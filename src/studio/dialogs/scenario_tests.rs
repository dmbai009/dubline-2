//! Dialogs used as a person does: drawn without a window, clicked by their texts.
use super::super::launcher::HostMode;
use super::super::prompt::{Prompt, PromptAction};
use super::*;
use crate::room::Host;

fn studio_with(dir: &Path, settings: serde_json::Value) -> Result<(Studio, Context)> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join("settings.json"), settings.to_string())?;
    let ctx = Context::default();
    let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.to_path_buf())?;
    app.launching = false;
    Ok((app, ctx))
}

fn studio(dir: &Path) -> Result<(Studio, Context)> {
    studio_with(dir, serde_json::json!({ "check_updates": false, "name": "Ann" }))
}

fn frame(app: &mut Studio, ctx: &Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 2400.0))),
        events,
        // Animations end within a few frames.
        predicted_dt: 0.1,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.interface(ui));
    output.textures_delta.clear();
    output
}

/// The interface once nothing moves any more: a dialog takes a few frames to find its size.
fn settled(app: &mut Studio, ctx: &Context) -> egui::FullOutput {
    let mut last = Vec::new();
    for _ in 0..100 {
        let output = frame(app, ctx, Vec::new());
        let now = texts(&output);
        if now == last {
            return output;
        }
        last = now;
    }
    panic!("The interface keeps moving");
}

fn texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
    fn walk(shape: &egui::Shape, found: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(label) => found.push((label.galley.text().to_owned(), egui::Rect::from_min_size(label.pos, label.galley.size()))),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    output.shapes.iter().for_each(|shape| walk(&shape.shape, &mut found));
    found
}

fn shows(output: &egui::FullOutput, text: &str) -> bool {
    texts(output).iter().any(|(shown, _)| shown == text)
}

/// A 1600x800 window at 200% UI zoom.
fn compact_frame(app: &mut Studio, ctx: &Context, events: Vec<egui::Event>) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0))),
        events,
        predicted_dt: 0.1,
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| app.dialogs(ui.ctx()));
    output.textures_delta.clear();
    output
}

#[test]
fn compact_dialog_keeps_close_visible_with_a_long_error() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    let lang = app.prefs.locale;
    app.window = Window::Files;
    app.dialogs.files = FilesTab::Video;
    app.error = true;
    app.status = "Import failed\n".repeat(25);
    for _ in 0..6 {
        compact_frame(&mut app, &ctx, Vec::new());
    }
    let output = compact_frame(&mut app, &ctx, Vec::new());
    for label in [lang.tr("files.title"), lang.tr(CLOSE)] {
        let (_, rect) = texts(&output).into_iter().find(|(text, _)| text == label)
            .with_context(|| format!("missing {label}"))?;
        assert!(ctx.content_rect().contains_rect(rect), "{label} at {rect:?}");
    }
    Ok(())
}

#[test]
fn compact_dialog_tabs_keep_independent_scroll_positions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    let lang = app.prefs.locale;
    app.window = Window::Help;
    app.dialogs.help = HelpTab::Guide;
    let settle = |app: &mut Studio| {
        for _ in 0..12 {
            compact_frame(app, &ctx, Vec::new());
        }
        compact_frame(app, &ctx, Vec::new())
    };
    assert!(shows(&settle(&mut app), lang.tr("help.intro")));
    let cursor = egui::Event::PointerMoved(Pos2::new(400.0, 200.0));
    compact_frame(&mut app, &ctx, vec![cursor]);
    compact_frame(&mut app, &ctx, vec![egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, -400.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: egui::Modifiers::NONE,
    }]);
    assert!(!shows(&settle(&mut app), lang.tr("help.intro")));
    app.dialogs.help = HelpTab::Keys;
    assert!(shows(&settle(&mut app), lang.tr("keys.playPause")));
    app.dialogs.help = HelpTab::Guide;
    assert!(!shows(&settle(&mut app), lang.tr("help.intro")));
    Ok(())
}

/// Clicks the control with this text; returns what was copied to the clipboard.
fn click(app: &mut Studio, ctx: &Context, text: &str) -> Result<Vec<String>> {
    let output = settled(app, ctx);
    let at = texts(&output).into_iter().find(|(shown, _)| shown == text).with_context(|| format!("{text} is shown"))?.1.center();
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    let mut copied = Vec::new();
    for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)], vec![egui::Event::PointerGone]] {
        for command in frame(app, ctx, events).platform_output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                copied.push(text);
            }
        }
    }
    Ok(copied)
}

