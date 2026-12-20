//! Room chat completion. Byte ranges edit UTF-8 strings, egui cursors count characters.
use super::*;
use egui::text::{CCursor, CCursorRange};
use egui::{Key, Modifiers, TextEdit};

const LIMIT: usize = 500;
const ROW: f32 = 25.0;

pub(super) struct Picker {
    message: String,
    caret: usize,
    replace: std::ops::Range<usize>,
    prefix: String,
    selected: usize,
    completed: bool,
    dismissed: bool,
}

impl Picker {
    fn at(message: &str, caret: usize) -> Option<Self> {
        let end = message.char_indices().nth(caret).map_or(message.len(), |(byte, _)| byte);
        let before = &message[..end];
        let at = before.rfind('@')?;
        let word = |c: char| c.is_alphanumeric() || c == '_';
        if before[..at].ends_with(word) {
            return None; // Email address.
        }
        let start = at + 1;
        let prefix = before[start..].to_lowercase();
        let rest = &message[end..];
        let end = end + rest.find(|c| !word(c)).unwrap_or(rest.len());
        Some(Self {
            message: message.into(), caret, replace: start..end, prefix,
            selected: 0, completed: false, dismissed: false,
        })
    }

    fn candidates<'a>(&self, people: &'a [String], me: &str) -> Vec<&'a str> {
        let room = LIMIT.saturating_sub(self.message.chars().count() - self.message[self.replace.clone()].chars().count());
        let mut names: Vec<_> = people.iter().map(|s| s.trim())
            .filter(|name| !name.is_empty() && *name != me && name.chars().count() <= room)
            .filter(|name| name.to_lowercase().starts_with(&self.prefix))
            .collect();
        names.sort_by_cached_key(|s| s.to_lowercase());
        names.dedup();
        names
    }

    fn fill(&mut self, name: &str) -> CCursorRange {
        self.message.replace_range(self.replace.clone(), name);
        self.replace.end = self.replace.start + name.len();
        let end = self.replace.end;
        if end == self.message.len() && self.message.chars().count() < LIMIT {
            self.message.push(' ');
        }
        // Leave punctuation and any text after the cursor in place.
        let after = end + usize::from(self.message[end..].starts_with(' '));
        let cursor = CCursor::end_of_str(&self.message[..after]);
        self.caret = cursor.index.0;
        self.completed = true;
        CCursorRange::one(cursor)
    }
}

