//! Optional, local-only diagnostics. Never serialize application objects,
//! arbitrary strings from drivers, paths, server messages or formatted errors.
use super::*;
use serde_json::{Value, json};
use std::collections::VecDeque;

const RECENT: usize = 12;

#[derive(Serialize)]
struct Failure {
    uptime_s: u64,
    category: &'static str,
    os_code: Option<i32>,
}

struct Run {
    kind: &'static str,
    started: Instant,
    outcome: Option<(&'static str, Duration)>,
}

impl Run {
    fn snapshot(&self) -> Value {
        let (result, duration) = self
            .outcome
            .unwrap_or_else(|| ("running", self.started.elapsed()));
        json!({"kind": self.kind, "result": result, "elapsed_ms": duration.as_millis()})
    }
}

/// Bounded history from this launch only. No log files, even after a crash.
pub(super) struct History {
    started: Instant,
    import: Option<Run>,
    export: Option<Run>,
    errors: VecDeque<Failure>,
    poll_failures: u64,
    lost_links: u64,
    last_join_route: Option<&'static str>,
    pub(super) restored: u64,
    pub(super) media_failures: u64,
    pub(super) saving: bool,
}

impl Default for History {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            import: None,
            export: None,
            errors: VecDeque::new(),
            poll_failures: 0,
            lost_links: 0,
            last_join_route: None,
            restored: 0,
            media_failures: 0,
            saving: false,
        }
    }
}

impl History {
    /// Keep only the transport of the submitted invitation. The form may
    /// change or be cleared before the user saves the connection failure.
    pub(super) fn joining(&mut self, invitation: &str) {
        self.last_join_route = Some(invite_route(invitation));
    }

    pub(super) fn start(&mut self, key: &str) {
        self.finish("superseded");
        let (slot, kind) = match key {
            "task.importingScene" => (&mut self.import, "scene"),
            "task.downloadingPack" => (&mut self.import, "pack"),
            "task.preparingVideo" => (&mut self.import, "local_video"),
            "task.exportingVideo" => (&mut self.export, "video"),
            "task.exportingMix" => (&mut self.export, "wav"),
            "task.exportingStems" => (&mut self.export, "stems"),
            "task.exportingPack" => (&mut self.export, "pack"),
            "task.savingProject" => (&mut self.export, "project_or_pack_copy"),
            _ => return,
        };
        *slot = Some(Run {
            kind,
            started: Instant::now(),
            outcome: None,
        });
    }

    pub(super) fn finish(&mut self, state: &'static str) {
        for run in [&mut self.import, &mut self.export].into_iter().flatten() {
            if run.outcome.is_none() {
                run.outcome = Some((state, run.started.elapsed()));
            }
        }
    }

    fn push(&mut self, category: &'static str, os_code: Option<i32>) {
        if self.errors.len() == RECENT {
            self.errors.pop_front();
        }
        self.errors.push_back(Failure {
            uptime_s: self.started.elapsed().as_secs(),
            category,
            os_code,
        });
    }

    pub(super) fn error(&mut self, error: &anyhow::Error) {
        let io = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>());
        let category = match RoomError::find(error) {
            Some(RoomError::Expired) => "session_expired",
            Some(RoomError::Removed) => "removed_from_room",
            Some(RoomError::Incompatible { .. }) => "incompatible_host",
            Some(RoomError::InvalidTake) => "invalid_upload",
            Some(RoomError::Locked { .. }) => "locked",
            Some(RoomError::TakeChanged) => "take_changed",
            Some(RoomError::SceneChanged) => "scene_changed",
            Some(RoomError::Overlap) => "clip_overlap",
            Some(_) => "room_refusal",
            _ if error.is::<workspace::NoSpace>() => "insufficient_space",
            _ if error.is::<workspace::StorageError>() => "workspace",
            _ if error.is::<audio::NoMicrophoneInput>() => "no_microphone_input",
            _ if error.is::<crate::room::UnverifiedRecording>() => "unverified_recording",
            _ if error.is::<RecordingProblem>() => "missing_or_damaged_recording",
            _ if media::Unsupported::find(error).is_some() => "unsupported_codec",
            _ if io.is_some() => "io",
            _ => "other",
        };
        self.push(category, io.and_then(std::io::Error::raw_os_error));
    }

    pub(super) fn poll_failed(&mut self, error: &anyhow::Error) {
        self.poll_failures += 1;
        self.error(error);
    }

    pub(super) fn link_failed(&mut self) {
        self.lost_links += 1;
        self.push("link_lost", None);
    }
}

