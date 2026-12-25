//! Widgets that reproduce the original Dubline stylesheet (base.css, studio.css,
//! dropdown.css) on top of egui's GPU renderer.
use super::layout::{bold, semibold};
use super::theme::Palette;
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    Ui, Vec2, Widget, WidgetInfo,
    epaint::{Mesh, RectShape, TessellationOptions, Tessellator},
};

/// Background of a CSS-like control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Fill {
    None,
    Solid(Color32),
    /// `linear-gradient(135deg, from, to)`.
    Diagonal(Color32, Color32),
    /// `linear-gradient(180deg, from, to)`.
    Vertical(Color32, Color32),
    /// `linear-gradient(90deg, from, to)`.
    Horizontal(Color32, Color32),
}

pub(super) fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub(super) fn rgba(hex: u32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        (hex >> 16) as u8,
        (hex >> 8) as u8,
        hex as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Paints a rounded rectangle with a solid or gradient fill.
pub(super) fn paint_fill(ui: &Ui, rect: Rect, radius: impl Into<CornerRadius>, fill: Fill) {
    let radius = radius.into();
    let painter = ui.painter();
    let (from, to, direction) = match fill {
        Fill::None => return,
        Fill::Solid(color) => {
            painter.rect_filled(rect, radius, color);
            return;
        }
        Fill::Diagonal(a, b) => (a, b, Vec2::new(1.0, 1.0).normalized()),
        Fill::Vertical(a, b) => (a, b, Vec2::new(0.0, 1.0)),
        Fill::Horizontal(a, b) => (a, b, Vec2::new(1.0, 0.0)),
    };
    let mut mesh = Mesh::default();
    let ppp = ui.ctx().pixels_per_point();
    let mut tessellator = Tessellator::new(
        ppp,
        TessellationOptions::default(),
        ui.ctx().fonts(|fonts| fonts.font_image_resolution()),
        Vec::new(),
    );
    tessellator.tessellate_rect(&RectShape::filled(rect, radius, Color32::WHITE), &mut mesh);
    let half = (rect.width() * direction.x.abs() + rect.height() * direction.y.abs()) / 2.0;
    for vertex in &mut mesh.vertices {
        let t = ((vertex.pos - rect.center()).dot(direction) / half.max(1.0) * 0.5 + 0.5)
            .clamp(0.0, 1.0);
        let color = lerp_color(from, to, t);
        let coverage = vertex.color.a() as f32 / 255.0;
        vertex.color = color.gamma_multiply(coverage);
    }
    painter.add(Shape::mesh(mesh));
}

pub(super) fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// `filter: brightness(1.12)` used by every hovered button.
fn brighten(color: Color32) -> Color32 {
    let scale = |c: u8| ((f32::from(c) * 1.12).min(255.0)) as u8;
    Color32::from_rgba_premultiplied(
        scale(color.r()),
        scale(color.g()),
        scale(color.b()),
        color.a(),
    )
}

fn brighten_fill(fill: Fill) -> Fill {
    match fill {
        Fill::None => Fill::None,
        Fill::Solid(c) => Fill::Solid(brighten(c)),
        Fill::Diagonal(a, b) => Fill::Diagonal(brighten(a), brighten(b)),
        Fill::Vertical(a, b) => Fill::Vertical(brighten(a), brighten(b)),
        Fill::Horizontal(a, b) => Fill::Horizontal(brighten(a), brighten(b)),
    }
}

/// The button classes of the original stylesheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// `.btn-record`: violet gradient.
    Record,
    /// `.btn-play`: green gradient.
    Play,
    /// `.btn-claim`: blue gradient.
    Claim,
    /// `.btn-delete`: red gradient.
    Delete,
    /// `.btn-outline`.
    Outline,
    /// `.btn-icon`.
    Icon,
    /// `.btn-header-action` / `.btn-chat-toggle`.
    Header,
    /// `.btn-share`.
    Share,
    /// `.btn-host`.
    Host,
    HostCast,
    HostReveal,
    HostPause,
    HostReset,
    /// Solid accent button (e.g. `.desktop-copy-btn`, primary dialog actions).
    Accent,
    /// Solid green success button (e.g. Open pack, Launch).
    Success,
    /// Plain text without a frame.
    Plain,
}

/// A button styled after the original CSS classes.
pub(super) struct CssButton {
    text: String,
    kind: Kind,
    font: Option<FontId>,
    padding: Option<Vec2>,
    radius: Option<f32>,
    selected: bool,
    min_size: Vec2,
    color: Option<Color32>,
    fill: Option<Fill>,
    stroke: Option<Color32>,
    hint: Option<String>,
    full_width: bool,
    glyph: Option<Glyph>,
}

/// Vector icons drawn in the button's text color, so they stay crisp and visible on
/// every theme where emoji glyphs on a colored fill do not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Glyph {
    Trash,
    Pin,
    PopOut,
    Dock,
    /// Notifications.
    Bell,
    /// Notifications held back: Do not disturb.
    BellOff,
}

const GLYPH: f32 = 14.0;

