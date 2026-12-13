use super::*;
use egui::CornerRadius;

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Locale {
    English,
    #[default]
    Russian,
    Ukrainian,
}

impl Locale {
    /// The interface language, for widgets drawn without the studio at hand.
    pub(super) fn of(ctx: &Context) -> Self {
        ctx.data(|data| data.get_temp::<Locale>(egui::Id::unique("dubline-locale")).unwrap_or_default())
    }

    pub(super) fn remember(self, ctx: &Context) {
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("dubline-locale"), self));
    }
}

pub(super) fn apply_style(ctx: &Context, theme: Theme) {
    use egui::FontFamily::Proportional;
    use egui::TextStyle::{Body, Button, Heading, Monospace, Small};
    set_palette(ctx, theme);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::new(6., 5.);
        style.spacing.button_padding = Vec2::new(8., 4.);
        style.spacing.interact_size.y = 25.;
        style
            .text_styles
            .insert(Body, FontId::new(12.5, Proportional));
        style
            .text_styles
            .insert(Button, FontId::new(12.5, Proportional));
        style
            .text_styles
            .insert(Heading, FontId::new(17.0, Proportional));
        style
            .text_styles
            .insert(Small, FontId::new(10.5, Proportional));
        style.text_styles.insert(Monospace, FontId::monospace(11.5));
    });

    if let Some(directory) =
        std::env::var_os("WINDIR").map(|root| PathBuf::from(root).join("Fonts"))
    {
        let mut fonts = egui::FontDefinitions::default();
        let mut load = |file: &str| {
            let data = fs::read(directory.join(file)).ok()?;
            fonts
                .font_data
                .insert(file.into(), Arc::new(egui::FontData::from_owned(data)));
            Some(file.to_owned())
        };
        let regular = load("segoeui.ttf");
        let semibold = load("seguisb.ttf");
        let bold = load("segoeuib.ttf");
        let mut fallbacks: Vec<String> = Vec::new();
        let emoji = load("seguiemj.ttf");
        // CJK captions and full-width symbols, as Chromium falls back on Windows.
        let cjk: Vec<String> = ["YuGothR.ttc", "malgun.ttf"]
            .into_iter()
            .filter_map(&mut load)
            .collect();
        if let Some(symbols) = fs::read(directory.join("seguisym.ttf"))
            .ok()
            .and_then(|data| super::fonts::without_emoji(&data))
        {
            fonts.font_data.insert(
                "seguisym.ttf".into(),
                Arc::new(egui::FontData::from_owned(symbols)),
            );
            fallbacks.push("seguisym.ttf".into());
        }
        fallbacks.extend(emoji);
        fallbacks.extend(cjk);
        let defaults = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        for (family, face) in [
            (egui::FontFamily::Proportional, regular.clone()),
            (egui::FontFamily::Name(SEMIBOLD.into()), semibold.or(regular.clone())),
            (egui::FontFamily::Name(BOLD.into()), bold.or(regular)),
        ] {
            let mut chain: Vec<String> = face.into_iter().collect();
            chain.extend(fallbacks.iter().cloned());
            chain.extend(defaults.iter().cloned());
            fonts.families.insert(family, chain);
        }
        let monospace = fonts.families.entry(egui::FontFamily::Monospace).or_default();
        monospace.extend(fallbacks.iter().cloned());
        ctx.set_fonts(fonts);
    }
}

/// Family names for the Segoe UI weights that match the original CSS font weights.
pub(super) const SEMIBOLD: &str = "semibold";
pub(super) const BOLD: &str = "bold";

pub(super) fn semibold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(SEMIBOLD.into()))
}

pub(super) fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name(BOLD.into()))
}

pub(super) fn set_palette(ctx: &Context, theme: Theme) {
    Palette::install(ctx, theme);
    let palette = theme.palette();
    let mut visuals = if theme == Theme::Light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.panel;
    visuals.window_stroke = Stroke::new(1., palette.border);
    visuals.extreme_bg_color = palette.bg;
    visuals.faint_bg_color = palette.raised;
    visuals.text_edit_bg_color = Some(palette.control);
    visuals.selection = egui::style::Selection {
        bg_fill: palette.accent.gamma_multiply(0.36),
        stroke: Stroke::new(1., palette.accent_text),
    };
    visuals.override_text_color = Some(palette.text);
    visuals.hyperlink_color = palette.accent_text;
    for (widget, fill, line) in [
        (
            &mut visuals.widgets.noninteractive,
            palette.panel,
            palette.border,
        ),
        (
            &mut visuals.widgets.inactive,
            palette.control,
            palette.border,
        ),
        (
            &mut visuals.widgets.hovered,
            palette.raised,
            palette.border_strong,
        ),
        (&mut visuals.widgets.active, palette.raised, palette.accent),
        (&mut visuals.widgets.open, palette.raised, palette.border),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, line);
        widget.corner_radius = CornerRadius::same(6);
        widget.expansion = 0.0;
    }
    ctx.set_theme(if theme == Theme::Light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    // egui keeps one style per system theme; ours applies whichever it considers current,
    // otherwise stock widgets fall back to its defaults (dark fields in the light theme).
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);
}