impl Studio {
    pub(super) fn chat_input(&mut self, ui: &mut Ui, width: f32, area: Rect) -> egui::Response {
        let id = egui::Id::unique("room-chat-input");
        let was_open = self.mentions.as_ref().is_some_and(|m| !m.dismissed) && ui.memory(|m| m.has_focus(id));
        let key = was_open.then(|| ui.input_mut(|input| {
            [Key::Escape, Key::ArrowDown, Key::ArrowUp, Key::Tab].into_iter()
                .find(|&k| input.consume_key(Modifiers::NONE, k))
                .map(|k| (k, false))
                .or_else(|| input.consume_key(Modifiers::SHIFT, Key::Tab).then_some((Key::Tab, true)))
        })).flatten();
        let input = ui.add_sized([width, 32.0],
            TextEdit::singleline(&mut self.message).id(id)
                .hint_text(self.prefs.locale.tr("chat.placeholder"))
                .char_limit(LIMIT).margin(Vec2::new(10.0, 7.0)),
        );
        let Some(mut state) = TextEdit::load_state(ui.ctx(), id) else { return input };
        let range = state.cursor.char_range().filter(|range| range.is_empty());
        let Some(range) = range else {
            self.mentions = None;
            return input;
        };
        let caret = range.primary.index.0;
        if self.mentions.as_ref().is_none_or(|m| m.caret != caret || m.message != self.message) {
            self.mentions = Picker::at(&self.message, caret);
        }
        let Some(menu) = self.mentions.as_mut() else { return input };
        let names = menu.candidates(&self.participants, self.prefs.name.trim());
        if names.is_empty() || !ui.is_enabled() {
            self.mentions = None;
            return input;
        }
        if matches!(key, Some((Key::Escape, _))) {
            menu.dismissed = true;
        }
        if menu.dismissed {
            return input;
        }
        let count = names.len();
        menu.selected = menu.selected.min(count - 1);
        let mut choose = false;
        match key {
            Some((Key::ArrowDown, _)) => {
                menu.selected = (menu.selected + 1) % count;
                menu.completed = false;
            }
            Some((Key::ArrowUp, _)) => {
                menu.selected = (menu.selected + count - 1) % count;
                menu.completed = false;
            }
            Some((Key::Tab, back)) => {
                if back || menu.completed {
                    menu.selected = (menu.selected + if back { count - 1 } else { 1 }) % count;
                }
                choose = true;
            }
            _ => {}
        }
        let rows = count.min(5).min(((area.height() - 22.0) / ROW).floor().max(1.0) as usize);
        let first = menu.selected.saturating_sub(rows / 2).min(count - rows);
        let mut rect = area;
        rect.min.y = rect.bottom() - ROW * rows as f32 - 22.0;
        // Keep the list alive between mouse-down and mouse-up. TextEdit loses
        // focus on an outside click, so return it after the click completes.
        let picking = ui.input(|i| i.pointer.interact_pos().is_some_and(|pos| rect.contains(pos))
            && (i.pointer.primary_down() || i.pointer.primary_released()));
        if !input.has_focus() && !picking {
            self.mentions = None;
            return input;
        }
        let palette = self.prefs.theme.palette();
        let painter = ui.painter_at(rect);
        painter.rect(rect, 6, palette.raised, Stroke::new(1.0, palette.border), egui::StrokeKind::Inside);
        for (index, name) in names.iter().enumerate().skip(first).take(rows) {
            let top = rect.top() + (index - first) as f32 * ROW;
            let row = Rect::from_min_size(Pos2::new(rect.left(), top), Vec2::new(rect.width(), ROW)).shrink(2.0);
            let response = ui.interact(row, id.with(*name), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.hovered() || index == menu.selected {
                painter.rect_filled(row, 4, palette.accent_soft);
            }
            painter.with_clip_rect(row).text(row.left_center() + Vec2::new(7.0, 0.0), egui::Align2::LEFT_CENTER,
                format!("@{name}"), FontId::proportional(12.0), palette.text);
            if response.clicked() {
                menu.selected = index;
                menu.dismissed = true;
                choose = true;
            }
        }
        let hint = format!("{}   {}/{}", self.prefs.locale.tr("chat.mentionHint"), menu.selected + 1, count);
        painter.text(rect.left_bottom() + Vec2::new(8.0, -11.0), egui::Align2::LEFT_CENTER, hint, FontId::proportional(10.0), palette.secondary);
        if choose {
            state.cursor.set_char_range(Some(menu.fill(names[menu.selected])));
            self.message.clone_from(&menu.message);
            state.store(ui.ctx(), id);
            menu.dismissed |= count == 1;
            input.request_focus();
            ui.ctx().request_repaint();
        }
        if !menu.dismissed {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter {
                tab: true, escape: true, horizontal_arrows: true, vertical_arrows: true,
            }));
        }
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_ui_mentions_utf8_boundaries_and_chat_limit() {
        assert!(Picker::at("abc@an", 6).is_none());
        let mut menu = Picker::at("🎬 @Ан, привет", 5).unwrap();
        assert_eq!(menu.fill("Анна Ли").primary.index.0, 10);
        assert_eq!(menu.message, "🎬 @Анна Ли, привет");
        let names = ["Аня".to_owned(), "Анна Ли".to_owned()];
        let mut menu = Picker::at(&format!("{} @А", "я".repeat(495)), 498).unwrap();
        assert_eq!(menu.candidates(&names, ""), vec!["Аня"]);
        menu.fill("Аня");
        assert_eq!(menu.message.chars().count(), LIMIT);
    }
}