/// Paints `glyph` in a 14 × 14 box at `origin`.
pub(super) fn paint_glyph(painter: &egui::Painter, glyph: Glyph, origin: Pos2, color: Color32, filled: bool) {
    let point = |x: f32, y: f32| origin + Vec2::new(x, y);
    let line = Stroke::new(1.5, color);
    match glyph {
        Glyph::Trash => {
            painter.line_segment([point(1.5, 3.5), point(12.5, 3.5)], line);
            painter.add(Shape::line(vec![point(5.0, 3.5), point(5.5, 1.5), point(8.5, 1.5), point(9.0, 3.5)], line));
            painter.add(Shape::closed_line(vec![point(3.0, 3.5), point(11.0, 3.5), point(10.2, 12.8), point(3.8, 12.8)], line));
            painter.line_segment([point(5.8, 6.0), point(6.0, 10.6)], Stroke::new(1.2, color));
            painter.line_segment([point(8.2, 6.0), point(8.0, 10.6)], Stroke::new(1.2, color));
        }
        Glyph::Pin => {
            let head = vec![point(4.5, 1.5), point(9.5, 1.5), point(9.0, 6.5), point(5.0, 6.5)];
            if filled {
                painter.add(Shape::convex_polygon(head.clone(), color, Stroke::NONE));
            }
            painter.add(Shape::closed_line(head, line));
            painter.line_segment([point(2.5, 7.5), point(11.5, 7.5)], line);
            painter.line_segment([point(7.0, 7.5), point(7.0, 13.0)], line);
        }
        Glyph::Bell | Glyph::BellOff => {
            // The dome, its rim and the clapper.
            let dome: Vec<Pos2> = (0..=12)
                .map(|step| {
                    let angle = std::f32::consts::PI * step as f32 / 12.0;
                    point(7.0 - 3.6 * angle.cos(), 6.2 - 3.8 * angle.sin())
                })
                .collect();
            let mut outline = vec![point(1.8, 10.5), point(3.4, 8.6)];
            outline.extend(dome);
            outline.extend([point(10.6, 8.6), point(12.2, 10.5)]);
            painter.add(Shape::closed_line(outline, line));
            painter.add(Shape::line(vec![point(5.6, 12.0), point(7.0, 13.0), point(8.4, 12.0)], line));
            if glyph == Glyph::BellOff {
                painter.line_segment([point(1.5, 1.5), point(12.5, 12.5)], Stroke::new(1.6, color));
            }
        }
        Glyph::PopOut | Glyph::Dock => {
            painter.add(Shape::line(vec![point(6.0, 2.5), point(1.5, 2.5), point(1.5, 12.5), point(11.5, 12.5), point(11.5, 8.0)], line));
            if glyph == Glyph::PopOut {
                painter.line_segment([point(6.5, 7.5), point(12.5, 1.5)], line);
                painter.add(Shape::line(vec![point(8.5, 1.5), point(12.5, 1.5), point(12.5, 5.5)], line));
            } else {
                painter.line_segment([point(12.5, 1.5), point(6.5, 7.5)], line);
                painter.add(Shape::line(vec![point(6.5, 3.5), point(6.5, 7.5), point(10.5, 7.5)], line));
            }
        }
    }
}

