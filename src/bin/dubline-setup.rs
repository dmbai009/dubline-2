//! Dubline 2 Setup: installs, updates and removes Dubline 2 for the current user.
//! `--silent` installs without a window; `--update --wait` replaces a running
//! installation after it closes; `--uninstall` removes it again.
#![windows_subsystem = "windows"]

use dubline::install::{self, Options};
use dubline::setup_ui::{Lang, REMOVE_TITLE, Setup, TITLE, launch};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Args {
    silent: bool,
    uninstall: bool,
    update: bool,
    run: bool,
    dir: Option<PathBuf>,
    wait: bool,
    no_desktop: bool,
    no_start_menu: bool,
    associate: Option<bool>,
    /// `--projects <folder>`: where projects live (a Dubline folder is made inside).
    projects: Option<PathBuf>,
}

fn args() -> Args {
    let list: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| list.iter().any(|item| item == flag);
    let value = |flag: &str| list.iter().position(|item| item == flag).and_then(|index| list.get(index + 1)).cloned();
    Args {
        silent: has("--silent"),
        uninstall: has("--uninstall"),
        update: has("--update"),
        run: has("--run"),
        dir: value("--dir").map(PathBuf::from),
        wait: has("--wait"),
        no_desktop: has("--no-desktop"),
        no_start_menu: has("--no-start-menu"),
        associate: if has("--associate") { Some(true) } else if has("--no-associate") { Some(false) } else { None },
        projects: value("--projects").map(PathBuf::from),
    }
}

/// Waits up to a minute for a running Dubline 2 to close (updates start while it exits).
fn wait_for_exit() {
    let started = Instant::now();
    while dubline::desktop::running() && started.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_millis(300));
}

/// An update keeps the shortcuts and association the installation already has.
fn update_options(dir: PathBuf) -> Options {
    Options {
        desktop: shortcut_exists(true),
        start_menu: shortcut_exists(false),
        associate: association_owned(&dir.join(install::APP_EXE)),
        allow_occupied: false,
        projects: None,
        dir,
    }
}

fn shortcut_exists(desktop: bool) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
        let id = if desktop { FOLDERID_Desktop } else { FOLDERID_Programs };
        unsafe {
            SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None)
                .ok()
                .and_then(|path| path.to_string().ok())
                .is_some_and(|path| Path::new(&path).join("Dubline 2.lnk").is_file())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = desktop;
        false
    }
}

fn association_owned(exe: &Path) -> bool {
    let output = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Classes\Dubline2.Project", "/v", "DublineOwner"])
        .output();
    output.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).to_lowercase().contains(&exe.to_string_lossy().to_lowercase()))
}

/// Uninstalling from inside the folder: a temporary copy removes it, then itself.
fn relaunch_from_temp(dir: &Path, silent: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    if !exe.starts_with(dir) {
        return false;
    }
    let copy = std::env::temp_dir().join(format!("dubline-uninstall-{}.exe", std::process::id()));
    if std::fs::copy(&exe, &copy).is_err() {
        return false;
    }
    let mut command = std::process::Command::new(&copy);
    command.args(["--uninstall", "--dir", &dir.to_string_lossy()]);
    if silent {
        command.arg("--silent");
    }
    command.spawn().is_ok()
}

fn delete_self_later() {
    if let Ok(exe) = std::env::current_exe()
        && exe.starts_with(std::env::temp_dir())
    {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // cmd needs its own quoting: pass the command line as is.
            let _ = std::process::Command::new("cmd")
                .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", exe.display()))
                .creation_flags(0x0800_0000)
                .spawn();
        }
    }
}

fn main() {
    let args = args();
    let lang = Lang::detect();
    let exe = std::env::current_exe().unwrap_or_default();
    if args.uninstall {
        let dir = args.dir.clone().or_else(|| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
        if relaunch_from_temp(&dir, args.silent) {
            return;
        }
        if args.silent {
            let _ = install::uninstall(&dir);
            delete_self_later();
            return;
        }
        run_window(lang, Mode::Uninstall { dir }, args);
        delete_self_later();
        return;
    }
    if args.silent {
        if args.wait {
            wait_for_exit();
        }
        let dir = args.dir.clone().or_else(install::installed_dir).unwrap_or_else(install::default_dir);
        let mut options = if args.update { update_options(dir.clone()) } else {
            Options {
                dir: dir.clone(),
                desktop: !args.no_desktop,
                start_menu: !args.no_start_menu,
                associate: args.associate.unwrap_or(true),
                allow_occupied: false,
                projects: None,
            }
        };
        // Also for updates: only when the command asks for it.
        options.projects = args.projects.clone();
        if let Some(associate) = args.associate {
            options.associate = associate;
        }
        let result = install::install(&exe, &options, &|_| {});
        if result.is_ok() && args.run {
            launch(&dir);
        }
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    }
    let dir = args.dir.clone().or_else(install::installed_dir).unwrap_or_else(install::default_dir);
    run_window(lang, Mode::Install { dir }, args);
}

enum Mode {
    Install { dir: PathBuf },
    Uninstall { dir: PathBuf },
}

fn run_window(lang: Lang, mode: Mode, _args: Args) {
    let (uninstall, dir) = match mode {
        Mode::Install { dir } => (false, dir),
        Mode::Uninstall { dir } => (true, dir),
    };
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(lang.t(if uninstall { REMOVE_TITLE } else { TITLE }))
        .with_inner_size([620.0, 460.0])
        .with_resizable(false);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let setup = Setup::new(lang, uninstall, &dir);
    let _ = eframe::run_native(
        lang.t(if uninstall { REMOVE_TITLE } else { TITLE }),
        options,
        Box::new(|context| {
            context.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(setup))
        }),
    );
}

