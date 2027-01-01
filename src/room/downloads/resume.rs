//! A cancelled or disconnected download can survive a new room session. Keep
//! complete frames outside the media tree, with a small self-describing footer.
//! A partial is never a playable asset and never carries a room key or a PIN.
use super::*;
use std::fs;
use std::io::SeekFrom;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    dubline_partial: Asset,
    bytes: u64,
    prefix_sha256: String,
}

fn path(store: &Store, name: &str) -> PathBuf {
    let key = hex::encode(Sha256::digest(name.as_bytes()));
    store.root().join(".dubline-partials").join(format!("{key}.part"))
}

pub(super) fn save(store: &Store, partial: &PartialFile, mut file: NamedTempFile) -> Result<()> {
    let Some(source) = &partial.source else { return Ok(()) };
    if partial.done == 0 || partial.done >= source.size || !archive::valid_asset(source) { return Ok(()); }
    let dest = path(store, &source.path);
    let dir = archive::parent(&dest);
    if !dir.exists() { fs::create_dir_all(dir)?; }
    ensure!(archive::plain_dir(dir), "Unexpected partial media directory");
    let footer = serde_json::to_vec(&Footer {
        dubline_partial: source.clone(),
        bytes: partial.done,
        prefix_sha256: hex::encode(partial.hash.clone().finalize()),
    })?;
    file.as_file_mut().set_len(partial.done)?;
    file.seek(SeekFrom::Start(partial.done))?;
    file.write_all(&footer)?;
    file.write_all(&(footer.len() as u32).to_be_bytes())?;
    file.as_file().sync_all()?;
    file.persist_noclobber(archive::long(&dest)).map_err(|e| e.error)?;
    Ok(())
}

pub(super) struct Saved {
    path: PathBuf,
    file: File,
    footer: Footer,
}

impl Saved {
    pub(super) fn open(store: &Store, name: &str) -> Option<Self> {
        let path = path(store, name);
        if !archive::plain_dir(archive::parent(&path)) || !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let mut file = File::open(&path).ok()?;
        let end = file.seek(SeekFrom::End(-4)).ok()?;
        let mut size = [0; 4];
        file.read_exact(&mut size).ok()?;
        let size = u32::from_be_bytes(size);
        if size > 1024 { return None; }
        let bytes = end.checked_sub(u64::from(size))?;
        file.seek(SeekFrom::Start(bytes)).ok()?;
        let mut data = vec![0; size as usize];
        file.read_exact(&mut data).ok()?;
        let footer: Footer = serde_json::from_slice(&data).ok()?;
        let source = &footer.dubline_partial;
        (source.path == name && archive::valid_asset(source) && footer.bytes == bytes && bytes > 0 && bytes < source.size)
            .then_some(Self { path, file, footer })
    }

    pub(super) fn restore(mut self, info: &Asset, target: &mut File, check: &dyn Fn() -> Result<()>) -> Result<PartialFile> {
        let mut partial = PartialFile::default();
        let source = self.footer.dubline_partial;
        if source.size == info.size && source.sha256 == info.sha256 {
            self.file.rewind()?;
            let mut buf = vec![0; CHUNK];
            while partial.done < self.footer.bytes {
                check()?;
                let count = (self.footer.bytes - partial.done).min(CHUNK as u64) as usize;
                self.file.read_exact(&mut buf[..count])?;
                target.write_all(&buf[..count])?;
                partial.hash.update(&buf[..count]);
                partial.done += count as u64;
            }
            if hex::encode(partial.hash.clone().finalize()) == self.footer.prefix_sha256 {
                partial.source = Some(source);
            } else {
                target.set_len(0)?;
                target.rewind()?;
                partial = PartialFile::default();
            }
        }
        drop(self.file);
        let _ = fs::remove_file(self.path);
        Ok(partial)
    }
}

#[test]
fn a_damaged_prefix_or_replaced_source_restarts_cleanly() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().into())?;
    let name = "media/test.mp4";
    let source = Asset { path: name.into(), size: 6, sha256: hex::encode(Sha256::digest(b"abcdef")) };
    for replaced in [false, true] {
        let mut file = archive::temp_in(root.path())?;
        file.write_all(b"abc")?;
        let mut partial = PartialFile { done: 3, source: Some(source.clone()), ..Default::default() };
        partial.hash.update(b"abc");
        save(&store, &partial, file)?;
        let mut current = source.clone();
        if replaced {
            current.sha256 = hex::encode(Sha256::digest(b"ghijkl"));
        } else {
            fs::OpenOptions::new().write(true).open(path(&store, name))?.write_all(b"X")?;
        }
        let mut file = tempfile::tempfile()?;
        let saved = Saved::open(&store, name).context("missing partial")?;
        let restored = saved.restore(&current, &mut file, &|| Ok(()))?;
        assert_eq!((restored.done, file.metadata()?.len(), file.stream_position()?), (0, 0, 0));
        assert!(!path(&store, name).exists());
    }
    Ok(())
}