impl CssButton {
    pub(super) fn new(kind: Kind, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind,
            font: None,
            padding: None,
            radius: None,
            selected: false,
            min_size: Vec2::ZERO,
            color: None,
            fill: None,
            stroke: None,
            hint: None,
            full_width: false,
            glyph: None,
        }
    }
    /// Draws a vector icon before the text (or alone when the text is empty).
    pub(super) fn glyph(mut self, glyph: Glyph) -> Self {
        self.glyph = Some(glyph);
        self
    }
    pub(super) fn font(mut self, font: FontId) -> Self {
        self.font = Some(font);
        self
    }
    pub(super) fn size(mut self, size: f32) -> Self {
        self.font = Some(semibold(size));
        self
    }
    pub(super) fn padding(mut self, x: f32, y: f32) -> Self {
        self.padding = Some(Vec2::new(x, y));
        self
    }
    pub(super) fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(radius);
        self
    }
    pub(super) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub(super) fn min_size(mut self, size: Vec2) -> Self {
        self.min_size = size;
        self
    }
    pub(super) fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }
    pub(super) fn fill(mut self, fill: Fill) -> Self {
        self.fill = Some(fill);
        self
    }
    pub(super) fn stroke(mut self, color: Color32) -> Self {
        self.stroke = Some(color);
        self
    }
    /// Tooltip, shown like the original `title` attribute.
    pub(super) fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub(super) fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// Width the button takes without a minimum size.
    pub(super) fn natural_width(&self, ui: &Ui) -> f32 {
        let palette = Palette::of(ui.ctx());
        let (_, _, color, padding, _, font) = self.style(&palette);
        ui.painter().layout_no_wrap(self.text.clone(), font, color).size().x + padding.x * 2.0 + self.glyph_width()
    }

    fn glyph_width(&self) -> f32 {
        match (self.glyph, self.text.is_empty()) {
            (None, _) => 0.0,
            (Some(_), true) => GLYPH,
            (Some(_), false) => GLYPH + 6.0,
        }
    }

    fn style(&self, palette: &Palette) -> (Fill, Option<Color32>, Color32, Vec2, f32, FontId) {
        let white = Color32::WHITE;
        let pill = 999.0;
        let sm = 6.0;
        let base = semibold(12.0);
        let (fill, stroke, color, padding, radius, font) = match self.kind {
            Kind::Record => (
                Fill::Diagonal(rgb(0x8b5cf6), rgb(0x6d28d9)),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Play => (
                Fill::Diagonal(rgb(0x10b981), rgb(0x059669)),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Claim => (
                Fill::Diagonal(rgb(0x3b82f6), rgb(0x2563eb)),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Delete => (
                Fill::Diagonal(rgb(0xef4444), rgb(0xb91c1c)),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Outline => (
                Fill::None,
                Some(palette.border_strong),
                palette.text,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Icon => (
                Fill::Solid(palette.control),
                Some(palette.border),
                palette.text,
                Vec2::new(9.0, 4.0),
                sm,
                base,
            ),
            Kind::Header => (
                Fill::Solid(palette.raised),
                Some(palette.border),
                palette.text,
                Vec2::new(12.0, 7.0),
                pill,
                base,
            ),
            Kind::Share => (
                Fill::Solid(palette.accent_soft),
                None,
                palette.accent_text,
                Vec2::new(10.0, 4.0),
                pill,
                semibold(11.0),
            ),
            Kind::Host => (
                Fill::Solid(rgba(0xf59e0b, 0.18)),
                Some(rgba(0xf59e0b, 0.35)),
                palette.warning_text,
                Vec2::new(10.0, 4.0),
                sm,
                semibold(11.0),
            ),
            Kind::HostCast => (
                Fill::Solid(rgba(0x8b5cf6, 0.2)),
                Some(rgba(0x8b5cf6, 0.45)),
                if palette.light { rgb(0x5b21b6) } else { rgb(0xc4b5fd) },
                Vec2::new(10.0, 4.0),
                sm,
                semibold(11.0),
            ),
            Kind::HostReveal => (
                Fill::Solid(rgba(0x14b8a6, 0.18)),
                Some(rgba(0x14b8a6, 0.42)),
                if palette.light { rgb(0x0f766e) } else { rgb(0x5eead4) },
                Vec2::new(10.0, 4.0),
                sm,
                semibold(11.0),
            ),
            Kind::HostPause => (
                Fill::Solid(rgba(0x3b82f6, 0.2)),
                Some(rgba(0x3b82f6, 0.45)),
                if palette.light { rgb(0x1d4ed8) } else { rgb(0x93c5fd) },
                Vec2::new(10.0, 4.0),
                sm,
                semibold(11.0),
            ),
            Kind::HostReset => (
                Fill::Solid(rgba(0xef4444, 0.18)),
                Some(rgba(0xef4444, 0.45)),
                if palette.light { rgb(0xb91c1c) } else { rgb(0xfca5a5) },
                Vec2::new(10.0, 4.0),
                sm,
                semibold(11.0),
            ),
            Kind::Accent => (
                Fill::Solid(palette.accent),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Success => (
                Fill::Solid(rgb(0x10b981)),
                None,
                white,
                Vec2::new(12.0, 7.0),
                sm,
                base,
            ),
            Kind::Plain => (
                Fill::None,
                None,
                palette.text,
                Vec2::new(0.0, 0.0),
                0.0,
                base,
            ),
        };
        (
            self.fill.unwrap_or(fill),
            self.stroke.or(stroke),
            self.color.unwrap_or(color),
            self.padding.unwrap_or(padding),
            self.radius.unwrap_or(radius),
            self.font.clone().unwrap_or(font),
        )
    }
}

impl Widget for CssButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let palette = Palette::of(ui.ctx());
        let (fill, stroke, color, padding, radius, font) = self.style(&palette);
        let galley = ui
            .painter()
            .layout_no_wrap(self.text.clone(), font, color);
        let mut size = galley.size() + padding * 2.0;
        size.x += self.glyph_width();
        if self.glyph.is_some() {
            size.y = size.y.max(GLYPH + padding.y * 2.0);
        }
        if self.full_width {
            size.x = size.x.max(ui.available_width());
        }
        size = size.max(self.min_size);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let enabled = ui.is_enabled();
        let selected = self.selected;
        let name = if self.text.trim().is_empty() { self.hint.clone().unwrap_or_default() } else { self.text.clone() };
        response.widget_info(|| WidgetInfo::selected(egui::Role::Button, enabled, selected, &name));
        if ui.is_rect_visible(rect) {
            let hovered = enabled && response.hovered();
            let pressed = enabled && response.is_pointer_button_down_on();
            let rect = if pressed {
                rect.translate(Vec2::new(0.0, 1.0))
            } else {
                rect
            };
            let radius = radius.min(rect.height() / 2.0);
            let mut fill = if hovered { brighten_fill(fill) } else { fill };
            let mut stroke = stroke;
            let text_color = color;
            if hovered {
                match self.kind {
                    Kind::Outline => fill = Fill::Solid(palette.control),
                    Kind::Icon => stroke = Some(palette.border_strong),
                    Kind::Header => {
                        fill = Fill::Solid(palette.control);
                        stroke = Some(palette.border_strong);
                    }
                    _ => {}
                }
            }
            let opacity = if enabled { 1.0 } else { 0.45 };
            let fade = |fill: Fill| match fill {
                Fill::None => Fill::None,
                Fill::Solid(c) => Fill::Solid(c.gamma_multiply(opacity)),
                Fill::Diagonal(a, b) => Fill::Diagonal(a.gamma_multiply(opacity), b.gamma_multiply(opacity)),
                Fill::Vertical(a, b) => Fill::Vertical(a.gamma_multiply(opacity), b.gamma_multiply(opacity)),
                Fill::Horizontal(a, b) => Fill::Horizontal(a.gamma_multiply(opacity), b.gamma_multiply(opacity)),
            };
            paint_fill(ui, rect, CornerRadius::same(radius.round() as u8), fade(fill));
            if let Some(stroke) = stroke {
                ui.painter().rect_stroke(
                    rect,
                    CornerRadius::same(radius.round() as u8),
                    Stroke::new(1.0, stroke.gamma_multiply(opacity)),
                    StrokeKind::Inside,
                );
            }
            let extra = self.glyph_width();
            let text_pos = Pos2::new(
                rect.center().x - (galley.size().x + extra) / 2.0 + extra,
                rect.center().y - galley.size().y / 2.0,
            );
            if let Some(glyph) = self.glyph {
                let origin = Pos2::new(rect.center().x - (galley.size().x + extra) / 2.0, rect.center().y - GLYPH / 2.0);
                paint_glyph(ui.painter(), glyph, origin, text_color.gamma_multiply(opacity), selected);
            }
            ui.painter()
                .galley(text_pos, galley, text_color.gamma_multiply(opacity));
            focus_ring(ui, &response, rect, radius);
            if enabled && (hovered || pressed) && self.kind != Kind::Plain {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
        match self.hint {
            Some(hint) => response.on_hover_text(hint),
            None => response,
        }
    }
}

/// `.tag` pill with optional custom colors.
pub(super) fn tag(ui: &mut Ui, text: &str, fill: Color32, color: Color32) -> Response {
    let font = bold(10.0);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = galley.size() + Vec2::new(12.0, 4.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(99), fill);
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        color,
    );
    response
}

/// A key of the shortcut sheet, drawn as a small raised keycap.
pub(super) fn keycap(ui: &mut Ui, text: &str) -> Response {
    let palette = Palette::of(ui.ctx());
    let galley = ui.painter().layout_no_wrap(text.to_owned(), semibold(11.0), palette.text);
    let size = Vec2::new((galley.size().x + 12.0).max(22.0), galley.size().y + 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect.translate(Vec2::new(0.0, 1.5)), CornerRadius::same(5), palette.border_strong);
    painter.rect(rect, CornerRadius::same(5), palette.control, Stroke::new(1.0, palette.border_strong), StrokeKind::Inside);
    painter.galley(rect.center() - galley.size() / 2.0, galley, palette.text);
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, text));
    response
}

/// Keeps arrow keys on a focused widget instead of moving the focus.
pub(super) fn lock_arrows(ui: &Ui, response: &Response, horizontal: bool) {
    ui.memory_mut(|memory| {
        memory.set_focus_lock_filter(
            response.id,
            egui::EventFilter { horizontal_arrows: horizontal, vertical_arrows: !horizontal, ..Default::default() },
        )
    });
}

/// The keyboard focus ring of custom widgets (Tab navigation).
pub(super) fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: f32) {
    if response.has_focus() && ui.is_rect_visible(rect) {
        ui.ctx().data_mut(|data| data.insert_temp(egui::Id::unique("focus-ring-drawn"), response.id));
        let palette = Palette::of(ui.ctx());
        ui.painter().rect_stroke(
            rect.expand(2.5),
            CornerRadius::same((radius + 2.5).round().min(255.0) as u8),
            Stroke::new(2.0, palette.accent),
            StrokeKind::Outside,
        );
    }
}

/// The same ring around a focused stock egui control, which draws none of its own.
/// Text fields show their caret instead.
pub(super) fn stock_focus_ring(ctx: &egui::Context) {
    let drawn = egui::Id::unique("focus-ring-drawn");
    let Some(id) = ctx.memory(|memory| memory.focused()) else {
        return;
    };
    let own = ctx.data_mut(|data| {
        let own = data.get_temp::<egui::Id>(drawn);
        data.remove::<egui::Id>(drawn);
        own
    }) == Some(id);
    if own || ctx.text_edit_focused() {
        return;
    }
    if let Some(response) = ctx.read_response(id) {
        let palette = Palette::of(ctx);
        let layer = egui::LayerId::new(response.layer_id.order, egui::Id::unique("stock-focus-ring"));
        let painter = ctx.layer_painter(layer).with_clip_rect(response.interact_rect.expand(4.0));
        painter.rect_stroke(response.rect.expand(2.5), CornerRadius::same(7), Stroke::new(2.0, palette.accent), StrokeKind::Outside);
    }
}

/// `.progress` bar: 6 px track with a violet-to-green gradient.
pub(super) fn progress(ui: &mut Ui, width: f32, fraction: f32, fill: Option<Fill>) -> Response {
    let palette = Palette::of(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(99), palette.control);
    let width = rect.width() * fraction.clamp(0.0, 1.0);
    if width > 0.5 {
        paint_fill(
            ui,
            Rect::from_min_size(rect.min, Vec2::new(width.max(6.0), rect.height())),
            CornerRadius::same(99),
            fill.unwrap_or(Fill::Horizontal(rgb(0x8b5cf6), rgb(0x10b981))),
        );
    }
    response
}

/// Paints the soft radial glow behind the studio (`--body-glow`).
pub(super) fn body_glow(ui: &Ui, rect: Rect, glow: Color32) {
    let center = Pos2::new(rect.left() + rect.width() * 0.2, rect.top() - rect.height() * 0.1);
    let radii = Vec2::new(720.0, 360.0);
    let mut mesh = Mesh::default();
    let rings = 24;
    let segments = 64;
    mesh.colored_vertex(center, glow);
    for ring in 1..=rings {
        let t = ring as f32 / rings as f32;
        // Smoothstep keeps the falloff close to the CSS radial gradient.
        let alpha = 1.0 - t * t * (3.0 - 2.0 * t);
        let color = glow.gamma_multiply(alpha);
        for segment in 0..segments {
            let angle = segment as f32 / segments as f32 * std::f32::consts::TAU;
            mesh.colored_vertex(
                center + Vec2::new(angle.cos() * radii.x, angle.sin() * radii.y) * t,
                color,
            );
        }
    }
    for segment in 0..segments {
        let next = (segment + 1) % segments;
        mesh.add_triangle(0, 1 + segment, 1 + next);
    }
    for ring in 1..rings {
        let inner = 1 + (ring - 1) * segments;
        let outer = 1 + ring * segments;
        for segment in 0..segments {
            let next = (segment + 1) % segments;
            mesh.add_triangle(inner + segment, outer + segment, outer + next);
            mesh.add_triangle(inner + segment, outer + next, inner + next);
        }
    }
    ui.painter().with_clip_rect(rect).add(Shape::mesh(mesh));
}

/// `input[type=range]` with `accent-color`, as Chromium draws it.
pub(super) fn range(
    ui: &mut Ui,
    value: &mut f64,
    span: std::ops::RangeInclusive<f64>,
    width: f32,
    label: &str,
) -> Response {
    let palette = Palette::of(ui.ctx());
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::click_and_drag());
    let enabled = ui.is_enabled();
    let (min, max) = (*span.start(), *span.end());
    let track = Rect::from_center_size(rect.center(), Vec2::new(rect.width() - 16.0, 6.0));
    if enabled
        && (response.dragged() || response.clicked())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let t = ((pointer.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
        let next = min + (max - min) * f64::from(t);
        if (next - *value).abs() > f64::EPSILON {
            *value = next;
            response.mark_changed();
        }
    }
    if response.double_clicked() {
        response.mark_changed();
    }
    if enabled && response.has_focus() {
        lock_arrows(ui, &response, true);
        // Arrow keys move by a hundredth of the span, like the native range input.
        let step = (max - min) / 100.0;
        let delta = ui.input(|input| {
            f64::from(i8::from(input.key_pressed(egui::Key::ArrowRight)) - i8::from(input.key_pressed(egui::Key::ArrowLeft)))
        });
        if delta != 0.0 {
            *value = (*value + delta * step).clamp(min, max);
            response.mark_changed();
        }
    }
    response.widget_info(|| {
        let mut info = WidgetInfo::slider(enabled, *value, label);
        info.label = Some(label.to_owned());
        info
    });
    let t = if max > min { ((*value - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let x = egui::lerp(track.x_range(), t);
    let opacity = if enabled { 1.0 } else { 0.45 };
    let rest = if palette.light { rgb(0xd7dbe5) } else { rgb(0xefefef) };
    let painter = ui.painter();
    painter.rect_filled(track, CornerRadius::same(3), rest.gamma_multiply(opacity));
    painter.rect_filled(
        Rect::from_min_max(track.min, Pos2::new(x, track.max.y)),
        CornerRadius::same(3),
        palette.accent.gamma_multiply(opacity),
    );
    let hovered = response.hovered() || response.dragged();
    if response.has_focus() {
        painter.circle_filled(Pos2::new(x, track.center().y), 12.0, palette.accent.gamma_multiply(0.3));
    }
    painter.circle_filled(
        Pos2::new(x, track.center().y),
        8.0,
        if hovered { brighten(palette.accent) } else { palette.accent }.gamma_multiply(opacity),
    );
    response
}

/// Whether the pointer or an arrow key is held down, anywhere.
pub(super) fn holding(ui: &Ui) -> bool {
    ui.input(|input| input.pointer.any_down() || input.key_down(egui::Key::ArrowLeft) || input.key_down(egui::Key::ArrowRight))
}

/// Whether an edit of a slider still goes on: the pointer or an arrow key is held on it.
/// What it changed is saved once it ends.
pub(super) fn held(ui: &Ui, response: &Response) -> bool {
    response.dragged() || response.is_pointer_button_down_on() || response.has_focus() && holding(ui)
}

/// Ends the edit of a number field at a press elsewhere. A click takes the focus from it
/// anyway, but a drag does not, and what was typed would be applied after the drag.
fn leave_on_press(ui: &Ui, field: &Response) {
    if field.has_focus() && !field.hovered() && ui.input(|input| input.pointer.any_pressed()) {
        field.surrender_focus();
    }
}

/// A number field that keeps what is typed or dragged to itself (under `key`) and returns it
/// once the edit ends. Escape drops it.
pub(super) fn number(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, value: f64, field: impl FnOnce(egui::DragValue<'_>) -> egui::DragValue<'_>) -> Option<f64> {
    let key = egui::Id::unique(("number-field", key));
    let pass = ui.ctx().cumulative_pass_nr();
    // An edit whose field went away unfinished is not picked up again later.
    let draft = ui.data(|data| data.get_temp::<(f64, u64)>(key)).filter(|(_, seen)| pass.saturating_sub(*seen) <= 1);
    let mut shown = draft.map_or(value, |(draft, _)| draft);
    let response = ui.add(field(egui::DragValue::new(&mut shown)).clamp_existing_to_range(false));
    leave_on_press(ui, &response);
    if draft.is_none() && !response.changed() {
        return None;
    }
    if response.dragged() || response.has_focus() {
        ui.data_mut(|data| data.insert_temp(key, (shown, pass)));
        return None;
    }
    ui.data_mut(|data| data.remove::<(f64, u64)>(key));
    let cancelled = ui.input(|input| input.key_pressed(egui::Key::Escape));
    (!cancelled && (shown - value).abs() > 1e-6).then_some(shown)
}

/// Keyboard state of an open dropdown: the highlighted option, the search query
/// and the type-ahead buffer (`dropdown.js`).
#[derive(Clone, Default)]
struct SelectState {
    active: usize,
    query: String,
    typed: String,
    typed_at: f64,
    scroll: bool,
}

/// The `dub-select-button` dropdown with its listbox popup.
/// Keys like the original: ↑/↓/Enter/Space open it; ↑/↓, Home/End, Enter/Space,
/// Escape and Tab work inside; long lists get a search field, short ones type-ahead.
pub(super) fn select(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
    current: usize,
    options: &[String],
    width: Option<f32>,
) -> Option<usize> {
    let palette = Palette::of(ui.ctx());
    let text = options.get(current).cloned().unwrap_or_default();
    let font = FontId::proportional(12.0);
    let mut galley = ui.painter().layout_no_wrap(text.clone(), font.clone(), palette.text);
    let arrow = ui.painter().layout_no_wrap("⌄".into(), font.clone(), palette.text);
    let natural = galley.size().x + arrow.size().x + 12.0 + 20.0;
    let size = Vec2::new(width.unwrap_or(natural).max(40.0), 32.0);
    // A long choice is elided with an ellipsis and shown whole in the tooltip.
    let room = size.x - 20.0 - arrow.size().x - 8.0;
    let clipped = galley.size().x > room;
    if clipped {
        let mut job = egui::text::LayoutJob::single_section(
            text.clone(),
            egui::TextFormat { font_id: font.clone(), color: palette.text, ..Default::default() },
        );
        job.wrap = egui::text::TextWrapping { max_width: room.max(8.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        galley = ui.painter().layout_job(job);
    }
    let searchable = options.len() >= 10;
    let popup_id = egui::Id::unique(("dub-select", ui.scope_id(), id));
    let state_id = popup_id.with("keys");
    let was_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(egui::Role::ComboBox, enabled, label);
        info.current_text_value = Some(text.clone());
        info
    });
    let opacity = if enabled { 1.0 } else { 0.5 };
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(7),
        palette.panel.gamma_multiply(opacity),
        Stroke::new(1.0, if response.hovered() || was_open { palette.border_strong } else { palette.border }),
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(Vec2::new(10.0, 0.0));
    let clip = Rect::from_min_max(inner.min, Pos2::new(inner.right() - arrow.size().x - 8.0, inner.max.y));
    painter.with_clip_rect(clip).galley(
        Pos2::new(inner.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        palette.text.gamma_multiply(opacity),
    );
    ui.painter().galley(
        Pos2::new(inner.right() - arrow.size().x, rect.center().y - arrow.size().y / 2.0 - 3.0),
        arrow,
        palette.text.gamma_multiply(opacity),
    );
    focus_ring(ui, &response, rect, 7.0);
    let response = if clipped && !was_open { response.on_hover_text(&text) } else { response };

    let mut chosen = None;
    let mut state: SelectState = ui.data(|data| data.get_temp(state_id)).unwrap_or_default();
    if !was_open {
        state = SelectState { active: current.min(options.len().saturating_sub(1)), ..SelectState::default() };
    }
    let visible: Vec<usize> = (0..options.len())
        .filter(|&index| state.query.is_empty() || options[index].to_lowercase().contains(&state.query.to_lowercase()))
        .collect();
    // A search moves the highlight to its first result.
    if !visible.contains(&state.active)
        && let Some(first) = visible.first()
    {
        state.active = *first;
    }
    // Keys reach a focused dropdown, and an open one whichever way it was opened.
    if (response.has_focus() || was_open) && enabled {
        if response.has_focus() {
            lock_arrows(ui, &response, false);
        }
        let (down, up, home, end, tab, enter) = ui.input(|input| {
            (
                input.key_pressed(egui::Key::ArrowDown),
                input.key_pressed(egui::Key::ArrowUp),
                input.key_pressed(egui::Key::Home),
                input.key_pressed(egui::Key::End),
                input.key_pressed(egui::Key::Tab),
                input.key_pressed(egui::Key::Enter) || !searchable && input.key_pressed(egui::Key::Space),
            )
        });
        if !was_open {
            if down || up {
                egui::Popup::open_id(ui.ctx(), popup_id);
                state.scroll = true;
            }
        } else {
            let at = visible.iter().position(|&index| index == state.active);
            let last = visible.len().saturating_sub(1);
            let next = if home {
                Some(0)
            } else if end {
                Some(last)
            } else if down {
                Some(at.map_or(0, |at| if at >= last { 0 } else { at + 1 }))
            } else if up {
                Some(at.map_or(last, |at| if at == 0 { last } else { at - 1 }))
            } else {
                None
            };
            if let Some(next) = next.and_then(|next| visible.get(next)) {
                state.active = *next;
                state.scroll = true;
            }
            // Enter or Space on the focused button "clicks" it, which closes the popup.
            let pressed = if response.has_focus() { response.clicked() } else { enter && !searchable };
            if pressed && visible.contains(&state.active) {
                chosen = Some(state.active);
            }
            if tab {
                egui::Popup::close_id(ui.ctx(), popup_id);
            }
            if !searchable {
                let now = ui.input(|input| input.time);
                let typed: String = ui.input(|input| {
                    input
                        .events
                        .iter()
                        .filter_map(|event| match event {
                            egui::Event::Text(text) if text.trim() != "" => Some(text.to_lowercase()),
                            _ => None,
                        })
                        .collect()
                });
                if !typed.is_empty() {
                    if now - state.typed_at > 0.7 {
                        state.typed.clear();
                    }
                    state.typed += &typed;
                    state.typed_at = now;
                    if let Some(index) = (0..options.len()).find(|&index| options[index].to_lowercase().starts_with(&state.typed)) {
                        state.active = index;
                        state.scroll = true;
                    }
                }
            }
        }
    }
    let shown = egui::Popup::from_toggle_button_response(&response)
        .id(popup_id)
        .width(rect.width().max(180.0))
        .frame(
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.border_strong))
                .corner_radius(8)
                .inner_margin(5)
                .shadow(egui::Shadow {
                    offset: [0, 5],
                    blur: 20,
                    spread: 0,
                    color: Color32::from_black_alpha(51),
                }),
        )
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if searchable {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut state.query)
                        .hint_text(super::layout::Locale::of(ui.ctx()).tr("dropdown.search"))
                        .desired_width(f32::INFINITY)
                        .margin(Vec2::new(8.0, 5.0)),
                );
                if !was_open {
                    search.request_focus();
                }
                // Enter takes the focus from the field in the same frame.
                if (search.has_focus() || search.lost_focus()) && was_open && ui.input(|input| input.key_pressed(egui::Key::Enter)) && visible.contains(&state.active) {
                    chosen = Some(state.active);
                    ui.close();
                }
                if search.has_focus() {
                    ui.memory_mut(|memory| memory.set_focus_lock_filter(search.id, egui::EventFilter { vertical_arrows: true, ..Default::default() }));
                    let (down, up) = ui.input(|input| (input.key_pressed(egui::Key::ArrowDown), input.key_pressed(egui::Key::ArrowUp)));
                    let at = visible.iter().position(|&index| index == state.active);
                    let last = visible.len().saturating_sub(1);
                    if down || up {
                        let next = if down { at.map_or(0, |at| (at + 1).min(last)) } else { at.map_or(0, |at| at.saturating_sub(1)) };
                        if let Some(next) = visible.get(next) {
                            state.active = *next;
                            state.scroll = true;
                        }
                    }
                }
                ui.add_space(5.0);
            }
            egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                for &index in &visible {
                    let option = &options[index];
                    let selected = index == current;
                    let galley = ui.painter().layout(
                        option.clone(),
                        if selected { semibold(12.0) } else { FontId::proportional(12.0) },
                        palette.text,
                        ui.available_width() - 18.0,
                    );
                    let height = (galley.size().y + 14.0).max(30.0);
                    let (row, item) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
                    item.widget_info(|| WidgetInfo::selected(egui::Role::ListItem, true, selected, option));
                    if item.hovered() && ui.input(|input| input.pointer.delta() != Vec2::ZERO) {
                        state.active = index;
                    }
                    if index == state.active {
                        ui.painter().rect(
                            row,
                            CornerRadius::same(5),
                            palette.bg,
                            Stroke::new(1.0, palette.accent),
                            StrokeKind::Inside,
                        );
                        if state.scroll {
                            item.scroll_to_me(None);
                            state.scroll = false;
                        }
                    }
                    if selected {
                        ui.painter().rect_filled(
                            Rect::from_min_size(row.min, Vec2::new(3.0, row.height())),
                            CornerRadius::same(2),
                            palette.accent,
                        );
                    }
                    ui.painter().galley(
                        Pos2::new(row.left() + 9.0, row.center().y - galley.size().y / 2.0),
                        galley,
                        palette.text,
                    );
                    if item.clicked() {
                        chosen = Some(index);
                        ui.close();
                    }
                }
            });
        });
    if was_open {
        // Escape closed the list: it must not also close the dialog around it.
        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    if shown.is_some() {
        ui.data_mut(|data| data.insert_temp(state_id, state));
    } else {
        ui.data_mut(|data| data.remove::<SelectState>(state_id));
    }
    if chosen.is_some() {
        egui::Popup::close_id(ui.ctx(), popup_id);
    }
    chosen
}

