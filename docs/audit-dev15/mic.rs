#[cfg(test)]
mod dev15_audit {
    use super::*;
    #[test]
    fn no_first_block() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path().to_owned())?;
        let (_, (path, output)) = Capture::create(&store, RATE)?;
        let (tx, rx) = bounded(4);
        let signals = Signals::default();
        let lost = std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                write_recording(&rx, output, &path, 48000, None, &signals, MICROPHONE_SILENT)
            });
            std::thread::sleep(MICROPHONE_SILENT * 2 + Duration::from_millis(300));
            let lost = signals.lost.load(Ordering::Relaxed);
            drop(tx);
            let _ = job.join().unwrap();
            lost
        });
        assert!(
            lost,
            "no microphone callbacks for two timeout periods, no warning"
        );
        Ok(())
    }
}
