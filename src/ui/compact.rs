//! Shared chrome for the two management pages. The launcher has its own spacing.
use super::theme::{
    THEME_KEY, ThemeChoice, apply_card_style, apply_theme_choice, pal, theme_is_light,
};
use crate::{MxRunApp, egui, log_line};
use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

pub(super) fn surface() -> Color32 {
    if theme_is_light() {
        Color32::WHITE
    } else {
        Color32::from_rgb(36, 39, 46)
    }
}
pub(super) fn inset() -> Color32 {
    if theme_is_light() {
        Color32::from_rgb(241, 243, 247)
    } else {
        Color32::from_rgb(23, 25, 31)
    }
}
pub(super) fn border() -> Stroke {
    Stroke::new(
        1.,
        if theme_is_light() {
            Color32::from_gray(221)
        } else {
            Color32::from_rgb(54, 58, 69)
        },
    )
}
pub(super) fn selected() -> Color32 {
    if theme_is_light() {
        Color32::from_rgb(255, 237, 210)
    } else {
        Color32::from_rgb(64, 52, 34)
    }
}
pub(super) const GOLD: Color32 = Color32::from_rgb(255, 190, 80);

/// egui 0.36 subtracts the theme stroke from padding before applying a
/// button's custom stroke. Reserve the same space even when not hovered.
pub(super) fn stable_button_borders(ui: &mut Ui) {
    let widgets = &mut ui.visuals_mut().widgets;
    widgets.inactive.bg_stroke = Stroke::new(widgets.hovered.bg_stroke.width, Color32::TRANSPARENT);
}

pub(super) fn action(label: &str, primary: bool) -> egui::Button<'_> {
    let color = if primary {
        Color32::from_gray(31)
    } else {
        pal().text
    };
    egui::Button::new(egui::RichText::new(label).color(color).size(13.))
        .fill(if primary { GOLD } else { surface() })
        .stroke(if primary { Stroke::NONE } else { border() })
        .corner_radius(5)
        .min_size(vec2(54., 30.))
}

pub(super) fn scroll(id: impl std::hash::Hash + std::fmt::Debug) -> egui::ScrollArea {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        })
}

pub(super) fn label(ui: &Ui, rect: Rect, text: &str, size: f32, color: Color32) {
    ui.painter_at(rect).text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(size),
        color,
    );
}

pub(super) fn icon(ui: &Ui, center: egui::Pos2, texture: egui::TextureId) {
    ui.painter().image(
        texture,
        Rect::from_center_size(center, vec2(22., 22.)),
        Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
        Color32::WHITE,
    );
}

pub(super) fn grid(ui: &Ui, c: egui::Pos2, color: Color32) {
    for x in [-4., 4.] {
        for y in [-4., 4.] {
            ui.painter().rect_stroke(
                Rect::from_center_size(c + vec2(x, y), vec2(5.5, 5.5)),
                1,
                (1.2, color),
                StrokeKind::Inside,
            );
        }
    }
}

impl MxRunApp {
    pub(super) fn change_theme(&mut self, ctx: &egui::Context, choice: ThemeChoice) {
        self.theme = choice;
        self.store.set_config(THEME_KEY, choice.as_str());
        apply_theme_choice(choice);
        apply_card_style(ctx);
        log_line(&format!("theme: {}", choice.as_str()));
        ctx.request_repaint();
    }

    pub(crate) fn open_settings(&mut self) {
        if !self.manager.active {
            self.settings.page = Default::default();
        }
        self.list.pending_delete = None;
        self.settings.visible = true;
        self.status.clear();
    }

    /// Open settings directly on the static shortcut cheat sheet (top-right
    /// `?` icon and tray menu entry). Shares settings window sizing and Esc.
    pub(crate) fn open_help(&mut self) {
        self.list.pending_delete = None;
        self.settings.capturing_hotkey = false;
        self.settings.pending_hotkey = None;
        self.settings.page = super::settings::Page::Shortcuts;
        self.settings.visible = true;
        self.status.clear();
    }