fn titled(title: &str) -> Scene {
    let mut scene = Scene::new(title.into());
    scene.roles = vec!["Hero".into()];
    scene.lines = vec![Line { id: 1, character: "Hero".into(), caption: "Hi".into(), start: 1.0, end: 2.0, ..Line::default() }];
    scene
}

/// A projects folder with one saved scene.
fn workspace_with(dir: &Path, title: &str) -> Result<()> {
    let library = Library::open(&Store::new(dir.to_path_buf())?)?;
    library.save(&Uuid::new_v4().to_string(), &titled(title), &[])
}

/// A studio hosting on this computer, with the connection dialog open.
fn hosting(dir: &Path) -> Result<(Studio, Context, u16, String)> {
    let (mut app, ctx) = studio(dir)?;
    let host = Host::start(0, "Ann".into(), titled("Room"), app.store.clone())?;
    let (port, code) = (host.port, host.code.clone());
    app.session = Session::Hosting(Box::new(HostSession::new(host)));
    app.window = Window::Connection;
    Ok((app, ctx, port, code))
}

fn address(app: &mut Studio, tab: ConnectionTab, address: &str) {
    app.dialogs.connection = tab;
    match tab {
        ConnectionTab::Vpn => app.dialogs.vpn_address = address.into(),
        ConnectionTab::Tunnel => app.dialogs.tunnel_endpoint = address.into(),
        _ => app.invite_address = address.into(),
    }
}

/// Joins with a copied invitation that names this computer by number, without a name lookup.
fn joins(invitation: &str, code: &str) -> Result<()> {
    let place = invitation.split_once('#').context("a key")?.0;
    place.parse::<std::net::SocketAddr>().with_context(|| format!("{place} is no address and port"))?;
    let guest = Guest::join(invitation, code, &format!("Bob{}", &Uuid::new_v4().simple().to_string()[..6]))?;
    guest.leave()
}

#[test]
fn copied_invitations_let_a_guest_in() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, port, code) = hosting(dir.path())?;
    let lang = app.prefs.locale;
    for (tab, place) in [
        (ConnectionTab::Direct, "127.0.0.1".to_owned()),
        (ConnectionTab::Vpn, " 127.0.0.1 ".to_owned()),
        (ConnectionTab::Tunnel, format!("127.0.0.1:{port}")),
    ] {
        address(&mut app, tab, &place);
        let link = click(&mut app, &ctx, lang.tr("desktop.copy"))?;
        assert_eq!(link.len(), 1, "{tab:?}: {link:?}");
        joins(&link[0], &code).with_context(|| format!("{tab:?}"))?;
        // The message with the PIN holds everything the guest's form needs.
        let message = click(&mut app, &ctx, lang.tr("desktop.copyAll"))?;
        let (invitation, pin) = entry::split_shared(message.first().context("copied")?);
        assert_eq!((invitation.as_deref(), pin.as_deref()), (Some(link[0].as_str()), Some(code.as_str())), "{tab:?}");
    }
    Ok(())
}

#[test]
fn an_incomplete_address_gives_no_invitation_to_copy() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, ..) = hosting(dir.path())?;
    let lang = app.prefs.locale;
    for (tab, place) in [
        (ConnectionTab::Direct, ""),
        (ConnectionTab::Direct, "my pc"),
        (ConnectionTab::Direct, "studio#1"),
        (ConnectionTab::Vpn, "0.0.0.0"),
        (ConnectionTab::Tunnel, ""),
        (ConnectionTab::Tunnel, "bore.example"),
        (ConnectionTab::Tunnel, ":27850"),
        (ConnectionTab::Tunnel, "bore.example:0"),
        (ConnectionTab::Tunnel, "bore.example:70000"),
    ] {
        address(&mut app, tab, place);
        for button in ["desktop.copy", "desktop.copyAll"] {
            assert_eq!(click(&mut app, &ctx, lang.tr(button))?, Vec::<String>::new(), "{tab:?} {place:?}");
        }
    }
    Ok(())
}

