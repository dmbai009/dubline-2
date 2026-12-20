use super::*;
use crate::model::{FreeTrack, SceneKind};
use egui::{Event, Modifiers, PointerButton};

struct Timeline {
    app: Studio,
    ctx: Context,
    _dir: tempfile::TempDir,
}

impl Timeline {
    fn new(kind: SceneKind) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let (mut app, ctx) = super::super::workflow_tests::studio(dir.path())?;
        app.scene = Scene::with_kind("Timeline".into(), kind);
        if kind == SceneKind::Free {
            app.scene.tracks = vec![FreeTrack::new("a".into(), "A".into())];
            app.scene.clips = vec![crate::free::recorded_clip("a", "recordings/test.wav".into(), 2.0, 3.0, "Ann", None, None)];
        } else {
            app.scene.roles = vec!["A".into()];
            app.scene.lines = vec![Line { id: 1, start: 3.0, end: 5.0, character: "A".into(), ..Line::default() }];
        }
        app.info = Some(media::VideoInfo { duration: 95.0, ..Default::default() });
        app.prefs.zoom = 60.0;
        app.tl.fit = false;
        app.tl.audio_open = false;
        let mut timeline = Self { app, ctx, _dir: dir };
        timeline.frame(vec![]);
        Ok(timeline)
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 500.0))),
            events,
            ..Default::default()
        };
        self.ctx.run_ui(input, |ui| {
            let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 400.0));
            if self.app.scene.free() {
                self.app.free_body(ui, rect);
            } else {
                self.app.timeline_body(ui, rect);
            }
            let map = Rect::from_min_size(Pos2::new(10.0, 420.0), Vec2::new(1000.0, 32.0));
            self.app.minimap(ui, map, rect);
        }).textures_delta.clear();
    }

    fn at(&self, seconds: f32, y: f32) -> Pos2 {
        Pos2::new(self.app.prefs.layout.role_column(1600.0) + seconds * 60.0, y)
    }

    fn mouse(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
    }

    fn drag(&mut self, from: Pos2, to: Pos2, button: PointerButton) {
        self.frame(vec![Event::PointerMoved(from)]);
        self.mouse(from, button, true);
        self.frame(vec![Event::PointerMoved(from.lerp(to, 0.5))]);
        self.mouse(to, button, false);
    }
}

#[test]
fn quick_reverse_range_uses_release_position_on_ruler_and_lane() -> Result<()> {
    for (kind, y) in [(SceneKind::Free, 12.0), (SceneKind::Dub, 12.0), (SceneKind::Dub, 85.0)] {
        let mut t = Timeline::new(kind)?;
        t.app.transport.range = Some((1.0, 2.0));
        t.drag(t.at(10.0, y), t.at(6.0, y), PointerButton::Primary);
        assert_eq!(t.app.transport.range, Some((6.0, 10.0)), "{kind:?}, y={y}");
        assert_eq!(t.app.transport.position, 6.0);
    }
    Ok(())
}

#[test]
fn escape_cancels_the_range_until_mouse_release() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Dub)?;
    let start = t.at(8.0, 12.0);
    t.frame(vec![Event::PointerMoved(start)]);
    t.mouse(start, PointerButton::Primary, true);
    t.frame(vec![Event::PointerMoved(t.at(10.0, 12.0))]);
    assert!(t.app.tl.selecting.is_some());
    t.frame(vec![Event::Key {
        key: egui::Key::Escape, physical_key: None, pressed: true,
        repeat: false, modifiers: Modifiers::NONE,
    }]);
    t.mouse(t.at(12.0, 12.0), PointerButton::Primary, false);
    assert_eq!(t.app.transport.range, None);
    assert_eq!(t.app.transport.position, 0.0);
    Ok(())
}

#[test]
fn leaving_a_room_drops_the_guest_timeline_selection() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Free)?;
    let host = crate::room::Host::start(0, "Bob".into(), Scene::new("Room".into()), t.app.store.clone())?;
    let guest = crate::room::Guest::join(&host.invite("127.0.0.1"), &host.code, "Ann")?;
    t.app.session = Session::Joined(Box::new(GuestSession::new(guest)));
    t.app.free_view.clips.insert(t.app.scene.clips[0].id.clone());
    t.app.tl.scroll.x = 6000.0;
    t.app.leave_room();
    assert!(t.app.free_view.clips.is_empty());
    assert_eq!(t.app.tl.scroll.x, 0.0);
    Ok(())
}

#[test]
fn returning_to_anchor_clears_the_range() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Free)?;
    let start = t.at(8.0, 12.0);
    t.frame(vec![Event::PointerMoved(start)]);
    t.mouse(start, PointerButton::Primary, true);
    for end in [10.0, 12.0, 8.0] {
        t.frame(vec![Event::PointerMoved(t.at(end, 12.0))]);
    }
    t.mouse(start, PointerButton::Primary, false);
    assert_eq!(t.app.transport.range, None);
    assert_eq!(t.app.transport.position, 8.0);
    Ok(())
}

