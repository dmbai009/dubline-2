//! Guest file queue. Workers download into private files. Only the calling thread
//! publishes verified files, reports progress and decides when to stop the batch.
use super::*;
use std::collections::VecDeque;
use tempfile::NamedTempFile;

mod resume;

pub(super) const SIZE_BATCH: usize = 1_024;
const WORKERS: usize = 3;
type Priority<'a> = Option<&'a (dyn Fn(&str) -> u64 + Sync)>;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncProgress {
    /// Bytes already on disk, including resumed prefixes.
    pub done: u64,
    /// Zero until all lengths are known (e.g. on earlier hosts).
    pub total: u64,
    /// New file bytes received this time (expanded, excluding restored prefixes).
    pub transferred: u64,
    /// Payload bytes on the network (before expansion).
    pub wire_bytes: u64,
    pub files_done: usize,
    pub files_total: usize,
    /// Index in the caller's input list, only on the event following a commit.
    pub installed: Option<usize>,
}

impl SyncProgress {
    pub fn fraction(self) -> f32 {
        if self.files_done == self.files_total { return 1.0; }
        let f = if self.total == 0 {
            self.files_done as f32 / self.files_total as f32
        } else {
            self.done as f32 / self.total as f32
        };
        f.min(0.9999)
    }
}

struct Meter {
    progress: SyncProgress,
    sizes: Vec<u64>,
    positions: Vec<u64>,
    bytes: u128,
    unknown: usize,
}

impl Meter {
    fn new(sizes: Vec<u64>) -> Self {
        let files_total = sizes.len();
        Self {
            progress: SyncProgress { files_total, ..Default::default() },
            positions: vec![0; files_total],
            bytes: sizes.iter().map(|&n| u128::from(n)).sum(),
            unknown: sizes.iter().filter(|&&size| size == 0).count(),
            sizes,
        }
    }

    fn advance(&mut self, i: usize, done: u64, size: u64, received: u64, wire_bytes: u64) {
        if self.sizes[i] == 0 { self.unknown -= 1; }
        self.bytes = self.bytes - u128::from(self.sizes[i]) + u128::from(size);
        self.sizes[i] = size;
        let p = &mut self.progress;
        if self.unknown == 0 { p.total = self.bytes.try_into().unwrap_or(u64::MAX); }
        p.transferred = p.transferred.saturating_add(received);
        p.wire_bytes = p.wire_bytes.saturating_add(wire_bytes);
        // Re-fetching from the host after a slow peer doesn't add to the file's size.
        let new = self.positions[i].max(done).min(size);
        p.done = (p.done - self.positions[i]).saturating_add(new);
        self.positions[i] = new;
    }
}

struct Pending {
    indices: VecDeque<usize>,
    sorted: Option<Instant>,
}

impl Pending {
    fn next(&mut self, names: &[&str], priority: Priority<'_>) -> Option<usize> {
        if let Some(key) = priority
            && self.sorted.is_none_or(|last| last.elapsed() >= Duration::from_millis(250))
        {
            // Re-evaluate the playhead without disturbing files in flight. Cap
            // how often a whole series is re-sorted on a fast LAN.
            self.indices.make_contiguous().sort_by_cached_key(|&i| (key(names[i]), i));
            self.sorted = Some(Instant::now());
        }
        self.indices.pop_front()
    }
}

#[test]
fn moving_the_playhead_changes_remaining_priorities() {
    let names = ["a", "b", "c", "d"];
    let mut queue = Pending { indices: (0..names.len()).collect(), sorted: None };
    let rank = |name: &str| u64::from(name != "c");
    assert_eq!(queue.next(&names, Some(&rank)), Some(2));
    queue.sorted = Some(Instant::now() - Duration::from_secs(1));
    assert_eq!(queue.next(&names, Some(&|name| u64::from(name != "d"))), Some(3));
    assert_eq!(queue.next(&names, None), Some(0));
    assert_eq!(queue.next(&names, None), Some(1));
    assert_eq!(queue.next(&names, None), None);
}

enum Transfer {
    Bytes(usize, u64, u64, u64, u64),
    Finished(usize, Result<(Asset, NamedTempFile)>),
}

struct Batch<'a> {
    guest: &'a Guest,
    store: &'a Store,
    cancel: &'a AtomicBool,
    /// One in-flight request per peer. If the peer times out, keep the
    /// reservation so no other worker pays the same timeout in this batch.
    unavailable_peers: Mutex<BTreeSet<(String, String)>>,
    stopped: AtomicBool,
}

impl Guest {
    /// Size hints cost one round trip for a typical episode. They do not
    /// authorize a download or replace checking each file against its hash.
    fn sizes_for(&self, names: &[&str], cancel: &AtomicBool) -> Result<Vec<u64>> {
        if !self.sizes || names.len() < 2 { return Ok(vec![0; names.len()]); }
        let mut sizes = Vec::with_capacity(names.len());
        for batch in names.chunks(SIZE_BATCH) {
            ensure!(!cancel.load(Ordering::Relaxed), "Join cancelled");
            let mut wire = self.connect()?;
            wire.send(&Request::Sizes {
                token: self.token.clone(),
                names: batch.iter().map(|&name| name.to_owned()).collect(),
            })?;
            match wire.response()? {
                Response::Sizes(values) if values.len() == batch.len() => sizes.extend(values),
                _ => bail!("Unexpected media lengths"),
            }
        }
        Ok(sizes)
    }