#[test]
fn an_address_with_a_scheme_or_port_never_becomes_a_broken_invitation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, port, code) = hosting(dir.path())?;
    let lang = app.prefs.locale;
    let mut broken = Vec::new();
    for (tab, place) in [
        // As ngrok shows it.
        (ConnectionTab::Tunnel, format!("tcp://127.0.0.1:{port}")),
        (ConnectionTab::Tunnel, format!("127.0.0.1 :{port}")),
        (ConnectionTab::Direct, format!("127.0.0.1:{port}")),
        (ConnectionTab::Vpn, format!("127.0.0.1:{port}")),
    ] {
        address(&mut app, tab, &place);
        // Refusing to copy is as good as correcting the address.
        for link in click(&mut app, &ctx, lang.tr("desktop.copy"))? {
            if let Err(error) = joins(&link, &code) {
                broken.push(format!("{tab:?} {place}: {error:#}"));
            }
        }
    }
    assert!(broken.is_empty(), "{broken:#?}");
    Ok(())
}

#[test]
fn the_launchers_choice_opens_the_matching_way_to_connect() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, port, _) = hosting(dir.path())?;
    let lang = app.prefs.locale;
    for (mode, tab) in [
        (HostMode::Cloudflare, ConnectionTab::Cloudflare),
        (HostMode::Direct, ConnectionTab::Direct),
        (HostMode::Relay, ConnectionTab::Relay),
        (HostMode::Porthole, ConnectionTab::Tunnel),
        (HostMode::Custom, ConnectionTab::Tunnel),
        (HostMode::Vpn, ConnectionTab::Vpn),
    ] {
        app.dialogs.connection_for(mode, (mode == HostMode::Vpn).then(|| "26.10.20.30".to_owned()));
        assert_eq!(app.dialogs.connection, tab);
    }
    // The detected VPN address is ready to share.
    let link = click(&mut app, &ctx, lang.tr("desktop.copy"))?;
    assert!(link.len() == 1 && link[0].starts_with(&format!("26.10.20.30:{port}#")), "{link:?}");
    // Starting again without a VPN keeps the address typed before.
    app.dialogs.connection_for(HostMode::Vpn, None);
    assert_eq!(app.dialogs.vpn_address, "26.10.20.30");
    Ok(())
}

fn open_audio_settings(app: &mut Studio) {
    app.dialogs.scope = SettingsScope::Personal;
    app.dialogs.settings = SettingsTab::Audio;
    app.window = Window::Settings;
}

#[test]
fn voice_settings_wait_for_apply_and_are_applied_together() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    let lang = app.prefs.locale;
    let mut scene = titled("Mine");
    let noise = model::NoiseSetting { enabled: true, strength: 0.4 };
    scene.noise_reduction.actors.insert("Ann".into(), noise.clone());
    app.adopt(scene, Vec::new());
    open_audio_settings(&mut app);
    let apply = lang.tr("settings.applySceneVoiceSettings");
    assert!(!shows(&settled(&mut app, &ctx), apply), "Nothing to apply yet");
    click(&mut app, &ctx, "+10 ms")?;
    click(&mut app, &ctx, "+10 ms")?;
    assert!(!app.scene.take_latency.contains_key("Ann"));
    // Closing Settings does not lose the change.
    app.window = Window::None;
    settled(&mut app, &ctx);
    open_audio_settings(&mut app);
    click(&mut app, &ctx, apply)?;
    assert_eq!(app.scene.take_latency.get("Ann"), Some(&20.0));
    assert_eq!(app.scene.noise_reduction.actors.get("Ann"), Some(&noise), "Sent with the delay, not reset");
    assert!(!shows(&settled(&mut app, &ctx), apply));
    Ok(())
}

#[test]
fn unapplied_voice_settings_stay_with_their_scene() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    let apply = app.prefs.locale.tr("settings.applySceneVoiceSettings");
    app.switch_document(Uuid::new_v4().to_string(), titled("First"), Vec::new())?;
    open_audio_settings(&mut app);
    click(&mut app, &ctx, "+10 ms")?;
    assert!(shows(&settled(&mut app, &ctx), apply));
    app.window = Window::None;
    settled(&mut app, &ctx);
    app.switch_document(Uuid::new_v4().to_string(), titled("Second"), Vec::new())?;
    open_audio_settings(&mut app);
    assert!(!shows(&settled(&mut app, &ctx), apply), "Nothing was changed for the second scene");
    Ok(())
}

