use super::super::widgets::bench::{Bench, dub, tracks};
use super::*;
use egui::Role;

fn counts(app: &Studio) -> Vec<(String, usize, usize)> {
    app.player_stats().into_iter().map(|(name, stats)| (name, stats.recorded, stats.claimed)).collect()
}

#[test]
fn progress_counts_takes_by_author_and_lines_by_owner() -> Result<()> {
    // Ann recorded line 2 of role A and line 5 of role B.
    let mut scene = dub();
    scene.role_claims.insert("A".into(), "Ann".into());
    scene.role_claims.insert("B".into(), "Bob".into());
    // A line of a free role given to Olga, and an old take that names no author.
    scene.lines[5].claimed_by = Some("Olga".into());
    scene.lines[3].take = Take { asset: Some("recordings/4.wav".into()), duration: Some(1.0), ..Take::default() };
    let bench = Bench::new(scene, 20.0)?;
    assert_eq!(counts(&bench.app), [("Ann".into(), 2, 2), ("Bob".into(), 1, 3), ("Olga".into(), 0, 1)]);
    Ok(())
}

#[test]
fn progress_of_a_free_scene_counts_clips_by_author() -> Result<()> {
    let mut scene = tracks();
    scene.clips[1].recorded_by = "Olga".into();
    let bench = Bench::new(scene, 20.0)?;
    assert_eq!(counts(&bench.app), [("Ann".into(), 2, 0), ("Olga".into(), 1, 0)]);
    Ok(())
}

#[test]
fn progress_leaves_out_deleted_tracks() -> Result<()> {
    let mut scene = tracks();
    scene.tracks[1].deleted = Some(1);
    let bench = Bench::new(scene, 20.0)?;
    assert_eq!(counts(&bench.app), [("Ann".into(), 2, 0)]);
    Ok(())
}

#[test]
fn initials_take_a_letter_of_two_words_or_two_of_one() {
    for (nick, expected) in [("Olga Koval", "OK"), ("ann", "AN"), ("x", "X"), ("іван_петро", "ІП"), ("a.b.c", "AB"), ("  mary-jane  ", "MJ"), ("東京", "東京"), ("", "")] {
        assert_eq!(initials(nick), expected, "{nick:?}");
    }
}

#[test]
fn a_nickname_always_has_the_same_colour() {
    assert_eq!([hsl(0.0, 1.0, 0.5), hsl(120.0, 1.0, 0.5), hsl(240.0, 1.0, 0.5)], [Color32::RED, Color32::GREEN, Color32::BLUE]);
    assert_eq!([hsl(77.0, 0.3, 0.0), hsl(77.0, 0.3, 1.0)], [Color32::BLACK, Color32::WHITE]);
    // "ab" is 97 * 31 + 98 = 3105, which is 225 degrees.
    assert_eq!(player_color("ab"), hsl(225.0, 0.62, 0.52));
    assert_ne!(player_color("Ann"), player_color("Olga"));
}

#[test]
fn chat_shows_the_local_time_of_day() {
    // The midnight today began with, for which the offset of today is the right one.
    let now = crate::model::timestamp_ms() as i64 / 1000 + local_offset();
    let midnight = (now.div_euclid(86_400) * 86_400 - local_offset()) as u64 * 1000;
    assert_eq!(chat_time(midnight), "00:00");
    assert_eq!(chat_time(midnight - 1), "23:59");
    assert_eq!(chat_time(midnight + (9 * 3600 + 5 * 60 + 59) * 1000), "09:05");
}

/// Bob's connection to the room Ann hosts.
fn with_bob(bench: &mut Bench) -> Result<crate::room::Guest> {
    bench.host()?;
    let host = bench.app.session.host().context("the room")?;
    let bob = crate::room::Guest::join(&host.invite("127.0.0.1"), &host.code, "Bob")?;
    refresh(bench);
    Ok(bob)
}

fn refresh(bench: &mut Bench) {
    let snapshot = bench.app.session.host().expect("the room").snapshot();
    bench.app.take_snapshot(snapshot);
    bench.rest();
}

