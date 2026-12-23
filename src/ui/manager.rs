use super::compact::*;
use super::rows::{MenuAction, RowKind, deleted_when, row_menu_ui, truncate_chars};
use super::theme::pal;
use crate::search::{Indexed, SourceFilter};
use crate::window::{drag_window, main_hwnd};
use crate::{Health, Item, Key, MxRunApp, RichText, egui, health_of, log_line};
use egui::{Align2, FontId, Rect, Sense, Ui, pos2, vec2};
use std::sync::mpsc;
mod dialogs;
mod table;
pub(crate) use dialogs::Dialog;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Column {
    Title,
    Keyword,
    Target,
    Launches,
    Status,
    Recent,
}

impl Column {
    pub(crate) fn compare(self, a: &Indexed, b: &Indexed) -> std::cmp::Ordering {
        match self {
            Self::Title => a.item.title.cmp(&b.item.title),
            Self::Keyword => a.item.keywords.first().cmp(&b.item.keywords.first()),
            Self::Target => a.item.icon_target().cmp(&b.item.icon_target()),
            Self::Launches => a.launches.cmp(&b.launches),
            Self::Recent => a.last_used.cmp(&b.last_used),
            Self::Status => {
                (a.item.health == Health::Broken).cmp(&(b.item.health == Health::Broken))
            }
        }
    }
}

impl MxRunApp {
    pub(crate) fn count_manager_items(&mut self) {
        self.broken_count = self
            .items
            .iter()
            .filter(|row| row.item.health == Health::Broken)
            .count();
        self.manager.discovered = self
            .items
            .iter()
            .filter(|row| SourceFilter::Discovered.matches(&row.item.source.provider))
            .count();
    }

    pub(crate) fn check_targets(&mut self, ctx: &egui::Context) {
        let snapshot: Vec<_> = self.items.iter().map(|row| row.item.clone()).collect();
        let (tx, rx) = mpsc::channel();
        self.manager.health_job = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let changes = snapshot
                .into_iter()
                .filter_map(|item| {
                    let health = health_of(&item);
                    (item.health != health).then_some((item, health))
                })
                .collect();
            if tx.send(changes).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(crate) fn poll_health(&mut self) {
        let Some(job) = &self.manager.health_job else {
            return;
        };
        let changes = match job.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(_) => vec![],
            Ok(rows) => rows,
        };
        self.manager.health_job = None;
        if changes.is_empty() {
            return;
        }
        let selected = self
            .list
            .results
            .get(self.list.selected)
            .and_then(|r| self.items.get(r.idx))
            .map(|r| r.item.id.clone());
        let mut changes: std::collections::HashMap<_, _> = changes
            .into_iter()
            .map(|pair| (pair.0.id.clone(), pair))
            .collect();
        let mut updated = vec![];
        for row in &mut self.items {
            if let Some((before, health)) = changes.remove(&row.item.id)
                && row.item == before
            {
                row.item.health = health;
                updated.push(row.item.clone());
            }
        }
        self.store.save_items(&updated);
        self.count_manager_items();
        log_line(&format!(
            "health: {} changed, {} broken",
            updated.len(),
            self.broken_count
        ));
        if self.manager.active
            && (self.manager.broken_only || matches!(self.manager.sort, Some((Column::Status, _))))
        {
            self.refresh_search();
            if let Some(id) = selected {
                self.select_id(&id);
            }
        }
    }

    pub(crate) fn enter_manage(&mut self, ctx: &egui::Context) {
        let from_settings = self.settings.visible;
        if from_settings {
            self.leave_settings();
        }
        if self.manager.active {
            return;
        }
        self.manager.launcher_selection = self.selected_launcher_item().map(|item| item.id.clone());
        self.manager.set_active(true, &mut self.list);
        self.manager.from_settings = from_settings;
        self.list.scroll_selected = true;
        self.manager.deleted_rows = self.store.deleted_sources();
        self.manager.show_deleted =
            std::env::var("MXRUN_SELFTEST_VIEW").is_ok_and(|v| v == "deleted");
        if !self.discovery.lock().is_ok_and(|g| g.running) {
            self.check_targets(ctx);
        }
        self.refresh_search();
        self.want_focus = true;
        self.status.clear();
        log_line(&format!("manage: open ({} items)", self.items.len()));
    }
    pub(crate) fn leave_manage(&mut self) {
        let back = self.manager.from_settings;
        self.manager.set_active(false, &mut self.list);
        self.manager.health_job = None;
        self.settings.visible = back;
        self.reset_status();
        self.refresh_search();
        if let Some(id) = self.manager.launcher_selection.take() {
            self.select_id(&id);
        }
        if !self.files.active && !self.calc_mode {
            self.snapshot_list();
        }
        if back {
            self.status.clear();
        }
        self.want_focus = true;
    }

