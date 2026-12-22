use crate::{AtomicBool, Color32, Ordering, egui, log_line};

// ---------- palette ----------
//
// The card's colours live in *two* tables, picked at runtime. They used to be
// scattered as `from_gray(78)` … `from_gray(150)` in a couple of dozen places —
// seven greys with no hierarchy, which is what made the card look muddy. Three
// tiers now, plus the accent, and a light twin for the light theme.
//
// `pal()` is a plain atomic read: the theme changes about once in a session, and
// threading a `&Palette` through every closure that draws a row was not worth
// the borrow friction.
pub(crate) struct Palette {
    /// Card background. Opaque on purpose: translucency hurt reading (2026-09-19).
    pub(crate) card: Color32,
    /// 1px hairline around the card; scaled by the summon animation.
    pub(crate) stroke_alpha: f32,
    /// Primary text: item titles, headings.
    pub(crate) text: Color32,
    /// Secondary text: the detail line, notes, hints that must stay readable.
    pub(crate) text_dim: Color32,
    /// Tertiary text: status line, launch counts, the "未启动" placeholder.
    pub(crate) text_faint: Color32,
    /// Matched characters and the keyword column.
    pub(crate) accent: Color32,
    /// Success / enabled state.
    pub(crate) ok: Color32,
    /// Delete confirmation.
    pub(crate) danger: Color32,
    /// Selected row: a quiet wash plus a 3px accent bar on the left.
    pub(crate) selected_bg: Color32,
    /// Hovered row: fainter still, and it never moves the selection.
    pub(crate) hover_bg: Color32,
    /// The drag grip on the title strip.
    pub(crate) grip: Color32,
    /// The mode chip's background.
    pub(crate) chip_bg: Color32,
    /// Scroll bar handle (idle / hovered).
    pub(crate) scroll: Color32,
    pub(crate) scroll_hover: Color32,
}

const DARK: Palette = Palette {
    card: Color32::from_rgb(26, 27, 34),
    stroke_alpha: 24.0,
    text: Color32::from_gray(235),
    text_dim: Color32::from_gray(155),
    text_faint: Color32::from_gray(105),
    accent: Color32::from_rgb(255, 190, 80),
    ok: Color32::from_rgb(140, 220, 140),
    danger: Color32::from_rgb(255, 140, 120),
    selected_bg: Color32::from_rgba_premultiplied(15, 15, 15, 15),
    hover_bg: Color32::from_rgba_premultiplied(8, 8, 8, 8),
    grip: Color32::from_gray(74),
    chip_bg: Color32::from_rgba_premultiplied(10, 10, 10, 10),
    scroll: Color32::from_gray(52),
    scroll_hover: Color32::from_gray(78),
};

const LIGHT: Palette = Palette {
    // Slightly cool white, so it does not glare like pure #FFF under a lamp.
    card: Color32::from_rgb(250, 250, 252),
    stroke_alpha: 26.0,
    text: Color32::from_gray(24),
    text_dim: Color32::from_gray(96),
    text_faint: Color32::from_gray(140),
    // The dark theme's amber is unreadable on white; this is the same hue,
    // darkened until it passes on a light background.
    accent: Color32::from_rgb(176, 106, 0),
    ok: Color32::from_rgb(20, 128, 64),
    danger: Color32::from_rgb(196, 40, 40),
    selected_bg: Color32::from_rgba_premultiplied(14, 14, 14, 14),
    hover_bg: Color32::from_rgba_premultiplied(7, 7, 7, 7),
    grip: Color32::from_gray(198),
    chip_bg: Color32::from_rgba_premultiplied(10, 10, 10, 10),
    scroll: Color32::from_gray(198),
    scroll_hover: Color32::from_gray(168),
};

/// Config key for the theme choice (`system` / `dark` / `light`).
pub(crate) const THEME_KEY: &str = "theme";

/// 0 = dark, 1 = light. See [`pal`].
static THEME_LIGHT: AtomicBool = AtomicBool::new(false);

pub(crate) fn pal() -> &'static Palette {
    if THEME_LIGHT.load(Ordering::Relaxed) {
        &LIGHT
    } else {
        &DARK
    }
}

pub(crate) fn theme_is_light() -> bool {
    THEME_LIGHT.load(Ordering::Relaxed)
}

