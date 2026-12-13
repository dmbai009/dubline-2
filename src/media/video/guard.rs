//! Keeps a decoder from taking the app down or hanging it: every call runs on the decoder's
//! own thread inside `catch_unwind`, and a call that does not answer in time gives the decoder
//! up (its thread is left behind; nothing waits for it again).
use super::{VideoDecoder, VideoFrame};
use crate::media::demux::Packet;
use anyhow::{Result, anyhow, bail};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

/// How long one decoder call may take before the decoder counts as hung.
pub const DEADLINE: Duration = Duration::from_secs(20);

enum Call {
    Decode(Packet),
    Flush,
    Reset,
}

type Answer = Result<Vec<VideoFrame>>;

/// A decoder running on its own thread.
pub struct Guarded {
    name: String,
    calls: Option<Sender<Call>>,
    answers: Receiver<Answer>,
    frames: VecDeque<VideoFrame>,
    deadline: Duration,
    broken: Option<String>,
}

impl Guarded {
    pub fn new(decoder: Box<dyn VideoDecoder>, deadline: Duration) -> Result<Self> {
        let name = decoder.name();
        let (calls, work) = unbounded::<Call>();
        let (reply, answers) = bounded::<Answer>(1);
        std::thread::Builder::new().name(format!("decoder: {name}")).spawn(move || {
            let mut decoder = decoder;
            while let Ok(call) = work.recv() {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    let result = match call {
                        Call::Decode(packet) => decoder.decode(&packet),
                        Call::Flush => decoder.flush(),
                        Call::Reset => {
                            decoder.reset_for_seek();
                            Ok(())
                        }
                    };
                    let mut frames = Vec::new();
                    while let Some(frame) = decoder.receive() {
                        frames.push(frame);
                    }
                    result.map(|()| frames)
                }));
                let answer = outcome.unwrap_or_else(|_| Err(anyhow!("The video decoder crashed")));
                if reply.send(answer).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self { name, calls: Some(calls), answers, frames: VecDeque::new(), deadline, broken: None })
    }

    fn call(&mut self, call: Call) -> Result<()> {
        if let Some(reason) = &self.broken {
            bail!("{reason}");
        }
        let Some(calls) = &self.calls else { bail!("The video decoder stopped") };
        if calls.send(call).is_err() {
            return Err(self.give_up(format!("The {} decoder stopped", self.name)));
        }
        match self.answers.recv_timeout(self.deadline) {
            Ok(Ok(frames)) => {
                self.frames.extend(frames);
                Ok(())
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(self.give_up(format!("The {} decoder stopped responding", self.name))),
        }
    }

    fn give_up(&mut self, reason: String) -> anyhow::Error {
        self.calls = None;
        self.broken = Some(reason.clone());
        anyhow!(reason)
    }
}

impl VideoDecoder for Guarded {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn decode(&mut self, packet: &Packet) -> Result<()> {
        self.call(Call::Decode(packet.clone()))
    }

    fn flush(&mut self) -> Result<()> {
        self.call(Call::Flush)
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.frames.pop_front()
    }

    fn reset_for_seek(&mut self) {
        self.frames.clear();
        let _ = self.call(Call::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Misbehaving {
        hang: bool,
    }

    impl VideoDecoder for Misbehaving {
        fn name(&self) -> String {
            "test".into()
        }
        fn decode(&mut self, packet: &Packet) -> Result<()> {
            if packet.data.first() == Some(&1) {
                panic!("decoder bug");
            }
            if self.hang {
                std::thread::sleep(Duration::from_secs(3600));
            }
            Ok(())
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
        fn receive(&mut self) -> Option<VideoFrame> {
            None
        }
        fn reset_for_seek(&mut self) {}
    }

    fn packet(byte: u8) -> Packet {
        Packet { track: 0, pts: 0.0, dts: None, duration: 0.0, keyframe: true, data: Arc::from(vec![byte]) }
    }

    #[test]
    fn a_panic_becomes_an_error() {
        let mut guarded = Guarded::new(Box::new(Misbehaving { hang: false }), DEADLINE).unwrap();
        assert!(guarded.decode(&packet(0)).is_ok());
        assert!(guarded.decode(&packet(1)).unwrap_err().to_string().contains("crashed"));
    }

    #[test]
    fn a_hang_gives_the_decoder_up() {
        let mut guarded = Guarded::new(Box::new(Misbehaving { hang: true }), Duration::from_millis(200)).unwrap();
        let started = std::time::Instant::now();
        assert!(guarded.decode(&packet(0)).unwrap_err().to_string().contains("stopped responding"));
        assert!(guarded.decode(&packet(0)).is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
