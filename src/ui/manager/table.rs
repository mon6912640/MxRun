use super::*;
impl MxRunApp {
    pub(super) fn deleted_table(&mut self, ui: &mut Ui) {
        let query = self.list.input.trim().to_lowercase();
        let rows: Vec<_> = self
            .manager
            .deleted_rows
            .iter()
            .filter(|row| {
                query.is_empty()
                    || row.title.to_lowercase().contains(&query)
                    || row.item.as_ref().is_some_and(|item| {
                        item.haystack().to_lowercase().contains(&query)
                            || item
                                .icon_target()
                                .is_some_and(|t| t.to_lowercase().contains(&query))
                    })
            })
            .collect();
        if rows.is_empty() {
            ui.label("没有符合条件的删除记录");
            return;
        }
        let mut restore = None;
        scroll("deleted").show_rows(ui, 38., rows.len(), |ui, range| {
            for i in range {
                let row = rows[i];
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 38.), Sense::hover());
                let mut title = r.shrink2(vec2(10., 0.));
                title.set_width(r.width() * 0.4);
                label(ui, title, &row.title, 14., pal().text);
                label(
                    ui,
                    r.translate(vec2(r.width() * 0.42, 0.)),
                    &deleted_when(row.at),
                    12.,
                    pal().text_dim,
                );
                let info = if row.provider == "cleaned" {
                    "已清理 · 允许重新发现"
                } else if row.item.is_some() {
                    "可恢复快捷项"
                } else {
                    "解除封锁，下次扫描找回"
                };
                label(
                    ui,
                    r.translate(vec2(r.width() * 0.60, 0.)),
                    info,
                    12.,
                    pal().text_dim,
                );
                ui.painter().hline(r.x_range(), r.bottom(), border());
                if ui
                    .put(
                        Rect::from_center_size(r.right_center() - vec2(44., 0.), vec2(72., 28.)),
                        action(
                            if row.item.is_some() {
                                "恢复"
                            } else {
                                "解除封锁"
                            },
                            false,
                        ),
                    )
                    .clicked()
                {
                    restore = Some((row.provider.clone(), row.external_id.clone()));
                }
            }
        });
        if let Some((provider, id)) = restore {
            self.status = match self.store.restore_deleted(&provider, &id) {
                Ok(true) => "已恢复该快捷项".into(),
                Ok(false) => "已解除封锁，下次扫描会重新发现它".into(),
                Err(e) => format!("恢复失败：{e}"),
            };
            self.rebuild_index(ui.ctx());
            self.refresh_search();
            self.check_targets(ui.ctx());
        }
    }

    pub(super) fn item_table(&mut self, ui: &mut Ui) {
        let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), 31.), Sense::hover());
        ui.painter().rect_filled(header, 0, inset());
        let sort = self.manager.sort.or_else(|| {
            self.list
                .input
                .is_empty()
                .then_some((Column::Launches, true))
        });
        for ((col, name), cell) in [
            (Column::Title, "应用名称"),
            (Column::Keyword, "关键词"),
            (Column::Target, "目标路径"),
            (Column::Launches, "启动次数"),
            (Column::Status, "状态"),
        ]
        .into_iter()
        .zip(cells(header))
        {
            let active = sort.filter(|(c, _)| *c == col);
            let arrow = match active {
                None => "",
                Some((_, true)) => " ↓",
                _ => " ↑",
            };
            let resp = ui.interact(cell, ui.id().with(name), Sense::click());
            label(
                ui,
                cell,
                &format!("{name}{arrow}"),
                12.,
                if resp.hovered() {
                    pal().accent
                } else {
                    pal().text_dim
                },
            );
            if resp.clicked() {
                self.manager.sort = Some((
                    col,
                    active.map_or(
                        matches!(col, Column::Status | Column::Launches),
                        |(_, desc)| !desc,
                    ),
                ));
                self.resort();
            }
        }
        if self.list.results.is_empty() {
            ui.add_space(18.);
            ui.label(if self.manager.broken_only && self.broken_count == 0 {
                "没有失效项"
            } else {
                "没有匹配的快捷项"
            });
            return;
        }
        let height = if self.manager.broken_only { 70. } else { 35. };
        let mut command = None;
        let mut drag = false;
        let mut area = scroll("manager");
        if std::mem::take(&mut self.list.scroll_selected) {
            let offset = height * self.list.selected as f32;
            let view = ui.available_height();
            let prev = self.manager.scroll_y;
            if offset < prev || offset + height > prev + view {
                area = area.vertical_scroll_offset(if offset < prev {
                    offset
                } else {
                    (offset + height - view).max(0.)
                });
            }
        }
        let output = area.show_rows(ui, height, self.list.results.len(), |ui, range| {
            for row in range {
                let idx = self.list.results[row].idx;
                let Some(indexed) = self.items.get(idx) else {
                    continue;
                };
                let item = &indexed.item;
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
                let mut line = r;
                line.set_height(35.);
                let [mut title, key, target, count, state] = cells(line);
                let mut hit = line;
                hit.max.x -= 44.;
                let resp = ui.interact(
                    hit,
                    ui.id().with(("manage", item.id.as_str())),
                    Sense::click_and_drag(),
                );
                let armed = self.list.pending_delete.as_ref() == Some(&item.id);
                if armed || self.list.selected == row || resp.hovered() {
                    let bg = if armed {
                        pal().danger.gamma_multiply(0.2)
                    } else if self.list.selected == row {
                        selected()
                    } else {
                        pal().hover_bg
                    };
                    ui.painter().rect_filled(line, 0, bg);
                }
                if self.list.selected == row {
                    ui.painter().rect_filled(
                        Rect::from_min_size(line.min, vec2(3., 35.)),
                        0,
                        pal().accent,
                    );
                }
                ui.painter().hline(r.x_range(), r.bottom(), border());
                let center = title.left_center() + vec2(11., 0.);
                if let Some(texture) = item.icon_target().and_then(|t| self.icons.get(t)) {
                    icon(ui, center, texture.id());
                } else {
                    grid(ui, center, pal().text_dim);
                }
                title.min.x += 30.;
                let keywords = item.keywords.join(", ");
                let path = item.icon_target().unwrap_or(&item.subtitle);
                label(ui, title, &truncate_chars(&item.title, 32), 14., pal().text);
                label(ui, key, &keywords, 13., pal().text);
                label(
                    ui,
                    target,
                    &fit_path(ui, path, target.width()),
                    12.,
                    pal().text_dim,
                );
                ui.painter().text(
                    count.right_center() - vec2(12., 0.),
                    Align2::RIGHT_CENTER,
                    indexed.launches,
                    FontId::proportional(13.),
                    pal().text_dim,
                );
                let broken = item.health == Health::Broken;
                let (status, color) = match item.health {
                    Health::Broken => ("!  失效", pal().danger),
                    Health::Unknown => ("待检查", pal().text_dim),
                    Health::Ok => ("正常", pal().text),
                };
                if item.health == Health::Ok {
                    let l = state.left_center();
                    ui.painter().add(egui::Shape::line(
                        vec![l + vec2(0., 0.), l + vec2(3., 3.), l + vec2(10., -4.)],
                        (1.3, pal().ok),
                    ));
                    label(ui, state.translate(vec2(15., 0.)), status, 12., color);
                } else {
                    label(ui, state, status, 12., color);
                }
                drag |= resp.drag_started();
                if resp.clicked() || resp.secondary_clicked() {
                    self.list.selected = row;
                    if self.list.pending_delete.take().is_some() {
                        self.status.clear();
                    }
                }
                if resp.double_clicked() {
                    command = Some((row, Operation::Menu(MenuAction::Edit, None)));
                } else if broken && resp.clicked() && ui.rect_contains_pointer(state) {
                    command = Some((row, Operation::Fix(false)));
                }
                let mut menu = |ui: &mut Ui| {
                    if broken && ui.button("修复…").clicked() {
                        command = Some((row, Operation::Fix(false)));
                        ui.close();
                    }
                    let path = self.row_existing_path(idx);
                    if let Some(act) = row_menu_ui(
                        ui,
                        RowKind::Manager,
                        self.row_command(idx).is_some(),
                        path.is_some(),
                    ) {
                        command = Some((row, Operation::Menu(act, path)));
                    }
                };
                resp.context_menu(&mut menu);
                let mut more = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_center_size(
                            line.right_center() - vec2(24., 0.),
                            vec2(38., 32.),
                        ))
                        .layout(egui::Layout::centered_and_justified(
                            egui::Direction::LeftToRight,
                        )),
                );
                more.push_id(&item.id, |ui| {
                    let button = ui.add(egui::Button::new("•••").frame(false));
                    egui::Popup::menu(&button).show(menu);
                });
                resp.on_hover_text(format!("{}    {}\n{}", item.title, keywords, path));
                if self.manager.broken_only {
                    let mut detail = r;
                    detail.min.y += 35.;
                    label(
                        ui,
                        detail.translate(vec2(10., 0.)),
                        "原路径不可用",
                        12.,
                        pal().text_dim,
                    );
                    let mut tools = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(detail.shrink2(vec2(8., 1.)))
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    );
                    for (name, op) in [
                        ("删除", Operation::Menu(MenuAction::Delete, None)),
                        ("重新指定", Operation::Fix(true)),
                        ("尝试修复", Operation::Fix(false)),
                    ] {
                        if tools.add(action(name, false)).clicked() {
                            command = Some((row, op));
                        }
                    }
                }
            }
        });
        self.manager.scroll_y = output.state.offset.y;
        if let Some((row, op)) = command {
            self.list.selected = row;
            match op {
                Operation::Fix(manual) => self.open_fix(ui.ctx(), manual),
                Operation::Menu(act, path) => match act {
                    MenuAction::Edit => self.open_edit(),
                    MenuAction::Delete => self.request_delete(ui.ctx()),
                    MenuAction::Reveal => self.reveal_selected(),
                    MenuAction::CopyCommand => self.copy_command(),
                    MenuAction::Properties => {
                        if let Some(path) = path {
                            self.show_properties(&path, ui.ctx());
                        }
                    }
                },
            }
        }
        if drag && let Some(hwnd) = main_hwnd() {
            drag_window(hwnd);
            self.save_position();
        }
    }
}

enum Operation {
    Fix(bool),
    Menu(MenuAction, Option<String>),
}

fn cells(row: Rect) -> [Rect; 5] {
    let x = [0., 0.235, 0.395, 0.715, 0.842, 0.95];
    std::array::from_fn(|i| {
        Rect::from_min_max(
            pos2(row.left() + row.width() * x[i] + 9., row.top()),
            pos2(row.left() + row.width() * x[i + 1] - 4., row.bottom()),
        )
    })
}

fn fit_path(ui: &Ui, path: &str, width: f32) -> String {
    let fits = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_string(), FontId::proportional(12.), pal().text_dim)
            .size()
            .x
            <= width
    };
    if fits(path) {
        return path.into();
    }
    let prefix: String = path.chars().take(3).collect();
    let mut out = format!("{prefix}…");
    let mut low = 0;
    let mut high = path.chars().count().saturating_sub(3);
    while low < high {
        let mid = (low + high).div_ceil(2);
        let start = path.char_indices().rev().nth(mid - 1).unwrap().0;
        let candidate = format!("{prefix}…{}", &path[start..]);
        if fits(&candidate) {
            out = candidate;
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    out
}
