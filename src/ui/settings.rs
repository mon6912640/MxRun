mod files;
use crate::icons::ICON_LOGO_64;
use crate::ui::rows::truncate_chars;
use crate::ui::theme::{SYSTEM_LIGHT, ThemeChoice, pal};
use crate::{
    DISCOVERY_KEY, DOWNLOAD_URL, Duration, FontId, Key, MxRunApp, Ordering, RichText,
    capture_hotkey, current_exe_path, egui, exe_build_stamp, integrate, log_line,
};

use super::compact::*;
use egui::{Align2, Color32, Rect, Sense, StrokeKind, Ui, pos2, vec2};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub(crate) enum Page {
    #[default]
    General,
    Appearance,
    Files,
    Discovery,
    Integration,
    Shortcuts,
    About,
}
const PAGES: [(Page, &str); 7] = [
    (Page::General, "常规"),
    (Page::Appearance, "外观"),
    (Page::Files, "文件搜索"),
    (Page::Discovery, "自动发现"),
    (Page::Integration, "系统集成"),
    (Page::Shortcuts, "快捷键"),
    (Page::About, "关于"),
];

/// Cheat-sheet cards: (title, [(keys, action)]). Static slices only — no
/// String allocation, no tooltips, no external files. Keep in sync with
/// `src/input.rs` (`digit_verdict`, `bare_digit_row`, `consume_digit`) and
/// `src/app/frame.rs` shortcut handling.
const CHEAT_DIGITS: &[(&str, &str)] = &[
    ("空框 1-8", "直接启动第 1 到 8 行"),
    ("词尾加数字", "原词无数字且列表不变时执行"),
    ("#N", "输入数字立即执行，如 b#3"),
    ("Ctrl/Alt+数字", "立即执行对应行"),
];
const CHEAT_COMMON: &[(&str, &str)] = &[
    ("Enter", "执行选中项；无匹配时新建"),
    ("空格", "执行当前选中项"),
    ("Insert / F2", "新建 / 编辑快捷项"),
    ("Delete", "连按两次删除，其它键取消"),
];
const CHEAT_LIST: &[(&str, &str)] = &[
    ("Ctrl+L", "开关最近 7 天使用列表"),
    ("Ctrl+C", "复制命令行（@ 下复制路径）"),
    ("Ctrl+D", "定位此项（@ 下可 Ctrl+Enter）"),
    ("Esc", "先清空输入，再按隐藏窗口"),
];
const CHEAT_MODES: &[(&str, &str)] = &[
    ("@", "文件搜索（支持 ext: 等语法）"),
    ("=", "计算器（回车不执行）"),
    ("带 * 的项", "回车弹参数输入框"),
    ("Ctrl+S", "@ 下弹卡片转为快捷项"),
];

pub(super) fn symbol(ui: &Ui, page: Page, c: egui::Pos2, color: Color32) {
    let p = ui.painter();
    let s = egui::Stroke::new(1.3, color);
    let at = |x, y| c + vec2(x, y);
    match page {
        Page::General => {
            for (x, y) in [(-3., -5.), (3., 0.), (-1., 5.)] {
                p.line_segment([at(-7., y), at(7., y)], s);
                p.circle(at(x, y), 1.8, surface(), s);
            }
        }
        Page::Appearance => {
            p.circle_stroke(c, 7., s);
            for (x, y) in [(-3., -2.), (1., -4.), (4., 0.), (-3., 2.)] {
                p.circle_filled(at(x, y), 1.2, color);
            }
        }
        Page::Files => {
            p.circle_stroke(at(-1.5, -1.5), 5.3, s);
            p.line_segment([at(2.5, 2.5), at(7., 7.)], s);
        }
        Page::Discovery => {
            for r in [3.5, 7.] {
                p.circle_stroke(c, r, s);
            }
            p.line_segment([c, at(7., -7.)], s);
        }
        Page::Integration => grid(ui, c, color),
        Page::Shortcuts => {
            p.rect_stroke(Rect::from_center_size(c, vec2(15., 11.)), 2., s, StrokeKind::Inside);
            for dx in [-4., 0., 4.] {
                p.line_segment([c + vec2(dx, -1.5), c + vec2(dx, 1.)], s);
            }
            p.line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, 3.5)], s);
        }
        Page::About => {
            p.circle_stroke(c, 7., s);
            p.line_segment([c, at(0., 4.)], s);
            p.circle_filled(at(0., -3.), 1., color);
        }
    }
}

