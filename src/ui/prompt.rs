use crate::ui::forms::Prompt;
use crate::ui::rows::truncate_chars;
use crate::ui::theme::pal;
use crate::{
    Action, Color32, FontId, Item, Key, MAX_ROWS, MxRunApp, PARAM_HISTORY_LIMIT, RichText, egui,
    log_line,
};

impl MxRunApp {
    /// Open the parameter prompt for an item (`NeedsInput` came back from the
    /// executor). AltRun's `frmParam`, inline.
    pub(crate) fn open_prompt(&mut self, item: Item, action: Action) {
        let history = self.store.param_history(&item.id, PARAM_HISTORY_LIMIT);
        log_line(&format!(
            "prompt: open for {:?} (history={})",
            item.title,
            history.len()
        ));
        self.prompt = Some(Prompt::new(item, action, history));
        // The top box is now the parameter field: take the keys.
        self.want_focus = true;
    }

    /// Enter in the parameter field: run the command with what was picked.
    pub(crate) fn finish_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let value = prompt.value();
        if value.is_empty() {
            // Nothing typed: ask again instead of running `cmd /k ` (AltRun's
            // dialog refused too).
            self.status = prompt.empty_hint().to_string();
            self.prompt = Some(prompt);
            self.want_focus = true;
            return;
        }

        self.launch_item(ctx, prompt.item.clone(), Some(prompt), false);
    }

    /// Keys while the parameter prompt is open.
    /// Every key handled here is *consumed* so the text box never sees it:
    /// Enter would otherwise surrender focus, and Esc would revert the text
    /// behind our back. Returns true when the prompt is done with this frame
    /// (the caller stops rendering, exactly like Enter on a result row).
    pub(crate) fn handle_prompt_keys(&mut self, ctx: &egui::Context) -> bool {
        // Esc, two stages (same shape as the main box and AltRun's dialog):
        // clear what was typed first, leave the prompt only when it is empty.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            if self.prompt.as_ref().is_some_and(|p| p.text.is_empty()) {
                log_line("prompt: cancelled");
                self.prompt = None;
                self.reset_status();
                self.want_focus = true;
            } else if let Some(p) = self.prompt.as_mut() {
                p.text.clear();
                p.refilter();
            }
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
            self.finish_prompt(ctx);
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)) {
            if let Some(p) = self.prompt.as_mut() {
                p.move_cursor(1);
            }
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)) {
            if let Some(p) = self.prompt.as_mut() {
                p.move_cursor(-1);
            }
        }
        // Delete removes the highlighted history entry, permanently. Only when a
        // row is highlighted: otherwise Delete belongs to the text field (it is
        // "delete the character", and stealing it would be a bug).
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
            let doomed = self.prompt.as_ref().and_then(|p| {
                let row = p.cursor?;
                p.suggestions.get(row).map(|h| p.history[*h].0.clone())
            });
            if let Some(value) = doomed {
                if let Some(p) = self.prompt.as_mut() {
                    let id = p.item.id.clone();
                    self.store.remove_param(&id, &value);
                    p.history.retain(|(v, _)| v != &value);
                    // `suggestions` indexes into `history`, so recompute rather
                    // than patch: a stale index would panic on the next frame.
                    p.refilter();
                    p.cursor = None;
                }
                log_line("prompt: history entry removed");
                self.status = "已从历史参数中删除该条".to_string();
            }
        }
        // Space is deliberately *not* consumed here: unlike the main box (where
        // it means "run the selected item"), inside a parameter it is just a
        // space.
        false
    }

    /// The parameter prompt, drawn where the search box and the command list
    /// normally are: a chip naming the command, the parameter field, and what
    /// this item was given before.
    pub(crate) fn render_prompt(&mut self, ui: &mut egui::Ui) {
        // Split the borrows up front: the closures below need the prompt and
        // the focus flag at once, and nothing else from `self`.
        let want_focus = &mut self.want_focus;
        let prompt = self.prompt.as_mut().expect("caller checked");

        let accent = pal().accent;

        // --- top box: "which command is asking" + what was typed ---
        ui.horizontal(|ui| {
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(255, 190, 80, 26))
                .corner_radius(egui::CornerRadius::same(7))
                .inner_margin(egui::Margin::symmetric(9, 4))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} {}",
                            prompt.action.effect.icon(),
                            truncate_chars(&prompt.item.title, 24)
                        ))
                        .size(14.0)
                        .color(accent),
                    );
                });
            let edit = egui::TextEdit::singleline(&mut prompt.text)
                .font(FontId::proportional(20.0))
                .hint_text(if prompt.run_line {
                    "输入要运行的命令…"
                } else {
                    "输入参数…"
                })
                .desired_width(f32::INFINITY)
                .frame(egui::Frame::default());
            let resp = ui.add(edit);
            if *want_focus {
                resp.request_focus();
                *want_focus = false;
            }
            if resp.changed() {
                prompt.refilter();
            }
        });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        // --- suggestion list: the parameters used with this item before ---
        let mut picked: Option<usize> = None;
        if prompt.suggestions.is_empty() {
            let msg = if prompt.history.is_empty() {
                "还没有历史参数 · 输入后回车即可"
            } else {
                "没有匹配的历史参数"
            };
            ui.label(RichText::new(msg).size(13.0).color(pal().text_dim));
        }
        for row in 0..prompt.suggestions.len().min(MAX_ROWS) {
            let h = prompt.suggestions[row];
            let value = prompt.history[h].0.clone();
            let uses = prompt.history[h].1;
            let selected = prompt.cursor == Some(row);
            let frame = egui::Frame::new()
                .fill(if selected {
                    Color32::from_rgba_unmultiplied(255, 190, 80, 30)
                } else {
                    Color32::TRANSPARENT
                })
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 5));
            let inner = frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(truncate_chars(&value, 60))
                            .size(14.0)
                            .color(if selected { accent } else { pal().text }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("用过 {uses} 次"))
                                .size(11.0)
                                .color(pal().text_faint),
                        );
                    });
                });
            });
            let resp = ui.interact(
                inner.response.rect,
                ui.id().with(("prompt-row", row)),
                egui::Sense::click(),
            );
            // Hover *tints*, it does not move the highlight — same rule as the
            // candidate rows (the user hit this on 2026-09-19: `↑↓` stopped
            // working because the mouse happened to rest over the list). Only a
            // click fills the field.
            if resp.hovered() && !selected {
                ui.painter().rect_filled(
                    inner.response.rect,
                    egui::CornerRadius::same(8),
                    pal().hover_bg,
                );
            }
            if resp.clicked() {
                picked = Some(row);
            }
        }
        // A click fills the field instead of running straight away — a stored
        // parameter is often the right one only *after* an edit, and filling is
        // what AltRun's combobox did.
        if let Some(row) = picked {
            let h = prompt.suggestions[row];
            prompt.text = prompt.history[h].0.clone();
            prompt.cursor = Some(row);
            *want_focus = true;
        }

        // --- hint line (this is the status bar while a prompt is open) ---
        let hint = if prompt.cursor.is_some() {
            format!(
                "回车执行「{}」 · Esc 返回",
                truncate_chars(&prompt.value(), 40)
            )
        } else if prompt.history.is_empty() {
            "回车执行 · Esc 返回".to_string()
        } else {
            "↑↓ 选历史参数 · 回车执行 · Esc 返回".to_string()
        };
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(RichText::new(hint).size(11.0).color(pal().text_faint));
        });
    }
}
