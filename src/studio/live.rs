//! Guests can use the timeline and chat while a scene downloads. The live link and
//! polling share one downloader, owned by the guest session even during fallback.
use super::Event;
use crate::archive::Store;
use crate::model::Scene;
use crate::room::{Guest, Link, LinkEvent, MissingMedia, Presence, Snapshot, SyncProgress, Timing};
use crossbeam_channel::Sender;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

/// Time between tries to download what failed.
const RETRY: Duration = Duration::from_secs(2);

/// A scene can keep receiving updates throughout its initial download. Subsequent
/// small updates (e.g. one new take) wait for their file so they can play at once.
#[derive(Default)]
pub(super) struct Gate {
    closed: AtomicBool,
    position_ms: AtomicU64,
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    /// A download job runs.
    running: bool,
    /// Metadata for this scene has already reached the window.
    streaming: bool,
    identity: Option<(Option<String>, Option<String>)>,
    cancel: Arc<AtomicBool>,
    /// An update waits for its media, and newer ones wait behind it.
    holding: bool,
    /// The newest update waiting for the job.
    latest: Option<Snapshot>,
    /// Files of the scene the window shows that the host does not have: updates go on without
    /// them while the job asks for them again.
    absent: BTreeSet<String>,
}

pub(super) struct Live {
    link: Link,
}

impl Live {
    /// Starts the session of `guest`; its events reach the window as [`Event::Live`].
    pub(super) fn start(guest: &Guest, store: Store, generation: u64, events: Sender<Event>, ctx: eframe::egui::Context, shared: Arc<Gate>) -> Self {
        let owner = guest.clone();
        let link = Link::start(guest, Timing::default(), move |event| match event {
            LinkEvent::Snapshot(snapshot) => admit(&shared, &owner, &store, generation, &events, &ctx, snapshot),
            event => {
                let _ = events.send(Event::Live(generation, event));
                ctx.request_repaint();
            }
        });
        Self { link }
    }

    pub(super) fn set_presence(&self, presence: Presence) {
        self.link.set_presence(presence);
    }

    pub(super) fn set_activity(&self, activity: Option<u8>) {
        self.link.set_activity(activity);
    }
}

#[derive(Default)]
pub(super) struct Downloads(pub(super) Arc<Gate>);

impl Downloads {
    pub(super) fn reconnecting() -> Self {
        let downloads = Self::default();
        downloads.0.state.lock().unwrap_or_else(PoisonError::into_inner).streaming = true;
        downloads
    }

    pub(super) fn seek(&self, position: f64) {
        self.0.position_ms.store((position * 1000.) as u64, Ordering::Relaxed);
    }

    /// The window accepts the join snapshot immediately. Do not depend on a
    /// second snapshot arriving: a polling host may stay on that revision.
    pub(super) fn begin(&self, guest: Guest, store: Store, generation: u64, events: Sender<Event>, ctx: eframe::egui::Context, snapshot: Snapshot) {
        let gate = self.0.clone();
        let mut state = gate.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.identity = Some(identity(&snapshot));
        state.running = true;
        state.streaming = true;
        state.latest = Some(snapshot);
        drop(state);
        std::thread::spawn(move || download(&gate, &guest, &store, generation, &events, &ctx));
    }
}

impl Drop for Downloads {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner).cancel.store(true, Ordering::Release);
    }
}

fn identity(snapshot: &Snapshot) -> (Option<String>, Option<String>) {
    (snapshot.active_session.clone(), snapshot.scene.media.video.clone())
}

/// Lower numbers are dispatched first. Keep all uses of a split recording:
/// the playhead can move between queued files.
struct Priority<'a> {
    sources: [Option<&'a str>; 3],
    uses: BTreeMap<&'a str, Vec<(u64, u64)>>,
}

