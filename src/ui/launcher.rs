use crate::file_mode::file_category;
use crate::icons::paint_row_icon;
use crate::input::{Prefix, calc_expression};
use crate::search::Scored;
use crate::ui::rows::{MenuAction, RowKind, launch_label, row_detail, row_menu_ui};
use crate::ui::theme::pal;
use crate::window::{drag_window, main_hwnd};
use crate::{
    Color32, FontId, Health, INDEX_COL_W, INDEX_SIZE, Key, LayoutJob, MxRunApp, RichText,
    TextFormat, egui, log_line, repair, search_box,
};

/// Keep the hit area inside the existing title strip and its top padding.
/// Allocating a 28-point widget in the row would push the results down.
fn title_button(
    ui: &egui::Ui,
    center: egui::Pos2,
    tip: &str,
    draw: impl FnOnce(&egui::Ui, egui::Pos2, Color32),
) -> bool {
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(28.0));
    let response = ui
        .interact(rect, ui.id().with(tip), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip);
    let color = if response.hovered() || response.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, 5, super::compact::selected());
        pal().accent
    } else {
        pal().text_dim
    };
    draw(ui, center, color);
    response.clicked()
}

fn gear(ui: &egui::Ui, center: egui::Pos2, color: Color32) {
    let stroke = egui::Stroke::new(1.35, color);
    let mut outline = Vec::with_capacity(32);
    for tooth in 0..8 {
        for (offset, radius) in [(-0.32, 6.0), (-0.18, 7.8), (0.18, 7.8), (0.32, 6.0)] {
            let angle = (tooth as f32 + offset) * std::f32::consts::FRAC_PI_4;
            outline.push(center + egui::Vec2::angled(angle) * radius);
        }
    }
    ui.painter().add(egui::Shape::closed_line(outline, stroke));
    ui.painter().circle_stroke(center, 2.6, stroke);
}

/// Vector question mark matching the gear and grid icons (no glyph lookup).
fn question_mark(ui: &egui::Ui, center: egui::Pos2, color: Color32) {
    let stroke = egui::Stroke::new(1.6, color);
    let pts: Vec<egui::Pos2> = [
        (-3.8, -3.4),
        (-2.8, -5.3),
        (-0.2, -6.0),
        (2.4, -5.2),
        (3.4, -3.4),
        (2.5, -1.6),
        (0.0, 0.3),
        (0.0, 2.6),
    ]
    .into_iter()
    .map(|(x, y)| center + egui::vec2(x, y))
    .collect();
    ui.painter().add(egui::Shape::line(pts, stroke));
    ui.painter().circle_filled(center + egui::vec2(0.0, 5.4), 1.3, color);
}

