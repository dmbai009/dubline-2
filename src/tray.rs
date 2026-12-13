//! The Dubline icon in the Windows notification area: it brings the hidden window back,
//! carries a small menu and shows the notifications.
//!
//! Notifications are the icon's own balloons (`NIF_INFO`). Windows 10 and 11 show them as
//! regular toasts and report a click on them to the icon, and, unlike WinRT toasts, they
//! need no registered AppUserModelID or Start menu shortcut, so a portable copy shows them
//! the same as an installed one.
//!
//! The icon lives on a thread of its own with a hidden window that receives its messages;
//! the studio talks to it through [`Port`], which tests replace with [`Recorder`].

/// One entry of the icon's menu: a separator when `label` is empty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuEntry {
    /// What a click reports in [`TrayEvent::Menu`]; 0 for entries that do nothing.
    pub id: u32,
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    /// Drawn in bold: what a click on the icon does too.
    pub default: bool,
    /// Entries of a submenu.
    pub children: Vec<MenuEntry>,
}

impl MenuEntry {
    pub fn item(id: u32, label: impl Into<String>) -> Self {
        Self { id, label: label.into(), enabled: true, ..Self::default() }
    }

    pub fn separator() -> Self {
        Self::default()
    }
}

/// What the icon shows: its tooltip, whether something waits for the person, and its menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub tooltip: String,
    pub attention: bool,
    pub menu: Vec<MenuEntry>,
}

/// A notification shown next to the icon.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub title: String,
    pub body: String,
    pub sound: bool,
}

/// What the person did with the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// A click on the icon (or Enter on it from the keyboard).
    Activate,
    /// A click on the notification shown last.
    NoteClicked,
    /// A menu entry was chosen.
    Menu(u32),
}

/// The studio's side of the icon.
pub trait Port {
    /// Shows the icon in `state`, adding it when it is not there yet.
    fn show(&mut self, state: &State);
    /// Shows `note` next to the icon.
    fn notify(&mut self, note: &Note);
    /// What happened since the last call.
    fn events(&mut self) -> Vec<TrayEvent>;
}

/// A [`Port`] that only records: for tests, and where there is no notification area.
#[derive(Clone, Default)]
pub struct Recorder {
    pub log: std::sync::Arc<std::sync::Mutex<Log>>,
}

#[derive(Default)]
pub struct Log {
    pub state: Option<State>,
    pub notes: Vec<Note>,
    /// Events [`Port::events`] hands out next.
    pub pending: Vec<TrayEvent>,
}

impl Port for Recorder {
    fn show(&mut self, state: &State) {
        self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).state = Some(state.clone());
    }

    fn notify(&mut self, note: &Note) {
        self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).notes.push(note.clone());
    }

    fn events(&mut self) -> Vec<TrayEvent> {
        std::mem::take(&mut self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pending)
    }
}

/// Copies `text` into a fixed, NUL-terminated UTF-16 field, cut with an ellipsis when long.
pub fn wide_field<const N: usize>(text: &str) -> [u16; N] {
    let mut field = [0u16; N];
    let units: Vec<u16> = text.encode_utf16().collect();
    let room = N - 1;
    let cut = if units.len() > room {
        // Leave space for the ellipsis and never split a surrogate pair.
        let mut end = room - 1;
        if (0xDC00..0xE000).contains(&units[end]) {
            end -= 1;
        }
        field[..end].copy_from_slice(&units[..end]);
        field[end] = 0x2026;
        end + 1
    } else {
        field[..units.len()].copy_from_slice(&units);
        units.len()
    };
    field[cut] = 0;
    field
}