impl<'a> Priority<'a> {
    fn new(scene: &'a Scene) -> Self {
        let sources = [scene.media.video.as_deref(), scene.original_audio(), scene.backing_audio()];
        let mut uses = BTreeMap::<_, Vec<_>>::new();
        let mut insert = |asset: &'a str, start: f64, end: f64| {
            uses.entry(asset).or_default().push(((start * 1000.) as u64, (end * 1000.) as u64));
        };
        for line in &scene.lines {
            for name in line.take.asset.iter().chain(&line.reference) {
                insert(name, line.start, line.end);
            }
        }
        for clip in &scene.clips {
            insert(&clip.asset, clip.start, clip.start + clip.source_out - clip.source_in);
        }
        Self { sources, uses }
    }

    fn rank(&self, name: &str, position: u64) -> u64 {
        if let Some(index) = self.sources.iter().position(|&asset| asset == Some(name)) {
            return index as u64;
        }
        self.uses.get(name).into_iter().flatten()
            .map(|&(start, end)| {
                // Prefer upcoming speech to an equally close past line.
                let distance = start.saturating_sub(position).max(position.saturating_sub(end).saturating_mul(2));
                distance.saturating_add(3)
            })
            .min().unwrap_or(u64::MAX)
    }
}

#[derive(Debug)]
pub(super) struct Progress {
    pub transfer: SyncProgress,
    /// Only invalidate this waveform while the batch is still downloading.
    pub installed: Option<String>,
    pub started: Instant,
}

impl Progress {
    pub(super) fn percent(&self) -> u8 {
        (self.transfer.fraction() * 100.) as u8
    }

    /// Compressed bytes measure network use. ETA depends on how quickly
    /// original bytes are being reconstructed, excluding resumed prefixes.
    pub(super) fn speed_and_eta(&self) -> (f64, Option<u64>) {
        let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
        let remaining = self.transfer.total.saturating_sub(self.transfer.done);
        let eta = (remaining != 0 && self.transfer.transferred != 0)
            .then(|| (remaining as f64 * elapsed / self.transfer.transferred as f64).ceil() as u64);
        (self.transfer.wire_bytes as f64 / elapsed, eta)
    }
}

/// Downloads and local recordings that still need verification.
fn missing(snapshot: &Snapshot, store: &Store, guest: &Guest) -> BTreeSet<String> {
    let names = snapshot.scene.asset_refs().into_iter();
    names.filter(|name| guest.needs_media(store, name)).map(str::to_owned).collect()
}

pub(super) fn admit(gate: &Arc<Gate>, guest: &Guest, store: &Store, generation: u64, events: &Sender<Event>, ctx: &eframe::egui::Context, snapshot: Snapshot) {
    let mut state = gate.state.lock().unwrap_or_else(PoisonError::into_inner);
    if gate.closed.load(Ordering::Acquire) {
        return;
    }
    let next = identity(&snapshot);
    if let Some(previous) = &state.identity && *previous != next {
        // A host can also rotate the session id while replacing a single take.
        // In that case preserve the ordinary "ready before shown" guarantee.
        let new_video = previous.1 != next.1 && next.1.is_some();
        state.cancel.store(true, Ordering::Release);
        state.cancel = Arc::default();
        if !state.absent.is_empty() {
            let assets = snapshot.scene.asset_refs();
            state.absent.retain(|name| assets.contains(name.as_str()));
        }
        state.streaming |= new_video;
    }
    state.identity = Some(next);
    // Updates keep their order: while one waits for its media, newer ones wait behind it.
    if state.streaming {
        let _ = events.send(Event::Live(generation, LinkEvent::Snapshot(snapshot.clone())));
        ctx.request_repaint();
    } else if state.holding {
        state.latest = Some(snapshot);
        return;
    } else {
        let missing = missing(&snapshot, store, guest);
        if missing.is_subset(&state.absent) {
            // Files the scene no longer uses are not asked for any more.
            state.absent = missing;
            let _ = events.send(Event::Live(generation, LinkEvent::Snapshot(snapshot)));
            drop(state);
            ctx.request_repaint();
            return;
        }
    }
    state.holding = true;
    state.latest = Some(snapshot);
    if std::mem::replace(&mut state.running, true) {
        return;
    }
    drop(state);
    let (gate, guest, store, events, ctx) = (gate.clone(), guest.clone(), store.clone(), events.clone(), ctx.clone());
    std::thread::spawn(move || download(&gate, &guest, &store, generation, &events, &ctx));
}

