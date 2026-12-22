#![windows_subsystem = "windows"]

//! MxRun - a modern keyboard launcher.
//!
//! Core loop: global hotkey (default Alt+F1, configurable) toggles a
//! borderless, translucent, rounded egui window. Keystrokes are fuzzy-matched
//! with nucleo (scored, not just filtered), ranked with frecency, and rendered
//! with matched characters highlighted. Enter executes, Esc hides, F2 edits the selected item.
//!
//! Event architecture: global hotkey / tray / tray-menu events are polled on
//! a DEDICATED BACKGROUND THREAD (not inside `App::ui`), because eframe's
//! event loop sleeps while the window is hidden — polling inside `ui()`
//! would silently stop and the window could never be re-shown. The thread
//! pushes viewport commands into a cloned `egui::Context` (plus an
//! `Arc<AtomicBool>` to request the settings view) and calls
//! `request_repaint` to wake the UI.

mod app;
mod discover;
mod exec;
mod file_mode;
mod filesearch;
mod health;
mod hotkey;
mod icons;
mod import;
mod input;
mod integrate;
mod ipc;
mod repair;
mod search;
mod search_box;
mod startup;
mod store;
mod tray;
mod ui;
mod window;

use app::MxRunApp;
use file_mode::*;
use health::*;
use hotkey::{capture_hotkey, parse_hotkey};
use icons::*;
use input::*;
use search::*;
use ui::theme::*;
use window::*;

use eframe::egui;
use egui::{Color32, FontId, Key, RichText, TextFormat, text::LayoutJob};
use global_hotkey::GlobalHotKeyManager;
use nucleo_matcher::{
    Config, Matcher,
    pattern::{CaseMatching, Normalization, Pattern},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use store::{
    Action, ArgSpec, BuiltinVerb, Effect, Health, Item, LaunchMode, PARAM_HISTORY_LIMIT, Source,
    Store, frecency_bonus,
};
use tray_icon::TrayIcon;
use ui::forms::*;
use ui::rows::*;

const MAX_ROWS: usize = 8;
const DEFAULT_HOTKEY: &str = "Alt+F1";

/// Where this thing can be downloaded from — **the only place**.
///
/// The portable zip is attached to a GitHub release and there is no winget /
/// scoop / mirror, so the settings page shows this and nothing else would be
/// honest (user's ask, 2026-10-17: "当前 git 地址是唯一下载的地址，写在设置页").
const DOWNLOAD_URL: &str = "https://github.com/mon6912640/MxRun";

/// Where the settings guide sends people for anything (whose `ae.exe` stands
/// in for `es.exe`) and for Everything.
const ANYTHING_DOWNLOAD_URL: &str = "https://github.com/mon6912640/anything/releases/latest";
const EVERYTHING_DOWNLOAD_URL: &str = "https://www.voidtools.com/zh-cn/downloads/";

/// When was the running `mxrun.exe` built?
///
/// Added after a user reported "typing `@` closes the window" (2026-09-19) — it
/// was the *previous* binary still running from the tray, where `Shift+2` ran row
/// 2 and the window hid as usual after launching. Nothing in the log said which
/// binary was in memory, so the first question ("am I even running the fix?")
/// could not be answered. Now it can: this string goes into the log at startup
/// and onto the settings page.
///
/// Uses the exe's own modification time: it is the one fact that always matches
/// what is actually on disk, with no build script to keep in sync.
fn exe_build_stamp() -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows::Win32::System::Time::FileTimeToSystemTime;
    let Ok(exe) = std::env::current_exe() else {
        return "未知".to_string();
    };
    let Ok(modified) = std::fs::metadata(&exe).and_then(|m| m.modified()) else {
        return "未知".to_string();
    };
    let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) else {
        return "未知".to_string();
    };
    // Windows FILETIME counts 100-ns ticks from 1601-01-01.
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let ticks = (since_epoch.as_secs() + EPOCH_DIFF_SECS) * 10_000_000
        + since_epoch.subsec_nanos() as u64 / 100;
    let ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut st = SYSTEMTIME::default();
    unsafe {
        // `FileTimeToSystemTime` alone hands back **UTC** — the first version of
        // this showed a build time eight hours off, which is worse than nothing
        // when the whole point is "is this the build I just made?".
        let mut local = FILETIME::default();
        if FileTimeToLocalFileTime(&ft, &mut local).is_err()
            || FileTimeToSystemTime(&local, &mut st).is_err()
        {
            return "未知".to_string();
        }
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
    )
}
/// Who owns the foreground right now, as `class "title" (process)`.
///
/// Written into the log when the card hides itself because it lost focus. Without
/// it, "the window vanished while I typed" cannot be told apart from "another
/// program grabbed the foreground", and the wrong half gets debugged.
fn foreground_report() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return "没有前台窗口".to_string();
        }
        let mut class = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut class);
        let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
        let mut title = [0u16; 160];
        let n = GetWindowTextW(hwnd, &mut title);
        let title = String::from_utf16_lossy(&title[..n.max(0) as usize]);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = if pid == 0 {
            "?".to_string()
        } else {
            process_name_of(pid).unwrap_or_else(|| format!("pid {pid}"))
        };
        format!("{process} · {class} · {}", truncate_chars(title.trim(), 40))
    }
}

/// The image name of a process id, without pulling in a whole process API.
fn process_name_of(pid: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if ok.is_err() {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        Some(
            std::path::Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or(full),
        )
    }
}

