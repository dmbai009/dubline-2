#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use dubline::studio;
use eframe::egui::{Vec2, ViewportBuilder};

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--mcp")) {
        if dubline::mcp::stdio().is_err() {
            std::process::exit(1);
        }
        return Ok(());
    }
    // Only an existing `.dubline` project opens; flags and other arguments are ignored.
    let cwd = std::env::current_dir().unwrap_or_default();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let open = dubline::desktop::project_from_args(args.iter().cloned(), &cwd);
    dubline::shell::finish_restart(&args);
    // A second launch hands its file to the running window and exits.
    if !dubline::desktop::claim(open.as_deref()) {
        return Ok(());
    }
    if let Ok(data) = studio::data_dir()
        && std::fs::create_dir_all(&data).is_ok()
    {
        dubline::recovery::install_panic_hook(&data);
    }
    let mut viewport = ViewportBuilder::default()
        .with_inner_size(Vec2::new(1440.0, 900.0))
        .with_min_inner_size(Vec2::new(1000.0, 680.0));
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Dubline 2",
        options,
        Box::new(move |cc| {
            let gpu = studio::adapter_description(cc);
            let ctx = cc.egui_ctx.clone();
            dubline::desktop::listen(move || ctx.request_repaint());
            Ok(Box::new(studio::Studio::new(cc.egui_ctx.clone(), gpu, open)?))
        }),
    )
}