/// Use fixed labels even when the adapter name came from an untrusted driver.
pub(super) fn gpu_family(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    [
        "GeForce RTX",
        "GeForce GTX",
        "NVIDIA",
        "Radeon",
        "AMD",
        "Intel Arc",
        "Intel",
        "Microsoft Basic Render Driver",
    ]
    .into_iter()
    .find(|label| lower.contains(&label.to_ascii_lowercase()))
    .unwrap_or("unknown")
}

fn invite_route(text: &str) -> &'static str {
    let (invitation, _) = entry::split_shared(text);
    let invite = invitation.as_deref().unwrap_or(text.trim());
    if invite.starts_with("relay://") {
        "relay"
    } else if invite.starts_with("https://") || invite.starts_with("http://") {
        "tunnel"
    } else if entry::is_invitation(invite) {
        "direct"
    } else {
        "unknown"
    }
}

fn audio_endpoint(input: bool, devices: &[String], selected: &str) -> Value {
    let selection = if selected.is_empty() {
        "default"
    } else if devices.iter().any(|name| name == selected) {
        "listed"
    } else {
        "not_listed"
    };
    let format = audio::last_format(input)
        .map(|(rate, channels)| json!({"rate_hz": rate, "channels": channels}));
    json!({"listed_devices": devices.len(), "selection": selection, "last_opened": format})
}

fn system() -> Value {
    let build = crate::desktop::registry_text(
        r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .and_then(|text| text.parse::<u32>().ok());
    let cpu = crate::desktop::registry_text(
        r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "VendorIdentifier",
    );
    let vendor = match cpu.as_deref() {
        Some("GenuineIntel") => "intel",
        Some("AuthenticAMD") => "amd",
        _ => "unknown",
    };
    #[cfg(windows)]
    let ram_mib = {
        windows::core::link!("kernel32.dll" "system" fn GetPhysicallyInstalledSystemMemory(kb: *mut u64) -> i32);
        let mut kb = 0;
        // SAFETY: the output pointer is valid for the duration of the call.
        (unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) } != 0).then_some(kb / 1024)
    };
    #[cfg(not(windows))]
    let ram_mib: Option<u64> = None;
    json!({
        "os": std::env::consts::OS, "arch": std::env::consts::ARCH, "windows_build": build,
        "cpu_vendor": vendor, "available_threads": std::thread::available_parallelism().ok().map(|n| n.get()),
        "installed_ram_mib": ram_mib,
    })
}

impl Studio {
    fn report_snapshot(&self) -> Value {
        let log = &self.diagnostic_log;
        let pending = self.pending.items();
        let guest_entry = self.launching && self.entry.page == entry::Page::Guest;
        let role = if self.guest() || guest_entry {
            "guest"
        } else if self.local() {
            "local"
        } else {
            "host"
        };
        let route = if self.guest() || guest_entry {
            log.last_join_route
                .unwrap_or_else(|| invite_route(&self.invite_input))
        } else {
            "not_applicable"
        };
        let peer_pings = self.peers.values().filter_map(|peer| peer.ping);
        let network = json!({
            "role": role, "participants": self.participants.len(), "guest_route": route,
            "guest_connected": self.guest(),
            "hosting_relay": self.session.hosting().is_some_and(|s| s.published.is_some()),
            "hosting_tunnel": self.session.hosting().is_some_and(|s| s.tunnel.is_some()),
            "protocol": self.session.guest().map(Guest::protocol),
            "live": self.session.joined().is_some_and(|s| s.link.is_some()),
            "ping_ms": self.ping, "min_peer_ping_ms": peer_pings.clone().min(), "max_peer_ping_ms": peer_pings.max(),
            "offline_attempts": self.offline, "download_in_progress": self.download.is_some(),
            "upload_limit_mb_s": self.prefs.upload_limit,
            "peer_sharing": self.session.guest().is_some_and(Guest::peer_sharing),
            "files_from_peers": self.session.guest().map(Guest::peer_downloads),
        });
        let video = self.info.map(|v| {
            json!({
                "width": v.width, "height": v.height, "fps": v.fps, "has_audio": v.has_audio,
                "duration_s": v.duration.round() as u64,
            })
        });
        let scene = json!({
            "kind": if self.scene.free() { "free" } else { "dub" }, "editor": self.scene.editor_mode,
            "lines": self.scene.lines.len(), "clips": self.scene.clips.len(),
            "audio_tracks": self.scene.media.audio_tracks.len(), "video": video,
            "preview_failed": self.preview_failed, "codec_issues": self.codec_problems.len(),
            "gpu_family": gpu_family(&self.gpu), "gpu_preview": self.display.is_some(),
            "acceleration": self.prefs.acceleration,
        });
        json!({
            "format": "dubline-diagnostics-v1", "version": env!("CARGO_PKG_VERSION"),
            "scene": scene, "network": network,
            "audio": {
                "input": audio_endpoint(true, &self.input_devices, &self.prefs.input),
                "output": audio_endpoint(false, &self.output_devices, &self.prefs.output),
                "mix_rate_hz": audio::RATE, "recording": self.recording.is_some(),
            },
            "storage": {
                "limit_gib": self.prefs.cache_gb, "cached_bytes_at_last_scan": self.cache_size.map(|(_, bytes)| bytes),
                "unavailable": self.storage_problem.is_some(), "save_failed": self.save_failed.get(),
            },
            "queue": {
                "unsent": pending.len(), "held": pending.iter().filter(|item| item.held.is_some()).count(),
                "inventory_complete": self.pending.inventory_complete(),
                "upload_in_progress": self.upload_in_flight.is_some(),
                "upload_failures": self.upload_failures, "edits": self.session.queued_edits(),
            },
            "since_launch": {
                "uptime_s": log.started.elapsed().as_secs(), "link_failures": log.lost_links,
                "poll_or_rejoin_failures": log.poll_failures, "connection_restorations": log.restored,
                "media_failures": log.media_failures, "recent_errors": log.errors,
                "last_import": log.import.as_ref().map(Run::snapshot), "last_export": log.export.as_ref().map(Run::snapshot),
            },
        })
    }

