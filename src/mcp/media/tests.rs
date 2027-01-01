use super::*;
use crate::model::Take;

fn fixture(store: &Store) -> Result<Scene> {
    let make = |recording: bool, amplitude: f32| -> Result<String> {
        let (name, temp) = store.allocate("wav", recording)?;
        let sound: Vec<_> = (0..RATE / 4)
            .map(|i| [amplitude * (i as f32 * 200.0 * std::f32::consts::TAU / RATE as f32).sin(); 2])
            .collect();
        std::fs::write(temp.path(), wav(&sound)?)?;
        store.commit(&name, temp)?;
        Ok(name)
    };
    let mut scene = Scene::new("Preview".into());
    scene.media.original = Some(make(false, 0.25)?);
    scene.mix.original.offset = 0.5;
    scene.mix.original.muted = true;
    scene.mix.dub.volume = 0.5;
    scene.roles.push("One".into());
    scene.lines.push(Line {
        id: 7,
        start: 0.5,
        end: 0.75,
        character: "One".into(),
        take: Take {
            id: Some("new".into()),
            asset: Some(make(true, 0.10)?),
            duration: Some(0.25),
            volume: 0.5,
            ..Default::default()
        },
        take_history: vec![Take {
            id: Some("old".into()),
            asset: Some(make(true, 0.75)?),
            ..Default::default()
        }],
        ..Default::default()
    });
    scene.validate()?;
    Ok(scene)
}

fn text(reply: &Value) -> Result<Value> {
    Ok(serde_json::from_str(
        reply["content"][0]["text"].as_str().context("No text")?,
    )?)
}

#[test]
fn scene_offset_mix_and_take_gains_and_history_are_respected() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().to_owned())?;
    let scene = fixture(&store)?;
    let cache = MixCache::default();
    let measure = |args: Value| text(&call("dubline_analyze", &args, &scene, &store, &cache)?);
    for (source, peak) in [("original", 0.25_f64), ("mix", 0.025), ("take", 0.05), ("raw", 0.1)] {
        let info = measure(json!({"source":source,"lineId":7}))?;
        let levels = &info["levels"];
        assert!((levels["peakDbfs"].as_f64().unwrap() - 20.0 * peak.log10()).abs() < 0.05);
        assert_eq!(info["duration"], 0.25);
        assert!(levels["truePeakDbtp"].is_number() && levels["lufs"].is_number());
        if source == "take" {
            assert!(levels["suggestedVolume"].as_f64().unwrap() > 0.5);
        } else {
            assert!(levels.get("suggestedVolume").is_none());
        }
    }
    let snippet = measure(json!({"source":"take","lineId":7,"start":0.1}))?;
    assert_eq!(snippet["duration"], 0.15);
    assert!(snippet["levels"].get("suggestedVolume").is_none());
    let old = measure(json!({"source":"take","lineId":7,"historyIndex":0}))?;
    assert_eq!(old["takeId"], "old");
    assert!(old["levels"]["peakDbfs"].as_f64().unwrap() > -3.0);
    let reply = call(
        "dubline_listen",
        &json!({"source":"original","lineId":7}),
        &scene,
        &store,
        &cache,
    )?;
    assert_eq!(reply["content"][1]["mimeType"], "audio/wav");
    assert!(reply["content"][1]["data"].as_str().unwrap().starts_with("UklGR"));
    assert_eq!(text(&reply)?["clock"], "scene");
    Ok(())
}

#[test]
fn rejects_hidden_takes_bad_ranges_and_paths() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().to_owned())?;
    let mut scene = fixture(&store)?;
    let cache = MixCache::default();
    scene.lines[0].take.hidden = true;
    scene.lines[0].take_history[0].hidden = true;
    for wrong in [
        json!({"source":"raw","lineId":7}),
        json!({"source":"take","lineId":7,"historyIndex":0}),
        json!({"source":"mix","lineId":7}),
        json!({"source":"original","start":0,"path":"recordings/private.wav"}),
        json!({"source":"original","lineId":7,"duration":12.01}),
        json!({"source":"original","lineId":7,"duration":0}),
        json!({"source":"original","start":-0.1}),
        json!({"source":"original","start":2.0}),
        json!({"source":"original","lineId":42}),
        json!({"source":"raw","start":0}),
        json!({"source":"original","lineId":7,"historyIndex":0}),
    ] {
        assert!(
            call("dubline_listen", &wrong, &scene, &store, &cache).is_err(),
            "{wrong}"
        );
    }
    assert_eq!(cache.bytes(), u64::from(RATE) * 2); // only 1/4 second of original decoded
    Ok(())
}

