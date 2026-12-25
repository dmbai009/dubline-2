use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Theme {
    #[default]
    #[serde(rename = "midnight", alias = "dark")]
    Dark,
    Graphite,
    Light,
    Ocean,
    Forest,
    Sunset,
}

#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub raised: Color32,
    pub control: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub glow: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_text: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub header: Color32,
    pub track_even: Color32,
    pub light: bool,
}

impl Theme {
    pub(super) const ALL: [Self; 6] = [
        Self::Dark,
        Self::Graphite,
        Self::Light,
        Self::Ocean,
        Self::Forest,
        Self::Sunset,
    ];

    pub(super) fn label(self, lang: Locale) -> &'static str {
        lang.tr(match self {
            Self::Dark => "theme.midnight",
            Self::Graphite => "theme.graphite",
            Self::Light => "theme.light",
            Self::Ocean => "theme.ocean",
            Self::Forest => "theme.forest",
            Self::Sunset => "theme.sunset",
        })
    }

    pub(super) fn palette(self) -> Palette {
        let colors = match self {
            Self::Graphite => [
                0x111315, 0x191c1f, 0x202428, 0x292e33, 0x333940, 0x4a535d, 0xf1f3f5, 0xa2a9b0,
                0x6f7881, 0xe87924, 0xfb9a4a,
            ],
            Self::Ocean => [
                0x07141b, 0x0d2029, 0x122b36, 0x193743, 0x244654, 0x386274, 0xe7f7fb, 0x91b3bd,
                0x5c828e, 0x0ea5b7, 0x4dd6e6,
            ],
            Self::Forest => [
                0x0b1510, 0x122019, 0x18291f, 0x21352a, 0x2c4737, 0x41634e, 0xedf7f0, 0x9ab4a2,
                0x66816d, 0x22a65a, 0x62d98d,
            ],
            Self::Sunset => [
                0x180d16, 0x25131f, 0x301927, 0x3d2132, 0x503047, 0x70445e, 0xfff1f6, 0xc1a0b0,
                0x876676, 0xe75480, 0xff8a9f,
            ],
            Self::Dark => [
                0x0b0b10, 0x14141b, 0x1a1a23, 0x22222d, 0x2a2a36, 0x3a3a48, 0xececf3, 0x9090a0,
                0x5c5c6c, 0x8b5cf6, 0xa78bfa,
            ],
            Self::Light => [
                0xedf0f6, 0xffffff, 0xf5f6fa, 0xe7eaf1, 0xd7dbe5, 0xb7bdca, 0x20232b, 0x626a79,
                0x8d94a2, 0x6d4ce8, 0x6743e2,
            ],
        };
        let [
            bg,
            panel,
            raised,
            control,
            border,
            border_strong,
            text,
            secondary,
            muted,
            accent,
            accent_text,
        ] = colors.map(|rgb| Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8));
        let light = self == Self::Light;
        let glow = match self {
            Self::Dark => 0x1b1430,
            Self::Graphite => 0x352016,
            Self::Light => 0xdcd4ff,
            Self::Ocean => 0x0a3947,
            Self::Forest => 0x164126,
            Self::Sunset => 0x57203c,
        };
        let soft = |alpha: f32| {
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), (alpha * 255.0) as u8)
        };
        Palette {
            bg,
            panel,
            raised,
            control,
            border,
            border_strong,
            text,
            secondary,
            muted,
            accent,
            accent_text,
            accent_soft: soft(match self {
                Self::Light => 0.12,
                Self::Sunset => 0.17,
                _ => 0.16,
            }),
            glow: Color32::from_rgb((glow >> 16) as u8, (glow >> 8) as u8, glow as u8),
            success: Color32::from_rgb(0x10, 0xb9, 0x81),
            success_soft: if light {
                Color32::from_rgba_unmultiplied(5, 150, 105, 31)
            } else {
                Color32::from_rgba_unmultiplied(16, 185, 129, 41)
            },
            warning: Color32::from_rgb(0xf5, 0x9e, 0x0b),
            warning_text: if light {
                Color32::from_rgb(0x85, 0x4d, 0x0e)
            } else {
                Color32::from_rgb(0xfc, 0xd3, 0x4d)
            },
            warning_soft: if light {
                Color32::from_rgba_unmultiplied(217, 119, 6, 31)
            } else {
                Color32::from_rgba_unmultiplied(245, 158, 11, 41)
            },
            danger: Color32::from_rgb(0xef, 0x44, 0x44),
            header: if light {
                Color32::from_rgba_unmultiplied(255, 255, 255, 238)
            } else {
                Color32::from_rgba_unmultiplied(20, 20, 27, 217)
            },
            track_even: if light { raised } else { Color32::from_rgb(0x16, 0x16, 0x1e) },
            light,
        }
    }
}

impl Palette {
    pub(super) fn install(ctx: &Context, theme: Theme) {
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("dubline-theme"), theme));
    }

    pub(super) fn of(ctx: &Context) -> Self {
        ctx.data(|data| {
            data.get_temp::<Theme>(egui::Id::unique("dubline-theme"))
                .unwrap_or_default()
        })
        .palette()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_saved_by_any_version_load_and_unknown_ones_fall_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        let open = |theme: &str| -> Result<Studio> {
            fs::write(&path, serde_json::json!({ "check_updates": false, "name": "Ann", "theme": theme }).to_string())?;
            Studio::new_at(Context::default(), "test".into(), None, dir.path().to_path_buf())
        };
        for (saved, theme) in [
            // The name before the themes got theirs, and the names since.
            ("dark", Theme::Dark),
            ("midnight", Theme::Dark),
            ("graphite", Theme::Graphite),
            ("light", Theme::Light),
            ("ocean", Theme::Ocean),
            ("forest", Theme::Forest),
            ("sunset", Theme::Sunset),
        ] {
            let app = open(saved)?;
            assert_eq!(app.prefs.theme, theme, "{saved}");
            app.save_prefs()?;
            let written: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            assert_eq!(written["theme"], if saved == "dark" { "midnight" } else { saved });
        }
        let app = open("neon")?;
        assert_eq!((app.prefs.theme, app.prefs.name.as_str()), (Theme::Dark, "Ann"), "Only the unknown theme is lost");
        Ok(())
    }
}
