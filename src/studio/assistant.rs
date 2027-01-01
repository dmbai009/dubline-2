use super::*;
use crate::mcp::{Bridge, Draft, Request, Snapshot};
use serde_json::{Value, json};
#[derive(Default)]
pub(super) struct Assistant {
    bridge: Option<Bridge>,
    scope: Option<String>,
    session: Uuid,
    revision: u64,
    propose: bool,
    draft: Option<Draft>,
    job: Option<Receiver<Completion>>,
    message: String,
    speakers: usize,
    page: usize,
}
impl Assistant {
    pub(super) fn changed(&mut self) {
        self.revision += 1;
    }
}
struct Completion {
    revision: String,
    request: Option<Request>,
    result: Result<(Value, Option<Draft>)>,
}
impl Studio {
    fn assistant_available(&self) -> bool {
        !self.guest()
            && !self.launching
            && !self.scene.free()
            && !self.workspace_moving
            && self.prefs.active_scene.is_some()
    }
    fn assistant_revision(&self) -> String {
        format!(
            "{}-{}-{}",
            self.assistant.session,
            self.assistant.revision,
            self.local()
        )
    }
    fn assistant_start(&mut self, request: Option<Request>) {
        let revision = self.assistant_revision();
        let mut scene = self.scene.clone();
        for (line, original) in scene.lines.iter_mut().zip(&self.scene.lines) {
            if !self.can_hear(line, &line.take) {
                line.take.hidden = true;
            }
            for take in &mut line.take_history {
                if !self.can_hear(original, take) {
                    take.hidden = true;
                }
            }
        }
        let snapshot = Snapshot {
            scene,
            revision: revision.clone(),
            store: self.store.clone(),
            cache: self.mix_cache.clone(),
            pending: self.assistant.draft.clone(),
            allow_proposals: request.is_none() || self.assistant.propose,
        };
        let speakers = self.assistant.speakers;
        let ctx = self.ctx.clone();
        let (send, recv) = crossbeam_channel::bounded(1);
        self.assistant.scope = self.prefs.active_scene.clone();
        self.assistant.message.clear();
        self.assistant.job = Some(recv);
        std::thread::spawn(move || {
            let local = json!({"name":"dubline_auto_roles","arguments":{"revision":revision,"speakers":speakers}});
            let result = snapshot.call(request.as_ref().map_or(&local, |r| &r.params));
            let _ = send.send(Completion {
                revision,
                request,
                result,
            });
            ctx.request_repaint();
        });
    }
    pub(super) fn poll_assistant(&mut self) {
        if self.assistant.scope.is_none() {
            return;
        }
        if !self.assistant_available() || self.assistant.scope != self.prefs.active_scene {
            self.assistant = Assistant::default();
            return;
        }
        let revision = self.assistant_revision();
        if self.assistant.draft.as_ref().is_some_and(|d| d.revision != revision) {
            self.assistant.draft = None;
            self.assistant.message = self.prefs.locale.tr("mcp.stale").into();
        }
        if let Some(job) = &self.assistant.job {
            let done = job.try_recv();
            if matches!(done, Err(crossbeam_channel::TryRecvError::Empty)) {
                return;
            }
            self.assistant.job = None;
            let Ok(done) = done else {
                self.assistant.message = self.prefs.locale.tr("mcp.failed").into();
                return;
            };
            let result = done.result.and_then(|(data, draft)| {
                ensure!(done.revision == revision, "Scene changed. Refresh the project.");
                if let Some(d) = draft {
                    ensure!(done.request.is_none() || self.assistant.propose, "Proposals disabled");
                    self.assistant.draft = Some(d);
                    self.assistant.page = 0;
                    self.overlays.toast(self.prefs.locale.tr("mcp.ready"));
                } else if done.request.is_none() {
                    self.assistant.message = self.prefs.locale.tr("mcp.noChanges").into();
                }
                Ok(data)
            });
            if let Some(req) = done.request {
                let _ = req.reply.send(result);
            } else if let Err(e) = result {
                self.assistant.message = e.to_string();
            }
        }
        if let Some(request) = self.assistant.bridge.as_ref().and_then(|b| b.requests.try_recv().ok()) {
            self.assistant_start(Some(request));
        }
    }
    fn assistant_apply(&mut self) -> Result<()> {
        let draft = self.assistant.draft.as_ref().context("No draft")?;
        ensure!(
            self.assistant_available()
                && self.assistant.scope == self.prefs.active_scene
                && draft.revision == self.assistant_revision(),
            "Scene changed"
        );
        ensure!(
            self.recording.is_none()
                && self.task.is_none()
                && self.effect_draft.is_none()
                && self.draft == self.draft_base,
            "Finish recording or editing before applying the draft"
        );
        let edit = draft.edit(&self.scene)?;
        self.apply_edit(edit)?;
        self.assistant.draft = None;
        self.assistant.message = self.prefs.locale.tr("mcp.applied").into();
        Ok(())
    }
    pub(super) fn assistant_settings(&mut self, ui: &mut Ui) {
        let lang = self.prefs.locale;
        ui.heading(lang.tr("mcp.title"));
        if !self.assistant_available() {
            ui.label(lang.tr("mcp.host"));
            return;
        }
        ui.label(lang.tr("mcp.privacy"));
        let mut enabled = self.assistant.bridge.is_some();
        let can_toggle = enabled || self.assistant.draft.is_none() && self.assistant.job.is_none();
        if ui
            .add_enabled(can_toggle, egui::Checkbox::new(&mut enabled, lang.tr("mcp.enable")))
            .changed()
        {
            if enabled {
                match self
                    .settings_path
                    .parent()
                    .context("No settings folder")
                    .and_then(|p| Bridge::start(p, self.ctx.clone()))
                {
                    Ok(bridge) => {
                        self.assistant.bridge = Some(bridge);
                        self.assistant.scope = self.prefs.active_scene.clone();
                        self.assistant.session = Uuid::new_v4();
                        self.assistant.message.clear();
                    }
                    Err(e) => self.assistant.message = e.to_string(),
                }
            } else {
                self.assistant = Assistant::default();
            }
        }
        if self.assistant.bridge.is_some() {
            ui.checkbox(&mut self.assistant.propose, lang.tr("mcp.allow"));
        }
        if let Ok(path) = std::env::current_exe() {
            let config = format!(
                "[mcp_servers.dubline]\ncommand = {}\nargs = [\"--mcp\"]\ntool_timeout_sec = 160",
                json!(path.to_string_lossy())
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button(lang.tr("mcp.copy")).clicked() {
                    ui.ctx().copy_text(config);
                    self.assistant.message = lang.tr("mcp.copied").into();
                }
                ui.monospace(format!("\"{}\" --mcp", path.display()));
            });
        }
        ui.separator();
        ui.strong(lang.tr("mcp.group"));
        ui.label(lang.tr("mcp.help"));
        let busy = self.assistant.job.is_some();
        ui.horizontal_wrapped(|ui| {
            if self.assistant.speakers == 0 {
                self.assistant.speakers = 3;
            }
            ui.label(lang.tr("mcp.voices"));
            ui.add(egui::DragValue::new(&mut self.assistant.speakers).range(1..=32));
            if ui
                .add_enabled(
                    !busy && self.assistant.draft.is_none(),
                    egui::Button::new(lang.tr("mcp.run")),
                )
                .clicked()
            {
                self.assistant_start(None);
            }
            if busy {
                ui.spinner();
                ui.label(lang.tr("mcp.working"));
            }
        });
        if !self.assistant.message.is_empty() {
            ui.label(&self.assistant.message);
        }
        let Some(draft) = &mut self.assistant.draft else {
            return;
        };
        let count = draft.rows.iter().filter(|r| r.checked).count();
        let mut apply = false;
        let mut cancel = false;
        ui.separator();
        let page = &mut self.assistant.page;
        let pages = draft.rows.len().div_ceil(12);
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("{}   {count}/{}", lang.tr("mcp.review"), draft.rows.len()));
            if ui.button(lang.tr("mcp.all")).clicked() {
                for r in &mut draft.rows {
                    r.checked = true;
                }
            }
            if ui.button(lang.tr("mcp.none")).clicked() {
                for r in &mut draft.rows {
                    r.checked = false;
                }
            }
            apply = ui
                .add_enabled(count > 0 && !busy, egui::Button::new(lang.tr("mcp.apply")))
                .clicked();
            cancel = ui
                .add_enabled(!busy, egui::Button::new(lang.tr("mcp.discard")))
                .clicked();
        });
        if pages > 1 {
            ui.horizontal(|ui| {
                if ui.add_enabled(*page > 0, egui::Button::new("◀")).clicked() {
                    *page -= 1;
                }
                ui.label(format!("{} / {pages}", *page + 1));
                if ui.add_enabled(*page + 1 < pages, egui::Button::new("▶")).clicked() {
                    *page += 1;
                }
            });
        }
        let mut audition = None;
        for row in draft.rows.iter_mut().skip(*page * 12).take(12) {
            let Some(line) = self.scene.lines.iter().find(|l| l.id == row.line_id) else {
                continue;
            };
            let t = line.start as u64;
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut row.checked, format!("{:02}:{:02}  #{}", t / 60, t % 60, line.id));
                if let Some(name) = &mut row.role {
                    ui.label(format!("{} →", line.character));
                    ui.add(
                        egui::TextEdit::singleline(name)
                            .desired_width(130.)
                            .id_salt(("mcp-role", line.id)),
                    );
                    if ui.small_button(lang.tr("insp.original")).clicked() {
                        audition = Some((line.clone(), None));
                    }
                    for other in &mut row.alternatives {
                        if ui.small_button(other.as_str()).clicked() {
                            std::mem::swap(name, other);
                            row.checked = true;
                        }
                    }
                } else {
                    ui.strong(row.details(line));
                    if ui.small_button(lang.tr("mcp.before")).clicked() {
                        audition = Some((line.clone(), Some(Ok(line.clone()))));
                    }
                    if ui.small_button(lang.tr("mcp.after")).clicked() {
                        audition = Some((line.clone(), Some(row.change(&self.scene, line))));
                    }
                }
                ui.label(line.caption.chars().take(120).collect::<String>());
            });
        }
        if let Some((line, preview)) = audition
            && self.recording.is_none()
            && !self.watching()
        {
            match preview {
                None => self.reference(&line),
                Some(Err(e)) => self.assistant.message = e.to_string(),
                Some(Ok(sample)) if !line.take.hidden => self.audition(line, sample.take),
                _ => {}
            }
        }
        if cancel {
            self.assistant.draft = None;
        }
        if apply && let Err(e) = self.assistant_apply() {
            self.assistant.message = e.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::reliability_tests::{recording, scene, studio};
    use super::*;
    fn dispatch(app: &mut Studio, name: &str, args: Value) -> Result<Value> {
        let (reply, rx) = crossbeam_channel::bounded(1);
        app.assistant_start(Some(Request {
            params: json!({"name":name,"arguments":args}),
            reply,
        }));
        let start = Instant::now();
        loop {
            app.poll_assistant();
            if let Ok(done) = rx.try_recv() {
                return done;
            }
            ensure!(start.elapsed() < Duration::from_secs(12), "Timed out");
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    fn setup(dir: &Path) -> Result<Studio> {
        let mut app = studio(dir)?;
        app.launching = false;
        app.scene = scene();
        app.scene.roles.push("Character".into());
        app.scene.lines[0].character = "Character".into();
        app.assistant.session = Uuid::new_v4();
        Ok(app)
    }
    #[test]
    fn mcp_role_review_is_atomic_undoable_and_scene_bound() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = setup(dir.path())?;
        let rev = app.assistant_revision();
        let old = app.scene.clone();
        let proposal = json!({"revision":rev,"assignments":[{"lineId":1,"role":"Alex"},{"lineId":2,"role":"Sam"}]});
        assert!(dispatch(&mut app, "dubline_assign_roles", proposal.clone()).is_err());
        app.assistant.propose = true;
        assert!(dispatch(&mut app, "dubline_assign_roles", proposal.clone()).is_err());
        let mut both = proposal.clone();
        both["replaceNamed"] = json!(true);
        dispatch(&mut app, "dubline_assign_roles", both)?;
        assert_eq!(app.scene, old);
        app.adopt(old.clone(), vec![]);
        app.poll_assistant();
        assert!(
            app.assistant.draft.is_some(),
            "room presence must not invalidate review"
        );
        app.assistant_apply()?;
        assert_eq!(app.scene.lines[0].character, "Alex");
        assert_eq!(app.scene.lines[1].character, "Sam");
        assert!(app.scene.roles.contains(&"Sam".into()));
        assert!(dispatch(&mut app, "dubline_assign_roles", proposal).is_err());
        app.apply_edit(Edit::UndoCaptionEdit)?;
        assert_eq!(app.scene, old);
        let rev = app.assistant_revision();
        dispatch(
            &mut app,
            "dubline_assign_roles",
            json!({"revision":rev,"assignments":[{"lineId":1,"role":"A"}]}),
        )?;
        app.apply_edit(Edit::SetTitle("New title".into()))?;
        assert!(app.assistant_apply().is_err());
        app.poll_assistant();
        assert!(app.assistant.draft.is_none());
        Ok(())
    }
    #[test]
    fn mcp_mix_previews_are_non_destructive() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = setup(dir.path())?;
        app.assistant.propose = true;
        app.scene.lines[0].take.asset = Some(recording(&app.store)?);
        app.scene.lines[0].take.id = Some(Uuid::new_v4().to_string());
        let old = app.scene.clone();
        let rev = app.assistant_revision();
        let bad = json!({"revision":rev,"changes":[{"lineId":1,"volume":0.6},{"lineId":2,"pan":9}]});
        assert!(dispatch(&mut app, "dubline_mix", bad).is_err());
        assert!(app.assistant.draft.is_none());
        dispatch(
            &mut app,
            "dubline_mix",
            json!({"revision":rev,"changes":[{"lineId":1,"volume":0.6,"effects":[{"type":"radio","amount":0.3}],"retake":"Try softer"}]}),
        )?;
        let preview = dispatch(
            &mut app,
            "dubline_listen",
            json!({"lineId":1,"source":"take","preview":true}),
        )?;
        assert!(
            preview["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "audio")
        );
        assert_eq!(app.scene, old);
        app.assistant_apply()?;
        assert_eq!(app.scene.lines[0].take.volume, 0.6);
        assert!(app.scene.lines[0].needs_retake);
        assert_eq!(app.scene.lines[0].take.asset, old.lines[0].take.asset);
        app.apply_edit(Edit::UndoCaptionEdit)?;
        assert_eq!(app.scene, old);
        Ok(())
    }
    #[test]
    fn mcp_auto_roles_from_original_and_example_labels() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut app = setup(dir.path())?;
        let (asset, mut temp) = app.store.allocate("wav", false)?;
        {
            let mut wav = hound::WavWriter::new(
                temp.as_file_mut(),
                hound::WavSpec {
                    channels: 1,
                    sample_rate: 48000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )?;
            for freq in [125., 250., 127., 248., 0.] {
                for i in 0..24000 {
                    wav.write_sample((((i as f32) * std::f32::consts::TAU * freq / 48000.).sin() * 9000.) as i16)?;
                }
            }
            wav.finalize()?;
        }
        app.store.commit(&asset, temp)?;
        app.scene.media.original = Some(asset);
        app.scene.lines = (0..5)
            .map(|i| Line {
                id: i + 1,
                start: i as f64 / 2.,
                end: (i + 1) as f64 / 2.,
                character: "Character".into(),
                ..Default::default()
            })
            .collect();
        let rev = app.assistant_revision();
        app.assistant.propose = true;
        dispatch(
            &mut app,
            "dubline_auto_roles",
            json!({"revision":rev,"examples":[{"lineId":1,"role":"Low"},{"lineId":2,"role":"High"}]}),
        )?;
        let rows = &mut app.assistant.draft.as_mut().unwrap().rows;
        assert_eq!(rows.iter().filter(|r| r.checked).count(), 2, "only explicit labels");
        assert_eq!(rows[2].alternatives, ["High"]);
        for row in rows {
            row.checked = true;
        }
        app.assistant_apply()?;
        let names: Vec<_> = app.scene.lines.iter().map(|l| l.character.as_str()).collect();
        assert_eq!(names, ["Low", "High", "Low", "High", "Character"]);
        Ok(())
    }
}
