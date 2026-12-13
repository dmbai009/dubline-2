//! The window of Dubline 2 Setup: license, options, progress and removal.
use crate::install::{self, Options};
use eframe::egui::{self, Color32, RichText, Vec2};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq)]
pub enum Lang {
    En,
    Ru,
    Uk,
}

impl Lang {
    pub fn detect() -> Self {
        #[cfg(windows)]
        {
            let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3ff;
            match id {
                0x19 => Self::Ru,
                0x22 => Self::Uk,
                _ => Self::En,
            }
        }
        #[cfg(not(windows))]
        Self::En
    }
    pub fn t(self, text: (&'static str, &'static str, &'static str)) -> &'static str {
        match self {
            Self::En => text.0,
            Self::Ru => text.1,
            Self::Uk => text.2,
        }
    }
}

pub const TITLE: (&str, &str, &str) = ("Dubline 2 Setup", "Установка Dubline 2", "Встановлення Dubline 2");
pub const REMOVE_TITLE: (&str, &str, &str) = ("Remove Dubline 2", "Удаление Dubline 2", "Видалення Dubline 2");
const WELCOME: (&str, &str, &str) = (
    "Dubline 2 is a collaborative dubbing studio. Read the license before installing.",
    "Dubline 2 — студия совместного дубляжа. Прочитайте лицензию перед установкой.",
    "Dubline 2 — студія спільного дубляжу. Прочитайте ліцензію перед встановленням.",
);
const ACCEPT: (&str, &str, &str) = ("I accept the license", "Я принимаю лицензию", "Я приймаю ліцензію");
const NEXT: (&str, &str, &str) = ("Next", "Далее", "Далі");
const BACK: (&str, &str, &str) = ("Back", "Назад", "Назад");
const CANCEL: (&str, &str, &str) = ("Cancel", "Отмена", "Скасувати");
const FOLDER: (&str, &str, &str) = ("Install folder", "Папка установки", "Тека встановлення");
const BROWSE: (&str, &str, &str) = ("Browse…", "Обзор…", "Огляд…");
const DESKTOP: (&str, &str, &str) = ("Desktop shortcut", "Ярлык на рабочем столе", "Ярлик на робочому столі");
const START_MENU: (&str, &str, &str) = ("Start menu shortcut", "Ярлык в меню «Пуск»", "Ярлик у меню «Пуск»");
const ASSOCIATE: (&str, &str, &str) = ("Open .dubline projects with Dubline 2", "Открывать проекты .dubline в Dubline 2", "Відкривати проєкти .dubline у Dubline 2");
const PER_USER: (&str, &str, &str) = (
    "Dubline 2 is installed for you only and does not need administrator rights. Settings stay in %LOCALAPPDATA%\\Dubline 2.",
    "Dubline 2 устанавливается только для вас и не требует прав администратора. Настройки хранятся в %LOCALAPPDATA%\\Dubline 2.",
    "Dubline 2 встановлюється лише для вас і не потребує прав адміністратора. Налаштування зберігаються в %LOCALAPPDATA%\\Dubline 2.",
);
const PROJECTS: (&str, &str, &str) = ("Project storage folder", "Папка хранения проектов", "Тека зберігання проєктів");
const PROJECTS_HELP: (&str, &str, &str) = (
    "Sources, working videos, recordings and the scene library. A Dubline folder is created inside the folder you choose; you can change it later in Settings.",
    "Исходники, рабочие видео, записи и библиотека сцен. В выбранной папке создаётся подпапка Dubline; позже её можно сменить в настройках.",
    "Вихідні файли, робочі відео, записи й бібліотека сцен. У вибраній теці створюється підтека Dubline; згодом її можна змінити в налаштуваннях.",
);
const PROJECTS_MOVE: (&str, &str, &str) = (
    "Your existing projects move there the next time Dubline 2 starts.",
    "Существующие проекты переедут туда при следующем запуске Dubline 2.",
    "Наявні проєкти переїдуть туди під час наступного запуску Dubline 2.",
);
const PROJECTS_UNUSABLE: (&str, &str, &str) = ("This folder cannot be used:", "Эту папку нельзя использовать:", "Цю теку не можна використати:");
const INSTALL: (&str, &str, &str) = ("Install", "Установить", "Встановити");
const INSTALLING: (&str, &str, &str) = ("Installing…", "Установка…", "Встановлення…");
const RUNNING: (&str, &str, &str) = (
    "Dubline 2 is running. Close it to continue.",
    "Dubline 2 запущен. Закройте его, чтобы продолжить.",
    "Dubline 2 запущено. Закрийте його, щоб продовжити.",
);
const RETRY: (&str, &str, &str) = ("Retry", "Повторить", "Повторити");
const DONE: (&str, &str, &str) = ("Dubline 2 is installed.", "Dubline 2 установлен.", "Dubline 2 встановлено.");
const RUN: (&str, &str, &str) = ("Run Dubline 2", "Запустить Dubline 2", "Запустити Dubline 2");
const FINISH: (&str, &str, &str) = ("Finish", "Готово", "Готово");
const FAILED: (&str, &str, &str) = ("Setup failed:", "Не удалось установить:", "Не вдалося встановити:");
const REMOVE_ASK: (&str, &str, &str) = (
    "Remove Dubline 2 from this computer? Your projects, recordings and settings are kept.",
    "Удалить Dubline 2 с этого компьютера? Проекты, записи и настройки сохранятся.",
    "Видалити Dubline 2 з цього комп’ютера? Проєкти, записи й налаштування збережуться.",
);
const REMOVE: (&str, &str, &str) = ("Remove", "Удалить", "Видалити");
const REMOVED: (&str, &str, &str) = ("Dubline 2 has been removed.", "Dubline 2 удалён.", "Dubline 2 видалено.");
const CLOSE: (&str, &str, &str) = ("Close", "Закрыть", "Закрити");
const OCCUPIED: (&str, &str, &str) = (
    "This folder already holds other files. Removing Dubline 2 later takes only its own files, but a folder of its own is tidier.",
    "В этой папке уже есть другие файлы. Удаление Dubline 2 позже затронет только его собственные файлы, но лучше выбрать отдельную папку.",
    "У цій теці вже є інші файли. Видалення Dubline 2 згодом торкнеться лише його власних файлів, але краще вибрати окрему теку.",
);
const OCCUPIED_CONFIRM: (&str, &str, &str) = ("Install into this folder anyway", "Всё равно установить в эту папку", "Усе одно встановити в цю теку");
const KEPT: (&str, &str, &str) = (
    "These items in the folder were not installed by Dubline 2 and were kept:",
    "Эти объекты в папке установил не Dubline 2, они сохранены:",
    "Ці об’єкти в теці встановив не Dubline 2, їх збережено:",
);
const IN_USE: (&str, &str, &str) = (
    "These files are in use and could not be removed:",
    "Эти файлы заняты и не были удалены:",
    "Ці файли зайняті й не були видалені:",
);

#[derive(Clone, PartialEq)]
enum Page {
    License,
    Options,
    Working,
    Done,
    Failed(String),
    ConfirmRemove,
    Removed,
}

pub struct Setup {
    lang: Lang,
    uninstall: bool,
    page: Page,
    accepted: bool,
    dir: String,
    desktop: bool,
    start_menu: bool,
    associate: bool,
    /// The project folder Dubline 2 uses now, and the parent folder chosen here, if any.
    projects_current: PathBuf,
    projects: Option<PathBuf>,
    projects_error: Option<String>,
    run: bool,
    /// The person confirmed installing into a folder with other files.
    occupied_confirmed: bool,
    /// What the removal left: files in use and items that were never Dubline 2's.
    left: install::Removal,
    progress: Arc<Mutex<(f32, Option<Result<install::Removal, String>>)>>,
    running: bool,
    logo: Option<Option<egui::TextureHandle>>,
}

impl Setup {
    pub fn new(lang: Lang, uninstall: bool, dir: &Path) -> Self {
        Self {
            lang,
            uninstall,
            page: if uninstall { Page::ConfirmRemove } else { Page::License },
            accepted: false,
            dir: dir.display().to_string(),
            desktop: true,
            start_menu: true,
            associate: true,
            projects_current: crate::studio::data_dir().map(|data| crate::install::projects_dir(&data)).unwrap_or_default(),
            projects: None,
            projects_error: None,
            run: true,
            occupied_confirmed: false,
            left: install::Removal::default(),
            progress: Arc::new(Mutex::new((0.0, None))),
            running: false,
            logo: None,
        }
    }
}

/// Starts the installed Dubline 2.
pub fn launch(dir: &Path) {
    let _ = std::process::Command::new(dir.join(install::APP_EXE)).current_dir(dir).spawn();
}

const ACCENT: Color32 = Color32::from_rgb(139, 92, 246);
const BACKGROUND: Color32 = Color32::from_rgb(19, 18, 26);

fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(Color32::WHITE)).fill(ACCENT).min_size(Vec2::new(110.0, 32.0))
}

