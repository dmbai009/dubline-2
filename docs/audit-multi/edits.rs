//! Time public editing operations on an in-memory project, excluding setup and verification.
use dubline::editor::{self, Patch, SceneOp};
use dubline::free::{self, ClipMove, FreeOp};
use dubline::model::{EditorMode, FreeTrack, Line, MAX_LINES, Scene, SceneKind};
use dubline::room::{Edit, State};
use std::time::{Duration, Instant};

fn measure(name: &str, mut run: impl FnMut() -> Duration) {
    run();
    let mut samples: Vec<_> = (0..9).map(|_| run()).collect();
    samples.sort_unstable();
    println!("{name}: {:.3} ms", samples[4].as_secs_f64() * 1000.);
}

fn main() {
    let mut dub = Scene::new("Dub".into());
    dub.editor_mode = EditorMode::Edit;
    dub.roles = vec!["A".into(), "B".into()];
    for id in 1..=MAX_LINES as u64 {
        dub.lines.push(Line {
            id,
            character: "A".into(),
            caption: format!("Line {id}"),
            start: id as f64,
            end: id as f64 + 0.5,
            ..Line::default()
        });
    }
    dub.validate().unwrap();
    let patches: Vec<_> = dub
        .lines
        .iter()
        .rev()
        .map(|line| {
            let mut patch = Patch::line(line, line);
            patch.value.caption.push('!');
            patch
        })
        .collect();
    measure("Patch 2000 captions", || {
        let mut scene = dub.clone();
        let start = Instant::now();
        editor::apply(&mut scene, &patches).unwrap();
        let elapsed = start.elapsed();
        assert!(scene.lines.iter().all(|line| line.caption.ends_with('!')));
        elapsed
    });
    measure("Delete and restore 2000 lines", || {
        let (mut scene, mut bin) = (dub.clone(), Vec::new());
        let ids: Vec<_> = scene.lines.iter().map(|line| line.id).collect();
        let ops = [
            SceneOp::DeleteLines(ids.clone()),
            SceneOp::RestoreLines(ids),
        ];
        let start = Instant::now();
        for op in ops {
            editor::apply_op(&mut scene, &mut bin, op).unwrap();
        }
        let elapsed = start.elapsed();
        assert_eq!(scene, dub);
        elapsed
    });
    measure("Room edit of one line in 2000", || {
        let mut state = State::new("Ann".into(), dub.clone(), Vec::new());
        let expected = dub.lines.last().unwrap().clone();
        let line = Line {
            caption: "Updated".into(),
            ..expected.clone()
        };
        let edit = Edit::UpdateLine { expected, line };
        let start = Instant::now();
        state.edit("Ann", edit, true).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(state.scene().lines.last().unwrap().caption, "Updated");
        elapsed
    });
    let mut scene = Scene::with_kind("Free".into(), SceneKind::Free);
    scene.tracks.push(FreeTrack::new("a".into(), "A".into()));
    for i in 0..free::MAX_CLIPS {
        let mut clip = free::recorded_clip(
            "a",
            "recordings/one.wav".into(),
            1.,
            i as f64,
            "Ann",
            None,
            None,
        );
        clip.id = format!("clip{i:04}");
        scene.clips.push(clip);
    }
    scene.validate().unwrap();
    let move_all = FreeOp::MoveClips(
        scene
            .clips
            .iter()
            .rev()
            .map(|c| ClipMove {
                clip: c.id.clone(),
                track: c.track.clone(),
                start: c.start + 1.,
            })
            .collect(),
    );
    let odds = scene
        .clips
        .iter()
        .skip(1)
        .step_by(2)
        .map(|c| c.id.clone())
        .collect();
    for (name, op, count) in [
        ("Room move 5000 clips", move_all, 5000),
        (
            "Room ripple delete 2500 of 5000 clips",
            FreeOp::RippleDelete(odds),
            2500,
        ),
    ] {
        measure(name, || {
            let mut state = State::new("Ann".into(), scene.clone(), Vec::new());
            let edit = Edit::Free(op.clone());
            let start = Instant::now();
            state.edit("Ann", edit, true).unwrap();
            let elapsed = start.elapsed();
            let clips = &state.scene().clips;
            assert_eq!(clips.len(), count);
            assert!(
                clips
                    .iter()
                    .enumerate()
                    .all(|(i, c)| c.start == (i + usize::from(count == 5000)) as f64)
            );
            elapsed
        });
    }
}