#[test]
fn a_pack_reference_starts_at_zero_and_never_substitutes_the_backing() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().to_owned())?;
    let mut scene = fixture(&store)?;
    let cache = MixCache::default();
    scene.kind = "pack".into();
    scene.media.backing = scene.media.original.take();
    let args = json!({"source":"original","lineId":7});
    assert!(call("dubline_listen", &args, &scene, &store, &cache).is_err());
    scene.lines[0].reference = scene.media.backing.take();
    let info = text(&call("dubline_listen", &args, &scene, &store, &cache)?)?;
    assert_eq!(info["clock"], "local");
    assert_eq!(info["start"], 0.0);
    Ok(())
}

#[test]
fn leveling_is_a_conservative_plan_for_audible_current_takes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().to_owned())?;
    let mut scene = fixture(&store)?;
    let cache = MixCache::default();
    let untouched = scene.clone();
    let proposed = level(&scene, &store, &cache, &[7])?;
    assert_eq!(proposed.len(), 1);
    assert_eq!(proposed[0].0, 7);
    assert!((0.501..1.0).contains(&proposed[0].1));
    assert_eq!(untouched, scene);
    assert!(level(&scene, &store, &cache, &[7, 7]).is_err());
    assert!(level(&scene, &store, &cache, &[8]).is_err());
    assert!(level(&scene, &store, &cache, &[7; 65]).is_err());
    scene.lines[0].take = scene.lines[0].take_history[0].clone();
    scene.lines[0].take.volume = 2.0;
    let reduced = level(&scene, &store, &cache, &[7])?;
    assert!(reduced[0].1 * 0.75 <= 0.801);
    scene.lines[0].take.hidden = true;
    assert!(level(&scene, &store, &cache, &[7])?.is_empty());
    scene.lines[0].take.hidden = false;
    scene.lines[0].take.volume = 0.0;
    assert!(level(&scene, &store, &cache, &[7])?.is_empty());
    scene.mix.normalize_voices = true;
    assert!(level(&scene, &store, &cache, &[7]).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn video_midpoint_is_a_bounded_png() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = Store::new(root.path().to_owned())?;
    let mut scene = fixture(&store)?;
    let cache = MixCache::default();
    let clip = root.path().join("fixture.mp4");
    crate::media::write_test_clip(&clip, 320, 180, 24, 24, &[])?;
    scene.media.video = Some(store.add(&clip, false)?);
    let preview = |args| call("dubline_frame", &args, &scene, &store, &cache);
    let reply = preview(json!({"lineId":7}))?;
    let info = text(&reply)?;
    assert_eq!(info["time"], 0.625);
    assert_eq!(info["width"], 320);
    assert_eq!(reply["content"][1]["mimeType"], "image/png");
    assert!(reply["content"][1]["data"].as_str().unwrap().starts_with("iVBOR"));
    assert!(preview(json!({"lineId":7, "time":0.1})).is_err());
    assert!(preview(json!({"time":4.0})).is_err());
    let evidence = call(
        "dubline_role_evidence",
        &json!({"lineIds":[7],"audio":true}),
        &scene,
        &store,
        &cache,
    )?;
    for i in 1..=3 {
        assert_eq!(evidence["content"][i]["type"], "image");
    }
    assert_eq!(evidence["content"][5]["type"], "audio");
    assert!(
        call(
            "dubline_role_evidence",
            &json!({"lineIds":[7,7]}),
            &scene,
            &store,
            &cache
        )
        .is_err()
    );
    Ok(())
}