    pub(crate) fn handle_settings_keys(&mut self, ctx: &egui::Context) -> bool {
        if self.settings.capturing_hotkey
            || !ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::F2))
        {
            return false;
        }
        if self.settings.pending_hotkey.take().is_none() {
            self.leave_settings();
        }
        ctx.request_repaint();
        true
    }

    pub(crate) fn leave_settings(&mut self) {
        self.settings.visible = false;
        self.settings.capturing_hotkey = false;
        self.settings.pending_hotkey = None;
        self.want_focus = true;
        self.reset_status();
        if self.files.active || self.calc_mode {
            self.refresh_search();
        }
    }

    pub(super) fn scanning(&self) -> bool {
        self.discovery_pending == Some(true)
            || self.discovery.lock().is_ok_and(|g| g.forced && g.running)
    }

    /// Returns false after navigation so the old page cannot process another click.
    pub(super) fn page_header(&mut self, ui: &mut Ui) -> bool {
        let settings = self.settings.visible;
        let (title, other) = if settings {
            ("设置", "快捷项管理")
        } else {
            ("快捷项管理", "设置")
        };
        ui.spacing_mut().item_spacing.y = 0.;
        stable_button_borders(ui);
        ui.spacing_mut().button_padding = vec2(10., 5.);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 43.), Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(
            r,
            egui::CornerRadius {
                nw: 9,
                ne: 9,
                sw: 0,
                se: 0,
            },
            surface(),
        );
        p.hline(r.x_range(), r.bottom(), border());
        icon(
            ui,
            r.left_center() + vec2(26., 0.),
            self.logo_texture(ui.ctx()),
        );
        label(ui, r.translate(vec2(47., 0.)), "MxRun", 17., pal().text);
        p.vline(
            r.left() + 108.,
            r.center().y - 8. ..=r.center().y + 8.,
            border(),
        );
        label(ui, r.translate(vec2(120., 0.)), title, 14., pal().text);
        let mut controls = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(r.shrink2(vec2(10., 3.)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let close = controls
            .add(egui::Button::new("×").frame(false).min_size(vec2(30., 30.)))
            .on_hover_text("关闭并隐藏窗口")
            .clicked();
        let back = controls
            .add(egui::Button::new("返回").frame(false))
            .on_hover_text("Esc")
            .clicked();
        let (sun, response) = controls.allocate_exact_size(vec2(30., 30.), Sense::click());
        let c = sun.center();
        let stroke = Stroke::new(
            1.25,
            if response.hovered() {
                pal().accent
            } else {
                pal().text_dim
            },
        );
        if theme_is_light() {
            p.circle_filled(c, 7., stroke.color);
            p.circle_filled(c + vec2(3., -3.), 6., surface());
        } else {
            p.circle_stroke(c, 4., stroke);
            for i in 0..8 {
                let dir = egui::Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([c + dir * 6., c + dir * 8.], stroke);
            }
        }
        if response
            .on_hover_text(if theme_is_light() {
                "切换为深色"
            } else {
                "切换为浅色"
            })
            .clicked()
        {
            self.change_theme(
                ui.ctx(),
                if theme_is_light() {
                    ThemeChoice::Dark
                } else {
                    ThemeChoice::Light
                },
            );
        }
        let switch = controls
            .add(egui::Button::new(other).frame(false))
            .clicked();
        if switch && settings {
            self.enter_manage(ui.ctx());
        } else if switch {
            self.open_settings();
        } else if close {
            if self.manager.active {
                self.leave_manage();
            }
            self.leave_settings();
            crate::window::hide_window(ui.ctx());
        } else if back {
            if settings {
                self.leave_settings();
            } else {
                self.leave_manage();
            }
        } else {
            return true;
        }
        ui.ctx().request_repaint();
        false
    }
}