/// A left-aligned label in a fixed-size slot (CSS text-overflow: ellipsis).
pub(super) fn label_in(ui: &mut Ui, size: impl Into<Vec2>, label: egui::Label) -> Response {
    ui.allocate_ui_with_layout(
        size.into(),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| ui.add(label),
    )
    .inner
}

/// `.switch-ui` toggle with its label on one row (knob first, like the original).
pub(super) fn toggle(ui: &mut Ui, value: &mut bool, label: &str, small: bool) -> Response {
    let palette = Palette::of(ui.ctx());
    let size = if small { Vec2::new(32.0, 18.0) } else { Vec2::new(40.0, 22.0) };
    let font = FontId::proportional(if small { 11.0 } else { 12.0 });
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, palette.text);
    let gap = 8.0;
    let total = Vec2::new(size.x + gap + galley.size().x, size.y.max(galley.size().y));
    let (rect, mut response) = ui.allocate_exact_size(total, Sense::click());
    let enabled = ui.is_enabled();
    if response.clicked() && enabled {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, enabled, *value, label));
    let opacity = if enabled { 1.0 } else { 0.5 };
    let knob = Rect::from_min_size(Pos2::new(rect.left(), rect.center().y - size.y / 2.0), size);
    let (fill, stroke) = if *value { (palette.accent, palette.accent) } else { (palette.control, palette.border_strong) };
    ui.painter().rect(knob, CornerRadius::same(99), fill.gamma_multiply(opacity), Stroke::new(1.0, stroke.gamma_multiply(opacity)), StrokeKind::Inside);
    focus_ring(ui, &response, knob, size.y / 2.0);
    let radius = (size.y - 6.0) / 2.0;
    let x = if *value { knob.right() - 3.0 - radius } else { knob.left() + 3.0 + radius };
    ui.painter().circle_filled(Pos2::new(x, knob.center().y), radius, Color32::WHITE.gamma_multiply(opacity));
    ui.painter().galley(
        Pos2::new(knob.right() + gap, rect.center().y - galley.size().y / 2.0),
        galley,
        palette.text.gamma_multiply(opacity),
    );
    response
}

