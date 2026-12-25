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

    /// The window that only says why an installation without one failed.
    pub fn failed(lang: Lang, dir: &Path, error: String) -> Self {
        Self { page: Page::Failed(error), ..Self::new(lang, false, dir) }
    }

    /// Remembers the folder chosen for projects, also when it is the one in use: that calls off
    /// a move still waiting from an earlier choice.
    fn choose_projects(&mut self, folder: PathBuf) {
        self.projects = Some(folder);
        self.projects_error = None;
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
                // The window has a fixed size, and the warnings do not fit under all the options.
                Page::Options => {
                    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        if self.running {
                            ui.colored_label(Color32::from_rgb(251, 191, 36), lang.t(RUNNING));
                            ui.add_space(8.0);
                        }
                        ui.label(RichText::new(lang.t(FOLDER)).strong());
                        ui.horizontal(|ui| {
                            if ui.add(egui::TextEdit::singleline(&mut self.dir).desired_width(ui.available_width() - 100.0)).changed() {
                                // The confirmation was for another folder.
                                self.occupied_confirmed = false;
                            }
                            if ui.add(secondary(lang.t(BROWSE))).clicked()
                                && let Some(folder) = rfd::FileDialog::new().pick_folder()
                            {
                                self.dir = folder.join("Dubline 2").display().to_string();
                                self.occupied_confirmed = false;
                            }
                        });
                        if self.occupied() {
                            ui.colored_label(Color32::from_rgb(251, 191, 36), lang.t(OCCUPIED));
                            ui.checkbox(&mut self.occupied_confirmed, lang.t(OCCUPIED_CONFIRM));
                        }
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
                                self.choose_projects(folder);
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
                    });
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

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};
    use eframe::App as _;
    use egui::{Event, Pos2, Rect};
    use std::fs;

    /// A setup window that knows no settings of this computer.
    fn setup(page: Page, dir: &Path, projects_current: &Path) -> Setup {
        Setup {
            lang: Lang::En,
            uninstall: matches!(page, Page::ConfirmRemove),
            page,
            accepted: false,
            dir: dir.display().to_string(),
            desktop: false,
            start_menu: false,
            associate: false,
            projects_current: projects_current.to_path_buf(),
            projects: None,
            projects_error: None,
            run: false,
            occupied_confirmed: false,
            left: install::Removal::default(),
            progress: Arc::new(Mutex::new((0.0, None))),
            running: false,
            logo: None,
        }
    }

    /// The size the setup program opens its window with.
    fn window_size() -> Vec2 {
        let program = include_str!("bin/dubline-setup.rs");
        let sides = program.split_once(".with_inner_size([").and_then(|(_, rest)| rest.split_once("])")).expect("the window size in dubline-setup.rs").0;
        let sides: Vec<f32> = sides.split(',').map(|side| side.trim().parse().expect("a side of the window")).collect();
        Vec2::new(sides[0], sides[1])
    }

    /// Draws one frame and returns its texts with where they are.
    fn frame(app: &mut Setup, ctx: &egui::Context, events: Vec<Event>) -> Vec<(String, Rect)> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, window_size())),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.ui(ui, &mut eframe::Frame::_new_kittest()));
        output.textures_delta.clear();
        let text = |shape: &egui::epaint::ClippedShape| match &shape.shape {
            egui::Shape::Text(text) => Some((text.galley.text().to_owned(), Rect::from_min_size(text.pos, text.galley.size()))),
            _ => None,
        };
        output.shapes.iter().filter_map(text).collect()
    }

    fn shows(app: &mut Setup, ctx: &egui::Context, wanted: &str) -> bool {
        frame(app, ctx, vec![]).iter().any(|(text, _)| text.contains(wanted))
    }

    /// Clicks the control with this label.
    fn click(app: &mut Setup, ctx: &egui::Context, label: &str) -> Result<()> {
        frame(app, ctx, vec![]);
        let at = frame(app, ctx, vec![]).into_iter().find(|(text, _)| text == label).with_context(|| format!("{label} is not shown"))?.1.center();
        let button = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(app, ctx, vec![Event::PointerMoved(at)]);
        frame(app, ctx, vec![button(true)]);
        frame(app, ctx, vec![button(false)]);
        Ok(())
    }

    #[test]
    fn the_options_open_only_after_the_license_is_accepted() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let mut app = setup(Page::License, &dir.path().join("Dubline 2"), dir.path());
        click(&mut app, &ctx, NEXT.0)?;
        assert!(app.page == Page::License);
        click(&mut app, &ctx, ACCEPT.0)?;
        click(&mut app, &ctx, NEXT.0)?;
        assert!(app.page == Page::Options);
        click(&mut app, &ctx, BACK.0)?;
        assert!(app.page == Page::License && app.accepted);
        Ok(())
    }

    #[test]
    fn an_occupied_folder_is_explained_and_blocks_the_installation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        fs::write(dir.path().join("notes.txt"), b"mine")?;
        let mut app = setup(Page::Options, dir.path(), &dir.path().join("Projects"));
        assert!(app.occupied() && shows(&mut app, &ctx, OCCUPIED.0));
        click(&mut app, &ctx, INSTALL.0)?;
        assert!(app.page == Page::Options && !app.running, "The button must stay off");
        // Spaces around a typed path do not hide what it holds; an empty path installs nowhere.
        app.dir = format!("  {}  ", dir.path().display());
        assert!(app.occupied());
        for free in [String::new(), "   ".into(), dir.path().join("Dubline 2").display().to_string()] {
            app.dir = free;
            assert!(!app.occupied() && !shows(&mut app, &ctx, OCCUPIED.0));
        }
        app.dir = "   ".into();
        click(&mut app, &ctx, INSTALL.0)?;
        assert!(app.page == Page::Options);
        Ok(())
    }

    #[test]
    fn an_occupied_folder_can_be_confirmed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("notes.txt"), b"mine")?;
        let mut missing = Vec::new();
        for lang in [Lang::En, Lang::Ru, Lang::Uk] {
            let ctx = egui::Context::default();
            let mut app = setup(Page::Options, dir.path(), &dir.path().join("Projects"));
            app.lang = lang;
            // The window has a fixed size: what does not fit may only be scrolled to.
            frame(&mut app, &ctx, vec![Event::PointerMoved(egui::pos2(310.0, 280.0))]);
            for _ in 0..20 {
                let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -100.0), phase: egui::TouchPhase::Move, modifiers: egui::Modifiers::NONE, source: egui::MouseWheelSource::Unknown };
                frame(&mut app, &ctx, vec![wheel]);
            }
            if let Err(error) = click(&mut app, &ctx, lang.t(OCCUPIED_CONFIRM)) {
                missing.push(error.to_string());
            } else {
                assert!(app.occupied_confirmed);
            }
        }
        assert!(missing.is_empty(), "{missing:?}");
        Ok(())
    }

    #[test]
    fn a_project_folder_that_cannot_hold_files_is_reported_before_anything_starts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let blocker = dir.path().join("file.txt");
        fs::write(&blocker, b"not a folder")?;
        let target = dir.path().join("Dubline 2");
        let mut app = setup(Page::Options, &target, &dir.path().join("Projects"));
        app.projects = Some(blocker.clone());
        click(&mut app, &ctx, INSTALL.0)?;
        assert!(app.page == Page::Options && !target.exists());
        assert!(shows(&mut app, &ctx, PROJECTS_UNUSABLE.0) && shows(&mut app, &ctx, "file.txt"));
        Ok(())
    }

    #[test]
    fn choosing_the_folder_in_use_still_reaches_the_installation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let mut app = setup(Page::Options, &dir.path().join("Dubline 2"), &dir.path().join("Projects").join("Dubline"));
        app.projects_error = Some("gone".into());
        app.choose_projects(dir.path().join("Projects"));
        // `install::set_projects` then calls off a move that waits.
        assert_eq!(app.projects, Some(dir.path().join("Projects")));
        assert!(!shows(&mut app, &ctx, PROJECTS_MOVE.0) && !shows(&mut app, &ctx, PROJECTS_UNUSABLE.0));
        Ok(())
    }

    #[test]
    fn a_failure_without_a_window_is_shown_in_one() {
        let ctx = egui::Context::default();
        let mut app = Setup { page: Page::Failed("dubline.exe is in use".into()), ..setup(Page::Options, Path::new("x"), Path::new("y")) };
        assert!(shows(&mut app, &ctx, FAILED.0) && shows(&mut app, &ctx, "dubline.exe is in use") && shows(&mut app, &ctx, CLOSE.0));
    }

    #[test]
    fn existing_projects_are_said_to_move_only_when_they_will() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let scene = |root: PathBuf| -> Result<PathBuf> {
            fs::create_dir_all(root.join("scenes"))?;
            fs::write(root.join("scenes").join(format!("{}.json", uuid::Uuid::new_v4())), b"{}")?;
            Ok(root)
        };
        let current = scene(dir.path().join("Current").join("Dubline"))?;
        let mut app = setup(Page::Options, &dir.path().join("Dubline 2"), &current);
        assert!(!shows(&mut app, &ctx, PROJECTS_MOVE.0));
        app.projects = Some(dir.path().join("New"));
        assert!(shows(&mut app, &ctx, PROJECTS_MOVE.0));
        // A folder that already holds projects is used as it is.
        scene(dir.path().join("Shared").join("Dubline"))?;
        app.projects = Some(dir.path().join("Shared"));
        assert!(!shows(&mut app, &ctx, PROJECTS_MOVE.0));
        // Nothing to move on a first install.
        app.projects = Some(dir.path().join("New"));
        app.projects_current = dir.path().join("none yet");
        assert!(!shows(&mut app, &ctx, PROJECTS_MOVE.0));
        Ok(())
    }

    #[test]
    fn the_last_page_tells_what_happened() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = egui::Context::default();
        let working = |uninstall: bool, result: Result<install::Removal, String>| {
            let mut app = setup(Page::Working, dir.path(), dir.path());
            app.uninstall = uninstall;
            app.progress.lock().unwrap().1 = Some(result);
            app
        };
        let mut app = working(false, Ok(install::Removal::default()));
        assert!(shows(&mut app, &ctx, DONE.0) && app.page == Page::Done);
        for uninstall in [false, true] {
            let mut app = working(uninstall, Err("dubline.exe is in use".into()));
            assert!(shows(&mut app, &ctx, "dubline.exe is in use") && !shows(&mut app, &ctx, DONE.0) && !shows(&mut app, &ctx, REMOVED.0));
        }
        let mut app = working(true, Ok(install::Removal::default()));
        assert!(shows(&mut app, &ctx, REMOVED.0) && !shows(&mut app, &ctx, IN_USE.0) && !shows(&mut app, &ctx, KEPT.0));
        // What stays is listed, the long tail as a number.
        let left = install::Removal { in_use: vec!["C:/D/cloudflared.exe".into()], kept: (1..=8).map(|n| PathBuf::from(format!("C:/D/own {n}.txt"))).collect() };
        let mut app = working(true, Ok(left));
        for wanted in [IN_USE.0, "cloudflared.exe", KEPT.0, "own 1.txt", "own 6.txt", "+2"] {
            assert!(shows(&mut app, &ctx, wanted), "{wanted}");
        }
        assert!(!shows(&mut app, &ctx, "own 7.txt"));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn installing_waits_for_a_running_dubline_and_reports_a_failure() -> Result<()> {
        use std::os::windows::process::CommandExt;
        const CHILD: &str = "DUBLINE_TEST_SETUP_RUNNING";
        // A process with a data folder of its own, so that the everyday Dubline is never asked.
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let ctx = egui::Context::default();
            let occupied = root.join("Occupied");
            fs::create_dir_all(&occupied)?;
            fs::write(occupied.join("notes.txt"), b"mine")?;
            let mut app = setup(Page::Options, &occupied, &root.join("Projects"));
            // Confirmed, the installation starts; this program carries no payload, so it fails.
            app.occupied_confirmed = true;
            click(&mut app, &ctx, INSTALL.0)?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !shows(&mut app, &ctx, FAILED.0) {
                assert!(std::time::Instant::now() < deadline, "No result");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(shows(&mut app, &ctx, "The setup has no payload"));
            assert_eq!(fs::read_dir(&occupied)?.count(), 1);
            // With Dubline running neither an installation nor a removal starts.
            crate::desktop::listen(|| {});
            for (page, button) in [(Page::Options, INSTALL.0), (Page::ConfirmRemove, REMOVE.0)] {
                let mut app = setup(page.clone(), &root.join("Dubline 2"), &root.join("Projects"));
                click(&mut app, &ctx, button)?;
                assert!(app.page == page && app.running);
                assert!(shows(&mut app, &ctx, RUNNING.0));
                click(&mut app, &ctx, RETRY.0)?;
                assert!(app.page == page && app.running, "Still running");
            }
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "setup_ui::tests::installing_waits_for_a_running_dubline_and_reports_a_failure", "--nocapture"])
            .env(CHILD, dir.path())
            .env("DUBLINE_DATA_DIR", dir.path().join("data"))
            .creation_flags(0x0800_0000)
            .output()?;
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Ok(())
    }
}
