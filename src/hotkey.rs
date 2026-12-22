use crate::{Key, MxRunApp, egui};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Parse a human string like "Alt+F1" / "Ctrl+Shift+K" into a HotKey.
pub(crate) fn parse_hotkey(s: &str) -> Option<HotKey> {
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;
    for part in s.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "alt" => mods |= Modifiers::ALT,
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "shift" => mods |= Modifiers::SHIFT,
            "win" | "super" | "meta" => mods |= Modifiers::SUPER,
            k => key = Some(parse_key_code(k)?),
        }
    }
    let mods = if mods.is_empty() { None } else { Some(mods) };
    Some(HotKey::new(mods, key?))
}

fn parse_key_code(k: &str) -> Option<Code> {
    let k = k.trim().to_ascii_lowercase();
    if k.len() == 1 {
        let c = k.chars().next()?;
        if c.is_ascii_alphabetic() {
            // Code::KeyA .. KeyZ
            return Some(match c {
                'a' => Code::KeyA,
                'b' => Code::KeyB,
                'c' => Code::KeyC,
                'd' => Code::KeyD,
                'e' => Code::KeyE,
                'f' => Code::KeyF,
                'g' => Code::KeyG,
                'h' => Code::KeyH,
                'i' => Code::KeyI,
                'j' => Code::KeyJ,
                'k' => Code::KeyK,
                'l' => Code::KeyL,
                'm' => Code::KeyM,
                'n' => Code::KeyN,
                'o' => Code::KeyO,
                'p' => Code::KeyP,
                'q' => Code::KeyQ,
                'r' => Code::KeyR,
                's' => Code::KeyS,
                't' => Code::KeyT,
                'u' => Code::KeyU,
                'v' => Code::KeyV,
                'w' => Code::KeyW,
                'x' => Code::KeyX,
                'y' => Code::KeyY,
                'z' => Code::KeyZ,
                _ => unreachable!(),
            });
        }
        if c.is_ascii_digit() {
            return Some(match c {
                '0' => Code::Digit0,
                '1' => Code::Digit1,
                '2' => Code::Digit2,
                '3' => Code::Digit3,
                '4' => Code::Digit4,
                '5' => Code::Digit5,
                '6' => Code::Digit6,
                '7' => Code::Digit7,
                '8' => Code::Digit8,
                '9' => Code::Digit9,
                _ => unreachable!(),
            });
        }
    }
    match k.as_str() {
        "f1" => Some(Code::F1),
        "f2" => Some(Code::F2),
        "f3" => Some(Code::F3),
        "f4" => Some(Code::F4),
        "f5" => Some(Code::F5),
        "f6" => Some(Code::F6),
        "f7" => Some(Code::F7),
        "f8" => Some(Code::F8),
        "f9" => Some(Code::F9),
        "f10" => Some(Code::F10),
        "f11" => Some(Code::F11),
        "f12" => Some(Code::F12),
        "space" => Some(Code::Space),
        "tab" => Some(Code::Tab),
        _ => None,
    }
}

/// egui key -> display name table for hotkey capture.
const CAPTURE_KEYS: &[(Key, &str)] = &[
    (Key::F1, "F1"),
    (Key::F2, "F2"),
    (Key::F3, "F3"),
    (Key::F4, "F4"),
    (Key::F5, "F5"),
    (Key::F6, "F6"),
    (Key::F7, "F7"),
    (Key::F8, "F8"),
    (Key::F9, "F9"),
    (Key::F10, "F10"),
    (Key::F11, "F11"),
    (Key::F12, "F12"),
    (Key::A, "A"),
    (Key::B, "B"),
    (Key::C, "C"),
    (Key::D, "D"),
    (Key::E, "E"),
    (Key::F, "F"),
    (Key::G, "G"),
    (Key::H, "H"),
    (Key::I, "I"),
    (Key::J, "J"),
    (Key::K, "K"),
    (Key::L, "L"),
    (Key::M, "M"),
    (Key::N, "N"),
    (Key::O, "O"),
    (Key::P, "P"),
    (Key::Q, "Q"),
    (Key::R, "R"),
    (Key::S, "S"),
    (Key::T, "T"),
    (Key::U, "U"),
    (Key::V, "V"),
    (Key::W, "W"),
    (Key::X, "X"),
    (Key::Y, "Y"),
    (Key::Z, "Z"),
    (Key::Num0, "0"),
    (Key::Num1, "1"),
    (Key::Num2, "2"),
    (Key::Num3, "3"),
    (Key::Num4, "4"),
    (Key::Num5, "5"),
    (Key::Num6, "6"),
    (Key::Num7, "7"),
    (Key::Num8, "8"),
    (Key::Num9, "9"),
    (Key::Space, "Space"),
    (Key::Tab, "Tab"),
];

/// Capture the next key combo from egui input. Returns "Alt+F1"-style text.
pub(crate) fn capture_hotkey(ctx: &egui::Context) -> Option<String> {
    let mods = ctx.input(|i| i.modifiers);
    for (key, name) in CAPTURE_KEYS {
        if ctx.input(|i| i.key_pressed(*key)) {
            let mut s = String::new();
            if mods.ctrl {
                s.push_str("Ctrl+");
            }
            if mods.alt {
                s.push_str("Alt+");
            }
            if mods.shift {
                s.push_str("Shift+");
            }
            s.push_str(name);
            return Some(s);
        }
    }
    None
}

impl MxRunApp {
    /// Apply a new hotkey string: re-register live, persist to config.
    pub(crate) fn apply_hotkey(&mut self, new_hotkey: &str) {
        let Some(desktop) = &self.desktop else { return };
        let Some(new_hk) = parse_hotkey(new_hotkey) else {
            self.status = format!("无效快捷键：{new_hotkey}");
            return;
        };
        let old = parse_hotkey(&self.hotkey_str);
        if let Some(old_hk) = old {
            let _ = desktop.hotkeys.unregister(old_hk);
        }
        match desktop.hotkeys.register(new_hk) {
            Ok(_) => {
                self.hotkey_str = new_hotkey.to_string();
                self.store.set_config("hotkey", new_hotkey);
                self.reset_status();
                self.status = format!("快捷键已更新为 {new_hotkey}，立即生效");
            }
            Err(e) => {
                // Roll back to the old hotkey.
                let state = if old.is_some_and(|hk| desktop.hotkeys.register(hk).is_ok()) {
                    "原快捷键仍可用"
                } else {
                    "原快捷键未能恢复，请重新设置"
                };
                self.status = format!("注册失败（可能被占用），{state}。{e}");
            }
        }
    }
}