/// The application icon at `size` pixels, as straight RGBA, with an amber dot in the
/// corner when something waits for the person.
pub fn icon_pixels(size: usize, badge: bool) -> Vec<u8> {
    let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")) else {
        return vec![0; size * size * 4];
    };
    let (width, height) = (icon.width as usize, icon.height as usize);
    let mut pixels = vec![0u8; size * size * 4];
    // Area average of the source pixels each target pixel covers, in premultiplied form.
    for y in 0..size {
        let (top, bottom) = (y * height / size, ((y + 1) * height / size).max(y * height / size + 1));
        for x in 0..size {
            let (left, right) = (x * width / size, ((x + 1) * width / size).max(x * width / size + 1));
            let mut sum = [0u64; 4];
            for sy in top..bottom.min(height) {
                for sx in left..right.min(width) {
                    let at = (sy * width + sx) * 4;
                    let alpha = u64::from(icon.rgba[at + 3]);
                    for channel in 0..3 {
                        sum[channel] += u64::from(icon.rgba[at + channel]) * alpha;
                    }
                    sum[3] += alpha;
                }
            }
            let count = ((bottom.min(height) - top) * (right.min(width) - left)).max(1) as u64;
            let at = (y * size + x) * 4;
            if sum[3] > 0 {
                for channel in 0..3 {
                    pixels[at + channel] = (sum[channel] / sum[3]).min(255) as u8;
                }
            }
            pixels[at + 3] = (sum[3] / count).min(255) as u8;
        }
    }
    if badge {
        let radius = size as f32 * 0.25;
        let center = size as f32 - radius - 0.5;
        for y in 0..size {
            for x in 0..size {
                let distance = ((x as f32 - center).powi(2) + (y as f32 - center).powi(2)).sqrt();
                let at = (y * size + x) * 4;
                // A dark ring keeps the dot visible on light and dark taskbars.
                let color: Option<[u8; 3]> = if distance <= radius - 1.0 {
                    Some([245, 158, 11])
                } else if distance <= radius + 0.5 {
                    Some([24, 24, 27])
                } else {
                    None
                };
                if let Some(color) = color {
                    pixels[at..at + 3].copy_from_slice(&color);
                    pixels[at + 3] = 255;
                }
            }
        }
    }
    pixels
}

#[cfg(windows)]
pub use imp::Tray;