#[test]
fn a_projects_folder_that_cannot_be_used_changes_nothing() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let other = dir.path().join("Other");
    workspace_with(&other, "Elsewhere")?;
    let (mut app, _) = studio(&dir.path().join("data"))?;
    app.switch_document(Uuid::new_v4().to_string(), titled("Home"), Vec::new())?;
    let before = (app.store.root().to_path_buf(), app.prefs.workspace.clone(), app.prefs.active_scene.clone());
    let unchanged = |app: &Studio| {
        assert_eq!((app.store.root().to_path_buf(), app.prefs.workspace.clone(), app.prefs.active_scene.clone()), before);
        assert_eq!(app.scene.title, "Home");
    };
    // While something runs, and while a room is open.
    app.begin("task.exportingVideo");
    assert!(app.use_workspace(other.clone()).is_err());
    unchanged(&app);
    app.task = None;
    let host = Host::start(0, "Ann".into(), app.scene.clone(), app.store.clone())?;
    app.session = Session::Hosting(Box::new(HostSession::new(host)));
    assert!(app.use_workspace(other.clone()).is_err());
    unchanged(&app);
    app.session = Session::default();
    // A folder that cannot exist: the question's answer explains it.
    let blocked = dir.path().join("file");
    fs::write(&blocked, b"not a folder")?;
    app.answer(Prompt::confirm(String::new(), PromptAction::UseWorkspace(blocked.join("Dubline"))), true, false);
    assert!(app.error && !app.status.is_empty());
    unchanged(&app);
    // Settings that cannot be saved would forget the folder at the next start.
    let settings = std::mem::replace(&mut app.settings_path, blocked.join("settings.json"));
    assert!(app.use_workspace(other.clone()).is_err());
    unchanged(&app);
    app.settings_path = settings;
    // Declined, then accepted.
    app.answer(Prompt::confirm(String::new(), PromptAction::UseWorkspace(other.clone())), false, false);
    unchanged(&app);
    app.answer(Prompt::confirm(String::new(), PromptAction::UseWorkspace(other)), true, false);
    assert_eq!(app.scene.title, "Elsewhere");
    Ok(())
}

#[test]
fn saved_packs_follow_the_projects_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(&dir.path().join("data"))?;
    let other = dir.path().join("Other");
    workspace_with(&other, "Elsewhere")?;
    for (root, name) in [(app.store.root().to_path_buf(), "home.zip"), (other.clone(), "away.zip")] {
        fs::create_dir_all(root.join("packs"))?;
        fs::write(root.join("packs").join(name), b"PK")?;
    }
    app.dialogs.files = FilesTab::Packs;
    app.window = Window::Files;
    let output = settled(&mut app, &ctx);
    assert!(shows(&output, "home.zip") && !shows(&output, "away.zip"));
    app.window = Window::None;
    app.use_workspace(other)?;
    settled(&mut app, &ctx);
    app.window = Window::Files;
    let output = settled(&mut app, &ctx);
    assert!(shows(&output, "away.zip") && !shows(&output, "home.zip"));
    Ok(())
}

/// A studio whose projects are in `Dubline` on another drive.
fn studio_on_another_drive(dir: &Path) -> Result<(Studio, Context, PathBuf)> {
    let projects = dir.join("drive").join("Dubline");
    let data = dir.join("data");
    let (app, ctx) = studio_with(&data, serde_json::json!({ "check_updates": false, "name": "Ann", "workspace": projects }))?;
    ensure!(app.store.root() == projects, "The studio uses the chosen folder");
    Ok((app, ctx, projects))
}

#[cfg(windows)]
#[test]
fn deleting_all_data_removes_the_projects_and_reports_what_it_could_not() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let (mut app, _ctx, projects) = studio_on_another_drive(dir.path())?;
    // Another program holds one of Dubline's files.
    let _held = fs::OpenOptions::new().write(true).create_new(true).share_mode(0).open(app.data_dir.join("crash.log"))?;
    app.switch_document(Uuid::new_v4().to_string(), titled("Old work"), Vec::new())?;
    let clip = projects.join("media").join(format!("{}.mp4", Uuid::new_v4()));
    fs::write(&clip, b"media")?;
    archive::register_path(&clip);
    let other = projects.join("media").join(format!("{}.mp4", Uuid::new_v4()));
    fs::write(&other, b"user file")?;
    let beside = dir.path().join("drive").join("Other work.txt");
    fs::write(&beside, b"keep")?;
    // Declined, nothing happens.
    app.answer(Prompt::confirm(String::new(), PromptAction::ClearData), false, false);
    assert!(workspace::is_workspace(&projects));
    app.answer(Prompt::confirm(String::new(), PromptAction::ClearData), true, false);
    assert!(!workspace::is_workspace(&projects) && !clip.exists());
    assert_eq!(fs::read(other)?, b"user file");
    assert!(beside.exists(), "Only the projects folder is Dubline's");
    assert!(app.error && !app.close_confirmed, "Dubline stays open to say so");
    let message = app.prefs.locale.tf("desktop.clearData.error", &[("message", &"")]);
    assert!(app.status.starts_with(message.split("  ").next().unwrap_or_default().trim_end()), "{}", app.status);
    Ok(())
}

