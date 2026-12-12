use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Screen {
    Studio,
    Packs,
    Video,
    Projects,
    Export,
    PersonalAudio,
    Interface,
    Storage,
    RoomSettings,
    ProjectAudio,
    Connection,
    Room,
    AudioMix,
    Scenes,
    Effects,
    Characters,
    Trash,
    Help,
}

impl Screen {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "studio" => Self::Studio,
            "packs" => Self::Packs,
            "video" => Self::Video,
            "projects" => Self::Projects,
            "export" => Self::Export,
            "audio" => Self::PersonalAudio,
            "interface" => Self::Interface,
            "storage" => Self::Storage,
            "room-settings" => Self::RoomSettings,
            "project-audio" => Self::ProjectAudio,
            "connection" => Self::Connection,
            "room" => Self::Room,
            "audio-mix" => Self::AudioMix,
            "scenes" => Self::Scenes,
            "effects" => Self::Effects,
            "characters" => Self::Characters,
            "trash" => Self::Trash,
            "help" => Self::Help,
            _ => return None,
        })
    }
}

pub(crate) struct UiCapture {
    pub(crate) screen: Screen,
    pub(crate) theme: Theme,
    pub(crate) size: Vec2,
    path: PathBuf,
    started: bool,
    _data: tempfile::TempDir,
}

impl UiCapture {
    pub(crate) fn parse(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<Self> {
        let argument = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .context("Expected a UI screen name")?;
        let screen =
            Screen::parse(&argument).with_context(|| format!("Unknown UI screen {argument}"))?;
        let path = args
            .next()
            .map(PathBuf::from)
            .context("Expected the output PNG path")?;
        let theme = match args
            .next()
            .as_deref()
            .and_then(|arg| arg.to_str())
            .unwrap_or("graphite")
        {
            "graphite" => Theme::Graphite,
            "ocean" => Theme::Ocean,
            "forest" => Theme::Forest,
            "sunset" => Theme::Sunset,
            "dark" => Theme::Dark,
            "light" => Theme::Light,
            _ => anyhow::bail!("Unknown UI theme"),
        };
        let mut size = Vec2::new(1440.0, 900.0);
        if let Some(dimensions) = args.next() {
            let dimensions = dimensions.to_str().context("Expected WIDTHxHEIGHT")?;
            let (width, height) = dimensions
                .split_once('x')
                .context("Expected WIDTHxHEIGHT")?;
            size = Vec2::new(width.parse()?, height.parse()?);
            ensure!(
                (1000.0..=3840.0).contains(&size.x) && (680.0..=2160.0).contains(&size.y),
                "Screenshot dimensions are out of range"
            );
        }
        Ok(Self {
            screen,
            theme,
            size,
            path,
            started: false,
            _data: tempfile::tempdir()?,
        })
    }

    pub(crate) fn data(&self) -> PathBuf {
        self._data.path().to_path_buf()
    }
}

impl Studio {
    pub(in crate::studio) fn configure_capture(&mut self, screen: Screen, theme: Theme) {
        self.prefs.theme = theme;
        self.prefs.name = "dmbai".into();
        self.dialogs.nickname.clone_from(&self.prefs.name);
        layout::set_palette(&self.ctx, theme);

        self.scene.title = "Сцена дубляжа".into();
        self.scene.roles = ["Нагіто", "Фуюхіко", "Сода", "Хаджіме", "Пеко"]
            .map(str::to_owned)
            .to_vec();
        let captions = [
            "У меня есть идея.",
            "Ты готов?",
            "Давай попробуем ещё раз.",
            "Начинаем через минуту.",
        ];
        for i in 0..54 {
            let start = 3.0 + i as f64 * 2.95;
            self.scene.lines.push(Line {
                id: i + 1,
                character: self.scene.roles[i as usize % 5].clone(),
                caption: captions[i as usize % captions.len()].to_owned(),
                start,
                end: start + 1.0 + (i % 4) as f64 / 3.0,
                ..Default::default()
            });
        }
        self.info = Some(VideoInfo {
            duration: 167.0,
            width: 1280,
            height: 720,
            fps: 23.976,
            has_audio: true,
        });
        self.position = 7.9;
        self.window = match screen {
            Screen::Studio => Window::None,
            Screen::Packs | Screen::Video | Screen::Projects | Screen::Export => Window::Files,
            Screen::PersonalAudio
            | Screen::Interface
            | Screen::Storage
            | Screen::RoomSettings
            | Screen::ProjectAudio => Window::Settings,
            Screen::Connection => Window::Connection,
            Screen::Room => Window::Room,
            Screen::AudioMix => Window::Audio,
            Screen::Scenes => Window::Scenes,
            Screen::Effects => Window::Effects,
            Screen::Characters => Window::Characters,
            Screen::Trash => Window::Trash,
            Screen::Help => Window::Help,
        };
        match screen {
            Screen::Packs => self.dialogs.files = FilesTab::Packs,
            Screen::Video => self.dialogs.files = FilesTab::Video,
            Screen::Projects => self.dialogs.files = FilesTab::Projects,
            Screen::Export => self.dialogs.files = FilesTab::Export,
            Screen::Interface => self.dialogs.settings = SettingsTab::Interface,
            Screen::Storage => self.dialogs.settings = SettingsTab::Storage,
            Screen::RoomSettings | Screen::ProjectAudio => {
                self.dialogs.scope = SettingsScope::Room;
                self.dialogs.room_settings = if matches!(screen, Screen::RoomSettings) {
                    SettingsTab::Room
                } else {
                    SettingsTab::Audio
                };
            }
            Screen::Connection => self.dialogs.connection = ConnectionTab::Tunnel,
            Screen::Effects => self.open_effects(FxTarget::Role(self.scene.roles[0].clone())),
            _ => {}
        }
    }

    pub(in crate::studio) fn capture_ui(&mut self, ctx: &Context) {
        let Some(capture) = &mut self.ui_capture else {
            return;
        };
        if capture.started {
            return;
        }
        self.frame_count = self.frame_count.saturating_add(1);
        if self.frame_count < 5 {
            ctx.request_repaint();
            return;
        }
        capture.started = true;
        let path = capture.path.clone();
        let ctx = ctx.clone();
        ctx.clone().request_screenshot(move |image| {
            if let Err(error) = write_screenshot(&path, &image) {
                eprintln!("Could not save {}: {error:#}", path.display());
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        });
    }
}

fn write_screenshot(path: &Path, image: &egui::ColorImage) -> Result<()> {
    archive::atomic_write(path, |file| {
        let mut encoder = png::Encoder::new(file, image.width() as u32, image.height() as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png = encoder.write_header()?;
        let bytes: Vec<_> = image
            .pixels()
            .iter()
            .flat_map(|pixel| pixel.to_array())
            .collect();
        png.write_image_data(&bytes)?;
        png.finish()?;
        Ok(())
    })
}