#[test]
fn ruler_double_click_selects_the_whole_scene() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Dub)?;
    let pos = t.at(5.0, 12.0);
    t.frame(vec![Event::PointerMoved(pos)]);
    for _ in 0..2 {
        t.mouse(pos, PointerButton::Primary, true);
        t.mouse(pos, PointerButton::Primary, false);
    }
    assert_eq!(t.app.transport.range, Some((0.0, 95.0)));
    assert_eq!(t.app.transport.position, 0.0);
    Ok(())
}

#[test]
fn seeking_in_empty_space_does_not_replay_a_previous_range() -> Result<()> {
    for kind in [SceneKind::Free, SceneKind::Dub] {
        let mut t = Timeline::new(kind)?;
        t.app.scene.editor_mode = EditorMode::Edit;
        t.app.transport.range = Some((1.0, 2.0));
        let pos = t.at(9.0, 250.0);
        t.frame(vec![Event::PointerMoved(pos)]);
        t.mouse(pos, PointerButton::Primary, true);
        t.mouse(pos, PointerButton::Primary, false);
        assert_eq!(t.app.transport.position, 9.0);
        assert_eq!(t.app.play_span(), (9.0, 95.0), "{kind:?}");
    }
    Ok(())
}

#[test]
fn minimap_resize_uses_the_edge_grabbed_on_press() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Dub)?;
    t.app.tl.scroll.x = 600.0;
    let width = 1600.0 - t.app.prefs.layout.role_column(1600.0) - SCROLLBAR;
    let right = 10.0 + width / 60.0;
    // 100 seconds across 1000 points. Move the left edge from 10 s to 15 s.
    t.drag(Pos2::new(110.0, 435.0), Pos2::new(160.0, 435.0), PointerButton::Primary);
    let zoom = t.app.prefs.zoom;
    let left = t.app.tl.scroll.x / zoom;
    assert!((left - 15.0).abs() < 0.001, "{left}");
    assert!((left + width / zoom - right).abs() < 0.001);
    Ok(())
}

#[test]
fn secondary_drag_does_not_move_a_free_clip() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Free)?;
    t.drag(t.at(4.0, 95.0), t.at(8.0, 95.0), PointerButton::Secondary);
    assert_eq!(t.app.scene.clips[0].start, 3.0);
    Ok(())
}

#[test]
fn replacing_a_take_cancels_the_drag_on_the_old_recording() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Dub)?;
    t.app.scene.lines[0].take = Take {
        id: Some("old".into()), asset: Some("recordings/old.wav".into()), recorded_by: Some("Ann".into()),
        duration: Some(2.0), ..Take::default()
    };
    let start = t.at(4.0, 85.0);
    t.frame(vec![Event::PointerMoved(start)]);
    t.mouse(start, PointerButton::Primary, true);
    t.frame(vec![Event::PointerMoved(t.at(5.0, 85.0))]);
    assert!(t.app.tl.take_drag.is_some());
    let mut scene = t.app.scene.clone();
    scene.lines[0].take.asset = Some("recordings/new.wav".into());
    scene.lines[0].take.id = Some("new".into());
    scene.validate()?;
    t.app.adopt(scene, vec![]);
    assert!(t.app.tl.take_drag.is_none());
    t.mouse(t.at(6.0, 85.0), PointerButton::Primary, false);
    assert_eq!(t.app.scene.lines[0].take.audio_start, None);
    Ok(())
}

#[test]
fn concurrent_move_cancels_stale_free_drag_but_unrelated_change_does_not() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Free)?;
    let start = t.at(4.0, 95.0);
    t.frame(vec![Event::PointerMoved(start)]);
    t.mouse(start, PointerButton::Primary, true);
    t.frame(vec![Event::PointerMoved(t.at(6.0, 95.0))]);
    let mut scene = t.app.scene.clone();
    scene.title = "Renamed".into();
    t.app.adopt(scene.clone(), vec![]);
    assert!(t.app.free_view.gesture.is_some());
    scene.clips[0].start = 12.0;
    t.app.adopt(scene, vec![]);
    t.mouse(t.at(8.0, 95.0), PointerButton::Primary, false);
    assert_eq!(t.app.scene.clips[0].start, 12.0);
    Ok(())
}

#[test]
fn switching_to_a_copy_drops_old_selection_and_active_drag() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Free)?;
    let start = t.at(4.0, 95.0);
    t.frame(vec![Event::PointerMoved(start)]);
    t.mouse(start, PointerButton::Primary, true);
    t.frame(vec![Event::PointerMoved(t.at(6.0, 95.0))]);
    assert!(t.app.free_view.gesture.is_some());
    let scene = t.app.scene.clone();
    t.app.switch_document(uuid::Uuid::new_v4().to_string(), scene, vec![])?;
    t.mouse(t.at(8.0, 95.0), PointerButton::Primary, false);
    assert_eq!(t.app.scene.clips[0].start, 3.0);
    assert!(t.app.free_view.clips.is_empty());
    Ok(())
}

#[test]
fn secondary_drag_does_not_move_an_editor_line() -> Result<()> {
    let mut t = Timeline::new(SceneKind::Dub)?;
    t.app.scene.editor_mode = EditorMode::Edit;
    t.app.scene.protect_timings = false;
    t.drag(t.at(4.0, 85.0), t.at(8.0, 85.0), PointerButton::Secondary);
    t.frame(vec![]);
    assert_eq!(t.app.scene.lines[0].start, 3.0);
    Ok(())
}
