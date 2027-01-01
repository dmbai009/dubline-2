//! Builds the Windows release: `dist/Dubline-2-<version>-Setup.exe` and a
//! portable `dist/Dubline-2-<version>-Windows-x64.zip`, both with the pinned
//! `cloudflared.exe` and the licenses of every bundled component, and the setup's
//! checksum file (`…-Setup.exe.sha256`), which updates read when GitHub's API is out
//! of reach. Publish all three with the release.
//!
//! `cargo run --release --bin dubline-package [-- --cloudflared <path>]`
//! Without `--cloudflared`, the pinned release is downloaded from GitHub and
//! verified by its SHA-256.
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The Cloudflared release the original Dubline pins (`tools/download-cloudflared.js`).
const CLOUDFLARED_VERSION: &str = "2026.9.3";
const CLOUDFLARED_SHA256: &str = "f096265ec2fcbe9bb6e2d64268db167ced3fcbb83d894bdb9e2fcdb26f2ea7e2";

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn cloudflared(root: &Path, explicit: Option<PathBuf>) -> Result<Vec<u8>> {
    let cache = root.join("target").join(format!("cloudflared-{CLOUDFLARED_VERSION}.exe"));
    let bytes = match explicit {
        Some(path) => fs::read(&path).with_context(|| format!("Reading {}", path.display()))?,
        None if cache.is_file() => fs::read(&cache)?,
        None => {
            let url = format!("https://github.com/cloudflare/cloudflared/releases/download/{CLOUDFLARED_VERSION}/cloudflared-windows-amd64.exe");
            println!("Downloading cloudflared {CLOUDFLARED_VERSION}…");
            dubline::desktop::download(&url, 200 << 20, &|_, _| {})?
        }
    };
    ensure!(sha256(&bytes) == CLOUDFLARED_SHA256, "cloudflared is not the pinned {CLOUDFLARED_VERSION} release");
    fs::write(&cache, &bytes)?;
    Ok(bytes)
}

/// License files of every crate compiled into the Windows application.
fn third_party(root: &Path) -> Result<BTreeMap<String, Vec<(String, Vec<u8>)>>> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"])
        .current_dir(root)
        .output()?;
    ensure!(output.status.success(), "cargo metadata failed");
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let mut licenses = BTreeMap::new();
    for (name, dir, expression) in shipped(&metadata)? {
        licenses.insert(name.clone(), license_files(&dir, &name, &expression)?);
    }
    licenses.insert(
        format!("cloudflared-{CLOUDFLARED_VERSION}"),
        vec![("LICENSE".into(), fs::read(root.join("assets/licenses/cloudflared/LICENSE"))?)],
    );
    // Compiled in from vendor/rnnoise.
    licenses.insert(
        "rnnoise-70f1d256".into(),
        vec![
            ("LICENSE".into(), fs::read(root.join("assets/licenses/rnnoise/LICENSE"))?),
            ("PROVENANCE.md".into(), fs::read(root.join("assets/licenses/rnnoise/PROVENANCE.md"))?),
        ],
    );
    Ok(licenses)
}

/// The crates `cargo metadata` lists as built into the application: reachable from the root
/// through normal and build dependencies, not dev-only ones. Each comes as its `name-version`,
/// its source folder and its license expression.
fn shipped(metadata: &serde_json::Value) -> Result<Vec<(String, PathBuf, String)>> {
    let packages: BTreeMap<String, &serde_json::Value> = metadata["packages"]
        .as_array()
        .context("No packages")?
        .iter()
        .filter_map(|package| Some((package["id"].as_str()?.to_owned(), package)))
        .collect();
    let resolve = &metadata["resolve"];
    let nodes: BTreeMap<String, &serde_json::Value> = resolve["nodes"]
        .as_array()
        .context("No dependency graph")?
        .iter()
        .filter_map(|node| Some((node["id"].as_str()?.to_owned(), node)))
        .collect();
    let root_id = resolve["root"].as_str().context("No root package")?.to_owned();
    // Everything reachable through normal and build dependencies, not dev-only ones.
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([root_id.clone()]);
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        for dependency in nodes.get(&id).and_then(|node| node["deps"].as_array()).into_iter().flatten() {
            let kinds = dependency["dep_kinds"].as_array().cloned().unwrap_or_default();
            if kinds.iter().any(|kind| kind["kind"].as_str() != Some("dev")) {
                queue.extend(dependency["pkg"].as_str().map(str::to_owned));
            }
        }
    }
    let mut crates = Vec::new();
    for id in seen.into_iter().filter(|id| *id != root_id) {
        let Some(package) = packages.get(&id) else { continue };
        let name = format!("{}-{}", package["name"].as_str().unwrap_or("?"), package["version"].as_str().unwrap_or("?"));
        let dir = Path::new(package["manifest_path"].as_str().unwrap_or_default()).parent().map(Path::to_path_buf).unwrap_or_default();
        crates.push((name, dir, package["license"].as_str().unwrap_or("see the crate").to_owned()));
    }
    Ok(crates)
}

/// The license files of a crate in `dir`, or a note of its license `expression` when it ships
/// none.
fn license_files(dir: &Path, name: &str, expression: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let upper = file.to_uppercase();
        if entry.path().is_file() && ["LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT"].iter().any(|prefix| upper.starts_with(prefix)) {
            files.push((file, fs::read(entry.path())?));
        }
    }
    files.sort();
    if files.is_empty() {
        files.push(("LICENSE-NOTE.txt".into(), format!("{name} is distributed under {expression}.\n").into_bytes()));
    }
    Ok(files)
}

