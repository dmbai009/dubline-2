//! A whole studio drawn frame by frame without a window: the interface tests press its keys
//! and click its controls, which they find by what assistive technology is told.
use super::super::*;
use egui::accesskit::{self, Node, NodeId};
use egui::{Event as Input, Key, Modifiers, PointerButton, Role};

const SIZE: Vec2 = Vec2::new(1600.0, 1900.0);

pub(in crate::studio) struct Bench {
    pub app: Studio,
    pub ctx: Context,
    /// Held while the following events arrive.
    pub held: Modifiers,
    /// Draws one part of the studio instead of all of it.
    pub part: Option<fn(&mut Studio, &mut Ui)>,
    nodes: Vec<(NodeId, Node)>,
    pub output: egui::FullOutput,
    dir: tempfile::TempDir,
}

impl Bench {
    /// Ann working alone on `scene`, whose video lasts `duration` seconds.
    pub fn new(scene: Scene, duration: f64) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("settings.json"), r#"{"check_updates":false,"name":"Ann"}"#)?;
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut app = Studio::new_at(ctx.clone(), "test".into(), None, dir.path().to_path_buf())?;
        app.launching = false;
        app.tl.audio_open = false;
        app.adopt(scene, Vec::new());
        app.info = Some(media::VideoInfo { duration, ..Default::default() });
        let mut bench = Self { app, ctx, held: Modifiers::NONE, part: None, nodes: Vec::new(), output: egui::FullOutput::default(), dir };
        bench.rest();
        Ok(bench)
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn tr(&self, key: &str) -> &'static str {
        self.app.prefs.locale.tr(key)
    }

    pub fn frame(&mut self, events: Vec<Input>) {
        self.frame_at(None, events);
    }

    /// A frame at `time` seconds (by default a sixtieth after the last one).
    pub fn frame_at(&mut self, time: Option<f64>, mut events: Vec<Input>) {
        events.insert(0, Input::ModifiersChanged(self.held));
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)), time, events, ..Default::default() };
        let (app, part) = (&mut self.app, self.part.unwrap_or(Studio::interface));
        let mut output = self.ctx.run_ui(input, |ui| part(app, ui));
        output.textures_delta.clear();
        if let Some(update) = output.platform_output.accesskit_update.take() {
            self.nodes = update.nodes;
        }
        self.output = output;
    }

    /// Lets what the last events changed settle on screen.
    pub fn rest(&mut self) {
        self.frame(Vec::new());
        self.frame(Vec::new());
    }

    pub fn key(&mut self, key: Key, modifiers: Modifiers) {
        let held = std::mem::replace(&mut self.held, modifiers);
        self.frame(vec![Input::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        self.frame(vec![Input::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        self.held = held;
    }

    pub fn press(&mut self, key: Key) {
        self.key(key, Modifiers::NONE);
    }

    /// Types the text a character a frame, as key presses with their text.
    pub fn type_text(&mut self, text: &str) {
        for letter in text.chars() {
            let mut events = Vec::new();
            if let Some(key) = Key::from_name(&letter.to_uppercase().to_string()) {
                events.push(Input::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
            }
            events.push(Input::Text(letter.to_string()));
            self.frame(events);
        }
    }

    pub fn pointer(&mut self, pos: Pos2) {
        self.frame(vec![Input::PointerMoved(pos)]);
    }

    pub fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.frame(vec![Input::PointerButton { pos, button, pressed, modifiers: self.held }]);
    }

    pub fn click_with(&mut self, pos: Pos2, button: PointerButton) {
        self.pointer(pos);
        self.button(pos, button, true);
        self.button(pos, button, false);
        self.rest();
    }

    pub fn click(&mut self, pos: Pos2) {
        self.click_with(pos, PointerButton::Primary);
    }

    /// Lets time pass, so that the next click starts a new one.
    pub fn pause(&mut self) {
        let now = self.ctx.input(|input| input.time);
        self.frame_at(Some(now + 1.0), Vec::new());
    }

    pub fn double_click(&mut self, pos: Pos2) {
        self.pause();
        self.pointer(pos);
        for _ in 0..2 {
            self.button(pos, PointerButton::Primary, true);
            self.button(pos, PointerButton::Primary, false);
        }
        self.rest();
    }

    /// Presses at `from`, moves to `to` in steps and lets go, a frame each.
    pub fn drag(&mut self, from: Pos2, to: Pos2) {
        self.pull(from, to);
        self.button(to, PointerButton::Primary, false);
        self.rest();
    }

    /// The same without letting go.
    pub fn pull(&mut self, from: Pos2, to: Pos2) {
        self.pointer(from);
        self.button(from, PointerButton::Primary, true);
        for step in 1..=8 {
            self.pointer(from + (to - from) * step as f32 / 8.0);
        }
    }

    /// Every control or text of this role with this label, with its place on screen.
    fn all(&self, role: Role, label: &str) -> Vec<(&Node, Rect)> {
        self.nodes
            .iter()
            .filter(|(_, node)| node.role() == role && node.label().or(node.value()).is_some_and(|text| text == label))
            .filter_map(|(_, node)| Some((node, bounds(node)?)))
            .collect()
    }

    pub fn shown(&self, role: Role, label: &str) -> bool {
        !self.all(role, label).is_empty()
    }

    #[track_caller]
    pub fn find(&self, role: Role, label: &str) -> Rect {
        match self.all(role, label).first() {
            Some((_, rect)) => *rect,
            None => panic!("no {role:?} {label:?} among {:?}", self.labels(role)),
        }
    }

    #[track_caller]
    pub fn enabled(&self, role: Role, label: &str) -> bool {
        let found = self.all(role, label);
        assert!(!found.is_empty(), "no {role:?} {label:?} among {:?}", self.labels(role));
        found.iter().any(|(node, _)| !node.is_disabled())
    }

    #[track_caller]
    pub fn enabled_at(&self, role: Role, place: Rect) -> bool {
        let found = self.nodes.iter().find(|(_, node)| node.role() == role && bounds(node) == Some(place));
        !found.unwrap_or_else(|| panic!("no {role:?} at {place:?}")).1.is_disabled()
    }

    #[track_caller]
    pub fn click_button(&mut self, label: &str) {
        assert!(self.enabled(Role::Button, label), "{label:?} is disabled");
        self.click(self.find(Role::Button, label).center());
    }

    pub fn labels(&self, role: Role) -> Vec<String> {
        self.nodes.iter().filter(|(_, node)| node.role() == role).filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned)).collect()
    }

    /// The control of this role and label closest to `beside` on its row.
    #[track_caller]
    pub fn beside(&self, role: Role, label: &str, beside: Rect) -> Rect {
        self.all(role, label)
            .into_iter()
            .map(|(_, rect)| rect)
            .filter(|rect| rect.y_range().contains(beside.center().y))
            .min_by(|a, b| (a.center().x - beside.center().x).abs().total_cmp(&(b.center().x - beside.center().x).abs()))
            .unwrap_or_else(|| panic!("no {role:?} {label:?} on the row at {beside:?}"))
    }

    /// Every control of this role and label, from the top.
    pub fn rects(&self, role: Role, label: &str) -> Vec<Rect> {
        let mut rects: Vec<Rect> = self.all(role, label).into_iter().map(|(_, rect)| rect).collect();
        rects.sort_by(|a, b| a.top().total_cmp(&b.top()).then(a.left().total_cmp(&b.left())));
        rects
    }

    /// Moves the keyboard focus to a control, as Tab or a screen reader would.
    #[track_caller]
    pub fn focus(&mut self, role: Role, label: &str) {
        let place = self.find(role, label);
        self.focus_at(role, place);
    }

    #[track_caller]
    pub fn focus_at(&mut self, role: Role, place: Rect) {
        let found = self.nodes.iter().find(|(_, node)| node.role() == role && bounds(node) == Some(place));
        let Some((id, _)) = found else { panic!("no {role:?} at {place:?}") };
        let request = accesskit::ActionRequest { action: accesskit::Action::Focus, target_tree: accesskit::TreeId::ROOT, target_node: *id, data: None };
        self.frame(vec![Input::AccessKitActionRequest(request)]);
        self.rest();
        assert!(self.ctx.memory(|memory| memory.focused()).is_some(), "{role:?} takes no focus");
    }

    /// The number field on the same row as the text `label`.
    #[track_caller]
    pub fn field(&self, label: &str) -> Rect {
        let text = self.find(Role::Label, label);
        self.fields()
            .into_iter()
            .filter(|rect| rect.left() > text.left() && rect.y_range().contains(text.center().y))
            .min_by(|a, b| a.left().total_cmp(&b.left()))
            .unwrap_or_else(|| panic!("no number field next to {label:?}"))
    }

    /// The first number field whose text ends with `unit`.
    #[track_caller]
    pub fn find_field_of(&self, unit: &str) -> Rect {
        let units = |node: &Node| node.label().or(node.value()).unwrap_or_default().trim() == unit.trim();
        let found = self.nodes.iter().find(|(_, node)| node.role() == Role::SpinButton && units(node));
        found.and_then(|(_, node)| bounds(node)).unwrap_or_else(|| panic!("no number field in {unit:?}"))
    }

    /// Every number field, from the top.
    pub fn fields(&self) -> Vec<Rect> {
        let mut fields: Vec<Rect> = self.nodes.iter().filter(|(_, node)| node.role() == Role::SpinButton).filter_map(|(_, node)| bounds(node)).collect();
        fields.sort_by(|a, b| a.top().total_cmp(&b.top()).then(a.left().total_cmp(&b.left())));
        fields
    }

    /// Opens the dropdown `label` and clicks one of its options.
    #[track_caller]
    pub fn choose(&mut self, label: &str, option: &str) {
        self.click(self.find(Role::ComboBox, label).center());
        self.click(self.find(Role::ListItem, option).center());
    }

    pub fn toast(&self) -> String {
        self.app.overlays.toast.as_ref().map(|toast| toast.text.clone()).unwrap_or_default()
    }

    #[track_caller]
    pub fn line(&self, id: u64) -> &Line {
        self.app.scene.lines.iter().find(|line| line.id == id).unwrap_or_else(|| panic!("no line {id}"))
    }

    #[track_caller]
    pub fn clip(&self, id: &str) -> &Clip {
        free::clip(&self.app.scene, id).unwrap_or_else(|| panic!("no clip {id}"))
    }

    pub fn undo(&mut self) {
        self.app.undo_edit(false);
        self.rest();
    }

    /// Opens a room with the current scene, hosted by Ann.
    pub fn host(&mut self) -> Result<()> {
        let host = crate::room::Host::start(0, "Ann".into(), self.app.scene.clone(), self.app.store.clone())?;
        self.app.session = Session::Hosting(Box::new(HostSession::new(host)));
        self.app.participants = vec!["Ann".into()];
        self.rest();
        Ok(())
    }

    /// Puts Ann into a room Olga hosts with the current scene.
    pub fn join(&mut self) -> Result<crate::room::Host> {
        let store = Store::new(self.path().join("host"))?;
        let host = crate::room::Host::start(0, "Olga".into(), self.app.scene.clone(), store)?;
        self.app.invite_input = host.invite("127.0.0.1");
        let guest = crate::room::Guest::join(&self.app.invite_input, &host.code, "Ann")?;
        self.app.session = Session::Joined(Box::new(GuestSession::new(guest)));
        self.app.take_snapshot(host.snapshot());
        self.rest();
        Ok(host)
    }

    /// Lets the queued edits of a guest reach the host and their answers arrive.
    #[track_caller]
    pub fn deliver(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.app.session.queued_edits() > 0 {
            assert!(Instant::now() < deadline, "the edits were never answered");
            self.app.flush_edits();
            std::thread::sleep(Duration::from_millis(2));
            self.app.process_events();
        }
    }
}

fn bounds(node: &Node) -> Option<Rect> {
    let rect = node.bounds()?;
    Some(Rect::from_min_max(Pos2::new(rect.x0 as f32, rect.y0 as f32), Pos2::new(rect.x1 as f32, rect.y1 as f32)))
}

/// Three roles and six lines of a second each; 2 and 5 are recorded by Ann.
pub(in crate::studio) fn dub() -> Scene {
    let mut scene = Scene::new("Dub".into());
    scene.roles = vec!["A".into(), "B".into(), "C".into()];
    for (id, role, start) in [(1, "A", 1.0), (2, "A", 4.0), (3, "B", 1.0), (4, "B", 7.0), (5, "B", 10.0), (6, "C", 13.0)] {
        scene.lines.push(Line { id, character: role.into(), caption: format!("Line {id}"), start, end: start + 1.0, ..Line::default() });
    }
    for id in [2, 5] {
        record(&mut scene, id);
    }
    scene.validate().expect("a valid scene");
    scene
}

/// Gives a line a take of a second by Ann.
pub(in crate::studio) fn record(scene: &mut Scene, id: u64) {
    let line = scene.lines.iter_mut().find(|line| line.id == id).expect("a line");
    line.take = Take {
        asset: Some(format!("recordings/{id}.wav")),
        id: Some(format!("take-{id}")),
        duration: Some(1.0),
        audio_start: Some(line.start),
        recorded_start: Some(line.start),
        recorded_by: Some("Ann".into()),
        ..Take::default()
    };
}

/// Tracks A (Ann's), B (free) and C (free); "one" 1–3 s and "two" 5–7 s on A, "three" 2–4 s on B.
pub(in crate::studio) fn tracks() -> Scene {
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    let track = |id: &str, name: &str| model::FreeTrack::new(id.into(), name.into());
    scene.tracks = vec![track("a", "A"), track("b", "B"), track("c", "C")];
    scene.tracks[0].claimed_by = Some("Ann".into());
    let clip = |id: &str, track: &str, start: f64| Clip {
        id: id.into(),
        source_in: 1.0,
        source_out: 3.0,
        ..free::recorded_clip(track, format!("recordings/{id}.wav"), 10.0, start, "Ann", None, None)
    };
    scene.clips = vec![clip("one", "a", 1.0), clip("three", "b", 2.0), clip("two", "a", 5.0)];
    scene.validate().expect("a valid scene");
    scene
}