/// The user's theme choice — `system` (default) / `dark` / `light`, stored in
/// the config table under `theme`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThemeChoice {
    System,
    Dark,
    Light,
}

impl ThemeChoice {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ThemeChoice::System => "system",
            ThemeChoice::Dark => "dark",
            ThemeChoice::Light => "light",
        }
    }

    pub(crate) fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => ThemeChoice::Dark,
            "light" => ThemeChoice::Light,
            _ => ThemeChoice::System,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => "跟随系统",
            ThemeChoice::Dark => "深色",
            ThemeChoice::Light => "浅色",
        }
    }
}

/// Is Windows itself in light mode?
///
/// `AppsUseLightTheme` under the personalisation key; a missing value counts as
/// dark, which is the theme this card was designed against.
pub(crate) fn system_theme_is_light() -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, REG_DWORD, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    unsafe {
        let mut key = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut key,
        )
        .is_err()
        {
            return false;
        }
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = Default::default();
        let ok = RegQueryValueExW(
            key,
            windows::core::PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok()
            && kind == REG_DWORD;
        let _ = RegCloseKey(key);
        ok && value != 0
    }
}

/// Resolve a choice into the active palette. `MXRUN_THEME` (`system|dark|light`)
/// wins over the stored setting — that is how the screenshots and quick A/B
/// runs drive it.
pub(crate) fn apply_theme_choice(choice: ThemeChoice) {
    let choice = match std::env::var("MXRUN_THEME") {
        Ok(v) if !v.trim().is_empty() => ThemeChoice::parse(&v),
        _ => choice,
    };
    // Remember what Windows itself says, so the settings page can describe the
    // *system* rather than whatever override happens to be in force.
    let system = system_theme_is_light();
    SYSTEM_LIGHT.store(system, Ordering::Relaxed);
    let light = match choice {
        ThemeChoice::Dark => false,
        ThemeChoice::Light => true,
        ThemeChoice::System => system,
    };
    THEME_LIGHT.store(light, Ordering::Relaxed);
}

/// What Windows reported the last time we looked.
pub(crate) static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);

/// Card-wide styling: a scroll bar that does not shout.
///
/// The list is keyboard-driven most of the time, so the bar is only a hint that
/// there is more — egui's default is wide and bright enough to pull the eye away
/// from the rows. (eframe 0.36 has no `style` hook on `App`, so this runs once
/// per frame from `ui`; it is a handful of field writes.)
pub(crate) fn apply_card_style(ctx: &egui::Context) {
    // egui's own widgets (real text fields, buttons, checkboxes, scroll bars)
    // need matching visuals — the palette only covers what we draw by hand.
    ctx.set_visuals(if theme_is_light() {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    });
    let p = pal();
    ctx.all_styles_mut(|style| {
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
        style.visuals.widgets.inactive.bg_fill = p.scroll;
        style.visuals.widgets.hovered.bg_fill = p.scroll_hover;
        style.visuals.widgets.active.bg_fill = p.scroll_hover;
        // Text fields sit on the card, which we paint ourselves: without this
        // egui would put its own (much darker) field background behind the
        // search box and the card's fill would be covered up.
        style.visuals.extreme_bg_color = Color32::TRANSPARENT;
    });
}

/// Load a CJK font (Microsoft YaHei) so Chinese text doesn't render as tofu.
/// egui's bundled fonts cover Latin only — without this every Chinese
/// character shows as an empty box.
pub(crate) fn install_cjk_font(ctx: &egui::Context) {
    // Debug: skip the CJK font (`MXRUN_NO_FONT=1`). Exists to *measure* what the
    // font costs — it is the largest thing we load ourselves (msyh.ttc is
    // 18.8 MB), and "why is the launcher bigger than AltRun" needs numbers, not
    // guesses (2026-10-14).
    if std::env::var_os("MXRUN_NO_FONT").is_some() {
        log_line("fonts: CJK font skipped (MXRUN_NO_FONT)");
        return;
    }
    const CANDIDATES: [&str; 3] = [
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/simsun.ttc",
    ];
    for path in CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "cjk".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
    eprintln!("warning: no CJK font found, Chinese text will not render");
}