fn main() -> Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let explicit = arguments.iter().position(|item| item == "--cloudflared").and_then(|index| arguments.get(index + 1)).map(PathBuf::from);
    let version = env!("CARGO_PKG_VERSION");
    println!("Building Dubline 2 {version}…");
    let status = Command::new("cargo")
        .args(["build", "--release", "--locked", "--bin", "dubline", "--bin", "dubline-setup"])
        .current_dir(&root)
        .status()?;
    ensure!(status.success(), "The release build failed");
    let release = root.join("target").join("release");
    let app = fs::read(release.join("dubline.exe"))?;
    let stub = fs::read(release.join("dubline-setup.exe"))?;
    let tunnel = cloudflared(&root, explicit)?;
    let licenses = third_party(&root)?;

    // The payload: the same files for the setup and the portable archive.
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
        writer.start_file(name, options)?;
        writer.write_all(bytes)?;
        Ok(())
    };
    add("dubline.exe", &app)?;
    add("cloudflared.exe", &tunnel)?;
    add("LICENSE", &fs::read(root.join("LICENSE"))?)?;
    add("README.md", &fs::read(root.join("README.md"))?)?;
    for guide in ["docs/mcp.md", "docs/mcp-media.md"] {
        add(guide, &fs::read(root.join(guide))?)?;
    }
    for (component, files) in &licenses {
        for (file, bytes) in files {
            add(&format!("Third-party licenses/{component}/{file}"), bytes)?;
        }
    }
    let payload = writer.finish()?.into_inner();

    let dist = root.join("dist");
    fs::create_dir_all(&dist)?;
    let portable = dist.join(format!("Dubline-2-{version}-Windows-x64.zip"));
    fs::write(&portable, &payload)?;
    let setup = dist.join(format!("Dubline-2-{version}-Setup.exe"));
    let mut installer = stub.clone();
    installer.extend_from_slice(&payload);
    installer.extend_from_slice(&(stub.len() as u64).to_le_bytes());
    installer.extend_from_slice(dubline::install::MAGIC);
    fs::write(&setup, &installer)?;
    if dubline::install::payload(&setup)? != (stub.len() as u64, payload.len() as u64) {
        bail!("The setup payload could not be read back");
    }
    let name = setup.file_name().context("setup name")?.to_string_lossy().into_owned();
    let checksum = dist.join(format!("{name}.sha256"));
    fs::write(&checksum, format!("{}  {name}\n", sha256(&installer)))?;
    for (path, bytes) in [(&setup, &installer), (&portable, &payload)] {
        println!("{}  {:.1} MB  sha256 {}", path.display(), bytes.len() as f64 / 1_048_576.0, sha256(bytes));
    }
    println!("{}", checksum.display());
    println!("{} third-party components", licenses.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn package(id: &str, dir: &Path, license: Option<&str>) -> serde_json::Value {
        json!({ "id": id, "name": id, "version": "1.0.0", "license": license, "manifest_path": dir.join(id).join("Cargo.toml") })
    }

    fn dependency(id: &str, kinds: &[Option<&str>]) -> serde_json::Value {
        json!({ "pkg": id, "dep_kinds": kinds.iter().map(|kind| json!({ "kind": kind })).collect::<Vec<_>>() })
    }

    #[test]
    fn licenses_cover_what_ships_and_nothing_built_only_for_tests() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ids = ["app", "runtime", "nested", "build-helper", "test-only", "both", "unreachable"];
        let metadata = json!({
            "packages": ids.iter().map(|id| package(id, dir.path(), Some("MIT OR Apache-2.0"))).collect::<Vec<_>>(),
            "resolve": {
                "root": "app",
                "nodes": [
                    { "id": "app", "deps": [
                        dependency("runtime", &[None]),
                        dependency("build-helper", &[Some("build")]),
                        dependency("test-only", &[Some("dev")]),
                        dependency("both", &[Some("dev"), None]),
                    ] },
                    { "id": "runtime", "deps": [dependency("nested", &[None])] },
                    { "id": "test-only", "deps": [dependency("unreachable", &[None])] },
                ]
            }
        });
        let names: BTreeSet<String> = shipped(&metadata)?.into_iter().map(|(name, _, _)| name).collect();
        let expected: BTreeSet<String> = ["both", "build-helper", "nested", "runtime"].iter().map(|id| format!("{id}-1.0.0")).collect();
        assert_eq!(names, expected);
        assert!(shipped(&json!({ "packages": [] })).is_err(), "Without a dependency graph nothing is assumed");
        Ok(())
    }

    #[test]
    fn license_files_are_found_in_any_spelling_or_noted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, bytes) in [("LICENSE-MIT", "mit"), ("license-apache.txt", "apache"), ("COPYING", "gpl"), ("NOTICE.md", "notice"), ("README.md", "readme")] {
            fs::write(dir.path().join(name), bytes)?;
        }
        fs::create_dir(dir.path().join("LICENSES"))?;
        let names: Vec<String> = license_files(dir.path(), "crate-1.0.0", "MIT")?.into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["COPYING", "LICENSE-MIT", "NOTICE.md", "license-apache.txt"]);
        let empty = tempfile::tempdir()?;
        let note = license_files(empty.path(), "bare-0.1.0", "Zlib")?;
        assert_eq!(note, [("LICENSE-NOTE.txt".to_owned(), b"bare-0.1.0 is distributed under Zlib.\n".to_vec())]);
        Ok(())
    }
}