#[test]
fn deleting_all_data_keeps_files_that_are_not_dublines() -> Result<()> {
    let dir = tempfile::tempdir()?;
    // The person's folder, named Dubline, chosen for the projects as it is.
    let projects = dir.path().join("drive").join("Dubline");
    fs::create_dir_all(projects.join("Holiday"))?;
    fs::write(projects.join("final cut.mp4"), b"my export")?;
    fs::write(projects.join("Holiday").join("beach.jpg"), b"my photo")?;
    let (mut app, _ctx, projects) = studio_on_another_drive(dir.path())?;
    app.switch_document(Uuid::new_v4().to_string(), titled("Old work"), Vec::new())?;
    app.answer(Prompt::confirm(String::new(), PromptAction::ClearData), true, false);
    assert!(!workspace::is_workspace(&projects), "Dubline's own data is gone");
    assert!(projects.join("final cut.mp4").exists() && projects.join("Holiday").join("beach.jpg").exists());
    Ok(())
}

#[test]
fn deleted_data_is_not_saved_again_while_the_window_closes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, projects) = studio_on_another_drive(dir.path())?;
    let data = app.data_dir.clone();
    app.switch_document(Uuid::new_v4().to_string(), titled("Old work"), Vec::new())?;
    // Changes that wait for their delayed save.
    app.edit_room(Edit::SetTitle("Edited a moment ago".into()));
    app.save_prefs_later();
    assert!(app.unsaved.is_some());
    app.answer(Prompt::confirm(String::new(), PromptAction::ClearData), true, false);
    assert!(!app.error && app.close_confirmed, "{}", app.status);
    // The last frames, and what closing does.
    frame(&mut app, &ctx, Vec::new());
    app.prefs.name = "Bob".into();
    eframe::App::on_exit(&mut app);
    assert!(!projects.exists() && !data.exists());
    Ok(())
}

#[test]
fn the_question_before_deleting_all_data_names_the_projects_folder() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx, projects) = studio_on_another_drive(dir.path())?;
    app.dialogs.scope = SettingsScope::Personal;
    app.dialogs.settings = SettingsTab::Storage;
    app.dialogs.association = Some(false);
    app.window = Window::Settings;
    let lang = app.prefs.locale;
    click(&mut app, &ctx, lang.tr("desktop.clearData.button"))?;
    let prompt = app.prompt.as_ref().context("a question")?;
    assert_eq!(prompt.action, PromptAction::ClearData);
    assert!(prompt.title.contains(&projects.display().to_string()), "{}", prompt.title);
    assert!(projects.exists(), "Nothing is deleted before the answer");
    Ok(())
}

