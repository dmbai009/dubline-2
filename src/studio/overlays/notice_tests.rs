use super::super::widgets::bench::{Bench, dub};
use super::*;
use egui::Role;

fn card(bench: &Bench) -> &Operation {
    bench.app.overlays.operations.last().expect("an operation")
}

/// Ends the running task as a finished job does.
fn end(bench: &mut Bench, outcome: std::result::Result<&str, &str>) {
    bench.app.task = None;
    match outcome {
        Ok(text) => bench.app.status(text),
        Err(text) => bench.app.failure(anyhow::anyhow!(text.to_owned())),
    }
    bench.rest();
}

#[test]
fn a_task_has_a_card_until_it_is_closed_or_the_next_one_starts() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.app.begin("task.exportingMix");
    bench.rest();
    assert_eq!(card(&bench).title, bench.tr("task.exportingMix"));
    assert!(card(&bench).state == OperationState::Running);
    bench.app.task.as_mut().context("the task")?.progress = 0.42;
    bench.rest();
    assert!(bench.shown(Role::Label, "42%"));
    end(&mut bench, Ok("Saved C:/films/mix.wav"));
    let finished = card(&bench);
    assert!(finished.state == OperationState::Success && finished.cancel.is_none());
    assert_eq!(finished.reveal.as_deref(), Some(Path::new("C:/films/mix.wav")));
    assert!(bench.enabled(Role::Button, bench.tr("background.reveal")));
    assert!(!bench.shown(Role::Button, bench.tr("background.cancel")));
    // The next task takes its place.
    bench.app.begin("task.exportingMix");
    bench.rest();
    assert_eq!(bench.app.overlays.operations.len(), 1);
    assert!(card(&bench).state == OperationState::Running);
    end(&mut bench, Ok("Saved C:/films/mix.wav"));
    bench.click_button("×");
    assert!(bench.app.overlays.operations.is_empty());
    Ok(())
}

#[test]
fn a_failed_task_shows_its_error_and_the_whole_of_a_long_one_on_request() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.app.begin("task.exportingMix");
    bench.rest();
    end(&mut bench, Err("The disk is gone"));
    assert!(card(&bench).state == OperationState::Error);
    assert_eq!(card(&bench).text, bench.app.status);
    assert!(card(&bench).details.is_none() && card(&bench).reveal.is_none());
    bench.app.begin("task.exportingMix");
    bench.rest();
    let long = "x".repeat(91);
    end(&mut bench, Err(&long));
    let whole = bench.app.status.clone();
    assert!(whole.contains(&long));
    assert_eq!(card(&bench).text.chars().count(), 91, "Ninety letters and the ellipsis");
    assert!(!bench.shown(Role::Label, &whole));
    bench.click_button(bench.tr("background.details"));
    assert!(bench.shown(Role::Label, &whole));
    Ok(())
}

#[test]
fn cancelling_asks_the_job_to_stop_and_a_second_time_lets_go_of_it() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    let cancel = bench.app.begin("task.exportingMix");
    bench.rest();
    bench.click_button(bench.tr("background.cancel"));
    assert!(cancel.load(Ordering::Relaxed));
    assert!(bench.app.task.is_some() && card(&bench).state == OperationState::Running, "The job still has to answer");
    bench.pause();
    bench.click_button(bench.tr("background.cancel"));
    assert!(bench.app.task.is_none(), "Another task can start");
    Ok(())
}

#[test]
fn an_abandoned_task_is_not_shown_as_done() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.app.begin("task.exportingMix");
    for _ in 0..2 {
        bench.pause();
        bench.rest();
        bench.click_button(bench.tr("background.cancel"));
    }
    assert!(bench.app.task.is_none());
    assert!(bench.app.overlays.operations.iter().all(|operation| operation.state != OperationState::Success));
    Ok(())
}

#[test]
fn a_toast_replaces_the_last_one_and_undoes_the_edit_it_names() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    bench.app.edit_room(Edit::Scene(editor::SceneOp::SetCharacter { ids: vec![1], character: "C".into() }));
    assert_eq!(bench.line(1).character, "C");
    bench.app.overlays.toast("First");
    bench.app.overlays.toast_history("Second".into(), "Put back".into(), ToastAction::Undo);
    bench.rest();
    assert!(bench.shown(Role::Label, "Second") && !bench.shown(Role::Label, "First"));
    bench.click_button("Put back");
    assert_eq!(bench.line(1).character, "A");
    // It goes by itself, a long text staying longer than a short one.
    let left = |bench: &mut Bench, text: &str| {
        bench.app.overlays.toast(text);
        bench.app.overlays.toast.as_ref().expect("a toast").until - Instant::now()
    };
    let (short, long) = (left(&mut bench, "Hi"), left(&mut bench, &"word ".repeat(100)));
    assert!(short > Duration::from_secs(2) && short < long && long <= Duration::from_secs(8));
    bench.app.overlays.toast.as_mut().expect("a toast").until = Instant::now();
    bench.rest();
    assert!(bench.app.overlays.toast.is_none());
    Ok(())
}