/// A slider drawn in the theme: an accent fill up to a solid handle, then an editable value.
/// egui's own slider paints its handle with the control fill, which nearly vanishes on the
/// dark themes.
pub(super) fn slider<N: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    decimals: usize,
    suffix: &str,
) -> Response {
    slider_edit(ui, value, range, decimals, suffix).0
}

/// [`slider`], and whether the edit of its handle or of its number still goes on.
pub(super) fn slider_edit<N: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    decimals: usize,
    suffix: &str,
) -> (Response, bool) {
    let palette = Palette::of(ui.ctx());
    let (low, high) = (range.start().to_f64(), range.end().to_f64());
    let width = ui.spacing().slider_width.max(48.0);
    let height = ui.spacing().interact_size.y.max(22.0);
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
    let radius = 8.0;
    let rail = Rect::from_min_max(
        Pos2::new(rect.left() + radius, rect.center().y - 2.0),
        Pos2::new(rect.right() - radius, rect.center().y + 2.0),
    );
    let step = if N::INTEGRAL { 1.0 } else { ((high - low) / 100.0).max(f64::EPSILON) };
    let mut current = value.to_f64().clamp(low, high);
    let set = |current: &mut f64, target: f64| {
        let target = if N::INTEGRAL { target.round() } else { (target * 10f64.powi(decimals as i32)).round() / 10f64.powi(decimals as i32) };
        let target = target.clamp(low, high);
        let changed = target != *current;
        *current = target;
        changed
    };
    let mut changed = false;
    if ui.is_enabled() {
        if let Some(pointer) = response.interact_pointer_pos()
            && (response.dragged() || response.clicked())
        {
            let t = ((pointer.x - rail.left()) / rail.width().max(1.0)).clamp(0.0, 1.0) as f64;
            changed |= set(&mut current, low + t * (high - low));
        }
        if response.has_focus() {
            lock_arrows(ui, &response, true);
            let (left, right) = ui.input(|input| (input.key_pressed(egui::Key::ArrowLeft), input.key_pressed(egui::Key::ArrowRight)));
            if left {
                let target = current - step;
                changed |= set(&mut current, target);
            }
            if right {
                let target = current + step;
                changed |= set(&mut current, target);
            }
        }
    }
    if changed {
        *value = N::from_f64(current);
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let fade = |color: Color32| if enabled { color } else { color.gamma_multiply(0.45) };
        let t = if high > low { ((current - low) / (high - low)) as f32 } else { 0.0 };
        let x = egui::lerp(rail.left()..=rail.right(), t);
        let painter = ui.painter();
        painter.rect_filled(rail, 2.0, fade(palette.border_strong));
        painter.rect_filled(Rect::from_min_max(rail.min, Pos2::new(x, rail.max.y)), 2.0, fade(palette.accent));
        let active = response.hovered() || response.dragged() || response.has_focus();
        let center = Pos2::new(x, rect.center().y);
        if active && enabled {
            painter.circle_filled(center, radius + 4.0, palette.accent.gamma_multiply(0.25));
        }
        let handle = if palette.light { Color32::WHITE } else { Color32::from_rgb(244, 244, 248) };
        painter.circle(center, radius, fade(handle), Stroke::new(2.0, fade(palette.accent)));
    }
    response.widget_info(|| WidgetInfo::slider(ui.is_enabled(), current, ""));
    let mut edited = *value;
    let field = ui.add(
        egui::DragValue::new(&mut edited)
            .range(range)
            .fixed_decimals(if N::INTEGRAL { 0 } else { decimals })
            .suffix(suffix)
            .speed(step),
    );
    if field.changed() {
        *value = edited;
        response.mark_changed();
    }
    leave_on_press(ui, &field);
    let editing = held(ui, &response) || field.dragged() || field.has_focus();
    (response | field, editing)
}

#[cfg(test)]
pub(super) mod bench;
#[cfg(test)]
mod control_tests;