fn secondary(text: &str) -> egui::Button<'_> {
    egui::Button::new(text).min_size(Vec2::new(90.0, 32.0))
}

impl Setup {
    /// Whether the chosen folder holds files that are not a Dubline 2 installation.
    fn occupied(&self) -> bool {
        let dir = self.dir.trim();
        !dir.is_empty() && install::target(Path::new(dir)) == install::Target::Occupied
    }

    fn start(&mut self, ctx: &egui::Context) {
        // Say at once when the chosen project folder cannot hold projects.
        if !self.uninstall
            && let Some(parent) = &self.projects
        {
            self.projects_error = crate::workspace::check_writable(&crate::workspace::destination_for(parent))
                .err()
                .map(|error| format!("{error:#}"));
            if self.projects_error.is_some() {
                return;
            }
        }
        if crate::desktop::running() {
            self.running = true;
            return;
        }
        self.running = false;
        self.page = Page::Working;
        let progress = self.progress.clone();
        let ctx = ctx.clone();
        let uninstall = self.uninstall;
        let options = Options {
            dir: PathBuf::from(self.dir.trim()),
            desktop: self.desktop,
            start_menu: self.start_menu,
            associate: self.associate,
            allow_occupied: self.occupied_confirmed,
            projects: self.projects.clone(),
        };
        std::thread::spawn(move || {
            let report = |value: f32| {
                progress.lock().unwrap().0 = value;
                ctx.request_repaint();
            };
            let result = if uninstall {
                install::uninstall(&options.dir)
            } else {
                std::env::current_exe()
                    .map_err(Into::into)
                    .and_then(|exe| install::install(&exe, &options, &report))
                    .map(|()| install::Removal::default())
            };
            progress.lock().unwrap().1 = Some(result.map_err(|error| format!("{error:#}")));
            ctx.request_repaint();
        });
    }
}