impl MxRunApp {
    /// Only dispatched by the launcher's keyboard branch, never globally.
    pub(crate) fn launcher_navigation(&mut self, ctx: &egui::Context) -> bool {
        if ctx.any_popup_open() {
            return false;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::M)) {
            self.enter_manage(ctx);
        } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Comma)) {
            self.open_settings();
        } else {
            return false;
        }
        ctx.request_repaint();
        true
    }

    fn name_layout_job(&self, sc: &Scored) -> LayoutJob {
        // `get`, never `[]`: a stale index must draw nothing, not kill the app.
        let Some(item) = (if self.files.active {
            self.files.rows.get(sc.idx)
        } else {
            self.items.get(sc.idx)
        }) else {
            return LayoutJob::default();
        };
        let name = &item.item.title;
        let mut job = LayoutJob::default();
        let font = FontId::proportional(17.0);
        let normal = pal().text;
        let hit = pal().accent;

        // Convert char indices to byte ranges.
        let char_to_byte: Vec<usize> = name.char_indices().map(|(b, _)| b).collect();
        let mut pos = 0usize; // char position
        let mut hits = sc.hit_indices.clone();
        hits.sort_unstable();
        hits.dedup();
        for h in hits {
            let h = h as usize;
            if h >= item.title_chars || h < pos {
                continue;
            }
            if h > pos {
                job.append(
                    &name[char_to_byte[pos]..char_to_byte[h]],
                    0.0,
                    TextFormat::simple(font.clone(), normal),
                );
            }
            let end = if h + 1 < item.title_chars {
                char_to_byte[h + 1]
            } else {
                name.len()
            };
            job.append(
                &name[char_to_byte[h]..end],
                0.0,
                TextFormat::simple(font.clone(), hit),
            );
            pos = h + 1;
        }
        if pos < item.title_chars {
            job.append(
                &name[char_to_byte[pos]..],
                0.0,
                TextFormat::simple(font, normal),
            );
        }
        job
    }

    pub(crate) fn render_search(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // A note that is on its way out owns the window for its last moments.
        if self.toast.is_some() {
            self.render_toast(ui);
            return;
        }
        // The first-run question (a machine that has never seen MxRun).
        if self.ask_integration {
            self.render_integration_ask(ui);
            return;
        }
        // The add / edit card takes over the whole window while it is open.
        if self.add.is_some() {
            self.render_add(ui);
            return;
        }
        // The manager: the same window, showing everything instead of results.
        if self.manager.active {
            self.render_manager(ui);
            return;
        }
        // An open parameter prompt takes over both the top box and the list.
        if self.prompt.is_some() {
            self.render_prompt(ui);
            return;
        }

        // One row for the logo, centered drag grip, optional mode and navigation.
        const GRIP_W: f32 = 26.0;
        let logo = self.logo_texture(ui.ctx());
        let navigated = ui
            .horizontal(|ui| {
                // The app mark, to the left of the name (2026-10-17, user asked):
                // this strip *is* the card's title bar, and a nameplate with a logo
                // reads as a product rather than a stray word.
                //
                // Sized to the label's own row height, not bigger: the card's height
                // is a constant (`LIST_CHROME` + rows × `ROW_HEIGHT`), so growing
                // this row would eat into the list for no reason.
                //
                // `Sense::hover` on purpose: the whole card is the drag handle, and
                // an image that sensed clicks would take the ground away under the
                // pointer for those 14 points (踩坑 23 is the same class of bug).
                ui.add(
                    egui::Image::new(egui::load::SizedTexture::new(logo, egui::vec2(14.0, 14.0)))
                        .sense(egui::Sense::hover()),
                );
                ui.add_space(2.0);
                let title = ui.label(RichText::new("MxRun").size(12.0).color(pal().text_dim));
                let grip = egui::Rect::from_center_size(
                    egui::pos2(ui.max_rect().center().x, title.rect.center().y),
                    egui::vec2(GRIP_W, 3.0),
                );
                ui.painter()
                    .rect_filled(grip, egui::CornerRadius::same(2), pal().grip);
                let settings = egui::pos2(ui.max_rect().right() - 14., title.rect.center().y - 2.);
                if title_button(ui, settings, "设置  Ctrl+,", gear) {
                    self.open_settings();
                    return true;
                }
                if title_button(
                    ui,
                    settings - egui::vec2(33., 0.),
                    "快捷项管理  Ctrl+M",
                    super::compact::grid,
                ) {
                    self.enter_manage(ctx);
                    return true;
                }
                if title_button(
                    ui,
                    settings - egui::vec2(66., 0.),
                    "快捷键速查",
                    question_mark,
                ) {
                    self.open_help();
                    return true;
                }
                if let Some((label, color)) = self.mode_chip() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Reserve room for the three title icons (33 px apart
                        // plus a 1 px margin), so mode chips never overlap `?`.
                        ui.add_space(100.);
                        egui::Frame::new()
                            .fill(pal().chip_bg)
                            .corner_radius(egui::CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(6, 1))
                            .show(ui, |ui| {
                                ui.label(RichText::new(label).size(11.0).color(color));
                            });
                    });
                }
                false
            })
            .inner;
        if navigated {
            ctx.request_repaint();
            return;
        }
        ui.add_space(3.0);
        let resp = search_box::show(ui, &mut self.list.input);
        if self.want_focus {
            resp.request_focus();
            self.want_focus = false;
        }
        if resp.changed() {
            self.refresh_search();
            self.after_query_change(&ctx);
        }

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(6.0);

        // Reserve the status line first, so the list below can never draw over
        // it (see `render_status_bar`).
        let status_rect = self.render_status_bar(ui);

        // --- Calculator result ---
        if self.calc_mode
            && self.calc_result.is_none()
            && !calc_expression(&self.list.input).is_empty()
        {
            // A `=` mode with nothing to show: say what it wants rather than
            // falling through to "no matches".
            ui.label(
                RichText::new("输入算式，例如 =1+2")
                    .size(15.0)
                    .color(pal().text_dim),
            );
            ui.add_space(4.0);
        }
        if let Some(result) = &self.calc_result {
            ui.label(
                RichText::new(format!("= {result}"))
                    .size(20.0)
                    .color(pal().ok),
            );
            ui.add_space(4.0);
        }
        // --- Result list ---
        //
        // The empty-state message goes *before* the scroll area: with
        // `auto_shrink(false)` the area takes every pixel left, so anything
        // drawn after it would be pushed off the card.
        if self.list.results.is_empty() && self.calc_result.is_none() && !self.calc_mode {
            if !self.files.active {
                if self.list.recent_only {
                    ui.label("最近 7 天没有使用记录");
                } else if self.list.input.trim().is_empty() {
                    ui.label("按 Insert 新建快捷项");
                } else if search_box::offer_files(ui, &mut self.list.input, &resp) {
                    self.list.selected = 0;
                    self.refresh_search();
                    self.after_query_change(ctx);
                }
                return;
            }
            let query = Prefix::Files.strip(&self.list.input);
            let (text, color) = match &self.files.error {
                Some(err) => (err.clone(), pal().danger),
                None if query.is_empty() => (
                    format!("文件搜索 · 使用 {} 索引", self.file_index_name()),
                    pal().text_dim,
                ),
                None if self.files.answered != query => {
                    ("正在搜索文件…".to_string(), pal().text_dim)
                }
                None => (
                    format!("没有匹配的文件（{} 索引里没找到）", self.file_index_name()),
                    pal().text_dim,
                ),
            };
            ui.label(RichText::new(text).size(13.0).color(color));
            if self.files.error.is_some() {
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
        //
        // Scrollable: eight rows at the current row height are more than a
        // 400px card holds, so the last one or two used to be cut off with no
        // way to reach them (the list only ever scrolls when the selection is
        // moved, which `scroll_selected` tracks).
        let mut clicked: Option<usize> = None;
        let mut run_now: Option<usize> = None;
        let mut menu_action: Option<(usize, MenuAction, Option<String>)> = None;
        let mut drag_now = false;
        let scroll_selected = std::mem::take(&mut self.list.scroll_selected);
        // Hover is drawn from the previous frame's state: the background has to
        // be painted before the row's `Response` exists. One frame of lag on a
        // faint tint is invisible.
        let hover_row = self.list.hover_row;
        let mut hovered_next = None;
        let list_area = egui::ScrollArea::vertical()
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
                    // A field slice, not `self.row(..)`: a method call borrows all of
                    // `self`, and this body needs `self.icons` mutably at the same time.
                    // `get` + `continue`: this is the line that used to panic and take the
                    // process with it when `results` and `file_rows` disagreed.
                    let Some(item) = (if self.files.active {
                        self.files.rows.get(sc.idx)
                    } else {
                        self.items.get(sc.idx)
                    }) else {
                        continue;
                    };
                    let selected = row == self.list.selected;
                    let bg = if selected {
                        pal().selected_bg
                    } else if hover_row == Some(row) {
                        // Much fainter than the selection: the pointer says "clickable",
                        // it does not say "this is what Enter will run".
                        pal().hover_bg
                    } else {
                        Color32::TRANSPARENT
                    };
                    let job = self.name_layout_job(sc);
                    // Category labels are derived from the default action's
                    // effect (there is no stored "kind" any more) — except in `@` mode,
                    // where the row is a file on disk and "应用" would be a lie.
                    let category = match item.item.default_action() {
                        _ if self.files.active => {
                            let is_dir = self
                                .files
                                .hits
                                .get(sc.idx)
                                .map(|h| h.is_dir)
                                .unwrap_or(false);
                            file_category(is_dir).1
                        }
                        Some(a) => a.effect.label(),
                        None => "快捷项",
                    };
                    let desc = row_detail(&item.item);
                    // The complete path, for the rows whose detail line had to be elided
                    // (the user asked why the path was cut short, 2026-09-19).
                    let full_path = if self.files.active {
                        self.files.hits.get(sc.idx).map(|h| h.path.clone())
                    } else {
                        None
                    };
                    let repairing = self.repairing(&item.item.id);
                    let broken = item.item.health == Health::Broken;
                    // Ask for the icon of this row; the worker delivers it a frame or
                    // two later and a vector placeholder stands in until then.
                    // Clone the target first: `self.icons` is a mutable borrow while
                    // `item` holds an immutable one.
                    let icon_target = item.item.icon_target().map(str::to_string);
                    let icon = match icon_target {
                        Some(target) => self.icons.get(&target),
                        None => None,
                    };
                    let launches = launch_label(item.launches);
                    let frame = egui::Frame::new()
                        .fill(bg)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 7));
                    let inner =
                        frame.show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                // The index, the way AltRun printed it in the first column.
                                // `Ctrl/Alt + N` runs this row; `;` and `'` are the second and
                                // third — so it is a *control label*, not decoration: 15 px and
                                // one tier brighter than before, right-aligned so the digits
                                // line up once `@` mode shows two-digit rows.
                                ui.allocate_ui_with_layout(
                                    egui::vec2(INDEX_COL_W, 20.0),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!("{}", row + 1))
                                                .size(INDEX_SIZE)
                                                // The selected row's number goes amber: it is the
                                                // row Enter will run, and the number is how you
                                                // would have reached it by keyboard.
                                                .color(if selected {
                                                    pal().accent
                                                } else {
                                                    pal().text_dim
                                                }),
                                        );
                                    },
                                );
                                paint_row_icon(ui, icon.as_ref(), category);
                                ui.add_space(4.0);
                                ui.vertical(|ui| {
                                    if broken || repairing {
                                        // The tag goes next to the name, where the eye
                                        // already is, and it is the reason the cleanup
                                        // button above exists.
                                        ui.horizontal(|ui| {
                                            ui.label(job);
                                            ui.label(
                                                RichText::new(if repairing {
                                                    "正在修复…"
                                                } else {
                                                    "失效"
                                                })
                                                .size(11.0)
                                                .color(if repairing {
                                                    pal().accent
                                                } else {
                                                    pal().danger
                                                }),
                                            );
                                        });
                                    } else {
                                        ui.label(job);
                                    }
                                    // Items that need a typed argument are marked with `*`:
                                    // AltRun's own convention for "this one asks for input",
                                    // and here it warns that Enter will open the parameter
                                    // prompt instead of running straight away.
                                    let needs_input = if item.item.wants_input() {
                                        "  ·  需要输入 *"
                                    } else {
                                        ""
                                    };
                                    let detail = ui.label(
                                        RichText::new(format!(
                                            "{}  ·  {}{}",
                                            category, desc, needs_input
                                        ))
                                        .size(12.0)
                                        .color(pal().text_dim),
                                    );
                                    // A long path is elided to keep one line per row; hovering
                                    // gives the whole thing back.
                                    if let Some(path) = &full_path
                                        && desc != *path
                                    {
                                        detail.on_hover_text(path);
                                    }
                                });
                                // Launch counter, flush right — this is what fills the wide
                                // empty side of the row.
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &launches {
                                            Some(text) => {
                                                ui.label(
                                                    RichText::new(text)
                                                        .size(11.0)
                                                        .color(pal().text_dim),
                                                );
                                            }
                                            None => {
                                                // Never launched: say so quietly rather than
                                                // leaving the column looking broken.
                                                ui.label(
                                                    RichText::new("未启动")
                                                        .size(11.0)
                                                        .color(pal().text_faint),
                                                );
                                            }
                                        }
                                    },
                                );
                            });
                        });
                    let rect = inner.response.rect;
                    // The selection is a quiet wash plus a short accent bar on the left —
                    // one glance at the bar says which row Enter will run, which a
                    // slightly-lighter rectangle never did.
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 1.0, rect.top() + 8.0),
                            egui::vec2(3.0, rect.height() - 16.0),
                        );
                        ui.painter()
                            .rect_filled(bar, egui::CornerRadius::same(2), pal().accent);
                    }
                    // A hair of air between rows: they used to butt right up against
                    // each other, which read as a table rather than a list.
                    ui.add_space(2.0);
                    // `click_and_drag`: a click still selects, a drag moves the window —
                    // the list is the biggest piece of the card, and AltRun let you drag
                    // by its list background too. egui only calls it a drag past its own
                    // threshold, so selection and the double click are unaffected.
                    let resp = ui.interact(rect, ui.id().with(row), egui::Sense::click_and_drag());
                    // **Hover does not select.** AltRun's list had no mouse-move handler
                    // at all: the selection moved only with the keyboard, a left click, or
                    // a right click (which fakes a left one first). Selecting on hover
                    // meant a mouse resting anywhere over the list stole the selection
                    // back after every ↑↓ — the arrow keys looked broken (reported
                    // 2026-09-19). A faint tint is left as the click affordance.
                    if resp.hovered() {
                        hovered_next = Some(row);
                    }
                    if resp.drag_started() {
                        drag_now = true;
                    }
                    // Keep the selection on screen when ↑↓/Tab/digits move it.
                    if selected && scroll_selected {
                        resp.scroll_to_me(Some(egui::Align::Center));
                    }
                    // AltRun's list semantics (docs/AltRun交互规格.md §1): a single
                    // click only *selects*, and a double click (or the middle button)
                    // runs it. Clicking to run was a mis-click waiting to happen once
                    // the list grew past a hundred entries.
                    if resp.clicked() {
                        clicked = Some(row);
                    }
                    if resp.double_clicked() || resp.clicked_by(egui::PointerButton::Middle) {
                        run_now = Some(row);
                    }
                    // AltRun's list had a right-click menu (添加 / 编辑 / 删除 /
                    // 打开所在目录). Add stays on Insert and the tray; the rest are here,
                    // from the one shared definition (`row_menu_ui`) so this list and the
                    // manager's can never drift apart.
                    let has_command = self.row_command(sc.idx).is_some();
                    let path = self.row_existing_path(sc.idx);
                    resp.context_menu(|ui| {
                        if let Some(action) =
                            row_menu_ui(ui, RowKind::Result, has_command, path.is_some())
                        {
                            menu_action = Some((row, action, path.clone()));
                        }
                    });
                }
            });
        self.check_status_overlap(status_rect, list_area.inner_rect);
        self.list.hover_row = hovered_next;
        if drag_now && let Some(hwnd) = main_hwnd() {
            drag_window(hwnd);
            self.save_position();
        }
        if let Some(row) = clicked {
            // Select only — running is the double click below.
            self.list.selected = row;
        }
        if let Some(row) = run_now {
            self.list.selected = row;
            self.execute_selected(ctx);
        }
        if let Some((row, action, path)) = menu_action {
            self.list.selected = row;
            match action {
                MenuAction::Edit => self.open_edit(),
                MenuAction::Delete => {
                    let ctx = ctx.clone();
                    self.request_delete(&ctx);
                }
                MenuAction::Reveal => self.reveal_selected(),
                MenuAction::CopyCommand => self.copy_command(),
                MenuAction::Properties => {
                    if let Some(path) = path {
                        self.show_properties(&path, ctx);
                    }
                }
            }
        }
    }

    pub(crate) fn request_refresh(&mut self, ctx: &egui::Context) {
        self.repair = None;
        self.status_note = None;
        self.list.pending_delete = None;
        self.reset_status();
        if !self.discovery.lock().is_ok_and(|g| g.running && g.forced) {
            self.discovery_pending = Some(true);
        }
        self.want_focus = true;
        ctx.request_repaint();
    }

    /// The status line, as a bottom panel of the card.
    ///
    /// It has to be laid out **before** the list. A `bottom_up` layout placed
    /// after a `ScrollArea` gets no space left — the scroll area has already
    /// taken the whole card — so the text was drawn on top of the last row
    /// (the overlap in the 2026-09-19 screenshot).
    pub(crate) fn render_status_bar(&mut self, ui: &mut egui::Ui) -> egui::Rect {
        let selected = self.selected_launcher_item();
        let broken = selected.is_some_and(|i| i.health == Health::Broken);
        let repairing = selected.is_some_and(|i| self.repairing(&i.id));
        let confirm = selected.is_some_and(|i| self.list.pending_delete.as_ref() == Some(&i.id));
        let scanning = self.discovery_pending == Some(true)
            || self
                .discovery
                .try_lock()
                .is_ok_and(|g| g.running && g.forced);
        let note = self
            .status_note
            .as_ref()
            .filter(|(until, _)| *until > std::time::Instant::now());
        let status = if repairing {
            "正在查找新的启动路径…".to_owned()
        } else if confirm && broken {
            "再次删除以确认".to_owned()
        } else if scanning {
            "正在刷新应用列表…".to_owned()
        } else if let Some((_, note)) = note {
            note.clone()
        } else if broken {
            "启动路径不存在".to_owned()
        } else {
            self.status.clone()
        };
        let idle = !repairing
            && !confirm
            && !scanning
            && note.is_none()
            && !broken
            && status == format!("{} 呼出 / 隐藏", self.hotkey_str);
        let status_color = if broken
            || confirm
            || status.contains("失败")
            || status.contains("打不开")
            || status.contains("找不到")
            || status.contains("没有可定位")
            || status.contains("无法")
            || status.contains("无效")
            || status == "启动路径不存在"
        {
            pal().danger
        } else if repairing || scanning || status.starts_with("正在") {
            pal().accent
        } else if note.is_some()
            || status.starts_with("已")
            || status.starts_with("刷新完成")
            || status.starts_with("自动发现")
        {
            pal().ok
        } else {
            pal().text_faint
        };
        let status_tooltip = status.clone();
        let actions = broken && !repairing;
        let mut action = None;
        let mut status_truncated = false;
        // One point for the separator and 30 for the content, down to the card edge.
        let rect = egui::Panel::bottom("mxrun-status")
            .exact_size(31.0)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                if actions {
                    action = repair::action_bar(ui, &status, scanning, confirm);
                } else if idle {
                    // Static literals only: no String allocation and no hover
                    // tooltip state on the per-frame status bar. Bare digits
                    // beat Ctrl+digit, so advertise them (and drop the old
                    // "Ctrl+数字 选行" label, which actually launched the row).
                    let shortcuts: &'static str = if self.files.active || self.calc_mode {
                        "Enter 执行 · F2 编辑 · F5 刷新"
                    } else if self.list.input.trim().is_empty() {
                        "1-8 直接启动 · Enter 执行 · F2 编辑 · F5 刷新"
                    } else {
                        "Enter 执行 · 直接按数字选行 · #N 指定序号"
                    };
                    ui.horizontal_centered(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(status).size(12.0).color(status_color))
                                .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(shortcuts).size(12.0).color(pal().text_faint),
                                )
                                .truncate(),
                            );
                        });
                    });
                } else {
                    let available_width = ui.available_width();
                    let text_width = ui
                        .painter()
                        .layout_no_wrap(
                            status.clone(),
                            egui::FontId::proportional(12.0),
                            status_color,
                        )
                        .size()
                        .x;
                    status_truncated = text_width > available_width;
                    ui.add_sized(
                        ui.available_size(),
                        egui::Label::new(RichText::new(status).size(12.0).color(status_color))
                            .truncate(),
                    );
                }
            })
            .response
            .rect;
        if actions {
            match action {
                Some(Key::F5) => self.request_refresh(ui.ctx()),
                Some(Key::F2) => self.open_edit(),
                Some(Key::Delete) => self.request_delete(ui.ctx()),
                _ => {}
            }
            return rect;
        }
        // The panel registers its own `click_and_drag` on its resize edge and
        // eats the press there, which made the status strip the one dead spot on
        // the card (measured: a drag at its top edge did nothing). Lay a drag
        // area on top of it — later widgets win — so the whole card drags.
        let drag = ui.interact(rect, ui.id().with("status-drag"), egui::Sense::drag());
        if drag.drag_started()
            && let Some(hwnd) = main_hwnd()
        {
            drag_window(hwnd);
            self.save_position();
        }
        if status_truncated {
            drag.on_hover_text(status_tooltip);
        }
        rect
    }

    /// Complain in the log if the list is drawn over the status line — the
    /// overlap a user found in a screenshot on 2026-09-19. Cheap (two rects),
    /// and it turns a "looks wrong" report into a line of evidence.
    pub(crate) fn check_status_overlap(&self, status: egui::Rect, list: egui::Rect) {
        // A shared edge is not an overlap — the scroll area and the panel meet
        // at exactly the same y, and `Rect::intersects` counts that. Only a
        // real intrusion (more than a pixel) is worth reporting.
        let intrudes = list.bottom() - status.top() > 1.0;
        if intrudes {
            log_line(&format!(
                "layout: list ({:.0}..{:.0}) overlaps the status bar ({:.0}..{:.0})",
                list.top(),
                list.bottom(),
                status.top(),
                status.bottom()
            ));
        } else if std::env::var_os("MXRUN_SELFTEST_RECTS").is_some() {
            log_line(&format!(
                "layout: list {:.0}..{:.0}, status {:.0}..{:.0} (no overlap)",
                list.top(),
                list.bottom(),
                status.top(),
                status.bottom()
            ));
        }
    }

    /// The short note that follows an add which left MxRun resident.
    pub(crate) fn render_toast(&mut self, ui: &mut egui::Ui) {
        let Some(toast) = self.toast.as_ref() else {
            return;
        };
        let green = pal().ok;
        ui.add_space(18.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(&toast.title).size(19.0).color(green));
            ui.add_space(10.0);
            ui.label(RichText::new(&toast.body).size(13.0).color(pal().text_dim));
        });
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.label(
                RichText::new("这条提示 2 秒后自己消失")
                    .size(11.0)
                    .color(pal().text_faint),
            );
        });
    }
}
