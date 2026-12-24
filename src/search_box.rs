//! Launcher search field and the two visible ways into prefix modes.
use super::{Prefix, pal, truncate_chars};
use eframe::egui::{
    self, FontId, RichText,
    text::{CCursor, CCursorRange},
};

const BUTTON_WIDTH: f32 = 72.0;

fn mode_button(ui: &mut egui::Ui, mode: Prefix, label: &str) -> egui::Response {
    let p = pal();
    let button = egui::Button::new((
        RichText::new(mode.ch()).size(15.0).color(p.accent),
        RichText::new(label).size(13.0).color(p.text_dim),
    ))
    .gap(5.0)
    .min_size(egui::vec2(BUTTON_WIDTH, 26.0))
    .corner_radius(6)
    .truncate();
    ui.add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

// Keep the caret after the prefix (or the entire carried-over query). In
// particular the old cursor may be at zero or span a selection.
fn activate(input: &mut String, edit: &egui::Response, mode: Prefix) {
    input.insert(0, mode.ch());
    let mut state = egui::TextEdit::load_state(&edit.ctx, edit.id).unwrap_or_default();
    let end = CCursor::new(input.chars().count());
    state.cursor.set_char_range(Some(CCursorRange::one(end)));
    state.store(&edit.ctx, edit.id);
    edit.request_focus();
    edit.ctx.request_repaint();
}

pub(super) fn show(ui: &mut egui::Ui, input: &mut String) -> egui::Response {
    ui.horizontal(|ui| {
        let empty = input.is_empty();
        let mut width = ui.available_width();
        if empty {
            width -= 2.0 * (BUTTON_WIDTH + ui.spacing().item_spacing.x);
        }
        let output = egui::TextEdit::singleline(input)
            .id_salt("launcher-query")
            .font(FontId::proportional(22.0))
            .hint_text(RichText::new("搜索应用、拼音，或直接按 1-8 启动…").size(20.0))
            .desired_width(width)
            // Tab walks the list and Esc clears the query without losing focus.
            .event_filter(egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: true,
                tab: true,
                escape: true,
                ..Default::default()
            })
            .frame(egui::Frame::default())
            .show(ui);
        let mut edit = output.response.response;
        if empty && input.is_empty() {
            let p = pal();
            let widgets = &mut ui.visuals_mut().widgets;
            widgets.inactive.weak_bg_fill = p.chip_bg;
            widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.grip);
            widgets.hovered.weak_bg_fill = p.selected_bg;
            widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.accent);
            for (mode, label, tip) in [
                (Prefix::Files, "文件", "输入 @报告 搜索本机文件和文件夹"),
                (Prefix::Calc, "计算", "输入 =128*36 计算结果"),
            ] {
                if mode_button(ui, mode, label).on_hover_text(tip).clicked() {
                    activate(input, &edit, mode);
                    edit.mark_changed();
                }
            }
        } else if let Some(mode) = Prefix::of(input)
            && mode.strip(input).is_empty()
        {
            // TextEdit's own placeholder disappears after one character. Paint
            // the example past the caret so it never becomes editable text.
            let hint = match mode {
                Prefix::Files => "输入文件名或文件夹名称…",
                Prefix::Calc => "输入算式，例如 128*36",
                Prefix::RowSelector => unreachable!(),
            };
            // The text clip rect only spans the typed glyphs in egui 0.36.
            let pos = egui::pos2(
                output.galley_pos.x + output.galley.size().x + 8.0,
                edit.rect.center().y,
            );
            ui.painter_at(edit.rect).text(
                pos,
                egui::Align2::LEFT_CENTER,
                hint,
                FontId::proportional(20.0),
                pal().text_dim,
            );
        }
        edit
    })
    .inner
}

/// Only offered for an unmatched launcher query. Enter still creates an item.
pub(super) fn offer_files(ui: &mut egui::Ui, input: &mut String, edit: &egui::Response) -> bool {
    let query = input.trim();
    if query.is_empty() || Prefix::of(query).is_some() {
        return false;
    }
    ui.label(
        RichText::new("未找到匹配的快捷项 · 按 Enter 新建")
            .size(13.0)
            .color(pal().text_dim),
    );
    ui.add_space(4.0);
    let label = format!("搜索本机文件「{}」  Ctrl+F", truncate_chars(query, 24));
    if mode_button(ui, Prefix::Files, &label).clicked()
        || ui.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::F))
    {
        activate(input, edit, Prefix::Files);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, Rect, pos2, vec2};

    // Drive the real widgets without taking over the desktop or opening a file.
    fn frame(ctx: &egui::Context, input: &mut String, events: Vec<Event>) -> egui::Response {
        let mut result = None;
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(644.0, 200.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| {
            let edit = show(ui, input);
            offer_files(ui, input, &edit);
            result = Some(edit);
        });
        output.textures_delta.clear();
        result.unwrap()
    }

    fn click(pos: egui::Pos2) -> Vec<Event> {
        let button = |pressed| Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        vec![Event::PointerMoved(pos), button(true), button(false)]
    }

    #[test]
    fn mode_buttons_focus_the_field_and_give_back_their_width() {
        for (button, prefix, text) in [(0, "@", "报告2026"), (1, "=", "128*36")] {
            let ctx = egui::Context::default();
            let mut input = String::new();
            let idle = frame(&ctx, &mut input, vec![]);
            let pos = idle.rect.right_center() + vec2(44.0 + button as f32 * 80.0, 0.0);
            let edit = frame(&ctx, &mut input, click(pos));
            assert_eq!(input, prefix);
            assert!(edit.changed() && edit.has_focus());
            let full = frame(&ctx, &mut input, vec![Event::Text(text.into())]);
            assert_eq!(input, format!("{prefix}{text}"));
            assert!(full.rect.width() >= idle.rect.width() + 2.0 * BUTTON_WIDTH);
            assert_eq!(full.rect.height(), idle.rect.height());
            input.clear();
            let restored = frame(&ctx, &mut input, vec![]);
            assert_eq!(restored.rect, idle.rect);
        }
    }

    #[test]
    fn unmatched_query_survives_click_and_ctrl_f_in_full() {
        let shortcut = Event::Key {
            key: egui::Key::F,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::CTRL,
        };
        for mouse in [false, true] {
            let ctx = egui::Context::default();
            let query = "年度总结".repeat(10);
            let mut input = query.clone();
            let edit = frame(&ctx, &mut input, vec![]);
            edit.request_focus();
            let events = if mouse {
                click(edit.rect.left_bottom() + vec2(50.0, 40.0))
            } else {
                vec![shortcut.clone()]
            };
            frame(&ctx, &mut input, events);
            assert_eq!(input, format!("@{query}"));
            frame(&ctx, &mut input, vec![Event::Text("2".into())]);
            assert_eq!(input, format!("@{query}2"));
        }
    }
}