#[cfg(windows)]
mod imp {
    use super::{MenuEntry, Note, Port, State, TrayEvent, icon_pixels, wide_field};
    use crossbeam_channel::{Receiver, Sender, unbounded};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_LARGE_ICON, NIIF_NOSOUND, NIIF_RESPECT_QUIET_TIME,
        NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NIN_SELECT,
        NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CREATESTRUCTW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON,
        HMENU, MF_CHECKED, MF_DEFAULT, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage,
        RegisterClassExW, RegisterWindowMessageW, SM_CXICON, SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
        WM_DESTROY, WM_NCCREATE, WM_NULL, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };
    use windows::core::{PCWSTR, w};

    /// Commands waiting for the icon's thread.
    const COMMANDS: u32 = WM_APP + 1;
    /// The icon's own callback message.
    const CALLBACK: u32 = WM_APP + 2;
    /// `NIN_KEYSELECT`: the icon chosen with the keyboard.
    const KEY_SELECT: u32 = NIN_SELECT | 1;
    const ICON_ID: u32 = 1;

    enum Command {
        Show(State),
        Notify(Note),
    }

    struct Shared {
        commands: Mutex<Vec<Command>>,
        events: Sender<TrayEvent>,
        wake: Box<dyn Fn() + Send + Sync>,
    }

    /// What the window procedure keeps, owned by the icon's thread.
    struct Window {
        shared: Arc<Shared>,
        state: State,
        added: bool,
        /// `TaskbarCreated`: Explorer restarted and the icon must be added again.
        taskbar_created: u32,
        small: HICON,
        small_badge: HICON,
        large: HICON,
    }

    /// The running icon. Dropping it removes the icon and ends its thread.
    pub struct Tray {
        hwnd: isize,
        shared: Arc<Shared>,
        events: Receiver<TrayEvent>,
        done: Receiver<()>,
    }

    impl Tray {
        /// Starts the icon's thread. `wake` runs after every event, so that the studio
        /// handles it even while its window is hidden.
        pub fn start(wake: impl Fn() + Send + Sync + 'static) -> anyhow::Result<Self> {
            let (events_tx, events) = unbounded();
            let shared = Arc::new(Shared { commands: Mutex::new(Vec::new()), events: events_tx, wake: Box::new(wake) });
            let (ready_tx, ready) = crossbeam_channel::bounded::<Result<isize, String>>(1);
            let (done_tx, done) = crossbeam_channel::bounded(1);
            let thread_shared = shared.clone();
            std::thread::Builder::new().name("dubline-tray".into()).spawn(move || {
                run(thread_shared, &ready_tx);
                let _ = done_tx.send(());
            })?;
            let hwnd = ready
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| anyhow::anyhow!("The notification area did not answer"))?
                .map_err(|error| anyhow::anyhow!(error))?;
            Ok(Self { hwnd, shared, events, done })
        }

        fn send(&self, command: Command) {
            self.shared.commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(command);
            let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), COMMANDS, WPARAM(0), LPARAM(0)) };
        }
    }

    impl Port for Tray {
        fn show(&mut self, state: &State) {
            self.send(Command::Show(state.clone()));
        }

        fn notify(&mut self, note: &Note) {
            self.send(Command::Notify(note.clone()));
        }

        fn events(&mut self) -> Vec<TrayEvent> {
            self.events.try_iter().collect()
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            let _ = unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            // The icon must be gone before the process ends, or it lingers until hovered.
            let _ = self.done.recv_timeout(Duration::from_secs(2));
        }
    }

    fn run(shared: Arc<Shared>, ready: &Sender<Result<isize, String>>) {
        unsafe {
            let instance = match GetModuleHandleW(None) {
                Ok(module) => module.into(),
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: w!("Dubline2.NotificationArea"),
                ..Default::default()
            };
            // A second icon in the same process finds the class registered already.
            RegisterClassExW(&class);
            let small = GetSystemMetrics(SM_CXSMICON).clamp(16, 64) as usize;
            let large = GetSystemMetrics(SM_CXICON).clamp(32, 128) as usize;
            let window = Box::new(Window {
                shared: shared.clone(),
                state: State::default(),
                added: false,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                small: make_icon(small, false),
                small_badge: make_icon(small, true),
                large: make_icon(large, false),
            });
            let pointer = Box::into_raw(window);
            // A hidden top-level window rather than a message-only one: only top-level windows
            // hear `TaskbarCreated`.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
                w!("Dubline2.NotificationArea"),
                w!("Dubline 2"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                Some(pointer as *const _),
            );
            let hwnd = match hwnd {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    drop(Box::from_raw(pointer));
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            let _ = ready.send(Ok(hwnd.0 as isize));
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    unsafe fn window<'a>(hwnd: HWND) -> Option<&'a mut Window> {
        let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Window;
        unsafe { pointer.as_mut() }
    }

    unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            if message == WM_NCCREATE {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                return DefWindowProcW(hwnd, message, wparam, lparam);
            }
            let Some(state) = window(hwnd) else {
                return DefWindowProcW(hwnd, message, wparam, lparam);
            };
            match message {
                COMMANDS => {
                    let commands = std::mem::take(&mut *state.shared.commands.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                    for command in commands {
                        match command {
                            Command::Show(next) => {
                                state.state = next;
                                apply(hwnd, state);
                            }
                            Command::Notify(note) => notify(hwnd, state, &note),
                        }
                    }
                    LRESULT(0)
                }
                CALLBACK => {
                    let event = (lparam.0 as u32) & 0xFFFF;
                    let reported = match event {
                        NIN_SELECT | KEY_SELECT => Some(TrayEvent::Activate),
                        NIN_BALLOONUSERCLICK => Some(TrayEvent::NoteClicked),
                        WM_CONTEXTMENU => menu(hwnd, state).map(TrayEvent::Menu),
                        _ => None,
                    };
                    if let Some(reported) = reported {
                        let _ = state.shared.events.send(reported);
                        (state.shared.wake)();
                    }
                    LRESULT(0)
                }
                WM_DESTROY => {
                    if state.added {
                        let data = base(hwnd);
                        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                    }
                    let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Window;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let owned = Box::from_raw(pointer);
                    for icon in [owned.small, owned.small_badge, owned.large] {
                        if !icon.is_invalid() {
                            let _ = DestroyIcon(icon);
                        }
                    }
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                _ if message == state.taskbar_created && message != 0 => {
                    state.added = false;
                    apply(hwnd, state);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, message, wparam, lparam),
            }
        }
    }

    fn base(hwnd: HWND) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: ICON_ID,
            ..Default::default()
        }
    }

    /// Adds the icon, or brings it up to date.
    fn apply(hwnd: HWND, state: &mut Window) {
        let mut data = base(hwnd);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK;
        data.hIcon = if state.state.attention { state.small_badge } else { state.small };
        data.szTip = wide_field(&state.state.tooltip);
        unsafe {
            if state.added {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
            } else if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                state.added = true;
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
            }
        }
    }

    fn notify(hwnd: HWND, state: &mut Window, note: &Note) {
        if !state.added {
            apply(hwnd, state);
        }
        let mut data = base(hwnd);
        data.uFlags = NIF_INFO;
        data.szInfoTitle = wide_field(&note.title);
        // An empty text would remove the balloon instead of showing it.
        data.szInfo = wide_field(if note.body.trim().is_empty() { " " } else { &note.body });
        data.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
        if !note.sound {
            data.dwInfoFlags |= NIIF_NOSOUND;
        }
        data.hBalloonIcon = state.large;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// Shows the menu at the pointer and returns the chosen entry.
    fn menu(hwnd: HWND, state: &Window) -> Option<u32> {
        unsafe {
            let root = build(&state.state.menu)?;
            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            // Without this the menu stays open after a click elsewhere.
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(root, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, None, hwnd, None);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(root);
            let chosen = chosen.0 as u32;
            (chosen != 0).then_some(chosen)
        }
    }

    unsafe fn build(entries: &[MenuEntry]) -> Option<HMENU> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for entry in entries {
                if entry.label.is_empty() {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    continue;
                }
                let label: Vec<u16> = entry.label.replace('&', "&&").encode_utf16().chain(Some(0)).collect();
                let mut flags = MF_STRING;
                if !entry.enabled {
                    flags |= MF_GRAYED;
                }
                if entry.checked {
                    flags |= MF_CHECKED;
                }
                if entry.default {
                    flags |= MF_DEFAULT;
                }
                if entry.children.is_empty() {
                    let _ = AppendMenuW(menu, flags, entry.id as usize, PCWSTR(label.as_ptr()));
                } else if let Some(sub) = build(&entry.children) {
                    // The submenu belongs to its parent and goes with it.
                    let _ = AppendMenuW(menu, flags | MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr()));
                }
            }
            Some(menu)
        }
    }

    /// An icon from straight RGBA pixels with alpha.
    fn make_icon(size: usize, badge: bool) -> HICON {
        let rgba = icon_pixels(size, badge);
        let mut bgra = rgba.clone();
        for pixel in bgra.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        // The 1-bit mask, rows padded to 16 bits: set where the icon is transparent.
        let stride = size.div_ceil(16) * 2;
        let mut mask = vec![0u8; stride * size];
        for y in 0..size {
            for x in 0..size {
                if rgba[(y * size + x) * 4 + 3] == 0 {
                    mask[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        unsafe { CreateIcon(None, size as i32, size as i32, 1, 32, mask.as_ptr(), bgra.as_ptr()) }.unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_texts_are_cut_with_an_ellipsis_and_stay_terminated() {
        let field: [u16; 8] = wide_field("Dubline");
        assert_eq!(String::from_utf16_lossy(&field[..7]), "Dubline");
        assert_eq!(field[7], 0);
        let field: [u16; 8] = wide_field("Dubline studio");
        let end = field.iter().position(|unit| *unit == 0).unwrap();
        assert_eq!(String::from_utf16_lossy(&field[..end]), "Dublin…");
        // A character outside the BMP is never split in half.
        let field: [u16; 4] = wide_field("ab😀c");
        let end = field.iter().position(|unit| *unit == 0).unwrap();
        assert_eq!(String::from_utf16_lossy(&field[..end]), "ab…");
    }

    #[test]
    fn the_icon_scales_down_and_the_badge_marks_its_corner() {
        let plain = icon_pixels(16, false);
        let badged = icon_pixels(16, true);
        assert_eq!(plain.len(), 16 * 16 * 4);
        assert!(plain.chunks_exact(4).any(|pixel| pixel[3] > 200), "The icon is visible");
        let corner = (13 * 16 + 13) * 4;
        assert_eq!(&badged[corner..corner + 4], &[245, 158, 11, 255]);
        let top = 7 * 16 * 4;
        assert_eq!(plain[..top], badged[..top], "Only the corner changes");
    }

    #[test]
    fn the_recorder_hands_out_events_once() {
        let mut recorder = Recorder::default();
        recorder.log.lock().unwrap().pending.push(TrayEvent::Activate);
        assert_eq!(recorder.events(), vec![TrayEvent::Activate]);
        assert!(recorder.events().is_empty());
        recorder.notify(&Note { title: "t".into(), body: "b".into(), sound: false });
        assert_eq!(recorder.log.lock().unwrap().notes.len(), 1);
    }
}