    pub(super) fn set_filter(&mut self, source: Option<SourceFilter>, broken: bool, deleted: bool) {
        self.manager.source = source;
        self.manager.show_deleted = deleted;
        self.refresh_note = None;
        self.manager.broken_only = broken;
        self.list.selected = 0;
        self.list.pending_delete = None;
        self.list.scroll_selected = true;
        self.status.clear();
        self.refresh_search();
    }

    pub(crate) fn handle_manage_keys(&mut self, ctx: &egui::Context) -> bool {
        if self.manager.dialog.is_some() || egui::Popup::is_any_open(ctx) {
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
            if self.list.pending_delete.take().is_some() {
                self.status.clear();
            } else {
                self.leave_manage();
            }
            return true;
        }
        if !self.manager.can_edit_rows() {
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
            self.request_delete(ctx);
            return false;
        }
        if self.list.pending_delete.is_some()
            && ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
            })
        {
            self.list.pending_delete = None;
            self.status.clear();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Insert)) {
            self.request_new();
            return true;
        }
        if ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, Key::F2)
                || i.consume_key(egui::Modifiers::NONE, Key::Enter)
        }) {
            self.open_edit();
            return true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::D)) {
            self.reveal_selected();
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)) {
            self.list.selected =
                (self.list.selected + 1).min(self.list.results.len().saturating_sub(1));
            self.list.scroll_selected = true;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)) {
            self.list.selected = self.list.selected.saturating_sub(1);
            self.list.scroll_selected = true;
        }
        false
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        let busy = self.scanning();
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 196.).max(100.);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.list.input)
                    .font(FontId::proportional(14.))
                    .hint_text("搜索名称、关键词或路径")
                    .desired_width(width)
                    .frame(
                        egui::Frame::new()
                            .fill(inset())
                            .stroke(border())
                            .corner_radius(6)
                            .inner_margin(egui::Margin {
                                left: 37,
                                right: 10,
                                top: 8,
                                bottom: 8,
                            }),
                    ),
            );
            super::settings::symbol(
                ui,
                super::settings::Page::Files,
                resp.rect.left_center() + vec2(19., 0.),
                pal().text_dim,
            );
            if self.want_focus {
                resp.request_focus();
                self.want_focus = false;
            }
            if resp.changed() {
                self.set_filter(
                    self.manager.source,
                    self.manager.broken_only,
                    self.manager.show_deleted,
                );
            }
            if ui
                .add_enabled(
                    !busy,
                    action(
                        if busy {
                            "扫描中…"
                        } else {
                            "扫描并修复"
                        },
                        false,
                    )
                    .min_size(vec2(102., 34.)),
                )
                .on_hover_text("F5  扫描开始菜单和桌面快捷方式并检查目标")
                .clicked()
            {
                self.request_refresh(ui.ctx());
            }
            if ui
                .add_enabled(
                    !self.manager.show_deleted,
                    action("+  新建", true).min_size(vec2(76., 34.)),
                )
                .clicked()
            {
                self.request_new();
            }
        });
        let all = self.items.len();
        let auto = self.manager.discovered;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 18.;
            for (name, n, source, broken, deleted) in [
                ("全部", all, None, false, false),
                (
                    "手工 / 导入",
                    all - auto,
                    Some(SourceFilter::Curated),
                    false,
                    false,
                ),
                (
                    "自动发现",
                    auto,
                    Some(SourceFilter::Discovered),
                    false,
                    false,
                ),
                ("失效", self.broken_count, None, true, false),
                (
                    "最近删除",
                    self.manager.deleted_rows.len(),
                    None,
                    false,
                    true,
                ),
            ] {
                let active = if self.manager.show_deleted {
                    deleted
                } else {
                    !deleted && self.manager.source == source && self.manager.broken_only == broken
                };
                let color = if active {
                    pal().text
                } else if broken && n > 0 {
                    pal().danger
                } else {
                    pal().text_dim
                };
                let resp = ui.add(
                    egui::Button::new(RichText::new(format!("{name}  {n}")).size(13.).color(color))
                        .frame(false)
                        .min_size(vec2(0., 39.)),
                );
                if active {
                    ui.painter().hline(
                        resp.rect.shrink(5.).x_range(),
                        resp.rect.bottom() - 1.,
                        (2.5, pal().accent),
                    );
                }
                if resp.clicked() {
                    self.set_filter(source, broken, deleted);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.manager.broken_only && !self.list.results.is_empty() {
                    if ui
                        .add_enabled(
                            !busy && self.manager.health_job.is_none(),
                            action("清理当前结果", false),
                        )
                        .clicked()
                    {
                        self.manager.dialog = Some(Dialog::Clean(
                            self.list
                                .results
                                .iter()
                                .map(|sc| self.items[sc.idx].item.clone())
                                .collect(),
                        ));
                    }
                } else if !self.manager.show_deleted
                    && ui
                        .add(
                            egui::Button::new(
                                if self.manager.sort == Some((Column::Recent, true)) {
                                    "按默认排序"
                                } else {
                                    "最近使用"
                                },
                            )
                            .frame(false),
                        )
                        .clicked()
                {
                    self.manager.sort = if self.manager.sort == Some((Column::Recent, true)) {
                        None
                    } else {
                        Some((Column::Recent, true))
                    };
                    self.resort();
                }
            });
        });
    }

    fn resort(&mut self) {
        let selected = self
            .list
            .results
            .get(self.list.selected)
            .map(|r| self.items[r.idx].item.id.clone());
        self.list.pending_delete = None;
        self.status.clear();
        self.refresh_search();
        if let Some(id) = selected {
            self.select_id(&id);
        }
    }

    pub(crate) fn render_manager(&mut self, ui: &mut Ui) {
        if !self.page_header(ui) {
            return;
        }
        let mut rect = ui.available_rect_before_wrap().shrink2(vec2(16., 10.));
        let footer = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 22.), rect.max);
        rect.max.y = footer.top() - 4.;
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        self.toolbar(&mut body);
        if self.manager.show_deleted {
            self.deleted_table(&mut body);
        } else {
            self.item_table(&mut body);
        }
        ui.painter()
            .hline(footer.x_range(), footer.top() - 4., border());
        let mut bar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(footer)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let note = self
            .refresh_note
            .as_ref()
            .filter(|(until, _)| *until > std::time::Instant::now())
            .cloned();
        let pending = self.list.pending_delete.is_some();
        if pending {
            if bar.button("确认删除").clicked() {
                self.request_delete(ui.ctx());
            }
            if bar.button("取消").clicked() {
                self.list.pending_delete = None;
                self.status.clear();
            }
        }
        let text = if pending {
            self.status.clone()
        } else if let Some((_, note)) = note {
            note.clone()
        } else if self.manager.health_job.is_some() {
            "正在检查目标…".into()
        } else if !self.status.is_empty() {
            self.status.clone()
        } else if self.manager.show_deleted {
            "恢复后可在「全部」中查看".into()
        } else {
            format!("共 {} 项", self.list.results.len())
        };
        bar.add(
            egui::Label::new(RichText::new(&text).size(12.).color(if pending {
                pal().danger
            } else {
                pal().text_dim
            }))
            .truncate(),
        )
        .on_hover_text(text);
        if !pending && !self.manager.show_deleted {
            bar.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Enter / F2 编辑    Insert 新建    Ctrl+D 定位    Del 删除    F5 刷新",
                        )
                        .size(12.)
                        .color(pal().text_dim),
                    )
                    .truncate(),
                );
            });
        }
        self.manager_dialog(ui.ctx());
    }
}