#[test]
fn the_host_grants_and_revokes_moderation_and_removes_a_participant() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    let _bob = with_bob(&mut bench)?;
    let snapshot = |bench: &Bench| bench.app.session.host().expect("the room").snapshot();
    assert!(snapshot(&bench).participants.contains(&"Bob".to_owned()));
    assert_eq!(bench.rects(Role::Button, "⋯").len(), 1, "Only Bob has a menu");
    bench.click_button("⋯");
    bench.click_button(bench.tr("moderator.grant"));
    assert!(snapshot(&bench).moderators.contains("Bob"));
    refresh(&mut bench);
    bench.click_button("⋯");
    assert!(!bench.shown(Role::Button, bench.tr("moderator.grant")));
    bench.click_button(bench.tr("moderator.revoke"));
    assert!(snapshot(&bench).moderators.is_empty());
    refresh(&mut bench);
    bench.click_button("⋯");
    bench.click_button(bench.tr("kick.button"));
    assert!(!snapshot(&bench).participants.contains(&"Bob".to_owned()));
    Ok(())
}

#[test]
fn a_guest_has_no_menu_for_other_participants() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    let _host = bench.join()?;
    assert!(bench.shown(Role::Label, "Olga"));
    assert!(!bench.shown(Role::Button, "⋯"));
    Ok(())
}

/// The workspace in a window of 1100 by 700 points.
fn small_window(app: &mut Studio, ui: &mut Ui) {
    let window = Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 700.0));
    app.workspace(&mut ui.new_child(UiBuilder::new().max_rect(window)));
}

#[test]
fn dragged_panels_keep_their_limits_and_a_double_click_resets_them() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.part = Some(small_window);
    bench.rest();
    // Alone there is no participant list: the timeline starts at the left edge.
    let body = Rect::from_min_max(Pos2::new(GAP, HEADER + GAP), Pos2::new(1100.0 - GAP, 700.0 - GAP));
    let top = |bench: &Bench| bench.app.prefs.layout.top;
    let inspector = |bench: &Bench| bench.app.prefs.layout.inspector;
    // By default the upper row takes half of the window and the inspector 320 points.
    // A drag starts a few points after the press.
    let near = |value: Option<f32>, expected: f32| value.is_some_and(|value| (value - expected).abs() < 14.0);
    let between = Pos2::new(body.left() + 60.0, body.top() + 350.0 + GAP / 2.0);
    bench.drag(between, between - Vec2::new(0.0, 40.0));
    assert!(near(top(&bench), 310.0), "{:?}", top(&bench));
    let lower = Pos2::new(between.x, body.top() + top(&bench).context("a height")? + GAP / 2.0);
    bench.pause();
    bench.drag(lower, Pos2::new(lower.x, 690.0));
    let most = body.height() - GAP - 250.0;
    assert_eq!(top(&bench), Some(most), "The timeline keeps 250 points");
    let edge = Pos2::new(between.x, body.top() + most + GAP / 2.0);
    bench.double_click(edge);
    assert_eq!(top(&bench), None);
    let side = Pos2::new(body.right() - 320.0 - GAP / 2.0, body.top() + 30.0);
    bench.pause();
    bench.drag(side, side + Vec2::new(300.0, 0.0));
    assert_eq!(inspector(&bench), Some(280.0));
    // The sizes are there again after a restart.
    let mut bench = {
        bench.app.save_prefs()?;
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(bench.path().join("settings.json"))?)?;
        let layout: StudioLayout = serde_json::from_value(saved["layout"].clone())?;
        assert_eq!((layout.inspector, layout.top), (Some(280.0), None));
        bench
    };
    // Sizes of a larger window do not push the panels over each other.
    bench.app.prefs.layout.inspector = Some(960.0);
    bench.app.prefs.layout.top = Some(5000.0);
    bench.rest();
    let side = body.right() - (body.width() - 2.0 * GAP - 240.0) - GAP / 2.0;
    bench.drag(Pos2::new(side, body.top() + 30.0), Pos2::new(side + 100.0, body.top() + 30.0));
    let left = inspector(&bench);
    assert!(near(left, body.width() - 2.0 * GAP - 240.0 - 100.0), "{left:?}");
    Ok(())
}

#[test]
fn the_role_column_takes_at_most_a_third_of_the_timeline() {
    let mut layout = StudioLayout::new();
    assert_eq!(layout.role_column(1000.0), 180.0);
    layout.resize_role_column(1000.0, 500.0);
    assert_eq!(layout.role_column(1000.0), 310.0);
    assert_eq!(layout.role_column(400.0), 124.0);
    layout.resize_role_column(1000.0, -500.0);
    assert_eq!(layout.role_column(1000.0), 102.0);
    assert_eq!(layout.role_column(100.0), 102.0);
    layout.reset_role_column();
    assert_eq!(layout.role_column(1000.0), 180.0);
}