    pub(super) fn report_button(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        let button =
            widgets::CssButton::new(widgets::Kind::Outline, lang.tr("settings.saveDiagnostics"));
        if !ui
            .add_enabled(
                !self.diagnostic_log.saving && self.recording.is_none(),
                button,
            )
            .on_hover_text(lang.tr("settings.diagnosticsPrivacy"))
            .clicked()
        {
            return;
        }
        let name = format!("Dubline-diagnostics-{}.json", model::timestamp_ms());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_file_name(name)
            .save_file()
        {
            self.save_report_to(path);
        }
    }

    /// Write independently of the task slot. A report must not cancel an
    /// ongoing export, consume its completion event or change its outcome.
    fn save_report_to(&mut self, path: PathBuf) {
        if self.diagnostic_log.saving {
            return;
        }
        let mut report = self.report_snapshot();
        let root = self.store.root().to_owned();
        self.diagnostic_log.saving = true;
        self.job_or(
            move || {
                Event::DiagnosticReport((|| {
                    ensure!(
                        archive::extension(&path).as_deref() == Some("json")
                            && !workspace::managed_destination(&root, &path),
                        "Invalid report location"
                    );
                    report["system"] = system();
                    let mut file = archive::temp_in(archive::parent(&path))?;
                    serde_json::to_writer_pretty(file.as_file_mut(), &report)?;
                    file.as_file().sync_all()?;
                    file.persist_noclobber(archive::long(&path))
                        .map_err(|failure| failure.error)?;
                    Ok(())
                })())
            },
            |error| Event::DiagnosticReport(Err(error)),
        );
    }

    pub(super) fn report_written(&mut self, result: Result<()>) {
        self.diagnostic_log.saving = false;
        let key = if let Err(error) = result {
            self.diagnostic_log.error(&error);
            "settings.diagnosticsError"
        } else {
            "settings.diagnosticsSaved"
        };
        self.overlays.toast(self.prefs.locale.tr(key));
    }
}

#[cfg(test)]
mod tests {
    use super::super::reliability_tests::{queue_take, scene, studio, wait};
    use super::*;
    use crate::room::{LinkEvent, Message, PeerStatus};