/// Downloads the new media of the newest waiting update, then hands it to the window. An
/// update with files the host is missing is handed over without them, and they are asked for
/// until they come or the scene no longer uses them; updates that need nothing else pass
/// meanwhile.
fn download(gate: &Gate, guest: &Guest, store: &Store, generation: u64, events: &Sender<Event>, ctx: &eframe::egui::Context) {
    let mut last_error = None;
    let mut told = BTreeSet::new();
    // An update whose download failed, to try again unless a newer one comes.
    let mut again: Option<Snapshot> = None;
    let lock = || gate.state.lock().unwrap_or_else(PoisonError::into_inner);
    let interrupted = || gate.closed.load(Ordering::Acquire) || lock().latest.is_some();
    // A newer update does not wait for the next try.
    let pause = || {
        let next = Instant::now() + RETRY;
        while Instant::now() < next && !interrupted() {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let fetch = |names: &[&str], cancel: &AtomicBool, priority: Option<&(dyn Fn(&str) -> u64 + Sync)>| {
        if names.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        let sent = std::cell::Cell::new(None::<Instant>);
        let report = |transfer: SyncProgress| {
            let installed = transfer.installed.and_then(|index| names.get(index).map(|name| name.to_string()));
            if installed.is_none() && sent.get().is_some_and(|at| at.elapsed() < Duration::from_millis(120)) {
                return;
            }
            sent.set(Some(Instant::now()));
            let _ = events.send(Event::Download(generation, Some(Progress { transfer, installed, started })));
            ctx.request_repaint();
        };
        report(SyncProgress { files_total: names.len(), ..SyncProgress::default() });
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| guest.sync_files_progress(store, names, None, cancel, priority, &report)))
            .unwrap_or_else(|payload| Err(anyhow::anyhow!("Internal error: {}", crate::recovery::panic_message(payload.as_ref()))))
    };
    // A file can be missing or the local disk full while the link is healthy. Each problem is
    // told once.
    let mut tell = |error: &anyhow::Error, last_error: &mut Option<String>| {
        let message = format!("{error:#}");
        let news = match error.downcast_ref::<MissingMedia>() {
            Some(missing) => missing.files.iter().filter(|name| told.insert((*name).clone())).count() > 0,
            None => last_error.as_ref() != Some(&message),
        };
        *last_error = Some(message.clone());
        if news {
            let _ = events.send(Event::MediaFailed(generation, message));
        }
        ctx.request_repaint();
    };
    loop {
        let (update, cancel) = {
            let mut state = lock();
            if gate.closed.load(Ordering::Acquire) {
                state.running = false;
                return;
            }
            let update = state.latest.take().or(again.take());
            state.holding = update.is_some();
            if update.is_none() && state.absent.is_empty() {
                state.running = false;
                if last_error.is_some() {
                    let _ = events.send(Event::MediaArrived(generation));
                    ctx.request_repaint();
                }
                return;
            }
            (update, state.cancel.clone())
        };
        let Some(snapshot) = update else {
            pause();
            // One at a time: an update with new media does not wait for all of them.
            let absent = lock().absent.clone();
            for name in &absent {
                if interrupted() {
                    break;
                }
                match fetch(&[name.as_str()], &cancel, None) {
                    Ok(()) => {
                        lock().absent.remove(name);
                    }
                    Err(error) if cancel.load(Ordering::Acquire) => drop(error),
                    Err(error) => {
                        tell(&error, &mut last_error);
                        if !error.is::<MissingMedia>() {
                            break;
                        }
                    }
                }
            }
            let _ = events.send(Event::Download(generation, None));
            ctx.request_repaint();
            continue;
        };
        let (wanted, absent) = (missing(&snapshot, store, guest), lock().absent.clone());
        let new: Vec<&str> = wanted.difference(&absent).map(String::as_str).collect();
        let index = Priority::new(&snapshot.scene);
        let rank = |name: &str| index.rank(name, gate.position_ms.load(Ordering::Relaxed));
        let result = fetch(&new, &cancel, Some(&rank));
        let _ = events.send(Event::Download(generation, None));
        ctx.request_repaint();
        if cancel.load(Ordering::Acquire) {
            continue;
        }
        let failure = result.err();
        if let Some(error) = failure.as_ref().filter(|error| !error.is::<MissingMedia>()) {
            tell(error, &mut last_error);
            again = Some(snapshot);
            pause();
            continue;
        }
        let pending = missing(&snapshot, store, guest);
        {
            let mut state = lock();
            if cancel.load(Ordering::Acquire) {
                continue;
            }
            state.absent = pending;
            state.holding = state.latest.is_some();
            if state.streaming {
                state.streaming = state.holding;
                if !new.is_empty() {
                    let _ = events.send(Event::MediaArrived(generation));
                }
            } else {
                let _ = events.send(Event::Live(generation, LinkEvent::Snapshot(snapshot)));
            }
        }
        if let Some(error) = failure {
            tell(&error, &mut last_error);
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Line, Scene};
    use crate::room::{Edit, Host};
    use anyhow::{Context, Result, ensure};
    use crossbeam_channel::{Receiver, unbounded};

    const GENERATION: u64 = 7;

    /// A host and a guest with folders of their own, and the guest's window queue.
    struct Room {
        host: Host,
        guest: Guest,
        ours: Store,
        theirs: Store,
        sender: Sender<Event>,
        events: Receiver<Event>,
        _dir: tempfile::TempDir,
    }

    impl Room {
        fn open() -> Result<Self> {
            let dir = tempfile::tempdir()?;
            let theirs = Store::new(dir.path().join("host"))?;
            let ours = Store::new(dir.path().join("guest"))?;
            let mut scene = Scene::new("Studio".into());
            scene.roles = vec!["Hero".into()];
            scene.lines = vec![Line { id: 1, character: "Hero".into(), caption: "Line".into(), start: 1.0, end: 2.0, ..Line::default() }];
            let host = Host::start(0, "Alice".into(), scene, theirs.clone())?;
            let guest = Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
            let (sender, events) = unbounded();
            Ok(Self { host, guest, ours, theirs, sender, events, _dir: dir })
        }

        /// Gives the room's line this caption and reference; returns the room update.
        fn update(&self, caption: &str, reference: Option<&str>) -> Result<Snapshot> {
            let mut scene = self.host.snapshot().scene;
            let line = &mut scene.lines[0];
            line.caption = caption.into();
            line.reference = reference.map(Into::into);
            self.host.replace(scene, Vec::new())?;
            Ok(self.host.snapshot())
        }

        /// A room update with a file the host lost, and that file.
        fn update_with_lost_file(&self, caption: &str) -> Result<(Snapshot, String)> {
            let lost = file(&self.theirs, b"lost")?;
            let snapshot = self.update(caption, Some(&lost))?;
            std::fs::remove_file(self.theirs.path(&lost)?)?;
            Ok((snapshot, lost))
        }

        fn admit(&self, gate: &Arc<Gate>, snapshot: Snapshot) {
            admit(gate, &self.guest, &self.ours, GENERATION, &self.sender, &eframe::egui::Context::default(), snapshot);
        }

        /// The next event but for progress reports.
        fn next(&self, seconds: u64) -> Option<Event> {
            let deadline = Instant::now() + Duration::from_secs(seconds);
            loop {
                match self.events.recv_deadline(deadline).ok()? {
                    Event::Download(generation, _) => assert_eq!(generation, GENERATION),
                    event => return Some(event),
                }
            }
        }

        /// The next failure the window is told of, past the updates it is shown meanwhile.
        fn failure(&self) -> Result<String> {
            loop {
                match self.next(10) {
                    Some(Event::MediaFailed(GENERATION, message)) => return Ok(message),
                    event => caption(event)?,
                };
            }
        }

        /// Waits for the update with this caption; returns the captions shown before it and the
        /// failures told.
        fn until(&self, wanted: &str) -> Result<(Vec<String>, Vec<String>)> {
            let (mut shown, mut told) = (Vec::new(), Vec::new());
            loop {
                match self.next(10) {
                    Some(Event::MediaFailed(GENERATION, message)) => told.push(message),
                    event => {
                        let caption = caption(event)?;
                        if caption == wanted {
                            return Ok((shown, told));
                        }
                        shown.push(caption);
                    }
                }
            }
        }
    }

    /// The caption of a room update.
    fn caption(event: Option<Event>) -> Result<String> {
        match event.context("Nothing reached the window")? {
            Event::Live(GENERATION, LinkEvent::Snapshot(snapshot)) => Ok(snapshot.scene.lines[0].caption.clone()),
            Event::MediaFailed(GENERATION, message) => anyhow::bail!("A download failed: {message}"),
            _ => anyhow::bail!("Another event came"),
        }
    }

    fn file(store: &Store, bytes: &[u8]) -> Result<String> {
        use std::io::Write;
        let (name, mut temp) = store.allocate("wav", true)?;
        temp.write_all(bytes)?;
        store.commit(&name, temp)?;
        Ok(name)
    }

    fn eventually(what: &str, done: impl Fn() -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            ensure!(Instant::now() < deadline, "Timed out waiting: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    #[test]
    fn network_speed_excludes_compression_and_eta_excludes_already_resumed_bytes() {
        let progress = Progress {
            transfer: SyncProgress {
                done: 900_000, total: 1_000_000, transferred: 200_000, wire_bytes: 100_000,
                files_done: 1, files_total: 3, installed: None,
            },
            started: Instant::now() - Duration::from_secs(10),
            installed: None,
        };
        let (speed, eta) = progress.speed_and_eta();
        assert!((9_000.0..=10_000.0).contains(&speed));
        assert!(matches!(eta, Some(5 | 6)));
        assert_eq!(progress.percent(), 90);
    }

    #[test]
    fn seeking_reorders_the_unstarted_takes_but_not_the_sources() {
        let mut scene = Scene::new("Test".into());
        scene.media.video = Some("video".into());
        scene.media.original = Some("audio".into());
        for (name, start) in [("first", 0.), ("later", 40.), ("last", 60.)] {
            let mut line = Line { start, end: start + 10., ..Line::default() };
            line.take.asset = Some(name.into());
            scene.lines.push(line);
        }
        let index = Priority::new(&scene);
        let order = |position| {
            let mut queue = ["history", "last", "later", "first", "audio", "video"];
            queue.sort_by_key(|name| index.rank(name, position));
            queue
        };
        assert_eq!(order(0), ["video", "audio", "first", "later", "last", "history"]);
        assert_eq!(order(45_000), ["video", "audio", "later", "last", "first", "history"]);
        assert_eq!(order(65_000), ["video", "audio", "last", "later", "first", "history"]);
    }

    #[test]
    fn the_first_snapshot_downloads_even_if_there_is_no_live_link_or_new_revision() -> Result<()> {
        let room = Room::open()?;
        let name = file(&room.theirs, b"initial")?;
        let initial = room.update("first", Some(&name))?;
        let media = Downloads::default();
        media.begin(room.guest.clone(), room.ours.clone(), GENERATION, room.sender.clone(), eframe::egui::Context::default(), initial);
        assert!(matches!(room.next(10), Some(Event::MediaArrived(GENERATION))));
        assert_eq!(std::fs::read(room.ours.path(&name)?)?, b"initial");
        assert!(!room.guest.needs_media(&room.ours, &name));
        eventually("initial download ends", || !media.0.state.lock().unwrap().running)?;
        assert!(room.events.is_empty(), "The join snapshot must not replay after the media arrives");
        Ok(())
    }

    #[test]
    fn changes_pass_immediately_during_initial_sync_and_a_scene_switch_cancels_the_old_queue() -> Result<()> {
        let room = Room::open()?;
        let name = file(&room.theirs, b"first")?;
        let next = file(&room.theirs, b"second")?;
        let media = Downloads::default();
        // Hold the worker until both updates have been admitted.
        let cancel = {
            let mut state = media.0.state.lock().unwrap();
            state.streaming = true;
            state.running = true;
            state.cancel.clone()
        };
        room.admit(&media.0, room.update("chat", Some(&name))?);
        assert_eq!(caption(room.events.try_recv().ok())?, "chat");
        assert!(!cancel.load(Ordering::Acquire));
        let mut switched = room.update("another scene", Some(&next))?;
        switched.active_session = Some("second".to_owned());
        room.admit(&media.0, switched);
        assert_eq!(caption(room.events.try_recv().ok())?, "another scene");
        assert!(cancel.load(Ordering::Acquire));
        download(&media.0, &room.guest, &room.ours, GENERATION, &room.sender, &eframe::egui::Context::default());
        assert!(matches!(room.next(10), Some(Event::MediaArrived(GENERATION))));
        assert!(!room.ours.path(&name)?.exists());
        assert_eq!(std::fs::read(room.ours.path(&next)?)?, b"second");
        Ok(())
    }

    #[test]
    fn a_replaced_recording_is_repaired_before_showing_the_update() -> Result<()> {
        let room = Room::open()?;
        let key = file(&room.theirs, b"good")?;
        room.guest.sync(&room.ours, &room.update("initial", Some(&key))?.scene)?;
        let path = room.ours.path(&key)?;
        std::fs::write(&path, b"corrupt")?;
        let gate = Arc::new(Gate::default());
        room.admit(&gate, room.update("repaired", Some(&key))?);
        assert_eq!(caption(room.next(10))?, "repaired");
        assert_eq!(std::fs::read(path)?, b"good");
        Ok(())
    }

    #[test]
    fn updates_whose_media_is_here_pass_at_once_and_in_order() -> Result<()> {
        let room = Room::open()?;
        let here = file(&room.theirs, b"mine")?;
        room.guest.sync(&room.ours, &room.update("synced", Some(&here))?.scene)?;
        let gate = Arc::new(Gate::default());
        for text in ["one", "two", "three"] {
            room.admit(&gate, room.update(text, Some(&here))?);
        }
        let shown: Vec<String> = (0..3).map(|_| caption(room.events.try_recv().ok())).collect::<Result<_>>()?;
        assert_eq!(shown, ["one", "two", "three"]);
        assert!(room.events.is_empty() && !gate.state.lock().unwrap().running);
        Ok(())
    }

    #[test]
    fn an_update_reaches_the_window_once_its_media_is_downloaded() -> Result<()> {
        let room = Room::open()?;
        let there = file(&room.theirs, b"a take of the host")?;
        let gate = Arc::new(Gate::default());
        room.admit(&gate, room.update("with media", Some(&there))?);
        let mut progress = Vec::new();
        let shown = loop {
            match room.events.recv_timeout(Duration::from_secs(10))? {
                Event::Download(GENERATION, fraction) => progress.push(fraction),
                event => break event,
            }
        };
        assert_eq!(caption(Some(shown))?, "with media");
        assert_eq!(std::fs::read(room.ours.path(&there)?)?, b"a take of the host", "The file came before the update");
        assert!(matches!(progress.pop(), Some(None)), "The progress bar goes away");
        assert!(progress.iter().all(|p| p.as_ref().is_some_and(|p| (0.0..=1.0).contains(&p.transfer.fraction()))), "{progress:?}");
        let last = progress.last().unwrap().as_ref().unwrap();
        assert_eq!(last.transfer.files_done, 1);
        assert_eq!(last.installed.as_deref(), Some(there.as_str()));
        eventually("the download job ends", || !gate.state.lock().unwrap().running)
    }

    #[test]
    fn a_newer_update_comes_after_one_whose_media_is_missing_and_stays_the_last() -> Result<()> {
        let room = Room::open()?;
        let there = file(&room.theirs, b"new take")?;
        let gate = Arc::new(Gate::default());
        // The host lost a file of the first update.
        let (waiting, lost) = room.update_with_lost_file("waiting")?;
        room.admit(&gate, waiting);
        let message = room.failure()?;
        assert!(message.contains(&lost), "{message}");
        room.admit(&gate, room.update("skipped", None)?);
        room.admit(&gate, room.update("newest", Some(&there))?);
        // The older ones may be shown or left out, but only in their order.
        let (shown, _) = room.until("newest")?;
        let place = |caption: &String| ["waiting", "skipped"].iter().position(|name| name == caption);
        assert!(shown.is_sorted_by_key(place), "Out of order: {shown:?}");
        assert!(room.ours.path(&there)?.is_file());
        eventually("the download job ends", || !gate.state.lock().unwrap().running)?;
        let mut later = room.events.try_iter().filter_map(|event| caption(Some(event)).ok());
        assert!(later.all(|caption| caption == "newest"), "An older update came after the newest");
        // Later ones pass at once.
        room.admit(&gate, room.update("after", Some(&there))?);
        assert_eq!(caption(room.events.try_recv().ok())?, "after");
        Ok(())
    }

    #[test]
    fn a_failed_download_is_reported_once_and_tried_until_it_works() -> Result<()> {
        let room = Room::open()?;
        let gate = Arc::new(Gate::default());
        let (patient, late) = room.update_with_lost_file("patient")?;
        room.admit(&gate, patient);
        // Two attempts, one message.
        let (mut attempts, mut shown, mut messages) = (0, false, Vec::new());
        while attempts < 2 {
            match room.events.recv_timeout(Duration::from_secs(10))? {
                Event::Download(_, None) => attempts += 1,
                Event::Download(..) => {}
                Event::MediaFailed(_, message) => messages.push(message),
                event => shown |= caption(Some(event))? == "patient",
            }
        }
        // The host's disk is back.
        std::fs::write(room.theirs.path(&late)?, b"lost")?;
        eventually("the file arrives", || room.ours.path(&late).is_ok_and(|path| path.is_file()))?;
        assert_eq!(std::fs::read(room.ours.path(&late)?)?, b"lost");
        // With its file here the update is shown, if it was not before.
        if !shown {
            messages.extend(room.until("patient")?.1);
        }
        messages.extend(room.events.try_iter().filter_map(|event| match event {
            Event::MediaFailed(_, message) => Some(message),
            _ => None,
        }));
        assert_eq!(messages.len(), 1, "{messages:?}");
        Ok(())
    }

    #[test]
    fn a_missing_file_is_named_once_and_announced_when_it_arrives() -> Result<()> {
        let room = Room::open()?;
        let there = file(&room.theirs, b"here")?;
        let lost = file(&room.theirs, b"lost")?;
        let mut scene = room.host.snapshot().scene;
        scene.lines[0].reference = Some(lost.clone());
        scene.media.backing = Some(there.clone());
        room.host.replace(scene, Vec::new())?;
        let away = room.theirs.path(&lost)?;
        std::fs::remove_file(&away)?;
        let gate = Arc::new(Gate::default());
        room.admit(&gate, room.host.snapshot());
        assert_eq!(caption(room.next(10))?, "Line");
        assert!(room.ours.path(&there)?.is_file(), "The other files come at once");
        let message = room.failure()?;
        assert!(message.contains(&lost) && !message.contains(&there), "{message}");
        // The next change of the room names nothing twice.
        room.host.apply(Edit::Chat("Hello".into()))?;
        room.admit(&gate, room.host.snapshot());
        assert_eq!(caption(room.next(10))?, "Line");
        std::fs::write(&away, b"lost")?;
        assert!(matches!(room.next(10), Some(Event::MediaArrived(GENERATION))));
        assert!(room.ours.path(&lost)?.is_file());
        eventually("the download job ends", || !gate.state.lock().unwrap().running)
    }

    #[test]
    fn leaving_the_room_ends_a_download_that_keeps_failing() -> Result<()> {
        let room = Room::open()?;
        let (snapshot, _) = room.update_with_lost_file("late")?;
        let waiting = |snapshot| Mutex::new(GateState { running: true, latest: Some(snapshot), ..GateState::default() });
        let gate = Gate { state: waiting(snapshot.clone()), ..Default::default() };
        std::thread::scope(|scope| -> Result<()> {
            let job = scope.spawn(|| download(&gate, &room.guest, &room.ours, GENERATION, &room.sender, &eframe::egui::Context::default()));
            let told = room.failure();
            gate.closed.store(true, Ordering::Release);
            told?;
            eventually("the job ends", || job.is_finished())
        })?;
        assert!(!room.events.try_iter().any(|event| matches!(event, Event::MediaFailed(..))), "No second message");
        assert!(!gate.state.lock().unwrap().running);
        // Closed before it starts, a job does nothing at all.
        let gate = Gate { closed: AtomicBool::new(true), state: waiting(snapshot), ..Default::default() };
        download(&gate, &room.guest, &room.ours, GENERATION, &room.sender, &eframe::egui::Context::default());
        assert!(room.events.is_empty() && !gate.state.lock().unwrap().running);
        Ok(())
    }

    #[test]
    fn a_file_missing_on_the_host_does_not_hold_back_other_changes() -> Result<()> {
        let room = Room::open()?;
        let there = file(&room.theirs, b"a reference")?;
        let mut scene = room.host.snapshot().scene;
        scene.lines[0].reference = Some(there.clone());
        room.host.replace(scene, Vec::new())?;
        std::fs::remove_file(room.theirs.path(&there)?)?;
        let media = Downloads::default();
        let _live = Live::start(&room.guest, room.ours.clone(), GENERATION, room.sender.clone(), eframe::egui::Context::default(), media.0.clone());
        let expected = room.host.snapshot().scene.lines[0].clone();
        room.host.apply(Edit::UpdateLine { line: Line { caption: "Edited".into(), ..expected.clone() }, expected })?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut told = Vec::new();
        while let Ok(event) = room.events.recv_deadline(deadline) {
            match event {
                Event::Live(_, LinkEvent::Snapshot(snapshot)) if snapshot.scene.lines[0].caption == "Edited" => return Ok(()),
                Event::MediaFailed(_, message) => told.push(message),
                _ => {}
            }
        }
        anyhow::bail!("The edit did not reach the guest in 5 s; the window was only told {told:?}")
    }

    /// Forwards connections to `port`, each piece `delay` later: a room over the internet.
    fn far_away(port: u16, delay: Duration) -> Result<u16> {
        use std::io::{Read, Write};
        use std::net::{Shutdown, TcpListener, TcpStream};
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let near = listener.local_addr()?.port();
        std::thread::spawn(move || {
            for guest in listener.incoming().map_while(Result::ok) {
                let Ok(host) = TcpStream::connect(("127.0.0.1", port)) else { return };
                let (Ok(guest_too), Ok(host_too)) = (guest.try_clone(), host.try_clone()) else { return };
                for (mut from, mut to) in [(guest, host), (host_too, guest_too)] {
                    let _ = to.set_nodelay(true);
                    std::thread::spawn(move || {
                        let mut buffer = vec![0; 1 << 20];
                        while let Ok(count) = from.read(&mut buffer) {
                            std::thread::sleep(delay);
                            if count == 0 || to.write_all(&buffer[..count]).is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown(Shutdown::Write);
                    });
                }
            }
        });
        Ok(near)
    }

    #[test]
    fn edits_do_not_wait_for_files_already_known_to_be_missing() -> Result<()> {
        let room = Room::open()?;
        // Takes whose recordings the host no longer has.
        let mut scene = room.host.snapshot().scene;
        for index in 0..12 {
            let asset = file(&room.theirs, format!("take {index}").as_bytes())?;
            std::fs::remove_file(room.theirs.path(&asset)?)?;
            let line = Line { id: 2 + index, start: 3.0 + index as f64, end: 4.0 + index as f64, ..scene.lines[0].clone() };
            let take = crate::model::Take { asset: Some(asset), id: Some(format!("take-{index}")), recorded_by: Some("Alice".into()), ..Default::default() };
            scene.lines.push(Line { take, ..line });
        }
        room.host.replace(scene, Vec::new())?;
        let port = far_away(room.host.port, Duration::from_millis(40))?;
        let invite = room.host.invite("127.0.0.1").replace(&format!(":{}#", room.host.port), &format!(":{port}#"));
        let guest = Guest::join(&invite, &room.host.code, "Cid")?;
        let media = Downloads::default();
        let _live = Live::start(&guest, room.ours.clone(), GENERATION, room.sender.clone(), eframe::egui::Context::default(), media.0.clone());
        let wait = |wanted: &dyn Fn(&Event) -> bool| -> Result<()> {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !wanted(&room.events.recv_deadline(deadline)?) {}
            Ok(())
        };
        wait(&|event| matches!(event, Event::MediaFailed(..)))?;
        // The guest has the room and was told what is missing. Now the host types.
        for caption in ["first", "second", "third"] {
            let expected = room.host.snapshot().scene.lines[0].clone();
            let typed = Instant::now();
            room.host.apply(Edit::UpdateLine { line: Line { caption: caption.into(), ..expected.clone() }, expected })?;
            wait(&|event| matches!(event, Event::Live(_, LinkEvent::Snapshot(snapshot)) if snapshot.scene.lines[0].caption == caption))?;
            assert!(typed.elapsed() < Duration::from_secs(1), "\"{caption}\" reached the window after {:?}", typed.elapsed());
        }
        // Nor does an update with a new file wait for all the missing ones.
        let added = file(&room.theirs, b"a new reference")?;
        let mut scene = room.host.snapshot().scene;
        scene.lines[0].reference = Some(added.clone());
        room.host.replace(scene, Vec::new())?;
        let changed = Instant::now();
        wait(&|event| matches!(event, Event::Live(_, LinkEvent::Snapshot(snapshot)) if snapshot.scene.lines[0].reference.as_ref() == Some(&added)))?;
        assert!(changed.elapsed() < Duration::from_secs(3), "The new file came after {:?}", changed.elapsed());
        assert!(room.ours.path(&added)?.is_file(), "The file comes before the update");
        Ok(())
    }
}
