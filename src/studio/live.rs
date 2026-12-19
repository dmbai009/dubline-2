//! A guest's live room session as the window sees it: room updates reach the window once
//! the media they use is on disk; everything else goes straight through.
use super::Event;
use crate::archive::Store;
use crate::room::{Guest, Link, LinkEvent, Presence, Snapshot, Timing};
use crossbeam_channel::Sender;
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

/// Holds room updates back while their media downloads.
#[derive(Default)]
struct Gate {
    closed: AtomicBool,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    /// A download job runs.
    running: bool,
    /// The newest update waiting for it.
    latest: Option<Snapshot>,
}

pub(super) struct Live {
    link: Link,
    gate: Arc<Gate>,
}

impl Live {
    /// Starts the session of `guest`; its events reach the window as [`Event::Live`].
    pub(super) fn start(guest: &Guest, store: Store, generation: u64, events: Sender<Event>, ctx: eframe::egui::Context) -> Self {
        let gate = Arc::new(Gate::default());
        let (shared, owner) = (gate.clone(), guest.clone());
        let link = Link::start(guest, Timing::default(), move |event| match event {
            LinkEvent::Snapshot(snapshot) => admit(&shared, &owner, &store, generation, &events, &ctx, snapshot),
            event => {
                let _ = events.send(Event::Live(generation, event));
                ctx.request_repaint();
            }
        });
        Self { link, gate }
    }

    pub(super) fn set_presence(&self, presence: Presence) {
        self.link.set_presence(presence);
    }

    pub(super) fn set_activity(&self, activity: Option<u8>) {
        self.link.set_activity(activity);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.gate.closed.store(true, Ordering::Release);
    }
}

fn admit(gate: &Arc<Gate>, guest: &Guest, store: &Store, generation: u64, events: &Sender<Event>, ctx: &eframe::egui::Context, snapshot: Snapshot) {
    let mut state = gate.state.lock().unwrap_or_else(PoisonError::into_inner);
    // Updates keep their order: while a download runs, newer ones wait behind it.
    if state.running {
        state.latest = Some(snapshot);
        return;
    }
    let missing = snapshot
        .scene
        .asset_refs()
        .into_iter()
        .any(|name| store.path(name).is_ok_and(|path| !path.is_file()));
    if !missing {
        drop(state);
        let _ = events.send(Event::Live(generation, LinkEvent::Snapshot(snapshot)));
        ctx.request_repaint();
        return;
    }
    state.running = true;
    state.latest = Some(snapshot);
    drop(state);
    let (gate, guest, store, events, ctx) = (gate.clone(), guest.clone(), store.clone(), events.clone(), ctx.clone());
    std::thread::spawn(move || download(&gate, &guest, &store, generation, &events, &ctx));
}

/// Downloads the media of the newest waiting update, then hands it to the window.
fn download(gate: &Gate, guest: &Guest, store: &Store, generation: u64, events: &Sender<Event>, ctx: &eframe::egui::Context) {
    let mut last_error = None;
    loop {
        let snapshot = {
            let mut state = gate.state.lock().unwrap_or_else(PoisonError::into_inner);
            match state.latest.take() {
                Some(snapshot) if !gate.closed.load(Ordering::Acquire) => snapshot,
                _ => {
                    state.running = false;
                    return;
                }
            }
        };
        let report = |fraction: f32| {
            let _ = events.send(Event::Download(generation, Some(fraction)));
            ctx.request_repaint();
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guest.sync_media(store, &snapshot.scene, None, &gate.closed, &report)))
            .unwrap_or_else(|payload| Err(anyhow::anyhow!("Internal error: {}", crate::recovery::panic_message(payload.as_ref()))));
        let _ = events.send(Event::Download(generation, None));
        if gate.closed.load(Ordering::Acquire) {
            return;
        }
        match result {
            Ok(()) => {
                last_error = None;
                let _ = events.send(Event::Live(generation, LinkEvent::Snapshot(snapshot)));
            }
            Err(error) => {
                // A file can be missing or the local disk full while the link is healthy.
                let message = format!("{error:#}");
                if last_error.as_ref() != Some(&message) {
                    let _ = events.send(Event::MediaFailed(generation, message.clone()));
                    last_error = Some(message);
                    ctx.request_repaint();
                }
                // Try the same update again unless a newer one arrived meanwhile.
                let mut state = gate.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state.latest.is_none() {
                    state.latest = Some(snapshot);
                }
                drop(state);
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        ctx.request_repaint();
    }
}
