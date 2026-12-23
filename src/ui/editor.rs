use crate::ui::forms::{AddForm, AddOrigin, Toast, action_command};
use crate::ui::rows::truncate_chars;
use crate::ui::theme::pal;
use crate::window::hide_window;
use crate::{
    Action, Duration, Effect, FontId, Health, Item, Key, MxRunApp, RichText, discover, egui,
    integrate, log_line, repair,
};

impl MxRunApp {
    // ---------- add / edit card ----------

    /// Open the card for a batch of paths (right-click, 发送到, `MxRun.exe "…"`).
    pub(crate) fn open_add(&mut self, mut paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        paths.retain(|p| !p.trim().is_empty());
        if paths.is_empty() {
            return;
        }
        let first = paths.remove(0);
        log_line(&format!(
            "add: open for {:?} (queue={})",
            first,
            paths.len()
        ));
        self.add = Some(AddForm::from_path(&first, paths));
        self.want_focus = true;
    }

    /// Open the card on the selected item (F2).
    pub(crate) fn open_edit(&mut self) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
            return;
        };
        let item = self.row(sc.idx).item.clone();
        match AddForm::from_item(item) {
            Some(form) => {
                log_line(&format!("edit: open for {:?}", form.title));
                self.add = Some(form);
            }
            // Builtin verbs, clipboard copies and reveals have no command line
            // to edit — say so instead of showing an empty box.
            None => {
                self.status = format!(
                    "「{}」是内建动作，暂时不能在界面里编辑",
                    self.row(sc.idx).item.title
                );
            }
        }
    }

    /// Take over any paths another process handed us.
    pub(crate) fn receive_pending_adds(&mut self, ctx: &egui::Context) {
        let incoming: Vec<String> = match self.requests.paths.lock() {
            Ok(mut queue) => std::mem::take(&mut *queue),
            Err(_) => return,
        };
        if incoming.is_empty() {
            return;
        }
        let opened = self.add.is_none();
        match self.add.as_mut() {
            // Already showing a card: queue behind it rather than losing them.
            Some(form) => form.queue.extend(incoming),
            None => self.open_add(incoming),
        }
        // Debug hook (`MXRUN_SELFTEST_ADD=1`): confirm the card without a
        // keyboard. This is the only way to verify the whole right-click path
        // (hand-off → card → database) from a script — keys cannot be delivered
        // to the window (CLAUDE.md pitfall 3).
        if opened {
            self.selftest_confirm_add(ctx);
        }
    }

    /// Walk the card through "press Enter" without a keyboard
    /// (`MXRUN_SELFTEST_ADD=1`). Twice, because that is what a human does: the
    /// first Enter on a colliding keyword only warns, the second replaces.
    pub(crate) fn selftest_confirm_add(&mut self, ctx: &egui::Context) {
        if std::env::var("MXRUN_SELFTEST_ADD").is_err() || self.add.is_none() {
            return;
        }
        for attempt in 1..=2 {
            log_line(&format!(
                "selftest: confirming the add card (attempt {attempt})"
            ));
            self.confirm_add(ctx);
            match self.add.as_ref() {
                Some(form) => log_line(&format!("selftest: card still open: {}", form.error)),
                None => break,
            }
        }
        log_line(&format!("selftest: after add status={:?}", self.status));
    }

    /// Enter on the card: create the item, or save the edit.
    pub(crate) fn confirm_add(&mut self, ctx: &egui::Context) {
        // Snapshot the card first: deciding whether the keyword collides needs
        // `&self`, and holding the `&mut self.add` borrow across that call is
        // exactly the kind of aliasing Rust refuses (correctly).
        let Some(form) = self.add.as_ref() else {
            return;
        };
        let keyword = form.keyword.trim().to_string();
        let mut title = form.title.trim().to_string();
        let command = form.command.trim().to_string();
        let editing = form.editing.clone();
        let source_path = form.source_path.clone();
        let overwrite_asked = form.overwrite_asked;

        // AltRun refused an empty keyword or command line by silently turning
        // the row into a blank separator; here it is simply refused
        // (docs/AltRun交互规格.md §11, "两个坑别照抄" ①).
        if keyword.is_empty() || command.is_empty() {
            self.set_add_error("关键字和命令行都不能为空");
            return;
        }
        if title.is_empty() {
            title = keyword.clone();
        }

        // Colliding keyword: warn once, replace on the second Enter. AltRun
        // asked with a modal; this is the same question without the modal.
        let editing_id = editing.as_ref().map(|i| i.id.clone());
        let clash = self.find_by_keyword(&keyword, editing_id.as_deref());
        if let Some(other) = clash.clone() {
            if !overwrite_asked {
                self.set_add_error(&format!(
                    "关键字「{keyword}」已被「{}」使用 —— 再按一次回车将覆盖它",
                    other.title
                ));
                if let Some(form) = self.add.as_mut() {
                    form.overwrite_asked = true;
                }
                return;
            }
        }

        // What gets written: the edited item, the collided item, or a new one.
        let Some(mut item) = editing
            .clone()
            .or_else(|| clash.clone())
            .or_else(|| Some(integrate::item_from_path(&source_path)))
        else {
            return;
        };
        let verb = if editing.is_some() {
            "updated"
        } else if clash.is_some() {
            "replaced"
        } else {
            "created"
        };

        let customized = discover::is_shortcut_provider(&item.source.provider)
            && item.default_action().and_then(action_command) != Some(command.as_str());
        if customized {
            item.health = Health::Unknown;
        }
        item.title = title;
        if item.keywords.is_empty() {
            item.keywords.push(keyword.clone());
        } else {
            // Only the first trigger word is on the card; the rest (imported
            // rows can carry several) are left alone.
            item.keywords[0] = keyword.clone();
        }
        if let Some(action) = item.actions.first_mut() {
            match &mut action.effect {
                Effect::Open { target } => *target = command.clone(),
                Effect::Run { line } => *line = command.clone(),
                _ => {
                    // Nothing to edit in a builtin verb: store the text as a
                    // plain "open" action instead.
                    action.effect = Effect::Open {
                        target: command.clone(),
                    };
                }
            }
        } else {
            item.actions = vec![Action::open(&command)];
        }

        // `upsert_from_source` keeps the id (and with it the launch count) when
        // the same source comes back; an edited row keeps its own id outright.
        //
        // Adding something on purpose also lifts an earlier tombstone: "delete"
        // means "do not bring this back by yourself", not "never again".
        self.store
            .clear_deleted(&item.source.provider, &item.source.external_id);
        let saved = if item.source.external_id.is_empty() {
            self.store
                .upsert_item(&item)
                .map(|()| Some(item.id.clone()))
        } else {
            self.store.upsert_from_source(item)
        };
        match saved {
            Ok(Some(id)) => {
                if customized {
                    self.store.set_meta(&repair::custom_key(&id), "1");
                }
                log_line(&format!(
                    "add: {verb} {keyword:?} -> {}",
                    truncate_chars(&command, 120)
                ));
                self.status = match verb {
                    "updated" => format!("已保存：{keyword}"),
                    "replaced" => format!("已覆盖：{keyword}"),
                    _ => format!("已添加：{keyword}"),
                };
                self.finish_add(ctx);
            }
            // Cannot happen: the tombstone was cleared just above. Say so
            // rather than closing the card as if it had saved something.
            Ok(None) => {
                log_line("add: refused by a tombstone that should have been cleared");
                self.set_add_error("这条之前被删过，仍处于删除状态");
            }
            Err(e) => {
                log_line(&format!("add: failed: {e}"));
                self.set_add_error(&format!("保存失败：{e}"));
            }
        }
    }

    fn set_add_error(&mut self, message: &str) {
        if let Some(form) = self.add.as_mut() {
            form.error = message.to_string();
        }
    }

    /// Leave the card: next queued path, or close according to where it came
    /// from.
    pub(crate) fn finish_add(&mut self, ctx: &egui::Context) {
        let origin = self.add.as_ref().map(|f| f.origin);
        // Multi-file right-click: the rest of the batch follows the same card.
        if let Some(form) = self.add.as_mut() {
            if !form.queue.is_empty() {
                let next = form.queue.remove(0);
                let rest = std::mem::take(&mut form.queue);
                self.add = Some(AddForm::from_path(&next, rest));
                self.want_focus = true;
                return;
            }
        }
        self.add = None;
        // The list changed: rebuild so the new item is searchable right away
        // (AltRun reloaded its list for the same reason).
        self.rebuild_index(ctx);
        self.refresh_search();
        if self.manager.active {
            self.check_targets(ctx);
        }
        match origin {
            Some(AddOrigin::External) => {
                // Nothing usually stays on screen: the user was in Explorer,
                // not here. The exception is the one case where something *does*
                // stay behind — this process, which the add request itself
                // started and which now sits in the tray with the hotkey
                // registered. Say so, once, then get out of the way.
                if self.cold_start_add && !self.add_note_shown {
                    self.add_note_shown = true;
                    log_line("add: noting that the launcher stays resident");
                    self.toast = Some(Toast {
                        until: std::time::Instant::now() + Duration::from_millis(2600),
                        title: self.status.clone(),
                        body: format!(
                            "MxRun 已在托盘运行（{} 呼出 · 右键托盘图标可退出）",
                            self.hotkey_str
                        ),
                    });
                    self.want_focus = false;
                    self.apply_window_size(ctx);
                } else {
                    log_line("add: done, hiding");
                    self.apply_window_size(ctx);
                    hide_window(ctx);
                }
            }
            Some(AddOrigin::Launcher) | None => {
                self.apply_window_size(ctx);
                self.want_focus = true;
            }
        }
    }

    pub(crate) fn cancel_add(&mut self, ctx: &egui::Context) {
        let origin = self.add.as_ref().map(|f| f.origin);
        let queued = self.add.as_ref().map(|f| f.queue.len()).unwrap_or(0);
        log_line(&format!("add: cancelled (queued={queued})"));
        self.add = None;
        match origin {
            Some(AddOrigin::External) => {
                self.apply_window_size(ctx);
                hide_window(ctx);
            }
            _ => {
                self.apply_window_size(ctx);
                self.want_focus = true;
                self.reset_status();
            }
        }
    }

    /// The first item (other than `except_id`) that already answers to
    /// `keyword`.
    fn find_by_keyword(&self, keyword: &str, except_id: Option<&str>) -> Option<Item> {
        let kw = keyword.to_lowercase();
        self.items
            .iter()
            .find(|i| {
                i.keywords_lower.iter().any(|k| *k == kw) && Some(i.item.id.as_str()) != except_id
            })
            .map(|i| i.item.clone())
    }

    /// Keys while the add / edit card is open.
    ///
    /// Returns true when the card is done with this frame. Space is not
    /// consumed (it is text here), and Tab/Shift+Tab are left to egui, which
    /// already moves focus between the fields.
    pub(crate) fn handle_add_keys(&mut self, ctx: &egui::Context) -> bool {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.cancel_add(ctx);
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
            self.confirm_add(ctx);
            return true;
        }
        false
    }

    /// The first-run question: MxRun has never been registered on this machine.
    /// A card rather than a system dialog: it uses the app's own language, and
    /// Esc ("不用了") is as easy to reach as Enter.
    pub(crate) fn render_integration_ask(&mut self, ui: &mut egui::Ui) {
        let mut answer: Option<bool> = None;
        ui.add_space(10.0);
        ui.label(RichText::new("要把 MxRun 加进右键菜单吗？").size(19.0));
        ui.add_space(10.0);
        for line in [
            "· 右键 → 发送到 → MxRun",
            "· 文件 / 文件夹右键 → 用 MxRun 添加(&M)",
            "",
            "加进去之后，右键只会弹一张小卡片（关键字、名称、命令行已预填），",
            "主窗口不会跳出来打扰你。写在 HKCU 下，不需要管理员权限，",
            "随时能在设置里移除。",
        ] {
            ui.label(RichText::new(line).size(13.0).color(if line.is_empty() {
                pal().text_faint
            } else {
                pal().text_dim
            }));
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
            ui.horizontal(|ui| {
                if ui.button(RichText::new("加入").size(14.0)).clicked() {
                    answer = Some(true);
                }
                if ui.button(RichText::new("不用了").size(14.0)).clicked() {
                    answer = Some(false);
                }
            });
        });
        if let Some(yes) = answer {
            let ctx = ui.ctx().clone();
            self.answer_integration(&ctx, yes);
        }
    }

    /// The add / edit card. Three fields, the buttons, and a line saying what
    /// is going to happen.
    pub(crate) fn render_add(&mut self, ui: &mut egui::Ui) {
        // Split the borrows: the closures need the form and the focus flag.
        let want_focus = &mut self.want_focus;
        let Some(form) = self.add.as_mut() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;

        ui.horizontal(|ui| {
            ui.heading(RichText::new(form.heading()).size(19.0));
            if form.queue.len() > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("还有 {} 个待添加", form.queue.len()))
                            .size(12.0)
                            .color(pal().text_dim),
                    );
                });
            }
        });
        ui.add_space(10.0);

        egui::Grid::new("mxrun-add-fields")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
                    ui.add(
                        egui::TextEdit::singleline(text)
                            .font(FontId::proportional(15.0))
                            .hint_text(hint)
                            .desired_width(408.0),
                    )
                };
                ui.label(RichText::new("关键字").size(14.0));
                let keyword = field(ui, &mut form.keyword, "输入什么能搜到它");
                if *want_focus {
                    keyword.request_focus();
                    *want_focus = false;
                }
                // Editing the keyword after a collision warning means the user
                // is fixing it, not confirming the overwrite.
                if keyword.changed() {
                    form.overwrite_asked = false;
                    form.error.clear();
                }
                ui.end_row();

                ui.label(RichText::new("名称").size(14.0));
                let title = field(ui, &mut form.title, "列表里显示的名字");
                if title.changed() {
                    form.error.clear();
                }
                ui.end_row();

                ui.label(RichText::new("命令行").size(14.0));
                let command = field(ui, &mut form.command, "要打开或运行什么");
                if command.changed() {
                    form.error.clear();
                }
                ui.end_row();
            });

        ui.add_space(8.0);
        // What the card is about. For a right-click add the source path is the
        // context the user just came from.
        let note = if form.is_editing() {
            "回车保存 · Esc 取消 · Tab 换行".to_string()
        } else if form.source_path.is_empty() {
            "回车添加 · Esc 取消".to_string()
        } else {
            format!(
                "来自 {} · 回车添加 · Esc 取消",
                truncate_chars(&form.source_path, 46)
            )
        };
        ui.label(RichText::new(note).size(11.0).color(pal().text_faint));
        if !form.error.is_empty() {
            ui.label(RichText::new(&form.error).size(12.0).color(pal().accent));
        }

        // Buttons, flush right (Enter/Esc do the same thing).
        ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
            ui.horizontal(|ui| {
                if ui
                    .button(RichText::new(form.confirm_label()).size(14.0))
                    .clicked()
                {
                    confirm = true;
                }
                if ui.button(RichText::new("取消").size(14.0)).clicked() {
                    cancel = true;
                }
            });
        });

        // The borrow of `form` ends here, so the store work can run.
        if confirm {
            let ctx = ui.ctx().clone();
            self.confirm_add(&ctx);
        } else if cancel {
            let ctx = ui.ctx().clone();
            self.cancel_add(&ctx);
        }
    }
}