    #[test]
    fn saved_report_is_anonymous_and_does_not_disturb_export() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(&dir.path().join("SECRET-workspace"))?;
        let secret = "SECRET";
        app.scene = scene();
        app.scene.title = secret.into();
        app.scene.kind = secret.into();
        app.scene.media.original_video_name = Some("SECRET.avi".into());
        app.prefs.name = secret.into();
        app.prefs.input = secret.into();
        app.prefs.output = secret.into();
        app.input_devices = vec![secret.into()];
        app.gpu = "NVIDIA SECRET".into();
        app.invite_input = "https://SECRET.invalid:9876/#token".into();
        app.invite_code = secret.into();
        app.launching = true;
        app.entry.page = entry::Page::Guest;
        app.launch.error = secret.into();
        app.message = secret.into();
        app.messages.push(Message {
            author: secret.into(),
            text: secret.into(),
            stamp: 1,
            system: None,
            params: Default::default(),
        });
        app.peers.insert(
            secret.into(),
            PeerStatus {
                ping: Some(36),
                activity: None,
            },
        );
        let id = queue_take(&mut app, 1)?;
        app.pending.hold(&id, secret)?;
        app.failure(anyhow::anyhow!("Could not open SECRET.wav"));
        app.failure(RoomError::Locked { by: secret.into() }.into());
        let export = app.begin("task.exportingMix");
        let path = dir.path().join("report.json");
        app.save_report_to(path.clone());
        wait(&mut app, |app| !app.diagnostic_log.saving);
        assert!(
            app.task
                .as_ref()
                .is_some_and(|task| Arc::ptr_eq(&task.cancel, &export))
        );
        let text = fs::read_to_string(path)?;
        assert!(!text.contains(secret) && !text.contains(&id) && !text.contains("token"));
        let report: Value = serde_json::from_str(&text)?;
        assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(report["system"]["os"], std::env::consts::OS);
        assert_eq!(report["scene"]["gpu_family"], "NVIDIA");
        assert_eq!(report["audio"]["input"]["selection"], "listed");
        assert_eq!(report["queue"]["held"], 1);
        assert_eq!(report["network"]["max_peer_ping_ms"], 36);
        assert_eq!(report["network"]["role"], "guest");
        assert_eq!(report["network"]["guest_route"], "tunnel");
        assert_eq!(report["since_launch"]["last_export"]["result"], "running");
        assert_eq!(
            report["since_launch"]["recent_errors"][1]["category"],
            "locked"
        );
        Ok(())
    }

    #[test]
    fn failed_guest_join_retains_only_the_attempted_transport_after_form_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        app.launching = true;
        app.enter_as(entry::Role::Guest);
        // Invalid key fails locally, before any network request.
        app.invite_input = "https://SECRET.invalid/#invalid-key".into();
        app.invite_code = "SECRET".into();
        app.join_room();
        app.invite_input.clear();
        wait(&mut app, |app| app.task.is_none());
        assert!(!app.launch.error.is_empty());
        let report = app.report_snapshot();
        assert_eq!(report["network"]["role"], "guest");
        assert_eq!(report["network"]["guest_connected"], false);
        assert_eq!(report["network"]["guest_route"], "tunnel");
        assert!(!report.to_string().contains("SECRET"));
        let key = "a".repeat(64);
        assert_eq!(
            invite_route(&format!("Join\nrelay://SECRET/room#{key}\nPIN: SECRET")),
            "relay"
        );
        assert_eq!(
            invite_route(&format!("Join\n127.0.0.1:1234#{key}\nPIN: SECRET")),
            "direct"
        );
        assert_eq!(invite_route(""), "unknown");
        Ok(())
    }

    #[test]
    fn history_bounds_errors_and_tracks_recovery_and_task_owners() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        for _ in 0..RECENT + 5 {
            app.diagnostic_log.poll_failed(&anyhow::anyhow!("SECRET"));
        }
        app.live_event(LinkEvent::Lost("SECRET".into()));
        app.live_event(LinkEvent::Clock {
            ping: 123,
            offset: 0,
        });
        let cancel = app.begin("task.importingScene");
        cancel.store(true, Ordering::Relaxed);
        assert!(!app.accept_result(&cancel));
        let old = app.begin("task.exportingMix");
        let current = app.begin("task.exportingVideo");
        app.events
            .send(Event::Operation(old, Ok("SECRET".into()), false))?;
        app.process_events();
        assert_eq!(
            app.report_snapshot()["since_launch"]["last_export"]["result"],
            "running"
        );
        let error = std::io::Error::from_raw_os_error(10054);
        app.events
            .send(Event::Operation(current, Err(error.into()), false))?;
        app.process_events();
        let report = app.report_snapshot();
        let history = &report["since_launch"];
        assert_eq!(history["recent_errors"].as_array().unwrap().len(), RECENT);
        assert_eq!(history["recent_errors"][RECENT - 1]["os_code"], 10054);
        assert_eq!(history["connection_restorations"], 1);
        assert_eq!(history["link_failures"], 1);
        assert_eq!(history["poll_or_rejoin_failures"], RECENT + 5);
        assert_eq!(history["last_import"]["result"], "cancelled");
        assert_eq!(history["last_export"]["kind"], "video");
        assert_eq!(history["last_export"]["result"], "failed");
        assert!(!report.to_string().contains("SECRET"));
        Ok(())
    }

    #[test]
    fn report_rejects_existing_files_managed_folders_and_wrong_extensions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = studio(dir.path())?;
        let existing = dir.path().join("personal.json");
        let managed = app.store.root().join("media").join("report.json");
        let wrong = dir.path().join("report.wav");
        fs::write(&existing, b"keep")?;
        for path in [&existing, &managed, &wrong] {
            app.save_report_to(path.clone());
            wait(&mut app, |app| !app.diagnostic_log.saving);
        }
        assert_eq!(app.diagnostic_log.errors.len(), 3);
        assert_eq!(fs::read(existing)?, b"keep");
        assert!(!managed.exists() && !wrong.exists());
        Ok(())
    }
}