fn tile(ui: &mut Ui, height: f32, title: &str, detail: &str, click: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(
        vec2(ui.available_width(), height),
        if click {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    p.rect(
        r,
        5,
        surface(),
        if click && resp.hovered() {
            egui::Stroke::new(1., pal().accent)
        } else {
            border()
        },
        StrokeKind::Inside,
    );
    if !click {
        let start = r.left() + 1.;
        for i in 0..60 {
            let width = (r.width() - 2.) / 60.;
            let color = surface().lerp_to_gamma(selected(), i as f32 / 59.);
            p.rect_filled(
                Rect::from_min_size(
                    pos2(start + i as f32 * width, r.top() + 2.),
                    vec2(width + 1., r.height() - 4.),
                ),
                0,
                color,
            );
        }
        for x in 0..22 {
            for y in 0..5 {
                p.circle_filled(
                    r.right_top() + vec2(-10. - 12. * x as f32, 9. + 12. * y as f32),
                    1.,
                    pal().accent.gamma_multiply(0.2),
                );
            }
        }
    }
    label(ui, r.translate(vec2(44., -10.)), title, 14., pal().text);
    label(ui, r.translate(vec2(44., 10.)), detail, 12., pal().text_dim);
    resp
}

fn toggle(ui: &mut Ui, title: &str, detail: &str, on: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.), Sense::click());
    let p = ui.painter();
    p.rect(
        r,
        5,
        surface(),
        if resp.hovered() {
            egui::Stroke::new(1., pal().accent)
        } else {
            border()
        },
        StrokeKind::Inside,
    );
    label(ui, r.translate(vec2(16., -10.)), title, 14., pal().text);
    label(ui, r.translate(vec2(16., 10.)), detail, 12., pal().text_dim);
    let c = r.right_center() - vec2(34., 0.);
    p.rect_filled(
        Rect::from_center_size(c, vec2(38., 21.)),
        11,
        if on { GOLD } else { pal().grip },
    );
    p.circle_filled(
        c + vec2(if on { 9. } else { -9. }, 0.),
        8.,
        if on {
            Color32::from_rgb(54, 36, 12)
        } else {
            Color32::WHITE
        },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

impl MxRunApp {
    pub(crate) fn render_settings(&mut self, ui: &mut Ui) {
        if !self.page_header(ui) {
            return;
        }
        let mut body = ui.available_rect_before_wrap();
        let mut side = body;
        side.set_width(150.);
        body.min.x = side.right();
        ui.painter().rect_filled(side, 0, inset());
        ui.painter().vline(side.right(), side.y_range(), border());
        let mut title = "";
        for (i, (page, name)) in PAGES.into_iter().enumerate() {
            let r = Rect::from_min_size(side.min + vec2(8., 12. + i as f32 * 38.), vec2(134., 36.));
            let response = ui.interact(r, ui.id().with(page), Sense::click());
            if response.clicked() && page != self.settings.page {
                self.settings.page = page;
                self.settings.capturing_hotkey = false;
                self.settings.pending_hotkey = None;
                self.status.clear();
            }
            let active = self.settings.page == page;
            if active {
                title = name;
                ui.painter().rect_filled(r, 5, selected());
                ui.painter().rect_filled(
                    Rect::from_min_size(r.min + vec2(0., 9.), vec2(3., 18.)),
                    2,
                    pal().accent,
                );
            } else if response.hovered() {
                ui.painter().rect_filled(r, 5, pal().hover_bg);
            }
            symbol(
                ui,
                page,
                r.left_center() + vec2(21., 0.),
                if active { pal().accent } else { pal().text_dim },
            );
            label(
                ui,
                r.translate(vec2(40., 0.)),
                name,
                14.,
                if active { pal().text } else { pal().text_dim },
            );
        }
        let version = format!(
            "v{}   {}",
            env!("CARGO_PKG_VERSION"),
            if self.settings.portable {
                "便携版"
            } else {
                ""
            }
        );
        ui.painter().text(
            side.left_bottom() + vec2(16., -15.),
            Align2::LEFT_BOTTOM,
            version,
            FontId::proportional(12.),
            pal().text_dim,
        );
        body = body.shrink2(vec2(18., 12.));
        ui.painter().text(
            body.min + vec2(0., 4.),
            Align2::LEFT_TOP,
            title,
            FontId::proportional(18.),
            pal().text,
        );
        body.min.y += 39.;
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(body));
        content.spacing_mut().item_spacing.y = 7.;
        scroll(("settings", self.settings.page)).show(&mut content, |ui| {
            ui.set_width(ui.available_width());
            match self.settings.page {
                Page::General => self.general(ui),
                Page::Appearance => self.render_theme_settings(ui),
                Page::Files => self.render_file_settings(ui),
                Page::Discovery => self.render_discovery_settings(ui),
                Page::Integration => self.render_integration(ui),
                Page::Shortcuts => self.render_shortcuts(ui),
                Page::About => self.render_about(ui),
            }
            if !self.status.is_empty() {
                ui.label(RichText::new(&self.status).size(12.).color(
                    if self.status.contains("失败") {
                        pal().danger
                    } else {
                        pal().text_dim
                    },
                ));
            }
        });
    }

    /// One-screen cheat sheet (two columns of static cards, no scrolling on
    /// the default 800×410 settings card). Drawn at explicit coordinates so
    /// nothing wraps or shifts between rows.
    fn render_shortcuts(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 6.0;
        let col_w = ((ui.available_width() - 14.0) * 0.5).max(100.0);
        let card = |ui: &mut Ui, title: &str, rows: &[(&str, &str)]| {
            let h = 28.0 + rows.len() as f32 * 21.0 + 6.0;
            let (r, _) = ui.allocate_exact_size(vec2(col_w, h), Sense::hover());
            ui.painter().rect(r, 5., surface(), border(), StrokeKind::Inside);
            ui.painter().text(
                pos2(r.left() + 12.0, r.top() + 16.0),
                Align2::LEFT_CENTER,
                title,
                FontId::proportional(13.0),
                pal().accent,
            );
            ui.painter().hline(
                (r.left() + 12.0)..=(r.right() - 12.0),
                r.top() + 27.0,
                border(),
            );
            for (i, (keys, desc)) in rows.iter().enumerate() {
                let y = r.top() + 38.0 + i as f32 * 21.0;
                ui.painter().text(
                    pos2(r.left() + 12.0, y),
                    Align2::LEFT_CENTER,
                    *keys,
                    FontId::proportional(12.0),
                    pal().text,
                );
                ui.painter().text(
                    pos2(r.left() + 116.0, y),
                    Align2::LEFT_CENTER,
                    *desc,
                    FontId::proportional(12.0),
                    pal().text_dim,
                );
            }
        };

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                card(ui, "数字选行", CHEAT_DIGITS);
                card(ui, "常用按键", CHEAT_COMMON);
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                card(ui, "列表与窗口", CHEAT_LIST);
                card(ui, "模式与文件搜索", CHEAT_MODES);
            });
        });
        for line in [
            "F5：重扫开始菜单并修复路径（仅主列表） · 「;」「'」分别执行第 2 / 3 行",
            "只输 @：按 MxRun 内打开次数列常开文件 · 无匹配时 Ctrl+F 转搜文件",
        ] {
            let (foot_r, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 19.0), Sense::hover());
            ui.painter().text(
                pos2(foot_r.left(), foot_r.center().y),
                Align2::LEFT_CENTER,
                line,
                FontId::proportional(11.5),
                pal().text_faint,
            );
        }
    }

    fn general(&mut self, ui: &mut Ui) {
        let r = tile(ui, 66., "呼出快捷键", "显示或隐藏 MxRun", false).rect;
        let c = r.left_center() + vec2(23., 0.);
        ui.painter().rect_stroke(
            Rect::from_center_size(c, vec2(18., 13.)),
            2,
            (1.2, pal().accent),
            StrokeKind::Inside,
        );
        for x in -1..=1 {
            for y in [-2., 2.] {
                ui.painter()
                    .circle_filled(c + vec2(x as f32 * 4., y), 1., pal().accent);
            }
        }
        let mut bar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(r.shrink2(vec2(14., 4.)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        if self.settings.capturing_hotkey {
            if bar.add(action("取消", false)).clicked() || ui.input(|i| i.key_pressed(Key::Escape))
            {
                self.settings.capturing_hotkey = false;
            } else if let Some(captured) = capture_hotkey(ui.ctx()) {
                self.settings.capturing_hotkey = false;
                self.settings.pending_hotkey = Some(captured);
            }
            bar.label("请按下新组合键，Esc 取消");
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        } else {
            if let Some(pending) = self.settings.pending_hotkey.clone() {
                if bar.add(action("保存", true)).clicked() {
                    self.apply_hotkey(&pending);
                    self.settings.pending_hotkey = None;
                }
                if bar.add(action("取消", false)).clicked() {
                    self.settings.pending_hotkey = None;
                }
            } else if bar
                .add(action("修改", false))
                .on_hover_text("Alt / Ctrl / Shift 搭配字母、数字、F1–F12、Space 或 Tab")
                .clicked()
            {
                self.settings.capturing_hotkey = true;
                self.status.clear();
            }
            let value = self
                .settings
                .pending_hotkey
                .as_ref()
                .unwrap_or(&self.hotkey_str);
            for (i, key) in value.split('+').rev().enumerate() {
                if i > 0 {
                    bar.label("+");
                }
                let (key_rect, _) = bar.allocate_exact_size(
                    vec2((key.len() as f32 * 8. + 14.).max(38.), 34.),
                    Sense::hover(),
                );
                let p = bar.painter();
                p.rect_filled(
                    key_rect.translate(vec2(0., 3.)),
                    5,
                    if i == 0 {
                        Color32::from_rgb(177, 104, 16)
                    } else {
                        pal().grip
                    },
                );
                p.rect(
                    key_rect,
                    5,
                    if i == 0 { GOLD } else { surface() },
                    border(),
                    StrokeKind::Inside,
                );
                p.text(
                    key_rect.center(),
                    Align2::CENTER_CENTER,
                    key.trim(),
                    FontId::proportional(16.),
                    if i == 0 { Color32::BLACK } else { pal().text },
                );
            }
        }
        let on = integrate::autostart_enabled();
        if toggle(ui, "开机自动启动", "登录 Windows 后静默驻留托盘", on) {
            let outcome = if on {
                integrate::disable_autostart()
            } else {
                current_exe_path()
                    .ok_or_else(|| "找不到自身路径".to_owned())
                    .and_then(|exe| integrate::enable_autostart(&exe))
            };
            self.status = match outcome {
                Ok(()) => if on {
                    "已关闭开机自启"
                } else {
                    "已开启静默自启"
                }
                .into(),
                Err(e) => format!("操作失败：{e}"),
            };
            log_line(&format!("autostart: {}", self.status));
        }
        self.discovery_toggle(ui);
        self.library_tile(ui);
    }

    fn library_tile(&mut self, ui: &mut Ui) {
        let counts = format!("共 {} 项    {} 项失效", self.items.len(), self.broken_count);
        let resp = tile(ui, 60., "快捷项管理", &counts, true);
        let r = resp.rect;
        grid(ui, r.left_center() + vec2(23., 0.), pal().text_dim);
        for (i, target) in self
            .items
            .iter()
            .filter_map(|it| it.item.icon_target())
            .take(4)
            .enumerate()
        {
            if let Some(t) = self.icons.get(target) {
                icon(
                    ui,
                    r.right_center() - vec2(117. - 22. * i as f32, 0.),
                    t.id(),
                );
            }
        }
        ui.painter().text(
            r.right_center() - vec2(20., 0.),
            Align2::CENTER_CENTER,
            "›",
            FontId::proportional(20.),
            pal().text_dim,
        );
        if resp.clicked() {
            self.enter_manage(ui.ctx());
        }
    }
    /// The app mark for the settings page: uploaded the first time that page is
    /// drawn, then reused (a per-frame `load_texture` would re-upload 16 KB each
    /// time).
    pub(crate) fn logo_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        self.logo
            .get_or_insert_with(|| {
                let image = egui::ColorImage::from_rgba_unmultiplied([64, 64], ICON_LOGO_64);
                ctx.load_texture("mxrun-logo", image, egui::TextureOptions::LINEAR)
            })
            .id()
    }

    fn render_about(&mut self, ui: &mut egui::Ui) {
        ui.heading(format!("MxRun v{}", env!("CARGO_PKG_VERSION")));
        ui.label(format!("构建时间  {}", exe_build_stamp()));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("下载地址").size(13.0));
            ui.add_space(8.0);
            let link = ui.add(
                egui::Label::new(RichText::new(DOWNLOAD_URL).size(12.0).color(pal().accent))
                    .sense(egui::Sense::click()),
            );
            if link.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if link.on_hover_text("点击在浏览器里打开").clicked() {
                match open::that(DOWNLOAD_URL) {
                    Ok(()) => {
                        log_line("about: opened the download url");
                        self.status = "已在浏览器打开下载地址".to_string();
                    }
                    Err(e) => {
                        log_line(&format!("about: open url failed: {e}"));
                        self.status = format!("打不开浏览器：{e}");
                    }
                }
            }
            // A deliberate target: the stock button is ~34×18, a small thing to
            // hit right next to a long link (measured 2026-10-17 — an automated
            // click aimed at the button landed on the link instead).
            let copy = ui.add(
                egui::Button::new(RichText::new("复制").size(12.0))
                    .min_size(egui::vec2(52.0, 20.0)),
            );
            if copy.clicked() {
                ui.ctx().copy_text(DOWNLOAD_URL.to_string());
                log_line("about: copied the download url");
                self.status = "已复制下载地址".to_string();
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new("便携包只在这个仓库的 Releases 页发布，没有其他分发渠道。")
                .size(11.0)
                .color(pal().text_faint),
        );
    }
    fn render_theme_settings(&mut self, ui: &mut Ui) {
        let width = (ui.available_width() - 16.) / 3.;
        ui.horizontal(|ui| {
            for choice in [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark] {
                let (r, response) = ui.allocate_exact_size(vec2(width, 104.), Sense::click());
                let p = ui.painter();
                let chosen = self.theme == choice;
                p.rect(
                    r,
                    5,
                    surface(),
                    if chosen || response.hovered() {
                        egui::Stroke::new(1.5, pal().accent)
                    } else {
                        border()
                    },
                    StrokeKind::Inside,
                );
                let mut preview = r.shrink(10.);
                preview.max.y -= 24.;
                let light = choice == ThemeChoice::Light
                    || (choice == ThemeChoice::System && SYSTEM_LIGHT.load(Ordering::Relaxed));
                p.rect_filled(preview, 4, Color32::from_gray(if light { 237 } else { 26 }));
                for i in 0..3 {
                    let pos = preview.min + vec2(9., 9. + i as f32 * 15.);
                    p.rect_filled(
                        Rect::from_min_size(pos, vec2(10., 10.)),
                        2,
                        if i == 0 { GOLD } else { Color32::GRAY },
                    );
                    p.rect_filled(
                        Rect::from_min_size(pos + vec2(16., 3.), vec2(preview.width() * 0.55, 4.)),
                        2,
                        Color32::from_gray(if light { 95 } else { 190 }),
                    );
                }
                p.text(
                    r.center_bottom() - vec2(0., 8.),
                    Align2::CENTER_BOTTOM,
                    choice.label(),
                    FontId::proportional(14.),
                    if chosen { pal().accent } else { pal().text },
                );
                if response.clicked() {
                    self.change_theme(ui.ctx(), choice);
                }
            }
        });
        ui.label(if SYSTEM_LIGHT.load(Ordering::Relaxed) {
            "Windows 当前为浅色"
        } else {
            "Windows 当前为深色"
        });
    }

    fn discovery_toggle(&mut self, ui: &mut Ui) {
        let enabled = self.store.get_config(DISCOVERY_KEY).as_deref() != Some("0");
        if toggle(
            ui,
            "自动发现应用",
            "启动时扫描开始菜单、桌面和 Windows 商店应用",
            enabled,
        ) {
            self.store
                .set_config(DISCOVERY_KEY, if enabled { "0" } else { "1" });
            if self.discovery_pending != Some(true) {
                self.discovery_pending = (!enabled).then_some(false);
            }
            self.status = if enabled {
                "已关闭自动发现，已有快捷项会保留"
            } else {
                "已开启自动发现"
            }
            .into();
            log_line(&format!("discover: switched {}", !enabled));
        }
    }

    fn render_discovery_settings(&mut self, ui: &mut Ui) {
        self.discovery_toggle(ui);
        let busy = self.scanning();
        ui.horizontal(|ui| {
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
                    .min_size(vec2(88., 30.)),
                )
                .clicked()
            {
                self.request_refresh(ui.ctx());
            }
            let note = if self.discovery_note.is_empty() {
                "本次运行尚无扫描结果"
            } else {
                &self.discovery_note
            };
            ui.add(egui::Label::new(note).truncate());
        });
        ui.label(RichText::new("按真实路径去重，跳过卸载程序和帮助文档。手工添加的快捷项会保留，主动删除的快捷项不会再次导入。").size(12.).color(pal().text_dim));
        self.library_tile(ui);
        if self.broken_count > 0 && ui.button("查看失效项").clicked() {
            self.enter_manage(ui.ctx());
            self.list.input.clear();
            self.set_filter(None, true, false);
        }
    }

    fn render_integration(&mut self, ui: &mut Ui) {
        let sendto = integrate::sendto_installed();
        let menu = integrate::shell_menu_installed();
        if toggle(
            ui,
            "发送到菜单",
            "在资源管理器中通过「发送到」添加快捷项",
            sendto,
        ) {
            let outcome = if sendto {
                integrate::uninstall_sendto()
            } else {
                integrate::install_sendto().map(|_| ())
            };
            self.integration_result(outcome, !sendto);
        }
        if toggle(
            ui,
            "资源管理器右键菜单",
            "在文件、目录和目录空白处显示添加入口",
            menu,
        ) {
            let outcome = if menu {
                integrate::uninstall_shell_menu()
            } else {
                integrate::install_shell_menu().map(|_| ())
            };
            self.integration_result(outcome, !menu);
        }
        ui.label(
            RichText::new("仅对当前用户生效。添加快捷项时会弹出确认框。")
                .size(12.)
                .color(pal().text_dim),
        );
    }

    fn integration_result(&mut self, outcome: Result<(), String>, enabled: bool) {
        self.status = match outcome {
            Ok(()) => {
                integrate::mark_integration_asked();
                if enabled {
                    "已加入菜单"
                } else {
                    "已移除菜单"
                }
                .into()
            }
            Err(e) => format!("操作失败：{e}"),
        };
        log_line(&format!("integration: {}", self.status));
    }
}