impl eframe::App for Setup {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let lang = self.lang;
        if self.page == Page::Working
            && let Some(result) = self.progress.lock().unwrap().1.take()
        {
            self.page = match (result, self.uninstall) {
                (Ok(_), false) => Page::Done,
                (Ok(left), true) => {
                    self.left = left;
                    Page::Removed
                }
                (Err(error), _) => Page::Failed(error),
            };
        }
        let logo = self.logo.get_or_insert_with(|| {
            eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon-256.png")).ok().map(|icon| {
                ctx.load_texture(
                    "setup-logo",
                    egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba),
                    egui::TextureOptions::LINEAR,
                )
            })
        });
        let logo = logo.clone();
        let panel = |margin: i8| egui::Frame::new().fill(BACKGROUND).inner_margin(egui::Margin::symmetric(24, margin));
        let footer_ui = |ui: &mut egui::Ui, this: &mut Self| this.buttons(ui, &ctx);
        egui::Panel::bottom("setup-buttons").frame(panel(16)).show_separator_line(false).show(ui, |ui| footer_ui(ui, self));
        egui::CentralPanel::default().frame(panel(20)).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(logo) = &logo {
                    ui.add(egui::Image::new(logo).fit_to_exact_size(Vec2::splat(44.0)));
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("Dubline 2").size(22.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new(env!("CARGO_PKG_VERSION")).color(Color32::GRAY));
                });
            });
            ui.add_space(14.0);
            let body = ui.available_height();
            match &self.page {
                Page::License => {
                    ui.label(lang.t(WELCOME));
                    ui.add_space(6.0);
                    let frame = egui::Frame::new().fill(Color32::from_gray(24)).corner_radius(6).inner_margin(10).show(ui, |ui| {
                        // A solid, always visible scroll bar shows that the license goes on.
                        ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                        egui::ScrollArea::vertical()
                            .max_height(body - 90.0)
                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(include_str!("../LICENSE")).size(11.0).monospace());
                            })
                    });
                    let scroll = frame.inner;
                    if scroll.state.clamped_offset().y + scroll.inner_rect.height() < scroll.content_size.y - 1.0 {
                        // Fade the last visible lines so a cut line reads as "more below".
                        let rect = scroll.inner_rect;
                        let fade = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - 28.0), egui::pos2(rect.right() - 12.0, rect.bottom()));
                        let mut mesh = egui::Mesh::default();
                        let clear = Color32::from_gray(24).gamma_multiply(0.0);
                        mesh.colored_vertex(fade.left_top(), clear);
                        mesh.colored_vertex(fade.right_top(), clear);
                        mesh.colored_vertex(fade.left_bottom(), Color32::from_gray(24));
                        mesh.colored_vertex(fade.right_bottom(), Color32::from_gray(24));
                        mesh.add_triangle(0, 1, 2);
                        mesh.add_triangle(1, 3, 2);
                        ui.painter().add(egui::Shape::mesh(mesh));
                    }
                    ui.checkbox(&mut self.accepted, lang.t(ACCEPT));
                }
                Page::Options => {
                    ui.label(RichText::new(lang.t(FOLDER)).strong());
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.dir).desired_width(ui.available_width() - 100.0));
                        if ui.add(secondary(lang.t(BROWSE))).clicked()
                            && let Some(folder) = rfd::FileDialog::new().pick_folder()
                        {
                            self.dir = folder.join("Dubline 2").display().to_string();
                        }
                    });
                    ui.add_space(10.0);
                    ui.label(RichText::new(lang.t(PROJECTS)).strong());
                    ui.label(RichText::new(lang.t(PROJECTS_HELP)).size(12.0).color(Color32::GRAY));
                    ui.horizontal(|ui| {
                        let shown = match &self.projects {
                            Some(parent) => crate::workspace::destination_for(parent),
                            None => self.projects_current.clone(),
                        };
                        let mut text = shown.display().to_string();
                        ui.add_enabled(false, egui::TextEdit::singleline(&mut text).desired_width(ui.available_width() - 100.0));
                        if ui.add(secondary(lang.t(BROWSE))).clicked()
                            && let Some(folder) = rfd::FileDialog::new().pick_folder()
                        {
                            let changed = crate::workspace::destination_for(&folder) != self.projects_current;
                            self.projects = changed.then_some(folder);
                            self.projects_error = None;
                        }
                    });
                    if let Some(parent) = &self.projects
                        && crate::workspace::is_workspace(&self.projects_current)
                        && !crate::workspace::is_workspace(&crate::workspace::destination_for(parent))
                    {
                        ui.label(RichText::new(lang.t(PROJECTS_MOVE)).size(12.0).color(Color32::GRAY));
                    }
                    if let Some(error) = &self.projects_error {
                        ui.colored_label(Color32::from_rgb(251, 113, 133), format!("{} {error}", lang.t(PROJECTS_UNUSABLE)));
                    }
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.desktop, lang.t(DESKTOP));
                    ui.checkbox(&mut self.start_menu, lang.t(START_MENU));
                    ui.checkbox(&mut self.associate, lang.t(ASSOCIATE));
                    ui.add_space(10.0);
                    ui.label(RichText::new(lang.t(PER_USER)).color(Color32::GRAY));
                    if self.occupied() {
                        ui.add_space(8.0);
                        ui.colored_label(Color32::from_rgb(251, 191, 36), lang.t(OCCUPIED));
                        ui.checkbox(&mut self.occupied_confirmed, lang.t(OCCUPIED_CONFIRM));
                    }
                    if self.running {
                        ui.add_space(8.0);
                        ui.colored_label(Color32::from_rgb(251, 191, 36), lang.t(RUNNING));
                    }
                }
                Page::Working => {
                    ui.add_space(30.0);
                    ui.label(lang.t(if self.uninstall { REMOVE } else { INSTALLING }));
                    let value = self.progress.lock().unwrap().0;
                    ui.add(egui::ProgressBar::new(value).show_percentage());
                }
                Page::Done => {
                    ui.add_space(30.0);
                    ui.label(RichText::new(lang.t(DONE)).size(16.0));
                    ui.add_space(8.0);
                    ui.checkbox(&mut self.run, lang.t(RUN));
                }
                Page::Failed(error) => {
                    ui.add_space(20.0);
                    ui.colored_label(Color32::from_rgb(251, 113, 133), lang.t(FAILED));
                    ui.label(error);
                }
                Page::ConfirmRemove => {
                    ui.add_space(20.0);
                    ui.label(lang.t(REMOVE_ASK));
                    ui.label(RichText::new(&self.dir).color(Color32::GRAY));
                    if self.running {
                        ui.add_space(8.0);
                        ui.colored_label(Color32::from_rgb(251, 191, 36), lang.t(RUNNING));
                    }
                }
                Page::Removed => {
                    ui.add_space(30.0);
                    ui.label(RichText::new(lang.t(REMOVED)).size(16.0));
                    for (title, paths) in [(IN_USE, &self.left.in_use), (KEPT, &self.left.kept)] {
                        if paths.is_empty() {
                            continue;
                        }
                        ui.add_space(10.0);
                        ui.label(lang.t(title));
                        for path in paths.iter().take(6) {
                            ui.label(RichText::new(path.display().to_string()).color(Color32::GRAY));
                        }
                        if paths.len() > 6 {
                            ui.label(RichText::new(format!("+{}", paths.len() - 6)).color(Color32::GRAY));
                        }
                    }
                }
            }
        });
    }
}

