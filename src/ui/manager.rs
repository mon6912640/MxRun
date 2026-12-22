use crate::health::{head_token_resolves, health_of};
use crate::input::Prefix;
use crate::search::SourceFilter;
use crate::ui::rows::{
    MenuAction, RowKind, deleted_when, launch_label, row_detail, row_menu_ui, truncate_chars,
};
use crate::ui::theme::pal;
use crate::window::{drag_window, main_hwnd};
use crate::{Color32, Effect, FontId, Health, Item, Key, MxRunApp, RichText, egui, exec, log_line};

impl MxRunApp {
    /// Re-check every item's target and remember what changed.
    ///
    /// Runs when the manager opens and after a scan — both are user-initiated or
    /// already off the hot path. Cost is one `stat` per item (~1 ms at 170), which
    /// is why it is not run per frame.
    pub(crate) fn refresh_health(&mut self) {
        let started = std::time::Instant::now();
        let mut broken = 0usize;
        let mut changed: Vec<Item> = Vec::new();
        let mut examples: Vec<String> = Vec::new();
        for indexed in self.items.iter_mut() {
            let health = health_of(&indexed.item);
            if health == Health::Broken {
                // Say *why*, not just "broken": diagnosing this by reading the code
                // again is exactly what went wrong on 2026-10-13, when an unquoted
                // path with spaces was reported as 失效 while the same task started
                // fine from a console.
                log_line(&format!(
                    "health: 失效判定 {} -> {:?}（首段能否解析={}）",
                    indexed.item.title,
                    indexed.item.default_action().map(|a| &a.effect),
                    indexed
                        .item
                        .default_action()
                        .map(|a| match &a.effect {
                            Effect::Open { target } | Effect::Reveal { path: target } => {
                                head_token_resolves(&exec::expand_env(target))
                            }
                            Effect::Run { line } => head_token_resolves(&exec::expand_env(line)),
                            _ => true,
                        })
                        .unwrap_or(true)
                ));
            }
            if health == Health::Broken {
                broken += 1;
                if examples.len() < 5 {
                    // Title *and* target: knowing which file vanished is the
                    // whole point of the check (the log is local-only).
                    examples.push(format!(
                        "{} -> {}",
                        indexed.item.title,
                        truncate_chars(indexed.item.icon_target().unwrap_or("(无)"), 70)
                    ));
                }
            }
            if health != indexed.item.health {
                indexed.item.health = health;
                changed.push(indexed.item.clone());
            }
        }
        // One write transaction for the lot: per-item writes made the first
        // check 408 ms.
        self.store.save_items(&changed);
        self.broken_count = broken;
        if !changed.is_empty() || broken > 0 {
            log_line(&format!(
                "health: {broken} broken of {} items ({} changed) in {}ms{}",
                self.items.len(),
                changed.len(),
                started.elapsed().as_millis(),
                if examples.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", examples.join(", "))
                }
            ));
        }
    }

    /// Delete every item whose target is gone.
    ///
    /// No tombstone on purpose: the entry is dead because its program is gone,
    /// and if the user reinstalls it, discovery should be free to add it again.
    pub(crate) fn purge_broken_items(&mut self, ctx: &egui::Context) {
        let doomed: Vec<String> = self
            .items
            .iter()
            .filter(|it| it.item.health == Health::Broken)
            .map(|it| it.item.id.clone())
            .collect();
        let mut removed = 0usize;
        for id in &doomed {
            if self.store.delete_item_by_id(id).is_ok() {
                removed += 1;
            }
        }
        log_line(&format!("health: removed {removed} broken items"));
        self.broken_count = 0;
        self.rebuild_index(ctx);
        self.status = format!("已清理 {removed} 个失效条目");
    }

    /// Enter the manager (tray menu → 快捷项管理, AltRun's `frmShortCutMan`).
    ///
    /// Same window, a different list: everything instead of the top eight, no
    /// score gate, a scrollbar instead of a cap. The filter box is the familiar
    /// search box, so narrowing 59 rows works the way everything else does.
    pub(crate) fn enter_manage(&mut self, ctx: &egui::Context) {
        if self.manager.active {
            return;
        }
        log_line(&format!("manage: open ({} items)", self.items.len()));
        self.manager.set_active(true, &mut self.list);
        // The manager is where a dead entry gets noticed, so this is where the
        // check runs: one `stat` per item, off the launcher's hot path.
        self.refresh_health();
        self.refresh_search();
        self.want_focus = true;
        let hint = if self.broken_count > 0 {
            format!(" · {} 条失效（可一键清理）", self.broken_count)
        } else {
            String::new()
        };
        self.status = format!(
            "快捷项管理 · 共 {} 条{} · 回车/F2 编辑 · Delete 删除 · Insert 新建 · Ctrl+D 定位 · Esc 返回",
            self.items.len(),
            hint
        );
        let _ = ctx;
        // Debug: `MXRUN_SELFTEST_VIEW=deleted` opens the "最近删除" panel, so a
        // screenshot script can reach it without clicking. Lives here, not at a
        // call site, because the manager has three ways in (tray, hotkey, test).
        if std::env::var("MXRUN_SELFTEST_VIEW").is_ok_and(|v| v == "deleted") {
            self.manager.show_deleted = true;
            self.manager.deleted_rows = self.store.deleted_sources();
        }
    }

    pub(crate) fn leave_manage(&mut self) {
        log_line("manage: close");
        self.manager.set_active(false, &mut self.list);
        self.refresh_search();
        self.reset_status();
        self.want_focus = true;
    }

    /// Keys while the manager is open. AltRun's manager keyboard, kept as it
    /// was: F2 编辑 / Insert 添加 / Delete 删除 / 双击编辑 — with Enter doing
    /// what double-click does, since there is no "run" here.
    pub(crate) fn handle_manage_keys(&mut self, ctx: &egui::Context) -> bool {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            self.leave_manage();
            return true;
        }
        if !self.manager.can_edit_rows() {
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
            self.request_delete(ctx);
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Insert)) {
            self.request_new();
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F2))
            || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
        {
            self.open_edit();
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::D)) {
            self.reveal_selected();
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)) {
            if !self.list.results.is_empty() {
                self.list.selected = (self.list.selected + 1).min(self.list.results.len() - 1);
            }
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)) {
            self.list.selected = self.list.selected.saturating_sub(1);
        }
        false
    }

    /// The "最近删除" panel: what the tombstones remember, with undo.
    ///
    /// A separate list rather than a fourth filter tab, because deleted items are
    /// **not** in the item list any more — they cannot be rows of the same model.
    fn render_deleted_panel(&mut self, ui: &mut egui::Ui) {
        if self.manager.deleted_rows.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new("还没有删除过任何条目。")
                    .size(13.0)
                    .color(pal().text_dim),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new("这里列出的东西会被自动发现跳过，恢复后才会重新出现。")
                    .size(12.0)
                    .color(pal().text_faint),
            );
            return;
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(format!(
                "{} 条已删除 · 点「恢复」撤销",
                self.manager.deleted_rows.len()
            ))
            .size(12.0)
            .color(pal().text_dim),
        );
        ui.add_space(6.0);

        let mut restore: Option<(String, String)> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for row in &self.manager.deleted_rows {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(truncate_chars(&row.title, 40))
                                .size(14.0)
                                .color(pal().text),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(deleted_when(row.at))
                                .size(11.0)
                                .color(pal().text_faint),
                        );
                        ui.add_space(8.0);
                        let what = if row.item.is_some() {
                            "可完整恢复"
                        } else {
                            "解除封锁（下次扫描找回）"
                        };
                        ui.label(RichText::new(what).size(11.0).color(pal().text_faint));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(RichText::new("恢复").size(12.0)).clicked() {
                                restore = Some((row.provider.clone(), row.external_id.clone()));
                            }
                        });
                    });
                    ui.separator();
                }
            });

        if let Some((provider, external_id)) = restore {
            match self.store.restore_deleted(&provider, &external_id) {
                Ok(true) => {
                    log_line(&format!("manage: restored {provider}:{external_id}"));
                    self.status = "已恢复该条目".to_string();
                }
                Ok(false) => {
                    log_line(&format!("manage: unblocked {provider}:{external_id}"));
                    self.status = "已解除封锁：下次扫描会重新发现它".to_string();
                }
                Err(e) => self.status = format!("恢复失败：{e}"),
            }
            self.manager.deleted_rows = self.store.deleted_sources();
            self.rebuild_index(ui.ctx());
            self.refresh_search();
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Esc 返回").size(12.0).color(pal().text_faint));
    }

    /// The manager: AltRun's `frmShortCutMan`, as a view of the same window.
    ///
    /// Columns follow the original's four (ShortCut / Name / Param Type /
    /// Command Line), adapted to this model: keyword, name, kind + command line,
    /// launch count. Deliberately **not** copied from the original: drag
    /// reordering (it dropped the frequency data), inline renaming (it bypassed
    /// duplicate detection) and the checkbox column it never had.
    pub(crate) fn render_manager(&mut self, ui: &mut egui::Ui) {
        // --- filter box (the same search box, with a different hint) ---
        let edit = egui::TextEdit::singleline(&mut self.list.input)
            .font(FontId::proportional(17.0))
            .hint_text(format!("筛选 {} 条条目…", self.items.len()))
            .desired_width(f32::INFINITY)
            .frame(egui::Frame::default());
        let resp = ui.add(edit);
        if self.want_focus {
            resp.request_focus();
            self.want_focus = false;
        }
        if resp.changed() {
            self.list.selected = 0;
            self.list.pending_delete = None;
            self.refresh_search();
        }

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("共 {} 条", self.list.results.len()))
                    .size(12.0)
                    .color(pal().text_dim),
            );
            ui.add_space(10.0);
            // Which half of the list to look at. Auto-discovered entries are
            // the ones worth reviewing in bulk, so they get their own switch.
            let mut picked = self.manager.source;
            for (label, value) in [
                ("全部", None),
                ("手工 / 导入", Some(SourceFilter::Curated)),
                ("自动发现", Some(SourceFilter::Discovered)),
            ] {
                if ui
                    .selectable_label(
                        self.manager.source == value,
                        RichText::new(label).size(12.0),
                    )
                    .clicked()
                {
                    picked = value;
                }
            }
            if picked != self.manager.source {
                self.manager.source = picked;
                self.list.selected = 0;
                self.refresh_search();
            }
            if let Some(id) = self.list.pending_delete.clone() {
                if let Some(it) = self.items.iter().find(|i| i.item.id == id) {
                    ui.label(
                        RichText::new(format!("再按一次 Delete 删除「{}」", it.item.title))
                            .size(12.0)
                            .color(pal().danger),
                    );
                }
            }
            // Two housekeeping actions, on the right of the same row: entries
            // whose program is gone, and the list of things that were deleted
            // (undo lives there).
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .selectable_label(
                        self.manager.show_deleted,
                        RichText::new("最近删除").size(12.0),
                    )
                    .clicked()
                {
                    self.list.pending_delete = None;
                    self.manager.show_deleted = !self.manager.show_deleted;
                    if self.manager.show_deleted {
                        self.manager.deleted_rows = self.store.deleted_sources();
                        log_line(&format!(
                            "manage: deleted view ({} rows)",
                            self.manager.deleted_rows.len()
                        ));
                    }
                }
                if self.manager.can_edit_rows() && self.broken_count > 0 {
                    if ui
                        .selectable_label(
                            false,
                            RichText::new(format!("清理失效 {} 条", self.broken_count))
                                .size(12.0)
                                .color(pal().danger),
                        )
                        .clicked()
                    {
                        self.purge_broken_items(ui.ctx());
                    }
                }
            });
        });
        ui.separator();

        if self.manager.show_deleted {
            self.render_deleted_panel(ui);
            return;
        }

        // --- rows ---
        let mut clicked: Option<usize> = None;
        let mut double: Option<usize> = None;
        let mut menu_action: Option<(MenuAction, Option<String>)> = None;
        let armed = self.list.pending_delete.clone();
        let selected = self.list.selected;
        // The keyboard arrows move this; hover no longer does.
        let new_selected = selected;
        let mut drag_now = false;
        let hover_row = self.list.hover_row;
        let mut hovered_next = None;

        // Same as the launcher: the status line reserves its space before the
        // scroll area, otherwise the rows draw over it.
        ui.add_space(4.0);
        let status_rect = self.render_status_bar(ui);

        // A filter can empty the manager; say so before the scroll area takes
        // the rest of the card (a label after it would be pushed off).
        if self.list.results.is_empty() {
            // `@` mode says *why* it is empty: "no es.exe" and "nothing matched"
            // must not look the same (the whole point of `file_error`).
            let (text, color) = if self.files.active {
                match &self.files.error {
                    Some(err) => (err.clone(), pal().danger),
                    None if Prefix::Files.strip(&self.list.input).is_empty() => (
                        format!(
                            "文件搜索 · 输入关键字开始搜索（{} 索引）",
                            self.file_index_name()
                        ),
                        pal().text_dim,
                    ),
                    None => (
                        format!("没有匹配的文件（{} 索引里没找到）", self.file_index_name()),
                        pal().text_dim,
                    ),
                }
            } else {
                ("没有匹配的条目".to_string(), pal().text_dim)
            };
            ui.label(RichText::new(text).size(13.0).color(color));
            if self.files.active && self.files.error.is_some() {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "设置 → 文件搜索 里有指引：es.exe 用不了时可以改用 anything 的 ae.exe",
                    )
                    .size(12.0)
                    .color(pal().text_faint),
                );
            }
            return;
        }

        let manager_area = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            // Wheel and scroll bar scroll it; dragging scrolls nothing — on a
            // frameless card, dragging anywhere should move the window (see the
            // drag handle in eframe::App::ui), which is what AltRun did too.
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show(ui, |ui| {
                for row in 0..self.list.results.len() {
                    let sc = &self.list.results[row];
                    // `get` + `continue`, for the same reason as the launcher's
                    // loop: a stale index skips a row instead of panicking.
                    let Some(indexed) = (if self.files.active {
                        self.files.rows.get(sc.idx)
                    } else {
                        self.items.get(sc.idx)
                    }) else {
                        continue;
                    };
                    let item = &indexed.item;
                    let is_armed = armed.as_deref() == Some(item.id.as_str());
                    let is_selected = row == selected;
                    let bg = if is_armed {
                        Color32::from_rgba_unmultiplied(200, 60, 50, 60)
                    } else if is_selected {
                        pal().selected_bg
                    } else if hover_row == Some(row) {
                        pal().hover_bg
                    } else {
                        Color32::TRANSPARENT
                    };
                    let (emoji, category) = match item.default_action() {
                        Some(a) => (a.effect.icon(), a.effect.label()),
                        None => ("•", "条目"),
                    };
                    let keyword = item.keywords.first().cloned().unwrap_or_default();
                    // Same wording as the launcher's rows: a UWP app's target is
                    // an AUMID, which is machine noise in a table (`row_detail`
                    // says "Windows 应用" for those).
                    let detail = truncate_chars(&row_detail(item), 70);
                    let launches =
                        launch_label(indexed.launches).unwrap_or_else(|| "未启动".into());

                    let frame = egui::Frame::new()
                        .fill(bg)
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 5));
                    let inner = frame.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(emoji).size(14.0));
                            // keyword, the column AltRun put first
                            ui.add_sized(
                                [110.0, 18.0],
                                egui::Label::new(
                                    RichText::new(truncate_chars(&keyword, 12))
                                        .size(13.0)
                                        .color(pal().accent),
                                )
                                .truncate(),
                            );
                            ui.add_sized(
                                [170.0, 18.0],
                                egui::Label::new(
                                    RichText::new(truncate_chars(&item.title, 18)).size(13.0),
                                )
                                .truncate(),
                            );
                            ui.label(
                                RichText::new(format!("{category} · {detail}"))
                                    .size(11.0)
                                    .color(pal().text_dim),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(launches).size(11.0).color(pal().text_faint),
                                    );
                                },
                            );
                        });
                    });
                    let rect = inner.response.rect;
                    // The same selection cue as the launcher: the accent bar says
                    // which row Enter / F2 acts on. (The armed-for-delete row is
                    // already red, so it does not need one.)
                    if is_selected && !is_armed {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 1.0, rect.top() + 7.0),
                            egui::vec2(3.0, rect.height() - 14.0),
                        );
                        ui.painter()
                            .rect_filled(bar, egui::CornerRadius::same(2), pal().accent);
                    }
                    // Same as the launcher's rows: click selects, drag moves the
                    // window (the manager fills the card too) — and hover does
                    // **not** select, or the arrow keys would fight the pointer.
                    let resp = ui.interact(
                        rect,
                        ui.id().with(("manage-row", row)),
                        egui::Sense::click_and_drag(),
                    );
                    if resp.hovered() {
                        hovered_next = Some(row);
                    }
                    if resp.drag_started() {
                        drag_now = true;
                    }
                    if resp.clicked() {
                        clicked = Some(row);
                    }
                    if resp.double_clicked() {
                        double = Some(row);
                    }
                    // Same shared definition as the launcher's rows.
                    let has_command = self.row_command(sc.idx).is_some();
                    let row_path = self.row_existing_path(sc.idx);
                    resp.context_menu(|ui| {
                        if let Some(action) =
                            row_menu_ui(ui, RowKind::Manager, has_command, row_path.is_some())
                        {
                            menu_action = Some((action, row_path.clone()));
                        }
                    });
                }
            });

        if new_selected != selected {
            self.list.selected = new_selected;
        }
        if let Some(row) = clicked {
            self.list.selected = row;
        }
        if let Some(row) = double {
            // AltRun: double-click edits (there is no "run" in the manager).
            self.list.selected = row;
            self.open_edit();
        }
        if let Some((action, path)) = menu_action {
            match action {
                MenuAction::Edit => self.open_edit(),
                MenuAction::Delete => {
                    let ctx = ui.ctx().clone();
                    self.request_delete(&ctx);
                }
                MenuAction::Reveal => self.reveal_selected(),
                MenuAction::CopyCommand => self.copy_command(),
                MenuAction::Properties => {
                    if let Some(path) = path {
                        self.show_properties(&path, ui.ctx());
                    }
                }
            }
        }
        self.check_status_overlap(status_rect, manager_area.inner_rect);
        self.list.hover_row = hovered_next;
        if drag_now && let Some(hwnd) = main_hwnd() {
            drag_window(hwnd);
            self.save_position();
        }
    }
}
