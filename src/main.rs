#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod studio;

use eframe::egui::{Vec2, ViewportBuilder};

fn main() -> eframe::Result {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let smoke = first.as_deref().is_some_and(|arg| arg == "--gpu-smoke");
    let diagnostic = if smoke {
        args.next().map(std::path::PathBuf::from)
    } else {
        None
    };
    let capture = if first.as_deref().is_some_and(|arg| arg == "--ui-screenshot") {
        Some(
            studio::UiCapture::parse(args)
                .map_err(|error| eframe::Error::AppCreation(error.into()))?,
        )
    } else {
        None
    };
    let open = first
        .filter(|_| !smoke && capture.is_none())
        .map(std::path::PathBuf::from);
    let size = capture
        .as_ref()
        .map_or(Vec2::new(1440.0, 900.0), |capture| capture.size);
    let mut viewport = ViewportBuilder::default()
        .with_inner_size(size)
        .with_min_inner_size(Vec2::new(1000.0, 680.0));
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/dubline.png")) {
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
            let gpu = cc
                .wgpu_render_state
                .as_ref()
                .map(|state| {
                    let info = state.adapter.get_info();
                    format!(
                        "{} · {:?} · {:?}",
                        info.name, info.backend, info.device_type
                    )
                })
                .unwrap_or_else(|| "GPU adapter unavailable".into());
            Ok(Box::new(studio::Studio::new(
                cc.egui_ctx.clone(),
                gpu,
                open,
                diagnostic,
                capture,
            )?))
        }),
    )
}