impl Setup {
    fn buttons(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        let ctx = ctx.clone();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match &self.page.clone() {
                Page::License => {
                    if ui.add_enabled(self.accepted, primary(lang.t(NEXT))).clicked() {
                        self.page = Page::Options;
                    }
                    if ui.add(secondary(lang.t(CANCEL))).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Page::Options => {
                    let label = if self.running { RETRY } else { INSTALL };
                    let ready = !self.dir.trim().is_empty() && (self.occupied_confirmed || !self.occupied());
                    if ui.add_enabled(ready, primary(lang.t(label))).clicked() {
                        self.start(&ctx);
                    }
                    if ui.add(secondary(lang.t(BACK))).clicked() {
                        self.page = Page::License;
                    }
                }
                Page::Working => {}
                Page::Done => {
                    if ui.add(primary(lang.t(FINISH))).clicked() {
                        if self.run {
                            launch(Path::new(self.dir.trim()));
                        }
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Page::Failed(_) | Page::Removed => {
                    if ui.add(primary(lang.t(CLOSE))).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                Page::ConfirmRemove => {
                    let label = if self.running { RETRY } else { REMOVE };
                    if ui.add(primary(lang.t(label))).clicked() {
                        self.start(&ctx);
                    }
                    if ui.add(secondary(lang.t(CANCEL))).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
    }
}