use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Theme {
    #[default]
    Graphite,
    Ocean,
    Forest,
    Sunset,
    Dark,
    Light,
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
}

impl Theme {
    pub(super) const ALL: [Self; 6] = [
        Self::Graphite,
        Self::Ocean,
        Self::Forest,
        Self::Sunset,
        Self::Dark,
        Self::Light,
    ];

    pub(super) fn label(self, lang: Locale) -> &'static str {
        let labels = match self {
            Self::Graphite => ("Graphite", "Графит", "Графіт"),
            Self::Ocean => ("Ocean", "Океан", "Океан"),
            Self::Forest => ("Forest", "Лес", "Ліс"),
            Self::Sunset => ("Sunset", "Закат", "Захід сонця"),
            Self::Dark => ("Dark", "Тёмная", "Темна"),
            Self::Light => ("Light", "Светлая", "Світла"),
        };
        lang.choose(labels)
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
