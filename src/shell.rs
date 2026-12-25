//! Windows shell integration of the studio window: taskbar progress, taskbar
//! flashing for events that happen while the window is in the background, and
//! opening folders in Explorer. Every call is a no-op elsewhere or before the
//! window handle is known.

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetForegroundWindow};

    static WINDOW: AtomicIsize = AtomicIsize::new(0);

    thread_local! {
        /// The taskbar object and the progress it shows, in thousandths (`-1` for none,
        /// `0` for indeterminate). COM objects stay on the UI thread that made them.
        static TASKBAR: RefCell<(Option<ITaskbarList3>, i32)> = const { RefCell::new((None, -1)) };
    }

    pub fn attach(handle: isize) {
        WINDOW.store(handle, Ordering::Relaxed);
    }

    fn window() -> Option<HWND> {
        let handle = WINDOW.load(Ordering::Relaxed);
        (handle != 0).then_some(HWND(handle as *mut _))
    }

    pub fn progress(fraction: Option<f32>) {
        let Some(hwnd) = window() else { return };
        let value = fraction.map_or(-1, |fraction| (fraction.clamp(0.0, 1.0) * 1000.0).round() as i32);
        TASKBAR.with(|cell| {
            let mut state = cell.borrow_mut();
            if state.1 == value {
                return;
            }
            if state.0.is_none() {
                // eframe already initialised COM on this thread; this only covers the case
                // where it did not, and its error for a different model is harmless.
                let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                let list: Option<ITaskbarList3> = unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }.ok();
                state.0 = list.filter(|list| unsafe { list.HrInit() }.is_ok());
            }
            let Some(list) = state.0.clone() else { return };
            state.1 = value;
            unsafe {
                let _ = match value {
                    -1 => list.SetProgressState(hwnd, TBPF_NOPROGRESS),
                    0 => list.SetProgressState(hwnd, TBPF_INDETERMINATE),
                    value => list
                        .SetProgressState(hwnd, TBPF_NORMAL)
                        .and_then(|()| list.SetProgressValue(hwnd, value as u64, 1000)),
                };
            }
        });
    }

    pub fn flash() {
        let Some(hwnd) = window() else { return };
        if unsafe { GetForegroundWindow() } == hwnd {
            return;
        }
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        let _ = unsafe { FlashWindowEx(&info) };
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn attach(_: isize) {}
    pub fn progress(_: Option<f32>) {}
    pub fn flash() {}
}

/// Hands the memory pages the process is not using now back to Windows, as Windows did for
/// minimized windows: what Dubline touches again comes back as it is used.
pub fn trim_memory() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Remembers the main window, from its native handle.
pub fn attach(window: &impl raw_window_handle::HasWindowHandle) {
    if let Ok(handle) = window.window_handle()
        && let raw_window_handle::RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        imp::attach(handle.hwnd.get());
    }
}

/// Shows the progress of a background task on the taskbar button: `None` clears it,
/// `Some(0.0)` shows a task that has not reported progress yet.
pub fn progress(fraction: Option<f32>) {
    imp::progress(fraction);
}

/// Flashes the taskbar button until the window is brought forward, unless it already is.
pub fn flash() {
    imp::flash();
}

/// Tells a new copy of Dubline that the one before it is still closing.
const RESTARTED: &str = "--restarted";

/// Starts Dubline again, for this copy to close right after.
pub fn restart() {
    // The running program of a test is the test runner.
    if cfg!(test) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg(RESTARTED).spawn();
    }
}

/// Lets the copy that started this one with [`restart`] close first: while it runs, it
/// would answer for this one, which would then just exit.
pub fn finish_restart(args: &[std::ffi::OsString]) {
    if args.iter().any(|arg| arg == RESTARTED) {
        wait_while(crate::desktop::running, std::time::Duration::from_secs(20));
    }
}

/// Waits until `running` is over, at most for `limit`.
fn wait_while(running: impl Fn() -> bool, limit: std::time::Duration) {
    let started = std::time::Instant::now();
    while running() && started.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Opens a folder in Windows Explorer.
pub fn open_folder(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(path).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_restarted_copy_waits_for_the_last_one_to_close() {
        let asked = std::cell::Cell::new(0);
        wait_while(
            || {
                asked.set(asked.get() + 1);
                asked.get() < 4
            },
            Duration::from_secs(60),
        );
        assert_eq!(asked.get(), 4);
        // One that never closes does not hold it forever.
        let started = Instant::now();
        wait_while(|| true, Duration::from_millis(150));
        assert!(started.elapsed() >= Duration::from_millis(150));
        // The argument is no project to open.
        assert_eq!(crate::desktop::project_from_args([RESTARTED.into()], &std::env::temp_dir()), None);
    }
}