/// Keeps a take of a line that could not be put there.
fn unsent(app: &mut Studio, line: u64, held: Option<&str>) -> Result<String> {
    let (name, mut temp) = app.store.allocate("wav", true)?;
    {
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut writer = hound::WavWriter::new(temp.as_file_mut(), spec)?;
        for index in 0..4_800_i16 {
            writer.write_sample((index % 100 - 50) * 100)?;
        }
        writer.finalize()?;
    }
    app.store.commit(&name, temp)?;
    let take = Take { asset: Some(name), id: Some(Uuid::new_v4().to_string()), duration: Some(0.1), audio_start: Some(1.0), recorded_by: Some("Ann".into()), ..Take::default() };
    let entry = app.pending_entry(line, None, take, held.map(str::to_owned));
    let id = entry.upload_id.clone();
    app.pending.push(entry, None)?;
    Ok(id)
}

#[test]
fn unsent_takes_are_listed_placed_and_discarded() -> Result<()> {
    let mut bench = Bench::new(dub(), 20.0)?;
    let placed = unsent(&mut bench.app, 1, Some("unsent.recovered"))?;
    let gone = unsent(&mut bench.app, 99, Some("Olga said no"))?;
    bench.rest();
    let title = format!("{} · 2", bench.tr("unsent.title"));
    assert!(!bench.shown(Role::Button, bench.tr("unsent.discard")));
    bench.click(bench.find(Role::Label, &format!("▸ {title}")).center());
    assert!(bench.shown(Role::Label, &format!("▾ {title}")));
    assert!(bench.shown(Role::Label, bench.tr("unsent.recovered")) && bench.shown(Role::Label, "Olga said no"));
    // The line of the second one no longer exists.
    let places: Vec<Rect> = bench.rects(Role::Button, bench.tr("unsent.place"));
    assert_eq!(places.iter().map(|place| bench.enabled_at(Role::Button, *place)).collect::<Vec<_>>(), [true, false]);
    bench.click(places[0].center());
    assert_eq!(bench.line(1).take.upload_id.as_deref(), Some(placed.as_str()), "{}", bench.app.status);
    assert!(bench.app.pending.get(&placed).is_none());
    // Discarding asks first.
    bench.click_button(bench.tr("unsent.discard"));
    assert!(bench.app.pending.get(&gone).is_some());
    let prompt = bench.app.prompt.take().context("a question")?;
    assert!(prompt.danger && prompt.title == bench.tr("unsent.discardConfirm"));
    bench.app.answer(prompt, true, false);
    bench.rest();
    assert!(bench.app.pending.is_empty());
    assert!(bench.labels(Role::Label).iter().all(|label| !label.contains(bench.tr("unsent.title"))));
    Ok(())
}

#[test]
fn a_guest_sees_takes_the_room_refused_and_not_those_on_their_way() -> Result<()> {
    let mut scene = dub();
    scene.role_claims.insert("A".into(), "Ann".into());
    let mut bench = Bench::new(scene, 20.0)?;
    let host = bench.join()?;
    let waiting = unsent(&mut bench.app, 1, None)?;
    bench.app.unsent_open = true;
    bench.rest();
    assert!(!bench.shown(Role::Button, bench.tr("unsent.retry")), "It is sent by itself");
    bench.app.pending.update(&waiting, |entry| entry.held = Some("Refused".into()))?;
    bench.rest();
    assert!(bench.shown(Role::Label, "Refused"));
    bench.click_button(bench.tr("unsent.retry"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !bench.app.pending.is_empty() {
        assert!(Instant::now() < deadline, "the take never arrived: {}", bench.app.status);
        std::thread::sleep(Duration::from_millis(5));
        bench.app.process_events();
        bench.app.take_snapshot(host.snapshot());
    }
    let arrived = host.snapshot().scene;
    assert_eq!(arrived.lines[0].take.upload_id.as_deref(), Some(waiting.as_str()));
    Ok(())
}
