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
        associate: dubline::desktop::association_owned(&dir.join(install::APP_EXE)),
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
    // Opened from its folder, the uninstaller has nothing to install.
    if args.uninstall || !args.silent && install::is_uninstaller(&exe) {
        let dir = args.dir.clone().or_else(|| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
        if args.silent {
            if args.wait {
                wait_for_exit();
            }
            // Half of the files of a running Dubline 2 would stay.
            if dubline::desktop::running() {
                std::process::exit(1);
            }
        }
        if relaunch_from_temp(&dir, args.silent) {
            return;
        }
        if args.silent {
            let removal = install::uninstall(&dir);
            delete_self_later();
            std::process::exit(if removal.is_ok_and(|left| left.in_use.is_empty()) { 0 } else { 1 });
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
        if install::starts_after(args.run, args.update, result.is_ok()) {
            launch(&dir);
        }
        let Err(error) = result else { return };
        if args.update && args.run {
            run_window(lang, Mode::Failed { dir, error: format!("{error:#}") }, args);
        }
        std::process::exit(1);
    }
    let dir = args.dir.clone().or_else(install::installed_dir).unwrap_or_else(install::default_dir);
    run_window(lang, Mode::Install { dir }, args);
}

enum Mode {
    Install { dir: PathBuf },
    Uninstall { dir: PathBuf },
    /// Says why an update without a window failed.
    Failed { dir: PathBuf, error: String },
}

fn run_window(lang: Lang, mode: Mode, _args: Args) {
    let uninstall = matches!(mode, Mode::Uninstall { .. });
    let setup = match mode {
        Mode::Install { dir } | Mode::Uninstall { dir } => Setup::new(lang, uninstall, &dir),
        Mode::Failed { dir, error } => Setup::failed(lang, &dir, error),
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
    let _ = eframe::run_native(
        lang.t(if uninstall { REMOVE_TITLE } else { TITLE }),
        options,
        Box::new(|context| {
            context.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(setup))
        }),
    );
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `check` in a process started with `arguments`: the command line belongs to the
    /// whole process. `test` is the calling test, which gets here again in that process.
    fn started_with(test: &str, arguments: &[&str], check: impl Fn(Args)) {
        const CHILD: &str = "DUBLINE_TEST_SETUP_ARGUMENTS";
        let case = arguments.join("|");
        if let Ok(wanted) = std::env::var(CHILD) {
            if wanted == case {
                check(args());
            }
            return;
        }
        let name = format!("{}::{test}", module_path!().split_once("::").map_or("", |(_, path)| path));
        let output = std::process::Command::new(std::env::current_exe().expect("the test program"))
            .args(["--exact", &name, "--"])
            .args(arguments)
            .env(CHILD, &case)
            .output()
            .expect("the test program runs again");
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success() && text.contains("1 passed"), "{case}: {text}");
    }

    #[test]
    fn the_command_of_an_update_is_understood() {
        // As `Studio::install_update` starts it.
        let command = ["--silent", "--update", "--wait", "--run", "--dir", r"C:\Users\Мія\Dubline 2"];
        started_with("the_command_of_an_update_is_understood", &command, |args| {
            assert!(args.silent && args.update && args.wait && args.run && !args.uninstall);
            assert_eq!(args.dir.as_deref(), Some(Path::new(r"C:\Users\Мія\Dubline 2")));
            // Shortcuts, the association and the projects stay as they are.
            assert_eq!((args.associate, args.projects), (None, None));
        });
    }

    #[test]
    fn the_command_that_windows_runs_to_uninstall_is_understood() {
        const TEST: &str = "the_command_that_windows_runs_to_uninstall_is_understood";
        started_with(TEST, &["--uninstall"], |args| assert!(args.uninstall && !args.silent && args.dir.is_none()));
        started_with(TEST, &["--uninstall", "--silent"], |args| assert!(args.uninstall && args.silent));
    }

    #[test]
    fn an_installation_without_a_window_takes_its_choices_from_the_command() {
        const TEST: &str = "an_installation_without_a_window_takes_its_choices_from_the_command";
        started_with(TEST, &[], |args| {
            assert!(!(args.silent || args.uninstall || args.update || args.run || args.wait || args.no_desktop || args.no_start_menu));
            assert_eq!((args.dir, args.associate, args.projects), (None, None, None));
        });
        let choices = ["--projects", r"D:\My films", "--silent", "--no-desktop", "--no-start-menu", "--no-associate"];
        started_with(TEST, &choices, |args| {
            assert!(args.silent && args.no_desktop && args.no_start_menu && !args.update && !args.run);
            assert_eq!((args.associate, args.projects), (Some(false), Some(PathBuf::from(r"D:\My films"))));
        });
        // A folder that was left out at the end is no folder.
        started_with(TEST, &["--associate", "--dir"], |args| assert_eq!((args.associate, args.dir), (Some(true), None)));
    }

    #[test]
    fn an_uninstaller_outside_the_folder_removes_it_without_a_copy() {
        let dir = std::env::temp_dir().join("Dubline 2 is not installed here");
        assert!(!relaunch_from_temp(&dir, true));
    }
}