/// The launcher's own size, and the size of the small add/edit card.
///
/// AltRun showed the add dialog as a separate little window and deliberately
/// kept the launcher itself off screen (`docs/AltRun交互规格.md` §11). MxRun
/// uses the same window reshaped instead of a second one: same "a small box
/// appears, you confirm, it goes away" experience, without a second window to
/// keep in sync (focus, z-order, backdrop, and `main_hwnd` all stay as they
/// are). Documented as a deliberate deviation.
const LAUNCHER_SIZE: [f32; 2] = [680.0, 400.0];
const ADD_SIZE: [f32; 2] = [540.0, 300.0];

/// `@` mode's card: the same width, tall enough for [`FILE_CARD_ROWS`] rows.
///
/// Sized from the **measured** row height (see [`ROW_HEIGHT`]), not a guess: the
/// first version assumed 35 px and the card that claimed 14 rows showed nine and
/// a half (spotted in the user's own screenshot, 2026-09-19).
fn file_card_size() -> [f32; 2] {
    let rows = FILE_CARD_ROWS as f32 * ROW_HEIGHT + LIST_CHROME;
    [LAUNCHER_SIZE[0], rows.max(LAUNCHER_SIZE[1])]
}
/// The manager is wider on purpose: command lines are long, and AltRun's own
/// manager gave the command column 400px for the same reason.
const MANAGER_SIZE: [f32; 2] = [880.0, 560.0];
/// Settings grew past the launcher's height (hotkey + discovery + integration),
/// and a settings page that hides its own buttons is worse than a taller card.
/// It scrolls too, so nothing can fall off the bottom again.
const SETTINGS_SIZE: [f32; 2] = [680.0, 560.0];

/// The row number in the first column.
///
/// It matters twice over: it is what `Ctrl/Alt+N` presses, and AltRun printed it
/// in the index column. At 11 px in the faintest grey it was hard to read — the
/// user asked for it bigger (2026-09-19). The column is wide enough for the two
/// digits `@` mode's taller list produces.
const INDEX_SIZE: f32 = 15.0;
const INDEX_COL_W: f32 = 22.0;

/// Summon animation: fade in over this long while rising this far.
///
/// Kept deliberately short — a launcher's animation budget is stricter than any
/// other app's (the design note says "跟手但不拖沓"). `MXRUN_ANIM_MS=0` turns it
/// off entirely for anyone who wants the AltRun snap.
const ANIM_MS_DEFAULT: f32 = 100.0;
const ANIM_RISE: f32 = 4.0;

/// Paths this instance was started with (before eframe owns the process).
static PENDING_PATHS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Config key for the auto-discovery switch (absent = on).
const DISCOVERY_KEY: &str = "discovery";

/// How much of the best score a row needs to stay on screen.///
/// With a realistic list a short query fuzzy-matches almost everything, because
/// nucleo happily finds subsequences inside the pinyin expansion ("dos" matches
/// "Win**d**ows" → d-o-s). The real hit still wins by an order of magnitude, so
/// the long tail is dropped rather than displayed. Measured with the sample
/// profile: `dos` scored 1088 for the intended row and 16–63 for the noise.
const SCORE_GATE: f64 = 0.15;

/// Append a timestamped line to `<data dir>\mxrun.log` (debug aid).
///
/// The data dir is `%APPDATA%\MxRun`, or `data\` beside the exe in portable
/// mode — the log follows the database so a portable folder stays
/// self-contained.
fn log_line(msg: &str) {
    let path = store::default_data_dir().join("mxrun.log");
    // The directory may not exist yet, and `OpenOptions::open` would then fail
    // **silently** (the result is deliberately ignored below) — so any code path
    // that logs before the database has been created lost its log entirely.
    // Found the hard way: the `MXRUN_TEST_LNK` hook exits before the store is
    // opened, and its output went nowhere on a fresh data directory.
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "[{ts}] {msg}")
        });
}

/// Log every panic, with its location, before the process dies.
///
/// A `windows_subsystem = "windows"` binary has no stderr: an unwinding panic
/// prints to nothing and the process vanishes, leaving only "the log stopped
/// here". That is how a user's report ("typing `@ever` exits the program",
/// 2026-09-19) became undiagnosable, so this is the cheapest permanent fix.
///
/// The default hook is kept as well, so `RUST_BACKTRACE=1` still works when the
/// program is started from a console.
fn install_panic_logger() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".to_string());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".to_string());
        let thread = std::thread::current();
        log_line(&format!(
            "PANIC at {location} in thread {:?}: {payload}",
            thread.name().unwrap_or("unnamed")
        ));
        previous(info);
    }));
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Was this process started by the autostart entry (or asked to stay quiet)?
///
/// `--tray` means "resident, no window": the tray icon appears, the hotkey is
/// registered, and nothing is put in front of the user. Anything handed over on
/// the command line (a right-click add) still opens its card — that is work the
/// user just asked for.
fn silent_start() -> bool {
    std::env::args()
        .skip(1)
        .any(|a| a == integrate::SILENT_FLAG)
        || std::env::var_os("MXRUN_SILENT").is_some()
}

/// The running executable's path.
///
/// Used for the autostart entry (and anything else that has to name this copy):
/// a portable folder can sit anywhere, so the path is asked for, never assumed.
fn current_exe_path() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()
}

fn main() -> eframe::Result<()> {
    startup::run()
}

#[cfg(test)]
mod tests;