    pub(crate) fn sync_files_progress(
        &self,
        store: &Store,
        missing: &[&str],
        revision: Option<u64>,
        cancel: &AtomicBool,
        priority: Priority<'_>,
        report: &dyn Fn(SyncProgress),
    ) -> Result<()> {
        let _keep_alive = revision.filter(|_| !missing.is_empty()).map(|rev| self.keep_alive(rev, Duration::from_secs(15)));
        let stale = self.check_cached(store, missing, cancel)?;
        let mut seen = BTreeSet::new();
        let (original, names): (Vec<_>, Vec<_>) = missing.iter().copied().enumerate().filter(|&(_, name)| {
            seen.insert(name) && (stale.contains_key(name) || self.needs_media(store, name))
        }).unzip();
        if names.is_empty() { return Ok(()); }
        let sizes = self.sizes_for(&names, cancel).unwrap_or_else(|_| vec![0; names.len()]);
        let mut meter = Meter::new(sizes);
        let mut lost = MissingMedia { files: Vec::new(), refusals: Vec::new() };
        let queue = Mutex::new(Pending { indices: (0..names.len()).collect(), sorted: None });
        let batch = Batch { guest: self, store, cancel, unavailable_peers: Mutex::default(), stopped: AtomicBool::new(false) };
        std::thread::scope(|scope| -> Result<()> {
            let (tx, rx) = crossbeam_channel::bounded(8);
            for _ in 0..WORKERS.min(names.len()) {
                let (tx, batch, names, queue) = (tx.clone(), &batch, &names, &queue);
                scope.spawn(move || {
                    while batch.check().is_ok() {
                        let Some(i) = lock(queue).next(names, priority) else { break };
                        let result = batch.fetch(names[i], &|done, size, received, wire_bytes| {
                            if tx.send(Transfer::Bytes(i, done, size, received, wire_bytes)).is_err() {
                                batch.stopped.store(true, Ordering::Release);
                            }
                        });
                        if tx.send(Transfer::Finished(i, result)).is_err() { break; }
                    }
                });
            }
            drop(tx);
            // Drop the receiver on every exit, including callback panics, so
            // blocked workers can leave the scope. Stop in-flight transfers too.
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) { self.0.store(true, Ordering::Release); }
            }
            let _stop = Stop(&batch.stopped);
            for event in rx {
                batch.check()?;
                meter.progress.installed = None;
                match event {
                    Transfer::Bytes(i, done, size, received, wire_bytes) => meter.advance(i, done, size, received, wire_bytes),
                    Transfer::Finished(i, Ok((info, file))) => {
                        self.install_media(store, &info, file, stale.get(names[i]))?;
                        meter.progress.files_done += 1;
                        meter.progress.installed = Some(original[i]);
                    }
                    Transfer::Finished(i, Err(error)) if matches!(Error::find(&error), Some(Error::Other(_))) => {
                        lost.files.push(names[i].to_owned());
                        lost.refusals.push(format!("{error:#}"));
                        continue;
                    }
                    Transfer::Finished(_, Err(error)) => return Err(error),
                }
                report(meter.progress);
            }
            batch.check()?;
            if lost.files.is_empty() { Ok(()) } else { Err(lost.into()) }
        })
    }
}

impl Batch<'_> {
    fn check(&self) -> Result<()> {
        ensure!(!self.cancel.load(Ordering::Acquire) && !self.stopped.load(Ordering::Acquire), "Join cancelled");
        Ok(())
    }

    fn fetch(&self, name: &str, report: &dyn Fn(u64, u64, u64, u64)) -> Result<(Asset, NamedTempFile)> {
        self.check()?;
        let target = self.store.path(name)?;
        let mut file = archive::temp_in(archive::parent(&target))?;
        let saved = resume::Saved::open(self.store, name);
        let mut partial = PartialFile::default();
        let guest = self.guest;
        if (saved.is_some() || guest.peer_sharing()) && let Ok((info, peers)) = guest.locate(name) {
            ensure!(archive::valid_asset(&info), "Invalid media metadata");
            if let Some(saved) = saved {
                partial = saved.restore(&info, file.as_file_mut(), &|| self.check())?;
                if partial.done > 0 { report(partial.done, info.size, 0, 0); }
            }
            if partial.done == 0 {
                for peer in peers {
                    self.check()?;
                    let id = (peer.address.clone(), peer.key.clone());
                    if !guest.peer_sharing() || !lock(&self.unavailable_peers).insert(id.clone()) { continue; }
                    let pace = std::cell::Cell::new((Instant::now(), 0));
                    let last = std::cell::Cell::new(0);
                    let fetched = fetch_from_peer(&peer, &info, file.as_file_mut(), &|done| {
                        self.check()?;
                        let (since, before) = pace.get();
                        if since.elapsed() >= PEER_PACE.0 {
                            ensure!(done - before >= PEER_PACE.1, "The participant sends too slowly");
                            pace.set((Instant::now(), done));
                        }
                        let received = done - last.replace(done);
                        report(done, info.size, received, received);
                        Ok(())
                    });
                    if fetched.is_ok() {
                        lock(&self.unavailable_peers).remove(&id);
                        guest.peer_downloads.fetch_add(1, Ordering::Relaxed);
                        return Ok((info, file));
                    }
                    file.as_file_mut().set_len(0)?;
                    file.as_file_mut().rewind()?;
                }
            }
        }
        let result = receive_host(|| guest.connect_once(), &guest.token, name, file.as_file_mut(), &mut partial,
            &|| self.check(), report).with_context(|| format!("Downloading {name} from the host"));
        match result {
            Ok(info) => Ok((info, file)),
            Err(error) => {
                // Retaining a prefix is best-effort. Preserve the original failure.
                let _ = resume::save(self.store, &partial, file);
                Err(error)
            }
        }
    }
}