#[test]
fn scenes_are_renamed_and_deleted_wherever_they_are_open() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = studio(dir.path())?;
    let (open, other) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    app.switch_document(other.clone(), titled("Other"), Vec::new())?;
    app.switch_document(open.clone(), titled("Open"), Vec::new())?;
    let answer = |app: &mut Studio, action: PromptAction, text: Option<&str>, accepted: bool| {
        let mut prompt = Prompt::confirm(String::new(), action);
        prompt.text = text.map(str::to_owned);
        app.answer(prompt, accepted, false);
    };
    // The open scene through its own edit, another one in the library.
    answer(&mut app, PromptAction::RenameScene(open.clone()), Some("  Episode 1 "), true);
    assert_eq!(app.scene.title, "Episode 1");
    answer(&mut app, PromptAction::RenameScene(other.clone()), Some("Episode 2"), true);
    assert_eq!((app.scene.title.as_str(), app.library.read(&other)?.scene.title.as_str()), ("Episode 1", "Episode 2"));
    assert_eq!(app.library.read(&other)?.scene.lines.len(), 1, "Only the title changes");
    // No name, or no answer.
    answer(&mut app, PromptAction::RenameScene(open.clone()), Some("   "), true);
    answer(&mut app, PromptAction::RenameScene(other.clone()), Some("Nothing"), false);
    assert_eq!((app.scene.title.as_str(), app.library.read(&other)?.scene.title.as_str()), ("Episode 1", "Episode 2"));
    // The open scene cannot be deleted under the person's hands.
    app.persist()?;
    answer(&mut app, PromptAction::DeleteScene(open.clone()), None, true);
    assert!(app.library.read(&open).is_ok());
    answer(&mut app, PromptAction::DeleteScene(other.clone()), None, false);
    assert!(app.library.read(&other).is_ok());
    answer(&mut app, PromptAction::DeleteScene(other.clone()), None, true);
    assert!(app.library.read(&other).is_err() && app.library_entries.iter().all(|entry| entry.id != other));
    // One that is gone already is reported.
    assert!(!app.error);
    answer(&mut app, PromptAction::DeleteScene(other), None, true);
    assert!(app.error);
    Ok(())
}

#[test]
fn only_a_confirmed_discard_forgets_an_unsent_take() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, _) = studio(dir.path())?;
    // Two lines: a newer take of the same line would replace the older one.
    let mut scene = titled("Room");
    scene.lines.push(Line { id: 2, character: "Hero".into(), caption: "Bye".into(), start: 3.0, end: 4.0, ..Line::default() });
    app.adopt(scene, Vec::new());
    let mut ids = Vec::new();
    for line in [1, 2] {
        let id = Uuid::new_v4().to_string();
        let take = Take { asset: Some("recordings/take.wav".into()), upload_id: Some(id.clone()), ..Take::default() };
        let entry = app.pending_entry(line, None, take, None);
        app.pending.push(entry, None)?;
        ids.push(id);
    }
    let waiting = |app: &Studio| ids.iter().map(|id| app.pending.get(id).is_some()).collect::<Vec<_>>();
    app.answer(Prompt::confirm(String::new(), PromptAction::DiscardTake(ids[0].clone())), false, false);
    assert_eq!(waiting(&app), [true, true], "Declined, both wait on");
    app.answer(Prompt::confirm(String::new(), PromptAction::DiscardTake(ids[0].clone())), true, false);
    assert_eq!(waiting(&app), [false, true]);
    // It does not come back at the next start.
    drop(app);
    let app = Studio::new_at(Context::default(), "test".into(), None, dir.path().to_path_buf())?;
    assert_eq!(waiting(&app), [false, true]);
    Ok(())
}

#[test]
fn a_task_card_shows_the_result_of_its_own_task() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    for (result, error) in [(Err(anyhow::anyhow!("The drive is gone")), true), (Ok("Exported".to_owned()), false)] {
        app.overlays.operations.clear();
        let cancel = app.begin("task.exportingVideo");
        frame(&mut app, &ctx, Vec::new());
        assert_eq!(app.overlays.operations.len(), 1);
        app.events.send(Event::Operation(cancel, result, false))?;
        app.process_events();
        let output = settled(&mut app, &ctx);
        assert_eq!(app.error, error);
        assert_eq!(shows(&output, "The drive is gone"), error);
        assert_eq!(shows(&output, "Exported"), !error);
        assert!(app.operation.is_none(), "The card is finished");
    }
    Ok(())
}

#[test]
fn the_card_of_a_loaded_video_shows_no_older_error() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut app, ctx) = studio(dir.path())?;
    app.failure(anyhow::anyhow!("The drive is gone"));
    app.overlays.toast = None;
    app.begin("task.preparingVideo");
    frame(&mut app, &ctx, Vec::new());
    let video = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/h264_main.mp4");
    app.events.send(Event::LocalVideo(Ok(video)))?;
    app.process_events();
    let output = settled(&mut app, &ctx);
    assert_eq!(app.overlays.operations.len(), 1);
    assert!(!shows(&output, "The drive is gone"), "{:?}", texts(&output).iter().map(|(text, _)| text).collect::<Vec<_>>());
    assert!(!app.error);
    Ok(())
}
