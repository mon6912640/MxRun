use super::*;
use crate::{Effect, discover, repair};

pub(crate) enum Dialog {
    Clean(Vec<Item>),
    Fix {
        old: Item,
        launches: u32,
        candidate: Option<Item>,
        manual: bool,
        input: String,
        error: String,
    },
}

impl MxRunApp {
    pub(super) fn open_fix(&mut self, ctx: &egui::Context, manual: bool) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
            return;
        };
        let row = &self.items[sc.idx];
        let old = row.item.clone();
        let mut candidate = None;
        if !manual && self.store.meta(&repair::custom_key(&old.id)).is_none() {
            let next = repair::check(&old, &discover::start_menu_roots());
            if next.health == Health::Ok {
                candidate = Some(next);
            }
        }
        self.list.pending_delete = None;
        self.status.clear();
        self.manager.dialog = Some(Dialog::Fix {
            old,
            launches: row.launches,
            candidate,
            manual,
            input: String::new(),
            error: String::new(),
        });
        ctx.request_repaint();
    }

    pub(super) fn manager_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.manager.dialog.take() else {
            return;
        };
        let mut apply = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::new("manager-dialog")).show(ctx, |ui| {
            stable_button_borders(ui);
            ui.set_width(430.);
            ui.spacing_mut().item_spacing.y = 8.;
            match &mut dialog {
                Dialog::Clean(items) => {
                    ui.heading(format!("清理这 {} 个失效项？", items.len()));
                    ui.label("可在「最近删除」中恢复。重装后仍允许自动发现。");
                    scroll("clean-items")
                        .max_height(200.)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for item in items.iter() {
                                ui.label(&item.title);
                                ui.label(
                                    RichText::new(item.icon_target().unwrap_or_default())
                                        .size(12.)
                                        .color(pal().text_dim),
                                );
                            }
                        });
                }
                Dialog::Fix {
                    old,
                    launches,
                    candidate,
                    manual,
                    input,
                    error,
                } => {
                    ui.heading(format!("修复「{}」", truncate_chars(&old.title, 22)));
                    ui.label("原路径不可用");
                    scroll("old-target")
                        .max_height(65.)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.label(old.icon_target().unwrap_or_default());
                        });
                    if *manual {
                        ui.label("新目标（如有启动参数，请一并填写）");
                        if ui
                            .add(egui::TextEdit::singleline(input).desired_width(f32::INFINITY))
                            .changed()
                        {
                            error.clear();
                        }
                    } else {
                        if let Some(item) = candidate {
                            ui.colored_label(pal().ok, "已找到可用目标");
                            ui.label(item.icon_target().unwrap_or_default());
                        } else {
                            ui.colored_label(pal().danger, "未找到可靠的新位置，请手动指定。");
                        }
                        if ui.button("重新指定").clicked() {
                            *manual = true;
                        }
                    }
                    ui.label(format!("保留关键词、参数历史和 {launches} 次启动记录。"));
                    if !error.is_empty() {
                        ui.colored_label(pal().danger, error.as_str());
                    }
                }
            }
            ui.horizontal(|ui| {
                cancel = ui.add(action("取消", false)).clicked();
                let enabled = match &dialog {
                    Dialog::Clean(_) => true,
                    Dialog::Fix {
                        manual: true,
                        input,
                        ..
                    } => !input.trim().is_empty(),
                    Dialog::Fix { candidate, .. } => candidate.is_some(),
                };
                let name = if matches!(dialog, Dialog::Clean(_)) {
                    "确认清理"
                } else {
                    "应用修复"
                };
                apply = ui.add_enabled(enabled, action(name, true)).clicked();
            });
        });
        if cancel || modal.should_close() {
            self.want_focus = true;
            return;
        }
        if !apply {
            self.manager.dialog = Some(dialog);
            return;
        }
        match &mut dialog {
            Dialog::Clean(items) => {
                self.status = match self.store.clean_broken(items) {
                    Ok(()) => format!("已清理 {} 项，可在最近删除中恢复", items.len()),
                    Err(e) => format!("清理失败：{e}"),
                };
            }
            Dialog::Fix {
                old,
                manual,
                candidate,
                input,
                error,
                ..
            } => {
                if !self.items.iter().any(|r| r.item == *old) {
                    self.status = "快捷项已变更，请重新检查".into();
                    return;
                }
                let next = if *manual {
                    retarget(old, input)
                } else {
                    candidate.take()
                };
                if let Some(item) = next
                    && health_of(&item) == Health::Ok
                {
                    self.status = match self.store.upsert_item(&item) {
                        Ok(()) => {
                            if *manual {
                                self.store.set_meta(&repair::custom_key(&item.id), "1");
                            }
                            format!("已修复「{}」", item.title)
                        }
                        Err(e) => format!("修复失败：{e}"),
                    };
                } else {
                    *error = "目标不可用，请检查路径后重试".into();
                    self.manager.dialog = Some(dialog);
                    return;
                }
            }
        }
        self.rebuild_index(ctx);
        self.refresh_search();
        self.want_focus = true;
    }
}

fn retarget(old: &Item, input: &str) -> Option<Item> {
    let mut next = old.clone();
    let target = match &mut next.actions.first_mut()?.effect {
        Effect::Open { target }
        | Effect::Run { line: target }
        | Effect::Reveal { path: target } => target,
        _ => return None,
    };
    *target = input.trim().into();
    next.health = Health::Ok;
    Some(next)
}

#[test]
fn manual_repair_only_changes_the_target_and_health() {
    let mut original = crate::store::seed_items().remove(0);
    original.health = Health::Broken;
    let updated = retarget(&original, "  D:/New Path/music.exe  ").unwrap();
    assert_eq!(updated.icon_target(), Some("D:/New Path/music.exe"));
    assert_eq!(updated.health, Health::Ok);
    assert_eq!(updated.id, original.id);
    assert_eq!(updated.keywords, original.keywords);
    assert_eq!(updated.source, original.source);
    assert_eq!(updated.arg, original.arg);
}
