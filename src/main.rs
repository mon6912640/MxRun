#![windows_subsystem = "windows"]

//! MxRun MVP - a modern keyboard launcher.
//!
//! Core loop: global hotkey (default Alt+F1, configurable) toggles a
//! borderless, translucent, rounded egui window. Keystrokes are fuzzy-matched
//! with nucleo (scored, not just filtered), ranked with frecency, and rendered
//! with matched characters highlighted. Enter executes, Esc hides, F2 opens
//! the in-window settings view.
//!
//! Event architecture: global hotkey / tray / tray-menu events are polled on
//! a DEDICATED BACKGROUND THREAD (not inside `App::ui`), because eframe's
//! event loop sleeps while the window is hidden — polling inside `ui()`
//! would silently stop and the window could never be re-shown. The thread
//! pushes viewport commands into a cloned `egui::Context` (plus an
//! `Arc<AtomicBool>` to request the settings view) and calls
//! `request_repaint` to wake the UI.

mod ui;
mod icons;
use ui::theme::*;
use icons::*;
mod discover;
mod exec;
mod filesearch;
mod import;
mod integrate;
mod ipc;
mod repair;
mod search_box;
mod store;

use eframe::egui;
use egui::{Color32, FontId, Key, RichText, TextFormat, text::LayoutJob};
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use nucleo_matcher::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use pinyin::ToPinyin;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use store::{
    Action, ArgSpec, BuiltinVerb, Effect, Health, Item, LaunchMode, PARAM_HISTORY_LIMIT, Source,
    Store, frecency_bonus,
};
use tray_icon::{
    TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};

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
        format!(
            "{process} · {class} · {}",
            truncate_chars(title.trim(), 40)
        )
    }
}

/// The image name of a process id, without pulling in a whole process API.
fn process_name_of(pid: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        PROCESS_NAME_FORMAT,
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

/// A path that fits one line: complete while it can be, elided in the **middle**
/// when it cannot.
///
/// The first version kept only the last three components (`…\EdgeCore\Optimized`),
/// which threw away where the file actually lives — the user asked "why is the
/// path incomplete?" (2026-09-19) and he was right: for finding a file, the drive
/// and the top level matter as much as the immediate parent.
///
/// Middle elision keeps both ends: `C:\…\Microsoft\Edge\Optimized`. The complete
/// path is still one hover away (see the row's tooltip).
fn elide_path(path: &str, max_chars: usize) -> String {
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        return truncate_chars(path, max_chars);
    }
    let head = parts[0]; // drive or UNC root
    // Add components from the end until the budget is gone, then join.
    let mut tail: Vec<&str> = Vec::new();
    let mut used = head.chars().count() + 3; // "…\" around the ellipsis
    for part in parts[1..].iter().rev() {
        let cost = part.chars().count() + 1;
        if used + cost > max_chars {
            break;
        }
        used += cost;
        tail.push(part);
    }
    if tail.is_empty() {
        return truncate_chars(path, max_chars);
    }
    tail.reverse();
    let joined = format!("{head}\\…\\{}", tail.join("\\"));
    // Hard cap last: one component can be long all by itself (a Chrome extension
    // id, a version folder), and the row must stay one line whatever happens.
    truncate_chars(&joined, max_chars)
}

/// How many characters a file row's folder line may use.
///
/// Measured against the card, not guessed: the row's detail line gets ~500 px and
/// the font is 12 px, so ~72 characters is where it stops wrapping. The first
/// attempt used 92 and the screenshot showed exactly the ragged two-line rows the
/// elision exists to prevent (2026-09-19).
const PATH_DETAIL_CHARS: usize = 72;

/// Short label for a file row: AltRun's command categories ("应用") say nothing
/// about a `.dll` or a `.sqlite` — those are just files.
fn file_category(is_dir: bool) -> (&'static str, &'static str) {
    if is_dir { ("📁", "文件夹") } else { ("📄", "文件") }
}

/// The folder a file lives in, ready for a row's detail line.
fn folder_of(path: &str) -> String {
    let parent = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    elide_path(&parent, PATH_DETAIL_CHARS)
}

/// The folder a file lives in, shortened from the left so the interesting end
/// (the last two levels) survives: `…\Network\Reporting`.
///
/// `exec::run` takes an `Item` because most effects need one, but opening a path
/// only needs the action. This keeps the file rows out of the item model while
/// still going through the one execution path.
fn file_stub_item(path: &str) -> Item {
    Item {
        id: format!("file:{path}"),
        title: path.to_string(),
        subtitle: String::new(),
        keywords: Vec::new(),
        actions: Vec::new(),
        arg: ArgSpec::default(),
        launch: LaunchMode::Normal,
        working_dir: None,
        source: Source {
            provider: "file".to_string(),
            external_id: path.to_string(),
        },
        health: Health::Ok,
    }
}

/// Build `@` mode's transient rows **and** the index list that points at them.
///
/// One function for both, deliberately: they are two halves of the same fact, and
/// keeping them in step by hand is what produced an index-out-of-bounds panic in
/// the render loop (see [`MxRunApp::build_file_rows`]). Pure, so the invariant is
/// covered by a test.
fn file_rows_for(
    hits: &[filesearch::FileHit],
    opened: &std::collections::HashMap<String, u32>,
) -> (Vec<Indexed>, Vec<Scored>) {
    let rows: Vec<Indexed> = hits
        .iter()
        .enumerate()
        .map(|(i, hit)| {
            let name = std::path::Path::new(&hit.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| hit.path.clone());
            let item = Item {
                // Transient by construction: this id never reaches the store, it
                // only has to be unique among these rows.
                id: format!("file:{i}:{}", hit.path),
                title: name,
                // The folder, not the whole path: the file name is already the
                // title, and a full path wraps to two lines, which makes every row
                // a different height.
                subtitle: folder_of(&hit.path),
                keywords: vec![hit.path.clone()],
                actions: vec![Action::open(&hit.path)],
                arg: ArgSpec::default(),
                launch: LaunchMode::Normal,
                working_dir: None,
                source: Source {
                    provider: "file".to_string(),
                    external_id: hit.path.clone(),
                },
                health: Health::Ok,
            };
            Indexed {
                searchable: item.haystack().to_lowercase(),
                title_chars: item.title.chars().count(),
                keywords_lower: vec![hit.path.to_lowercase()],
                frec_bonus: 0.0,
                launches: opened.get(&hit.path).copied().unwrap_or(0),
                last_used: hit.modified,
                item,
            }
        })
        .collect();
    let scores: Vec<Scored> = (0..rows.len())
        .map(|idx| Scored {
            idx,
            // Everything already ranked; the row order *is* the ranking.
            score: (rows.len() - idx) as f64,
            strong: true,
            hit_indices: Vec::new(),
        })
        .collect();
    (rows, scores)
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

// ---------- startup guards ----------
//
// A launcher is started by double-clicking, so "launch it again" is a normal
// user action rather than a developer mistake. It must never be a silent
// death: this binary is built with `windows_subsystem = "windows"`, so a
// panic at startup prints to a stderr nobody owns — the user just sees
// nothing happen.

/// Process-wide mutex guarding the database file.
const INSTANCE_MUTEX: &str = "MxRun.SingleInstance.v1";

/// Keeps the instance mutex alive for the whole process (see below).
static INSTANCE_HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Take the single-instance lock; `false` means another MxRun already owns it.
///
/// Required because redb opens the database with an exclusive file lock: a
/// second process cannot open it, and it used to die on `.expect()` with
/// "另一个程序已锁定文件的一部分". The handle is deliberately kept in a
/// static — dropping it would destroy the mutex while we are still running.
/// The OS releases it when we exit, crashes included.
fn acquire_single_instance() -> bool {
    let name: Vec<u16> = INSTANCE_MUTEX
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        // CreateMutexW leaves the last error untouched on success, so clear it
        // first — otherwise we might read a stale ERROR_ALREADY_EXISTS.
        SetLastError(ERROR_SUCCESS);
        match CreateMutexW(None, true, PCWSTR(name.as_ptr())) {
            Ok(handle) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    false
                } else {
                    let _ = INSTANCE_HANDLE.set(handle.0 as usize);
                    true
                }
            }
            Err(e) => {
                // Can't even create a mutex — don't refuse to start over it.
                log_line(&format!("single-instance mutex unavailable: {e}"));
                true
            }
        }
    }
}

/// Show a blocking Win32 dialog. The only way to tell the user anything
/// before the egui window exists (there is no console to print to).
fn message_box(text: &str, title: &str, is_error: bool) {
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let text = wide(text);
    let title = wide(title);
    let icon = if is_error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | icon | MB_SETFOREGROUND | MB_TOPMOST,
        );
    }
}

/// Run `--import` and report through a dialog plus the log.
fn run_import(cli: import::CliImport) {
    log_line(&format!(
        "import: start path={} curated={}",
        cli.path.display(),
        cli.curated
    ));
    let mut store = match Store::open() {
        Ok(s) => s,
        Err(e) => {
            log_line(&format!("import: cannot open store: {e}"));
            message_box(&format!("无法打开数据文件：{e}"), "MxRun 导入", true);
            return;
        }
    };
    for w in &store.warnings {
        log_line(&format!("store: {w}"));
    }
    match import::import_file(&mut store, &cli.path, cli.curated) {
        Ok(report) => {
            for note in &report.notes {
                log_line(&format!("import: {note}"));
            }
            log_line(&format!(
                "import: lines={} commands={} imported={} needs_input={} builtin={} removed_seed={} skipped(sep={} unwanted={} unsupported={} deleted={})",
                report.lines,
                report.commands,
                report.imported,
                report.needs_input,
                report.builtin,
                report.removed_seed,
                report.skipped_separator,
                report.skipped_unwanted,
                report.skipped_unsupported,
                report.skipped_deleted
            ));
            message_box(
                &format!(
                    "{}\n来源：{}",
                    report.summary(),
                    cli.path.display()
                ),
                "MxRun 导入完成",
                false,
            );
        }
        Err(e) => {
            log_line(&format!("import: failed: {e}"));
            message_box(
                &format!("导入失败：{e}\n\n来源：{}", cli.path.display()),
                "MxRun 导入",
                true,
            );
        }
    }
}

/// Install or remove the two Explorer entry points from the command line.
///
/// The same operations are buttons in the settings page; having them as
/// switches too means a portable copy can register itself, and it is the only
/// way to verify the registry/shortcut work without clicking.
fn run_integration(install: bool) -> bool {
    let mut lines: Vec<String> = Vec::new();
    let mut failed = false;

    let sendto = if install {
        integrate::install_sendto().map(|p| format!("已加入「发送到」：{}", p.display()))
    } else {
        integrate::uninstall_sendto().map(|()| "已从「发送到」移除".to_string())
    };
    match sendto {
        Ok(msg) => lines.push(msg),
        Err(e) => {
            lines.push(format!("发送到：{e}"));
            failed = true;
        }
    }

    let menu = if install {
        integrate::install_shell_menu().map(|n| format!("已注册 {n} 处右键菜单（文件 / 目录 / 目录空白处）"))
    } else {
        integrate::uninstall_shell_menu().map(|()| "已移除右键菜单".to_string())
    };
    match menu {
        Ok(msg) => lines.push(msg),
        Err(e) => {
            lines.push(format!("右键菜单：{e}"));
            failed = true;
        }
    }

    for line in &lines {
        log_line(&format!("integration: {line}"));
    }
    // Answering through the command line counts as answering: a scripted setup
    // should not leave a question pending for the next interactive start.
    integrate::mark_integration_asked();
    message_box(
        &format!(
            "{}\n\n之后：右键一个文件/文件夹 → 发送到 → MxRun（或右键菜单）。\n\
             MxRun 只会弹出一个小确认框，主窗口不会出现。",
            lines.join("\n")
        ),
        if install { "MxRun 右键集成" } else { "MxRun 移除右键集成" },
        failed,
    );
    true
}

fn main() -> eframe::Result<()> {
    // Anchor the clock the wake probe and the icon timings both read.
    PROC_START.get_or_init(std::time::Instant::now);

    // A windowed program has no console, so a panic message goes *nowhere* and
    // the process just disappears — which is exactly how a user reported it
    // ("输入 @ever 就会退出程序了", 2026-09-19) and why that report could not be
    // diagnosed: the log simply stopped. Log panics from now on, with the
    // location, so the next one names itself.
    install_panic_logger();

    // Debug: prove the panic logger works (`MXRUN_SELFTEST_PANIC=1`). A diagnostic
    // that has never been seen firing is a guess, and this one exists precisely
    // because an unexplained exit could not be diagnosed.
    if std::env::var_os("MXRUN_SELFTEST_PANIC").is_some() {
        panic!("deliberate panic: MXRUN_SELFTEST_PANIC is set");
    }

    // Debug: exercise the autostart registry path without clicking
    // (`MXRUN_SELFTEST_AUTOSTART=on|off`). Registry writes cannot be unit-tested
    // without touching the real key, so this is how the packaging check proves the
    // entry appears, points at the right exe, and goes away again.
    if let Ok(what) = std::env::var("MXRUN_SELFTEST_AUTOSTART") {
        let exe = std::env::current_exe().unwrap_or_default();
        let outcome = if what == "off" {
            integrate::disable_autostart()
        } else {
            integrate::enable_autostart(&exe)
        };
        log_line(&format!(
            "selftest: autostart {what} -> {outcome:?} (now installed={} points_at_me={})",
            integrate::autostart_enabled(),
            integrate::autostart_points_at(&exe)
        ));
    }

    // Debug: isolate the `es.exe` spawn so a human ear can judge it
    // (`MXRUN_SELFTEST_ESSPAWN=5` → five spawns, one per second). Written because
    // a user reported "every keystroke in @ mode plays a sound effect"
    // (2026-09-19) and the agent cannot hear: with this the only variable left is
    // the child process, and the flags can be A/B'd with `MXRUN_ES_FLAGS`.
    if let Ok(n) = std::env::var("MXRUN_SELFTEST_ESSPAWN") {
        let n: u32 = n.parse().unwrap_or(3);
        let flags = std::env::var("MXRUN_ES_FLAGS").unwrap_or_else(|_| "no_window".to_string());
        log_line(&format!("esspawn: {n} spawns, flags={flags}"));
        for i in 0..n {
            log_line(&format!("esspawn: {}/{}", i + 1, n));
            let _ = filesearch::probe_spawn(&flags);
            std::thread::sleep(Duration::from_millis(1000));
        }
        log_line("esspawn: done");
    }

    // Debug: resolve a `.lnk` from the command line and print what the item
    // would be (`MXRUN_TEST_LNK=<path>`). Exists to compare against a real
    // AltRun: a shortcut that carries arguments must resolve to
    // `Path + ' ' + Arguments` (untUtilities.pas:881-887), and this prints the
    // answer for *any* .lnk on disk — including ones we did not create.
    if let Ok(lnk) = std::env::var("MXRUN_TEST_LNK") {
        let item = integrate::item_from_path(&lnk);
        let command = match item.default_action().map(|a| &a.effect) {
            Some(store::Effect::Open { target }) => target.clone(),
            Some(store::Effect::Run { line }) => line.clone(),
            other => format!("{other:?}"),
        };
        log_line(&format!(
            "lnk: {lnk} -> keyword={:?} command={:?} workdir={:?}",
            item.title, command, item.working_dir
        ));
        return Ok(());
    }

    // Debug: dump what the store actually holds (`MXRUN_SELFTEST_ITEMS=1`).
    // Written to answer "this entry does not start — what *is* it?" without
    // guessing: it prints the source identity and the working directory next to
    // the command, which is exactly what is invisible from the UI.
    if std::env::var_os("MXRUN_SELFTEST_ITEMS").is_some() {
        log_line(&format!(
            "items: data_dir={} exists={}",
            store::default_data_dir().display(),
            store::default_data_dir().join("mxrun.redb").exists()
        ));
        match Store::open() {
            Ok(mut store) => {
                let repaired = integrate::repair_missing_working_dirs(&mut store);
                if let Some(note) = &repaired {
                    log_line(&format!("items: {note}"));
                }
                match store.load_items() {
                    Ok(items) => {
                        log_line(&format!("items: {} in the store", items.len()));
                        for item in &items {
                            let command = match item.default_action().map(|a| &a.effect) {
                                Some(store::Effect::Open { target }) => target.clone(),
                                Some(store::Effect::Run { line }) => line.clone(),
                                Some(store::Effect::Reveal { path }) => path.clone(),
                                Some(store::Effect::Copy { text }) => format!("copy:{text}"),
                                Some(store::Effect::Builtin { verb }) => format!("builtin:{verb:?}"),
                                None => "(no action)".into(),
                            };
                            // What the executor will actually use, not just what
                            // the item carries: the effective working directory is
                            // the item's own, else the launcher's for `.\`, else
                            // the program's folder — and "which one won" is the
                            // question that matters when a program writes its
                            // output in an unexpected place.
                            let effective = item
                                .default_action()
                                .map(|a| match &a.effect {
                                    store::Effect::Open { target } => exec::build_command(
                                        target,
                                        &item.arg,
                                        None,
                                        item.working_dir.as_deref(),
                                    ),
                                    store::Effect::Run { line } => exec::build_command(
                                        line,
                                        &item.arg,
                                        None,
                                        item.working_dir.as_deref(),
                                    ),
                                    _ => Ok((String::new(), None)),
                                })
                                .and_then(|r| r.ok())
                                .and_then(|(_, dir)| dir);
                            log_line(&format!(
                                "item: id={} provider={} source={} workdir={:?} effective_cwd={:?} cmd={:?}",
                                item.id,
                                item.source.provider,
                                item.source.external_id,
                                item.working_dir,
                                effective,
                                command
                            ));
                        }
                    }
                    Err(e) => log_line(&format!("items: load failed: {e}")),
                }
            }
            Err(e) => log_line(&format!("items: store open failed: {e}")),
        }
        return Ok(());
    }

    let args: Vec<String> = std::env::args().skip(1).collect();

    // Import mode runs headless and is checked *before* the single-instance
    // guard on purpose: it is a maintenance command, and answering "MxRun is
    // already running" to `--import` would be useless. redb's own file lock
    // already prevents two writers, and the failure is reported in the dialog.
    if let Some(cli) = import::parse_args(args.iter().cloned()) {
        run_import(cli);
        return Ok(());
    }

    if args.iter().any(|a| a == "--install-integration") {
        run_integration(true);
        return Ok(());
    }
    if args.iter().any(|a| a == "--uninstall-integration") {
        run_integration(false);
        return Ok(());
    }

    // Anything else on the command line is a path the user pointed at us:
    // "发送到 → MxRun", the shell context menu, or a drop on the exe.
    let paths: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .map(|a| a.trim().trim_matches('"').to_string())
        .filter(|a| !a.is_empty())
        .collect();

    if !acquire_single_instance() {
        // Someone else is already running: hand the paths over and leave.
        // No dialog — "不打扰" is the whole point of this interaction
        // (docs/AltRun交互规格.md §11), and AltRun's own "already running"
        // message box was the thing users had to click away.
        match ipc::send(&paths) {
            Ok(file) => log_line(&format!(
                "handoff: sent {} path(s) to the running instance ({})",
                paths.len(),
                file.display()
            )),
            Err(e) => {
                log_line(&format!("handoff: failed: {e}"));
                message_box(
                    &format!("MxRun 已经在运行，但无法把路径交给它：{e}"),
                    "MxRun",
                    true,
                );
            }
        }
        return Ok(());
    }

    // First instance with paths: start straight in the add dialog. The viewport
    // is created at the dialog's size so the small card never flashes at
    // launcher size first.
    let start_with_paths = !paths.is_empty();
    if start_with_paths {
        let _ = PENDING_PATHS.set(paths);
    }
    let start_size = if start_with_paths {
        ADD_SIZE
    } else {
        LAUNCHER_SIZE
    };

    // Pay the one-off shell-imaging initialisation (~145 ms, measured) while
    // eframe is still creating its window and GL context. Our own code does not
    // run until that finishes, so without this the cost lands *after* the first
    // frame and the list shows placeholders for ~200 ms before the icons arrive.
    std::thread::spawn(|| {
        com_init_thread();
        let _ = icon_pixels(std::path::Path::new("cmd.exe"), 16);
    });

    // Renderer: Glow (OpenGL) by default, chosen by measurement (release build,
    // same binary, only the backend differing — see the E1 notes in README):
    //   glow: 157 MB private commit, 27 threads, 493 handles
    //   wgpu: 464 MB private commit, 55 threads, 881 handles
    // Output was pixel-identical and the hotkey->first-frame latency the same
    // (1.8-5.9 ms). MXRUN_RENDERER=wgpu is the escape hatch if OpenGL misbehaves
    // on another GPU/driver.
    let (renderer, renderer_name) = match std::env::var("MXRUN_RENDERER").as_deref() {
        Ok("wgpu") => (eframe::Renderer::Wgpu, "wgpu"),
        _ => (eframe::Renderer::Glow, "glow"),
    };
    log_line(&format!(
        "renderer={renderer_name} (MXRUN_RENDERER={:?})",
        std::env::var("MXRUN_RENDERER")
    ));

    let options = eframe::NativeOptions {
        renderer,
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_transparent(true)
            // Explicit: the taskbar / Alt+Tab entry. It already read "MxRun"
            // (eframe defaults to the crate name), but that would silently
            // follow a rename of the binary.
            .with_title("MxRun")
            // Without this eframe installs the **egui logo** as the window icon
            // (it treats an absent icon as "use mine"), so the taskbar and Alt+Tab
            // showed egui's mark until 2026-10-17.
            .with_icon(window_icon())
            .with_always_on_top()
            .with_inner_size(start_size)
            .with_min_inner_size([480.0, 200.0])
            // A silent start (autostart at login, `--tray`) must not put anything
            // on screen. Skipping our own `show_window` was not enough: eframe
            // shows the viewport itself unless it is told otherwise.
            .with_visible(!silent_start()),
        ..Default::default()
    };
    eframe::run_native(
        "MxRun",
        options,
        Box::new(|cc| match MxRunApp::new(cc) {
            Ok(app) => Ok(Box::new(app)),
            Err(msg) => {
                log_line(&format!("startup failed: {msg}"));
                message_box(
                    &format!(
                        "MxRun 启动失败：\n\n{msg}\n\n数据目录：{}",
                        store::default_data_dir().display()
                    ),
                    "MxRun 启动失败",
                    true,
                );
                std::process::exit(1);
            }
        }),
    )
}

// ---------- hotkey parsing / capturing ----------

/// Parse a human string like "Alt+F1" / "Ctrl+Shift+K" into a HotKey.
fn parse_hotkey(s: &str) -> Option<HotKey> {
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
                'a' => Code::KeyA, 'b' => Code::KeyB, 'c' => Code::KeyC, 'd' => Code::KeyD,
                'e' => Code::KeyE, 'f' => Code::KeyF, 'g' => Code::KeyG, 'h' => Code::KeyH,
                'i' => Code::KeyI, 'j' => Code::KeyJ, 'k' => Code::KeyK, 'l' => Code::KeyL,
                'm' => Code::KeyM, 'n' => Code::KeyN, 'o' => Code::KeyO, 'p' => Code::KeyP,
                'q' => Code::KeyQ, 'r' => Code::KeyR, 's' => Code::KeyS, 't' => Code::KeyT,
                'u' => Code::KeyU, 'v' => Code::KeyV, 'w' => Code::KeyW, 'x' => Code::KeyX,
                'y' => Code::KeyY, 'z' => Code::KeyZ,
                _ => unreachable!(),
            });
        }
        if c.is_ascii_digit() {
            return Some(match c {
                '0' => Code::Digit0, '1' => Code::Digit1, '2' => Code::Digit2,
                '3' => Code::Digit3, '4' => Code::Digit4, '5' => Code::Digit5,
                '6' => Code::Digit6, '7' => Code::Digit7, '8' => Code::Digit8,
                '9' => Code::Digit9,
                _ => unreachable!(),
            });
        }
    }
    match k.as_str() {
        "f1" => Some(Code::F1), "f2" => Some(Code::F2), "f3" => Some(Code::F3),
        "f4" => Some(Code::F4), "f5" => Some(Code::F5), "f6" => Some(Code::F6),
        "f7" => Some(Code::F7), "f8" => Some(Code::F8), "f9" => Some(Code::F9),
        "f10" => Some(Code::F10), "f11" => Some(Code::F11), "f12" => Some(Code::F12),
        "space" => Some(Code::Space),
        "tab" => Some(Code::Tab),
        _ => None,
    }
}

/// egui key -> display name table for hotkey capture.
const CAPTURE_KEYS: &[(Key, &str)] = &[
    (Key::F1, "F1"), (Key::F2, "F2"), (Key::F3, "F3"), (Key::F4, "F4"),
    (Key::F5, "F5"), (Key::F6, "F6"), (Key::F7, "F7"), (Key::F8, "F8"),
    (Key::F9, "F9"), (Key::F10, "F10"), (Key::F11, "F11"), (Key::F12, "F12"),
    (Key::A, "A"), (Key::B, "B"), (Key::C, "C"), (Key::D, "D"), (Key::E, "E"),
    (Key::F, "F"), (Key::G, "G"), (Key::H, "H"), (Key::I, "I"), (Key::J, "J"),
    (Key::K, "K"), (Key::L, "L"), (Key::M, "M"), (Key::N, "N"), (Key::O, "O"),
    (Key::P, "P"), (Key::Q, "Q"), (Key::R, "R"), (Key::S, "S"), (Key::T, "T"),
    (Key::U, "U"), (Key::V, "V"), (Key::W, "W"), (Key::X, "X"), (Key::Y, "Y"),
    (Key::Z, "Z"),
    (Key::Num0, "0"), (Key::Num1, "1"), (Key::Num2, "2"), (Key::Num3, "3"),
    (Key::Num4, "4"), (Key::Num5, "5"), (Key::Num6, "6"), (Key::Num7, "7"),
    (Key::Num8, "8"), (Key::Num9, "9"),
    (Key::Space, "Space"), (Key::Tab, "Tab"),
];

/// Capture the next key combo from egui input. Returns "Alt+F1"-style text.
fn capture_hotkey(ctx: &egui::Context) -> Option<String> {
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

// ---------- window show / hide helpers (callable from any thread) ----------
//
// Visibility is tracked in our own atomic, NOT via egui's ViewportInfo:
// `ViewportInfo::visible()` proved unreliable in egui 0.36 (always None).
//
// Show/hide/close use DIRECT WIN32 CALLS (ShowWindow / SetWindowPos /
// PostMessage) on our own HWND. We deliberately do NOT use
// `Context::send_viewport_cmd` for visibility: in eframe 0.36 viewport
// commands issued from a background thread (and even from deferred UI
// frames) were silently dropped, producing the "hotkey can show but never
// hide" bug. Win32 ShowWindow is thread-safe and deterministic.

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HWND, LPARAM, SetLastError, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR};

static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);
static HIDE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MAIN_HWND: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

// --- E1a wake-latency probe (temporary instrumentation) ---
//
// A launcher's real hot path is "hidden -> visible", not cold start: the user
// presses the hotkey dozens of times a day. This measures how long that takes,
// from the moment we decide to show the window to the first frame egui
// actually renders — i.e. how long eframe takes to wake from its sleep.
static PROC_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static WAKE_T0_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Microseconds since the process started. `main` anchors the clock so both the
/// wake probe and the icon timings share one origin (lazily initialising it here
/// would make whichever caller ran first read 0).
fn us_since_start() -> u64 {
    PROC_START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

fn window_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::Relaxed)
}

struct EnumCtx {
    pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    // Our process owns several top-level windows (winit's "Thread Event
    // Target" helper is ALSO visible and owns no title) — the main window is
    // the one titled "MxRun".
    //
    // The title check alone is the discriminator. Do NOT also require
    // IsWindowVisible: that filter made main_hwnd() fail exactly when it was
    // needed — on the first frame (winit has not shown the window yet, so the
    // initial centering silently did nothing) and while the window is hidden
    // (the handle survives only because of the MAIN_HWND cache).
    if pid == ctx.pid {
        let mut text = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
        let title = String::from_utf16_lossy(&text[..len.min(256)]);
        if title == "MxRun" {
            ctx.found = Some(hwnd);
            return BOOL(0); // stop enumerating
        }
    }
    BOOL(1)
}

/// Locate (and cache) our main window handle.
fn main_hwnd() -> Option<HWND> {
    if let Some(h) = MAIN_HWND.get() {
        return Some(HWND(*h as _));
    }
    let mut ctx = EnumCtx {
        pid: std::process::id(),
        found: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }
    ctx.found.map(|h| {
        let _ = MAIN_HWND.set(h.0 as usize);
        h
    })
}

fn show_window(ctx: &egui::Context) {
    show_window_sized(ctx, None);
}

/// Show the window, optionally at a given size.
///
/// The size matters for the hand-off path: the add card must be small from its
/// very first frame. The window's own size is otherwise owned by the app (see
/// `MxRunApp::apply_window_size`), which is why `None` keeps it untouched.
fn show_window_sized(ctx: &egui::Context, size: Option<[f32; 2]>) {
    // Snapshot the window the user is in *before* we take focus: the
    // window-control actions (and {%wd}/{%wt}/{%wc}) refer to that window, not
    // to MxRun itself. AltRun captured the same values at hotkey-press time
    // (docs/AltRun交互规格.md §4).
    //
    // Not for the add hand-off: there the user is in Explorer, and clobbering
    // the snapshot would make "恢复窗口" bring back Explorer instead of the app
    // they were actually working in.
    if size.is_none() {
        exec::remember_foreground();
    }
    WINDOW_VISIBLE.store(true, Ordering::Relaxed);
    match main_hwnd() {
        Some(hwnd) => unsafe {
            let mut rect = std::mem::zeroed();
            let _ = GetWindowRect(hwnd, &mut rect);
            let current = [
                (rect.right - rect.left) as f32,
                (rect.bottom - rect.top) as f32,
            ];
            let [ww, wh] = size.unwrap_or(current);

            // Where to put it: the position the user dragged it to last time
            // (AltRun's WinTop/WinLeft), clamped so a monitor change cannot
            // leave the card off-screen; otherwise centred at 1/3 height.
            let (x, y) = place_for([ww, wh]);
            if remembered_position().is_some() {
                log_line(&format!("window: placed at {x},{y} (remembered)"));
            }
            let flags = if size.is_some() {
                SWP_SHOWWINDOW
            } else {
                SWP_NOSIZE | SWP_SHOWWINDOW
            };
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                ww as i32,
                wh as i32,
                flags,
            );
            force_foreground(hwnd);
        },
        // Should not happen now that the handle lookup no longer requires the
        // window to be visible, but if it does the show is a silent no-op —
        // worth a line in the log.
        None => log_line("show: main window handle not found"),
    }
    ctx.request_repaint();
}

/// Take the foreground, the way that actually works from a background process.
///
/// `SetForegroundWindow` alone is **refused** unless the calling process already
/// owns the foreground (Windows' foreground-lock). A launcher summoned by a
/// global hotkey is exactly that case, so the plain call left the card *visible
/// but unfocused* — and the "hide when focus is lost" rule then made it vanish
/// ~300 ms later. The user saw it as "typing `@` closes the window"
/// (2026-09-19); the log said `hide: lost focus — explorer.exe · Progman ·
/// Program Manager`, i.e. the foreground had fallen back to the desktop.
///
/// The fix is `AttachThreadInput` on the current foreground thread, which is the
/// documented way to be allowed to switch. **No synthetic keystrokes**: the first
/// version also tapped `Alt`, which is a *global* input event — and this machine
/// turned out to be running a Unity game (`Fish to Dish.exe · UnityWndClass`)
/// that grabs the foreground again on stray Alt presses. Provoking other
/// programs to steal focus in order to take focus is a bad trade; if the attach
/// fails we stay visible but unfocused and say so in the log.
fn force_foreground(hwnd: HWND) {
    use windows::Win32::System::Threading::AttachThreadInput;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        if foreground_is_ours() {
            return;
        }
        let fg = GetForegroundWindow();
        let target_thread = GetWindowThreadProcessId(fg, None);
        let this = windows::Win32::System::Threading::GetCurrentThreadId();
        let attached = target_thread != 0
            && target_thread != this
            && AttachThreadInput(target_thread, this, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(target_thread, this, false);
        }
        if foreground_is_ours() {
            if attached {
                log_line("show: foreground taken (attach)");
            }
        } else {
            // Visible but unfocused. The `FOCUS_EVER_HELD` gate keeps it on
            // screen; the user can click it, which works every time.
            log_line(&format!(
                "show: could not take the foreground — {}",
                foreground_report()
            ));
        }
    }
}

/// Where the user last dragged the card (AltRun's WinTop/WinLeft).///
/// Kept in a process-wide slot rather than read from the store on every show:
/// `show_window` is called from the hotkey thread, which does not own the
/// database. The app fills it in at startup and after every drag.
static WINDOW_POS: std::sync::Mutex<Option<(i32, i32)>> = std::sync::Mutex::new(None);

fn remembered_position() -> Option<(i32, i32)> {
    WINDOW_POS.lock().ok().and_then(|p| *p)
}

fn set_remembered_position(pos: Option<(i32, i32)>) {
    if let Ok(mut slot) = WINDOW_POS.lock() {
        *slot = pos;
    }
}

/// The stored position (AltRun's `WinTop`/`WinLeft`), read from the config.
fn stored_position(store: &Store) -> Option<(i32, i32)> {
    let x = store.get_config("win_x")?.parse::<i32>().ok()?;
    let y = store.get_config("win_y")?.parse::<i32>().ok()?;
    Some((x, y))
}

/// Where a window of this size should go: the remembered spot if there is one,
/// otherwise centred at 1/3 height. Always clamped into the screen, so a
/// remembered position from a monitor that is no longer attached cannot leave
/// the card invisible.
fn place_for(size: [f32; 2]) -> (i32, i32) {
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let (w, h) = (size[0] as i32, size[1] as i32);
    match remembered_position() {
        Some((x, y)) => (x.clamp(0, (sw - w).max(0)), y.clamp(0, (sh - h).max(0))),
        None => ((sw - w) / 2, (sh - h) / 3),
    }
}

/// Where the card is right now, straight from the window manager.
fn current_position() -> Option<(i32, i32)> {
    let hwnd = main_hwnd()?;
    let mut rect = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some((rect.left, rect.top))
}

/// Hand the window to the OS and let it run its own move loop, the way every
/// Win32 app does (`ReleaseCapture` + `WM_NCLBUTTONDOWN` with `HTCAPTION`).
///
/// The call blocks until the drag ends, which is exactly what makes remembering
/// the position easy: when it returns, the new position is final.
fn drag_window(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
        // The modal move loop underneath that call pumps its own messages and
        // swallows the mouse ones: winit never sees the button come up, so egui
        // keeps believing the pointer is down and **ignores the next drag**
        // (measured with synthesized input 2026-09-19: every second drag did
        // nothing — which is exactly what "I can't drag it" felt like). Post
        // the release ourselves so the input state catches up.
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
    }
}

fn hide_window(_ctx: &egui::Context) {
    HIDE_EPOCH.fetch_add(1, Ordering::Relaxed);
    WINDOW_VISIBLE.store(false, Ordering::Relaxed);
    if let Some(hwnd) = main_hwnd() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

// --- E2 spike: native system backdrop (Mica) ---

/// Ask DWM to paint the Win11 system material behind this window.
/// `MXRUN_BACKDROP=mica|acrylic` (or a raw DWMSBT_* number). Win11 22H2+.
///
/// mica (2) samples the *wallpaper* and deliberately does NOT show the windows
/// behind — so "nothing behind changed" is not evidence either way. acrylic (3)
/// blurs everything behind, which makes it the useful discriminator for
/// whether the backdrop pipeline works on this window at all.
fn apply_backdrop(hwnd: HWND, mode: &str) {
    // DWMWA_SYSTEMBACKDROP_TYPE = 38 (not in older SDK headers; raw value).
    const DWMWA_SYSTEMBACKDROP_TYPE: i32 = 38;
    let value: i32 = match mode {
        "mica" => 2,     // DWMSBT_MAINWINDOW
        "acrylic" => 3,  // DWMSBT_TRANSIENTWINDOW
        other => match other.parse::<i32>() {
            Ok(v) if v > 0 => v,
            _ => return,
        },
    };
    let r = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_SYSTEMBACKDROP_TYPE),
            &value as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        )
    };
    log_line(&format!(
        "backdrop: DwmSetWindowAttribute(SYSTEMBACKDROP_TYPE={value}) -> {r:?}"
    ));
}

/// Did DWM accept our request for native rounded corners? (Logged; the card's
/// own radius no longer depends on it — see `CARD_RADIUS`.)
static DWM_ROUNDED: AtomicBool = AtomicBool::new(false);

/// Our own corner radius.
///
/// **Deliberately the same as Win11's `DWMWCP_ROUND`** (8px): the two arcs then
/// coincide instead of leaving a crescent of desktop between them — which is
/// exactly what "the wallpaper bleeds into the corner" was (user, 2026-09-19).
/// Painting it even when DWM is doing the clipping also means we cannot end up
/// with square corners if DWM decides not to round a transparent window.
const CARD_RADIUS: u8 = 8;

/// Ask DWM for its own rounded corners (Win11 22H2+) and remember the answer.
///
/// On Win11 this is also what gets the window its drop shadow (which a
/// PrintWindow capture cannot show, so it needs a human eye).
///
/// `MXRUN_ROUND=0` turns it off (the corners then come from `CARD_RADIUS`).
fn apply_round_corners(hwnd: HWND) {
    if std::env::var("MXRUN_ROUND").is_ok_and(|v| v == "0") {
        log_line("corners: disabled by MXRUN_ROUND=0");
        return;
    }
    // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2 (Win11 22H2+).
    const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
    const DWMWCP_ROUND: i32 = 2;
    let r = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(DWMWA_WINDOW_CORNER_PREFERENCE),
            &DWMWCP_ROUND as *const i32 as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        )
    };
    let ok = r.is_ok();
    DWM_ROUNDED.store(ok, Ordering::Relaxed);
    log_line(&format!(
        "corners: DwmSetWindowAttribute(CORNER_PREFERENCE=ROUND) -> {r:?} (dwm_owns_corners={ok})"
    ));
}

/// How long the summon animation runs; `MXRUN_ANIM_MS=0` disables it.
fn anim_ms() -> f32 {
    std::env::var("MXRUN_ANIM_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(ANIM_MS_DEFAULT)
}

/// The window's current size in points — used to re-place it during the rise.
fn applied_size_of(hwnd: HWND) -> [f32; 2] {
    let mut rect = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok();
    [
        (rect.right - rect.left) as f32,
        (rect.bottom - rect.top) as f32,
    ]
}

/// AltRun behaviour: the window hides the moment it loses focus
/// (docs/AltRun交互规格.md §6). Ask Win32 for the foreground window directly
/// rather than trusting egui's ViewportInfo — egui 0.36's `visible()` is always
/// None (see the README pitfall notes), and `focused` is no more trustworthy.
/// Anything owned by this process counts as "still ours", so an open dialog or
/// an IME window does not dismiss the launcher.
/// Has the card held the foreground since it was last shown?
///
/// The focus-loss rule needs it (2026-09-19): hiding a window that never got the
/// focus is not "the user looked away", it is us giving up before we started.
static FOCUS_EVER_HELD: AtomicBool = AtomicBool::new(false);

fn foreground_is_ours() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return true; // no foreground window mid-switch: don't misread it as a blur
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    pid == std::process::id()
}

fn toggle_window(ctx: &egui::Context) {
    if window_visible() {
        hide_window(ctx);
    } else {
        WAKE_T0_US.store(us_since_start(), Ordering::Relaxed); // E1a probe
        show_window(ctx);
    }
}

/// Ask winit to close the window (clean exit) from any thread.
/// Set by the tray's 退出 just before it closes the window, so the close handler
/// knows this one is meant (see the `close_requested` check in `App::ui`).
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn close_window() {
    QUITTING.store(true, Ordering::Relaxed);
    if let Some(hwnd) = main_hwnd() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Turn a launcher command's target into a path the shell can produce an icon
/// for. Handles the shapes that appear in real command lists: a bare name
/// ("calc.exe"), a quoted path with arguments, an unquoted path with
/// arguments. Returns None for things with no file behind them (URLs).
/// Resolve a bare command name against PATH the way the shell would,
/// honouring PATHEXT. Imported AltRun rows carry bare names with no extension
/// (`nslookup`, `mspaint`) and command lines whose head is a bare name
/// (`cmd /k %p`), neither of which is a path.
fn resolve_in_path(name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains(['\\', '/']) {
        return None;
    }
    // Memoised: the health check asks about the same handful of bare commands
    // (`calc`, `notepad`, `cmd`) over and over, and each miss costs every PATH
    // entry × every PATHEXT extension — that alone made the first check 2.5 ms
    // per item.
    thread_local! {
        static CACHE: std::cell::RefCell<
            std::collections::HashMap<String, Option<std::path::PathBuf>>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    if let Some(hit) = CACHE.with(|c| c.borrow().get(name).cloned()) {
        return hit;
    }
    let found = resolve_in_path_uncached(name);
    CACHE.with(|c| c.borrow_mut().insert(name.to_string(), found.clone()));
    found
}

fn resolve_in_path_uncached(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    for dir in std::env::split_paths(&path) {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn icon_source(target: &str) -> Option<std::path::PathBuf> {
    let t = target.trim();
    if t.is_empty() {
        return None;
    }
    // Shell namespace paths have no file behind them but the shell still knows
    // how to image them — this is how a UWP app's logo is obtained
    // (`shell:AppsFolder\<AUMID>`). Passing them through unchanged is the whole
    // trick; `exists()` would always say no.
    if t.get(..6).is_some_and(|prefix| prefix.eq_ignore_ascii_case("shell:")) {
        return Some(std::path::PathBuf::from(t));
    }
    // "C:\path with spaces\app.exe" -arg
    if let Some(rest) = t.strip_prefix('"') {
        let end = rest.find('"')?;
        let p = std::path::PathBuf::from(&rest[..end]);
        return p.exists().then_some(p);
    }
    // Exact path, or path + arguments: try the whole string first so paths with
    // spaces survive, then the part before the first space.
    let whole = std::path::Path::new(t);
    if whole.exists() {
        return Some(whole.to_path_buf());
    }
    if let Some((head, _)) = t.split_once(' ') {
        let p = std::path::Path::new(head);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        // `cmd /k %p` — the head is a bare command name, not a path.
        if let Some(found) = resolve_in_path(head) {
            return Some(found);
        }
    }
    resolve_in_path(t)
}

// ---------- search data structures ----------

/// A command enriched for searching: pinyin-expanded haystack + frecency.
struct Indexed {
    item: Item,
    /// title + subtitle + keywords + full pinyin + pinyin initials (lowercased)
    searchable: String,
    /// char length of `item.title` (highlight boundary)
    title_chars: usize,
    /// lowercased trigger words, precomputed for the keyword weighting
    keywords_lower: Vec<String>,
    frec_bonus: f64,
    /// How many times this item has been launched (shown in the row).
    launches: u32,
    /// Unix seconds of the last launch — the `Ctrl+L` recent list sorts on it.
    last_used: u64,
}

struct Scored {
    idx: usize,
    score: f64,
    /// The query hits a *token start* in the searchable text (`chrome` for
    /// `chr`, `calc` for `c`) rather than being scattered through it
    /// (`c`…`o`…`c`…`o`…`s` in "Cocos Dashboard"). Short queries only accept
    /// these; see [`MIN_FUZZY_CHARS`].
    strong: bool,
    /// char indices into `item.title` to highlight (may be empty)
    hit_indices: Vec<u32>,
}

/// Score one indexed item against an already-parsed pattern.
///
/// Kept as a free function so the ranking rules (including trigger-word
/// weighting) can be unit-tested without an egui context.
fn rank_item(
    idx: usize,
    it: &Indexed,
    query: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
    idx_buf: &mut Vec<u32>,
) -> Option<Scored> {
    // Match the display title for highlighting, and the pinyin-expanded
    // haystack for reach; take the better score.
    buf.clear();
    idx_buf.clear();
    let title_score = pattern.indices(Utf32Str::new(&it.item.title, buf), matcher, idx_buf);
    let hits = if title_score.is_some() { idx_buf.clone() } else { Vec::new() };

    buf.clear();
    let hay_score = pattern.score(Utf32Str::new(&it.searchable, buf), matcher);

    let (base, hits) = match (title_score, hay_score) {
        (Some(s), hs) => {
            let s = s as f64;
            let alt = hs.map(|x| x as f64 * 0.9).unwrap_or(0.0);
            if s >= alt { (s, hits) } else { (alt, Vec::new()) }
        }
        (None, Some(s)) => (s as f64 * 0.9, Vec::new()),
        (None, None) => return None,
    };

    // Trigger words outrank fuzzy title hits: typing `stea` must put Steam
    // first even when other titles fuzzy-match just as well.
    let q = query.trim().to_lowercase();
    let keyword_bonus = it
        .keywords_lower
        .iter()
        .map(|k| {
            if *k == q {
                1000.0
            } else if k.starts_with(&q) {
                400.0
            } else if k.contains(&q) {
                200.0
            } else {
                0.0
            }
        })
        .fold(0.0, f64::max);

    Some(Scored {
        idx,
        score: base + keyword_bonus + it.frec_bonus,
        strong: is_token_start(&it.searchable, &q),
        hit_indices: hits,
    })
}

/// Does `query` sit at the start of some word in `haystack`?
///
/// The searchable text is lowercase with the fields — and the per-syllable
/// pinyin — separated by spaces, so "a word start" is exactly what a user means
/// by "starts with": `chr` is a word start in "chrome", not in "cocos dashboard".
/// Cheap (a handful of comparisons per item) and pure enough to test.
fn is_token_start(haystack: &str, query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    if haystack.starts_with(query) {
        return true;
    }
    haystack
        .match_indices(' ')
        .any(|(i, _)| haystack[i + 1..].starts_with(query))
}

/// Queries this short only accept token-start matches. One or two letters is a
/// "find me something starting with this" gesture; letting them fuzzy-match
/// everywhere is what filled the list with noise (125 of 198 items matched `e`,
/// 2026-09-19). Measured with the diagnostic: at 3, `e` drops from eight rows to
/// six all-real ones and `ch`/`py` lose their scattered filler, while the
/// hand-written one- and two-letter keywords (`b`, `g`, `zd`) still match as
/// token starts and stay.
const MIN_FUZZY_CHARS: usize = 3;

/// Drop the long tail of weak fuzzy matches (see [`SCORE_GATE`]). Expects a
/// sorted list; a zero best score means nothing matched strongly, so nothing is
/// dropped.
fn apply_score_gate(results: &mut Vec<Scored>) {
    let Some(best) = results.first().map(|s| s.score) else {
        return;
    };
    if best <= 0.0 {
        return;
    }
    let floor = best * SCORE_GATE;
    results.retain(|s| s.score >= floor);
}

/// Right-hand launch counter: `None` when the item has never run, so unused
/// rows stay clean instead of showing a wall of zeroes.
fn launch_label(count: u32) -> Option<String> {
    match count {
        0 => None,
        1 => Some("启动 1 次".to_string()),
        n => Some(format!("启动 {n} 次")),
    }
}

/// Second line of a row. Falls back to what the item will actually run, so
/// imported rows (which carry no description) are not half empty.
fn row_detail(item: &Item) -> String {
    if !item.subtitle.trim().is_empty() {
        return item.subtitle.clone();
    }
    let target = item.icon_target().unwrap_or_default();
    // A UWP app's target is its AUMID (`shell:AppsFolder\Microsoft.Windows…!App`),
    // which is machine noise in a row. Say what it is instead.
    if target.starts_with("shell:AppsFolder\\") {
        return "Windows 应用".to_string();
    }
    truncate_chars(target, 64)
}

/// Build the searchable index for a list of items.
///
/// Free function (not a method) so the ranking can be measured and tested
/// without a window: the diagnostic below drives it directly on a copy of a real
/// database, which is how the "noise" question gets answered with numbers rather
/// than taste.
fn index_items(items: Vec<Item>, store: &mut Store) -> Vec<Indexed> {
    items
        .into_iter()
        .map(|item| {
            let base = item.haystack();
            let mut full = String::new();
            let mut initials = String::new();
            for ch in base.chars() {
                let mut buf = [0u8; 4];
                let s: &str = ch.encode_utf8(&mut buf);
                if let Some(py) = s.to_pinyin().next().flatten() {
                    let plain = py.plain();
                    full.push_str(plain);
                    full.push(' ');
                    if let Some(c) = plain.chars().next() {
                        initials.push(c);
                    }
                }
            }
            let searchable = if initials.is_empty() {
                base.to_lowercase()
            } else {
                format!("{} {} {}", base.to_lowercase(), full, initials)
            };
            let frec = store.get_frecency(&item.id);
            Indexed {
                title_chars: item.title.chars().count(),
                keywords_lower: item
                    .keywords
                    .iter()
                    .map(|k| k.trim().to_lowercase())
                    .filter(|k| !k.is_empty())
                    .collect(),
                item,
                searchable,
                frec_bonus: frecency_bonus(&frec),
                launches: frec.count,
                last_used: frec.last_used,
            }
        })
        .collect()
}

/// Rank `items` for `query` exactly the way the launcher does, and return the
/// top rows with their scores. Used by the diagnostic and the tests — the point
/// is that it cannot drift from what the UI does.
#[cfg(test)]
fn rank_all(items: &[Indexed], query: &str, limit: usize) -> Vec<(String, f64, bool)> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf: Vec<char> = Vec::new();
    let mut idx_buf: Vec<u32> = Vec::new();
    let mut scored: Vec<Scored> = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        if let Some(sc) = rank_item(
            idx,
            it,
            query,
            &pattern,
            &mut matcher,
            &mut buf,
            &mut idx_buf,
        ) {
            scored.push(sc);
        }
    }
    let before_gate = scored.len();
    apply_score_gate(&mut scored);
    // Mirror the launcher: short queries drop scattered matches.
    if query.chars().count() < MIN_FUZZY_CHARS {
        scored.retain(|sc| sc.strong);
    }
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    let _ = before_gate;
    scored
        .into_iter()
        .take(limit)
        .map(|sc| {
            (
                items[sc.idx].item.title.clone(),
                sc.score,
                sc.strong,
            )
        })
        .collect()
}

/// Does this item still point at something that exists?
///
/// `Health::Broken` existed from the start but nothing ever set it, so the
/// manager could not tell a working entry from one whose program had been
/// uninstalled. Rules, in the order they are checked:
///
/// * a built-in verb or a clipboard grab has no path at all → `Ok`;
/// * shell namespace targets (`shell:AppsFolder\…`, `::{CLSID}`), URLs and
///   unexpanded variables cannot be checked cheaply → `Ok` (never cry wolf);
/// * a path (quoted or with arguments) that exists → `Ok`, otherwise the head
///   token gets one more chance through `PATH` (`calc`, `notepad`);
/// * anything else → `Broken`.
/// "3 分钟前" / "2 天前" for the deleted list; anything unparseable shows nothing.
fn deleted_when(at: u64) -> String {
    if at == 0 {
        return String::new();
    }
    let now = unix_now_secs();
    let secs = now.saturating_sub(at);
    match secs {
        0..=59 => format!("{secs} 秒前"),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86_399 => format!("{} 小时前", secs / 3600),
        86_400..=2_592_000 => format!("{} 天前", secs / 86_400),
        _ => format!("{} 天前", secs / 86_400),
    }
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "3 分钟前" / "2 天前" for the deleted list. Anything older than a month is
/// dated instead, because "37 天前" helps nobody.
/// Does this item still point at something that exists?
///
/// `Health::Broken` existed from the start but nothing ever set it, so the
/// manager could not tell a working entry from one whose program had been
/// uninstalled. Rules, in the order they are checked:
///
/// * a built-in verb or a clipboard grab has no path at all → `Ok`;
/// * shell namespace targets (`shell:AppsFolder\…`, `::{CLSID}`), URLs and
///   unexpanded variables cannot be checked cheaply → `Ok` (never cry wolf);
/// * a path (quoted or with arguments) that exists → `Ok`, otherwise the head
///   token gets one more chance through `PATH` (`calc`, `notepad`);
/// * anything else → `Broken`.
fn health_of(item: &Item) -> Health {
    let Some(action) = item.default_action() else {
        return Health::Unknown;
    };
    let target = match &action.effect {
        Effect::Builtin { .. } | Effect::Copy { .. } => return Health::Ok,
        Effect::Open { target } | Effect::Reveal { path: target } => target.clone(),
        Effect::Run { line } => line.clone(),
    };
    let expanded = exec::expand_env(&target);
    let t = expanded.trim();
    if t.is_empty() {
        return Health::Unknown;
    }
    let lower = t.to_lowercase();
    // Not a filesystem path: the shell, the browser or a variable decides.
    if lower.starts_with("shell:")
        || lower.starts_with("::")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("www.")
        || t.contains('%')
    {
        return Health::Ok;
    }
    match icon_source(t) {
        Some(path) if path.is_file() || path.is_dir() => Health::Ok,
        Some(_) => Health::Broken,
        // No path shape at all (an unquoted command line, say): try the head of
        // the command before calling it broken.
        //
        // ⚠️ Longest prefix first, **not** the text before the first space: an
        // unquoted `C:\Program Files\Python312\python.exe -m pkg` would otherwise
        // be cut at `C:\Program`, resolve nowhere, and be reported as 失效
        // (measured 2026-10-13 on the user's own entry — a false alarm, since the
        // same task does start). A path that exists only as a *prefix* of an
        // unquoted command line is not something to execute, which is exactly
        // why this is the health *check* and not the executor.
        None => {
            if head_token_resolves(t) {
                Health::Ok
            } else {
                Health::Broken
            }
        }
    }
}

/// Does the command line start with something that exists — a path, or a bare
/// name found on `PATH`?
///
/// Tries the whole string first, then sheds one space-separated token at a time
/// (right to left) so paths with spaces survive. Same shape as [`icon_source`],
/// kept as its own function so the two can be unit-tested apart.
fn head_token_resolves(command: &str) -> bool {
    let t = command.trim();
    if std::path::Path::new(t).exists() {
        return true;
    }
    let mut end = t.len();
    while let Some(cut) = t[..end].rfind(' ') {
        let head = t[..cut].trim();
        if !head.is_empty() {
            // The full target can be a directory. A shortened prefix must be
            // a file: "Program Files" can coexist with "Program Files (x86)".
            if std::path::Path::new(head).is_file() || resolve_in_path(head).is_some() {
                return true;
            }
        }
        end = cut;
    }
    false
}

/// Is any of this process's top-level windows on screen right now?
///
/// Asks Windows by **enumerating windows**, not by looking up "the main window":
/// started with `--tray`, this process owns ten top-level windows (nine helpers
/// plus the card), and the class/title lookup behind [`main_hwnd`] was pointing at
/// a hidden helper — so both the hide and the check were aimed at the wrong window
/// (measured 2026-09-19: `visible_after=false` in the log while an enumeration
/// showed `class=W visible=True`).
fn window_on_screen() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct Probe {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let probe = unsafe { &mut *(lparam.0 as *mut Probe) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == probe.pid && unsafe { IsWindowVisible(hwnd).as_bool() } {
            probe.found = true;
            return windows::core::BOOL(0); // stop early
        }
        windows::core::BOOL(1)
    }
    let mut probe = Probe {
        pid: std::process::id(),
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM(&mut probe as *mut Probe as isize));
    }
    probe.found
}

/// Hide every visible top-level window this process owns.
///
/// The blunt version of [`hide_window`], for the one case where aiming at a single
/// handle is not reliable: the silent start, where eframe presents a window that
/// our own lookup does not name.
fn hide_all_our_windows() {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, ShowWindow,
    };
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let want = unsafe { *(lparam.0 as *const u32) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == want && unsafe { IsWindowVisible(hwnd).as_bool() } {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        windows::core::BOOL(1)
    }
    let pid = std::process::id();
    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM(&pid as *const u32 as isize));
    }
}

/// Was this process started by the autostart entry (or asked to stay quiet)?
///
/// `--tray` means "resident, no window": the tray icon appears, the hotkey is
/// registered, and nothing is put in front of the user. Anything handed over on
/// the command line (a right-click add) still opens its card — that is work the
/// user just asked for.
fn silent_start() -> bool {
    std::env::args().skip(1).any(|a| a == integrate::SILENT_FLAG)
        || std::env::var_os("MXRUN_SILENT").is_some()
}

/// The running executable's path.
///
/// Used for the autostart entry (and anything else that has to name this copy):
/// a portable folder can sit anywhere, so the path is asked for, never assumed.
fn current_exe_path() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Parameter prompt (P1-1)
// ---------------------------------------------------------------------------

/// An open parameter prompt.
///
/// AltRun popped a modal dialog here (`frmParam`: a combobox holding the
/// parameter history). MxRun keeps the two stages — pick the command, then say
/// what to give it — but not the second window: the top box *becomes* the
/// parameter field and the list becomes the suggestion list, so the window
/// never changes size and nothing steals focus (see `docs/开发进度.md` §4).
struct Prompt {
    /// The command being launched, cloned: while the prompt is open the result
    /// list is no longer what is on screen, so an index into it would be a trap.
    item: Item,
    action: Action,
    /// Parameter history for this item, `(value, uses)`, already sorted by use
    /// count. Loaded once when the prompt opens, so typing never touches the
    /// database.
    history: Vec<(String, u32)>,
    /// Indices into `history` matching what is typed right now.
    suggestions: Vec<usize>,
    /// Highlighted suggestion (Up/Down). `None` = "use what I typed".
    cursor: Option<usize>,
    /// What the user typed.
    text: String,
    /// True when the text *is* the command line ([`BuiltinVerb::RunInput`]).
    run_line: bool,
}

impl Prompt {
    fn new(item: Item, action: Action, history: Vec<(String, u32)>) -> Self {
        let run_line = matches!(
            action.effect,
            Effect::Builtin { verb: BuiltinVerb::RunInput }
        );
        let mut prompt = Self {
            item,
            action,
            history,
            suggestions: Vec::new(),
            cursor: None,
            text: String::new(),
            run_line,
        };
        prompt.refilter();
        prompt
    }

    /// Recompute the suggestions after the text changed. Typing also drops the
    /// highlight: it means "I want my own text, not a remembered one".
    fn refilter(&mut self) {
        self.suggestions = filter_history(&self.history, &self.text);
        self.cursor = None;
    }

    /// What Enter will use: the highlighted suggestion, else the typed text.
    fn value(&self) -> String {
        match self.cursor.and_then(|i| self.suggestions.get(i)) {
            Some(&h) => self.history[h].0.clone(),
            None => self.text.trim().to_string(),
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.suggestions.is_empty() {
            self.cursor = None;
            return;
        }
        let last = self.suggestions.len() as isize - 1;
        self.cursor = Some(match self.cursor {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, last) as usize,
        });
    }

    fn empty_hint(&self) -> &'static str {
        if self.run_line {
            "输入要运行的命令（Esc 返回）"
        } else {
            "请输入参数（Esc 返回）"
        }
    }
}

/// Indices of the history entries containing `query`, case-insensitively.
/// An empty query keeps everything (the store already sorted by use count).
fn filter_history(history: &[(String, u32)], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    history
        .iter()
        .enumerate()
        .filter(|(_, (value, _))| q.is_empty() || value.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect()
}

// ---------------------------------------------------------------------------
// Add / edit card (the way items get in)
// ---------------------------------------------------------------------------

/// Where the card came from — it decides what happens when it closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddOrigin {
    /// Right-click / 发送到 / `MxRun.exe "<path>"`. The launcher was never on
    /// screen, so confirming or cancelling leaves nothing behind (AltRun's
    /// "不打扰", `docs/AltRun交互规格.md` §11).
    External,
    /// Opened from the launcher itself (F2): closing returns to the list.
    Launcher,
}

/// The command line behind an action, when it has one. `None` for the effects
/// that are not a command (builtin verbs, clipboard, reveal) — those cannot be
/// meaningfully edited as text.
fn action_command(action: &Action) -> Option<&str> {
    match &action.effect {
        Effect::Open { target } => Some(target),
        Effect::Run { line } => Some(line),
        _ => None,
    }
}

/// The add / edit card: the same three fields AltRun's `frmShortCut`
/// pre-filled (关键字 / 名称 / 命令行), in the same window instead of a second
/// one.
struct AddForm {
    origin: AddOrigin,
    /// The item being changed (F2). `None` = creating a new one.
    editing: Option<Item>,
    /// The path this came in as. Identity for re-adds: same file, same row.
    source_path: String,
    /// Paths still waiting behind this one (a multi-file right-click).
    queue: Vec<String>,
    keyword: String,
    title: String,
    command: String,
    /// The first Enter on a colliding keyword only warns; the second replaces.
    overwrite_asked: bool,
    /// Why the last attempt was refused.
    error: String,
}

impl AddForm {
    /// A new item derived from a path (the right-click / 发送到 flow).
    fn from_path(path: &str, queue: Vec<String>) -> Self {
        let item = integrate::item_from_path(path);
        let command = item
            .default_action()
            .and_then(action_command)
            .unwrap_or_default()
            .to_string();
        Self {
            origin: AddOrigin::External,
            editing: None,
            source_path: path.to_string(),
            queue,
            keyword: item.keywords.first().cloned().unwrap_or(item.title.clone()),
            title: item.title.clone(),
            command,
            overwrite_asked: false,
            error: String::new(),
        }
    }

    /// An empty card, seeded with the query that matched nothing — AltRun's
    /// other way in ("无此项 "%s", 添加它?", `frmALTRun.pas:748-752`).
    fn blank(seed: &str) -> Self {
        Self {
            origin: AddOrigin::Launcher,
            editing: None,
            source_path: String::new(),
            queue: Vec::new(),
            keyword: seed.to_string(),
            title: seed.to_string(),
            command: String::new(),
            overwrite_asked: false,
            error: String::new(),
        }
    }

    /// The same card, filled in from an existing item (F2 编辑). `None` when the
    /// item has no editable command line (builtin verb, clipboard copy…).
    fn from_item(item: Item) -> Option<Self> {
        let command = action_command(item.default_action()?)?.to_string();
        Some(Self {
            origin: AddOrigin::Launcher,
            source_path: item.source.external_id.clone(),
            keyword: item
                .keywords
                .first()
                .cloned()
                .unwrap_or_else(|| item.title.clone()),
            title: item.title.clone(),
            command,
            editing: Some(item),
            queue: Vec::new(),
            overwrite_asked: false,
            error: String::new(),
        })
    }

    fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// "添加" or "保存", depending on what the card is doing.
    fn confirm_label(&self) -> &'static str {
        if self.is_editing() { "保存" } else { "添加" }
    }

    fn heading(&self) -> &'static str {
        if self.is_editing() { "✎ 编辑条目" } else { "＋ 添加条目" }
    }
}

/// What a row's context menu asked for (a manager row or a result row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Edit,
    Delete,
    Reveal,
    /// Copy the command line (`Ctrl+C` outside `@` mode).
    CopyCommand,
    /// Show the shell's property sheet (`ShellExecuteEx` + `properties`).
    Properties,
}

/// Which list a row belongs to. The two menus share one definition
/// ([`row_menu`]) and differ only in what makes sense for that list —
/// previously each was written out by hand, so adding an entry meant editing
/// five places and remembering both lists (2026-10-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    /// A launcher result row (an item, or a transient `@` file row).
    Result,
    /// A row of 快捷项管理.
    Manager,
}

impl MenuAction {
    /// Menu text, keyboard shortcut included. The hint is the whole point of
    /// putting a shortcut in a menu.
    fn label(&self) -> &'static str {
        match self {
            MenuAction::Edit => "编辑 (F2)",
            MenuAction::Delete => "删除 (Delete)",
            MenuAction::Reveal => "打开所在目录 (Ctrl+D)",
            MenuAction::CopyCommand => "复制命令行 (Ctrl+C)",
            MenuAction::Properties => "文件属性",
        }
    }
}

/// The entries of a row's context menu, in order.
///
/// Entries that cannot work for *this* row are left out rather than shown
/// disabled — AltRun did the same (it hid 打开所在目录 unless the target was a
/// real directory). `has_command` decides whether the command/text entries are
/// meaningful at all: a separator-only row or a 内建动作 has no command line, and
/// 属性 needs a path.
fn row_menu(kind: RowKind, has_command: bool, has_path: bool) -> Vec<MenuAction> {
    let mut out = vec![MenuAction::Edit, MenuAction::Delete, MenuAction::Reveal];
    if has_path {
        out.push(MenuAction::Properties);
    }
    if has_command {
        out.push(MenuAction::CopyCommand);
    }
    let _ = kind; // both lists currently offer the same set; kept for future divergence
    out
}

/// Render a row's context menu and report the chosen entry.
///
/// One function for the launcher and the manager: they may not drift apart.
fn row_menu_ui(
    ui: &mut egui::Ui,
    kind: RowKind,
    has_command: bool,
    has_path: bool,
) -> Option<MenuAction> {
    let mut chosen = None;
    let items = row_menu(kind, has_command, has_path);
    // `into_iter`: `MenuAction` is `Copy`, and `label(self)` takes it by value.
    for (i, action) in items.into_iter().enumerate() {
        // A rule before the "what it does with a file" group.
        if i > 0 && matches!(&action, MenuAction::Properties) {
            ui.separator();
        }
        if ui.button(action.label()).clicked() {
            chosen = Some(action);
            ui.close();
        }
    }
    chosen
}

/// The manager's "where did this come from" filter. Auto-discovered items are
/// the ones worth reviewing in bulk, so they get their own switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceFilter {
    /// Hand-made, imported, and the demo rows.
    Curated,
    /// Found by the Start Menu scan.
    Discovered,
}

impl SourceFilter {
    fn matches(self, provider: &str) -> bool {
        match self {
            SourceFilter::Discovered => discover::is_discovered_provider(provider),
            SourceFilter::Curated => !discover::is_discovered_provider(provider),
        }
    }
}

/// A short note that shows itself for a couple of seconds and then takes the
/// window away with it.
///
/// Used for the one case where the add flow leaves something behind that the
/// user did not ask for: MxRun was **not** running, so the right-click started
/// it, and after the item is stored the process stays resident in the tray with
/// the hotkey registered (`docs/开发进度.md` §2.11). AltRun simply exited there;
/// the user asked for "stay resident, but say so".
struct Toast {
    /// When it should disappear.
    until: std::time::Instant,
    title: String,
    body: String,
}

/// How far back the `Ctrl+L` recent list looks.
const RECENT_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// Was this item used inside the recent window? Never-used items (`last_used`
/// 0) are not "recent" — AltRun's LatestList only ever held real launches.
///
/// A timestamp in the *future* counts as recent on purpose: clocks jump
/// backwards (NTP, DST, a manual fix), and that must not empty the list of
/// things the user just launched.
fn is_recent(last_used: u64, now: u64) -> bool {
    last_used > 0 && now.saturating_sub(last_used) <= RECENT_WINDOW_SECS
}

/// Which row a digit key asks for, given the modifiers that are held.
///
/// **A bare digit is never a command.** Digits are how you search for the items
/// that have them in their name — `360安全卫士`, `7-Zip`, `1password` — and a
/// launcher that swallowed `7` would make those unreachable. AltRun drew the
/// same line: its number keys only fire with `Alt` or `Ctrl`
/// (`frmALTRun.pas:1566`).
///
/// The tenth row is `0`, exactly as AltRun printed it in its index column.
fn digit_row(key: Key, ctrl: bool, alt: bool) -> Option<usize> {
    use egui::Key::*;
    if !ctrl && !alt {
        return None;
    }
    Some(match key {
        Num1 => 0,
        Num2 => 1,
        Num3 => 2,
        Num4 => 3,
        Num5 => 4,
        Num6 => 5,
        Num7 => 6,
        Num8 => 7,
        Num9 => 8,
        Num0 => 9,
        _ => return None,
    })
}

/// A bare digit runs a row **only while the search box is empty**.
///
/// With text in the box, digits are search text — `python 3.12`, `3.12`, `win
/// 11` all have to be typeable. The empty-box half is the same idea as AltRun's
/// "space with an empty box runs the first item": with nothing typed, a key is
/// a command; once you are typing, it is input.
///
/// Cost, measured before choosing it: no item in the real lists starts with a
/// digit (0 of 175 Start Menu shortcuts, 0 of 72 curated keywords), so nothing
/// becomes unreachable — and a digit-leading query can still be found by any
/// of its later characters ("zip" finds 7-Zip).
fn bare_digit_row(key: Key, input_is_empty: bool) -> Option<usize> {
    if !input_is_empty {
        return None;
    }
    digit_row(key, true, false)
}

/// `;` runs the second row and `'` the third — AltRun's own shortcuts
/// (`frmALTRun.pas:1588-1594`), kept as they were. The price is that neither
/// character can be typed into the search box; AltRun's keywords were always
/// plain identifiers, and so are the user's.
const SEMICOLON_ROW: usize = 1;
const QUOTE_ROW: usize = 2;

/// Which row a `Ctrl`/`Alt` + digit asks for, reading the keyboard. Our own
/// keys are *consumed* so the digits never reach the search box.
fn consume_digit(ctx: &egui::Context) -> Option<usize> {
    let mut found = None;
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            if found.is_some() {
                return true;
            }
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            if !modifier_is_clean_digit_command(modifiers) {
                return true;
            }
            let Some(row) = digit_row(*key, modifiers.ctrl, modifiers.alt) else {
                return true;
            };
            found = Some(row);
            false
        });
    });
    found
}

/// May this key event be read as a row-selector command?
///
/// `Ctrl`/`Alt` only, and **never with Shift**. The reason is not taste: egui's
/// `Modifiers::matches_logically` only checks the modifiers the *pattern* asks
/// for, so `consume_key(Modifiers::NONE, Key::Num2)` happily matched `Shift+2` —
/// which on this keyboard types `@`, the file-search prefix. Typing `@` ran row 2
/// and the prefix was unreachable; `#` (`Shift+3`) and `!@#$%^&*()` were the same
/// bug waiting (user report, 2026-09-19). Filtering on the real modifier set here
/// is the fix; the digits that *are* text must reach the box as text.
fn modifier_is_clean_digit_command(modifiers: &egui::Modifiers) -> bool {
    if modifiers.shift || modifiers.command {
        return false;
    }
    modifiers.ctrl || modifiers.alt
}

/// The same for a bare digit with an empty search box (`bare_digit_row`).
///
/// "Bare" now means what it says: no Shift, no Ctrl, no Alt — the key really does
/// type that digit. Anything else is text (or another shortcut) and is left alone.
fn consume_bare_digit(ctx: &egui::Context, input_is_empty: bool) -> Option<usize> {
    if !input_is_empty {
        return None;
    }
    let mut found = None;
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            if found.is_some() {
                return true;
            }
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            // `@` is `Shift+2` here: it must stay text, or the file-search prefix
            // can never be typed.
            if modifiers.shift || modifiers.ctrl || modifiers.alt || modifiers.command {
                return true;
            }
            let Some(row) = bare_digit_row(*key, input_is_empty) else {
                return true;
            };
            found = Some(row);
            false
        });
        // Swallow the character too, so the box does not flash the digit before
        // the row runs (`execute` clears the box anyway).
        if found.is_some() {
            i.events.retain(|event| {
                !matches!(event, egui::Event::Text(t) if t.len() == 1 && t.chars().all(|c| c.is_ascii_digit()))
            });
        }
    });
    found
}

/// Noise-exclusion fragments are stored as one config string. `;` separates them
/// on disk (the fragments themselves contain `\`), but the settings box shows one
/// per line — and accepts both, so a paste of either shape works.
const EXCLUSION_SEP: char = ';';

fn split_exclusions(raw: &str) -> Vec<String> {
    raw.split([EXCLUSION_SEP, '\n', '\r'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// One per line, which is what the settings text box wants.
fn exclusions_for_edit(list: &[String]) -> String {
    list.join("\n")
}

fn join_exclusions(list: &[String]) -> String {
    list.join(&EXCLUSION_SEP.to_string())
}

/// How long the box waits after the last keystroke before asking Everything —
/// long enough that typing "report" is one query, short enough to feel instant.
const FILE_DEBOUNCE_MS: u64 = 120;

/// Rows `@` mode shows at once. Deliberately **not** `MAX_ROWS`: the user asked
/// for file results to be capped independently (2026-09-19), because scrolling a
/// long list is the point of searching the disk.
const FILE_ROWS: usize = 40;

/// How many rows the card is tall in `@` mode (the user picked a taller card for
/// file search, 2026-09-19).
const FILE_CARD_ROWS: usize = 14;

/// How tall one row really is — measured, not guessed.
///
/// The first `file_card_size` assumed 35 px per row, so the card that was supposed
/// to show 14 rows showed about nine and a half — visible in the user's own
/// `@ever` screenshot (2026-09-19). 51 px is what a row takes: a 17 px title, a
/// 12 px detail line, the frame's margins and the gap between rows.
const ROW_HEIGHT: f32 = 51.0;

/// Everything above and below the list: the title strip, the search box and the
/// status line. Measured the same way as [`ROW_HEIGHT`] — at 115 the fourteenth
/// row was clipped by the status bar, at 132 the last row still was.
const LIST_CHROME: f32 = 168.0;

/// The calculator's mode prefix: `=1+2`.
/// It used to be implicit (any query that looked like an expression got
/// evaluated), which the bare-digit rules then broke — from an empty box the
/// leading `1` of `1+2` runs row 1 instead of being typed. A prefix fixes that
/// and gives the calculator a discoverable way in.
const CALC_PREFIX: char = '=';

/// `@`: file search through Everything (`es.exe`), or anything (`ae.exe`) when
/// `es.exe` is missing or fails.
const FILE_PREFIX: char = '@';

/// A leading character that switches the box into a **mode** instead of a plain
/// search.
///
/// A table (2026-09-19) because there are three of them and the checks had begun
/// to scatter. `#` is special — not a mode but a *suffix* on an ordinary query
/// (`b#3`) — so it is only described here, handled by `split_selector`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Prefix {
    /// `=1+2` → evaluate instead of searching.
    Calc,
    /// `@report` → search the disk instead of the list.
    Files,
    /// `b#3` → run row 3 of whatever `b` matches.
    RowSelector,
}

impl Prefix {
    fn ch(self) -> char {
        match self {
            Prefix::Calc => CALC_PREFIX,
            Prefix::Files => FILE_PREFIX,
            Prefix::RowSelector => '#',
        }
    }

    /// The mode a leading character selects, if any.
    fn of(input: &str) -> Option<Prefix> {
        match input.trim_start().chars().next()? {
            CALC_PREFIX => Some(Prefix::Calc),
            FILE_PREFIX => Some(Prefix::Files),
            _ => None,
        }
    }

    /// Everything after the prefix.
    fn strip(self, input: &str) -> &str {
        input
            .trim_start()
            .strip_prefix(self.ch())
            .unwrap_or("")
            .trim()
    }

    /// Short label for the title-strip chip.
    fn label(self) -> &'static str {
        match self {
            Prefix::Calc => "计算器",
            Prefix::Files => "文件搜索",
            Prefix::RowSelector => "按序号选行",
        }
    }

    /// One line for the status bar, so each mode explains itself.
    fn hint(self) -> &'static str {
        match self {
            Prefix::Calc => "计算器 · 回车复制结果 · 退格删掉 = 返回搜索",
            Prefix::Files => {
                "文件搜索 · Enter 打开 · Ctrl+Enter 所在目录 · Ctrl+C 复制路径 · Ctrl+S 固定成条目"
            }
            Prefix::RowSelector => "",
        }
    }
}

/// Is the box in calculator mode? Leading space is forgiven, nothing else.
fn is_calc_mode(input: &str) -> bool {
    Prefix::of(input) == Some(Prefix::Calc)
}

/// Is the box searching the disk?
fn is_file_mode(input: &str) -> bool {
    Prefix::of(input) == Some(Prefix::Files)
}

/// The expression to evaluate: everything after the prefix.
fn calc_expression(input: &str) -> &str {
    Prefix::Calc.strip(input)
}

/// Evaluate a calculator expression, formatted the way the list shows it.
///
/// `evalexpr` does *integer* arithmetic when both sides are integers, so
/// `100/8` came out as `12` — which is not what a calculator should say. When
/// the expression divides, the literals are turned into floats first
/// (`100/8` → `100.0/8.0` → `12.5`). Everything else keeps exact integer math,
/// which also stops `2^10` from printing as `1024.0000000000002`.
fn eval_calc(expr: &str) -> Option<String> {
    if expr.is_empty() {
        return None;
    }
    let source = if expr.contains('/') {
        floatify(expr)
    } else {
        expr.to_string()
    };
    let value = evalexpr::eval(&source).ok()?;
    let n = value.as_number().ok()?;
    // `1/0` is `inf` once the literals are floats; a calculator says "no"
    // rather than printing `inf`. Same for NaN.
    if !n.is_finite() {
        return None;
    }
    Some(format_number(n, expr.contains('/') || expr.contains('.')))
}

/// Rewrite numeric literals as floats: `100/8` → `100.0/8.0`.
fn floatify(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len() + 8);
    let mut digits = String::new();
    for c in expr.chars() {
        if c.is_ascii_digit() || c == '.' {
            digits.push(c);
            continue;
        }
        push_literal(&mut digits, &mut out);
        out.push(c);
    }
    push_literal(&mut digits, &mut out);
    out
}

fn push_literal(digits: &mut String, out: &mut String) {
    if digits.is_empty() {
        return;
    }
    out.push_str(digits);
    if !digits.contains('.') {
        out.push_str(".0");
    }
    digits.clear();
}

/// Print a number the way a person would: `3`, not `3.0`; `0.3`, not
/// `0.30000000000000004`.
fn format_number(n: f64, float_math: bool) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    if !float_math {
        return format!("{n}");
    }
    let trimmed = format!("{n:.10}");
    let trimmed = trimmed.trim_end_matches('0').trim_end_matches('.');
    // Rounding to ten decimals must not turn a tiny non-zero number into `0`.
    if trimmed.is_empty() || trimmed == "-" || trimmed.parse::<f64>() == Ok(0.0) {
        format!("{n}")
    } else {
        trimmed.to_string()
    }
}

/// What a trailing digit in the search box means.
///
/// AltRun's rule was "a trailing character that kills the search is a command,
/// not input" (`frmALTRun.pas:1411-1470`): digit = the Nth row of the list you
/// were just looking at, space = the row you had highlighted. We keep the idea
/// but adapt the trigger to a fuzzy matcher, which almost never returns nothing
/// (measured: even `zz` returns eight rows) — so "the digit changed nothing"
/// counts as well as "the digit killed the list".
#[derive(Debug, PartialEq, Eq)]
enum DigitVerdict {
    /// Run this zero-based row of the *previous* list.
    Run(usize),
    /// Not a digit at the end — nothing to decide.
    NotADigit,
    /// The prefix is not what the previous list was built from: the input
    /// changed by more than one appended character (paste, delete, a click).
    NotAnAppend,
    /// The digit is part of a name that has digits in it (`pycharm64`, `x64`,
    /// `Python 3.12`): the user is *typing* a number, not picking a row.
    PrefixHasDigit,
    /// The digit is doing real filtering (`b` → `b3` went 8 rows → 2).
    DigitFilters,
    /// The previous list did not reach that row (AltRun's second guard).
    NoSuchRow,
    /// There was no previous list to point at.
    NoPreviousList,
}

/// Decide what a trailing digit means. Pure, so the rules can be tested without
/// a keyboard (which Windows makes impossible to automate here).
///
/// - `input` — the search box as it is now
/// - `prev_input` — the search box as it was one keystroke ago
/// - `prev_rows` — how many rows that list showed
/// - `cur_rows` — how many rows the list shows now
/// - `same_as_prev` — the current rows are the very same items as before
fn digit_verdict(
    input: &str,
    prev_input: &str,
    prev_rows: usize,
    cur_rows: usize,
    same_as_prev: bool,
) -> DigitVerdict {
    let Some(digit) = input.chars().last().and_then(|c| c.to_digit(10)) else {
        return DigitVerdict::NotADigit;
    };
    // The digit has to be the one character that was just appended, otherwise
    // the "previous list" is not the list this digit was typed against.
    let prefix = &input[..input.len() - 1];
    if prefix != prev_input {
        return DigitVerdict::NotAnAppend;
    }
    if prefix.is_empty() {
        // The empty box is its own rule (`consume_bare_digit`): the list on
        // screen is the one to count rows in.
        return DigitVerdict::NoPreviousList;
    }
    // Safety belt the original did not need: in a fuzzy matcher the digit the
    // user is *typing* usually does not change anything either (`pycharm` →
    // `pycharm6` still matches `pycharm64`), and 19 of 177 titles here contain
    // digits. A prefix that already has one is a name being typed.
    if prefix.chars().any(|c| c.is_ascii_digit()) {
        return DigitVerdict::PrefixHasDigit;
    }
    if prev_rows == 0 {
        return DigitVerdict::NoPreviousList;
    }
    // AltRun: the digit killed the search. Ours: or it changed nothing at all.
    if cur_rows > 0 && !same_as_prev {
        return DigitVerdict::DigitFilters;
    }
    // `0` is the tenth row, exactly as AltRun's index column printed it.
    let row = if digit == 0 { 10 } else { digit as usize };
    if prev_rows < row {
        return DigitVerdict::NoSuchRow;
    }
    DigitVerdict::Run(row - 1)
}

/// The explicit selector: `b#3` = the third row of the results for `b`, `#3` =
/// the third row of the whole list. Returns the query to search for and, once a
/// digit follows the `#`, the zero-based row it names.
///
/// `#` is a *mode marker*, not a key binding: both characters are still typed
/// normally, we just stop treating everything from `#` on as search text. The
/// cost is that `#` cannot start a query (nothing in the real lists does).
fn split_selector(input: &str) -> (&str, Option<usize>) {
    let Some((query, sel)) = input.split_once('#') else {
        return (input, None);
    };
    // `#` alone, or `#x`: the selector is being typed (or was a typo). The query
    // half still drives the list, which is what makes `b#3` readable while you
    // type it.
    let digits: String = sel.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() != sel.len() {
        return (query, None);
    }
    match digits.parse::<usize>() {
        // 1-based on screen; `0` is the tenth row, like everywhere else here.
        Ok(0) => (query, Some(9)),
        Ok(n) => (query, Some(n - 1)),
        Err(_) => (query, None),
    }
}

/// The list as it was one keystroke ago — AltRun's `m_LastShortCutPointerList`
/// (`frmALTRun.pas:2350`), which is what its digit and space commands point at.
///
/// Kept by item **id**, not by index: deleting an item shifts every index after
/// it, and firing at the wrong row is exactly the kind of bug that is invisible
/// until it launches something embarrassing.
#[derive(Clone, Default)]
struct ListSnapshot {
    /// The search box's text when this list was built.
    input: String,
    /// Visible rows, in display order.
    ids: Vec<String>,
}

/// What the last keystroke decided, for the log.
impl DigitVerdict {
    fn reason(&self) -> &'static str {
        match self {
            DigitVerdict::Run(_) => "run",
            DigitVerdict::NotADigit => "not-a-digit",
            DigitVerdict::NotAnAppend => "not-an-append",
            DigitVerdict::PrefixHasDigit => "prefix-has-digit",
            DigitVerdict::DigitFilters => "digit-filters",
            DigitVerdict::NoSuchRow => "no-such-row",
            DigitVerdict::NoPreviousList => "no-previous-list",
        }
    }
}

/// Where the last discovery run ended up, shared with the UI thread.
#[derive(Default)]
struct DiscoveryState {
    forced: bool,
    /// `None` until a scan finishes.
    output: Option<discover::ScanOutput>,
    /// Set while a scan is running, so a second one is not started.
    running: bool,
}

struct MxRunApp {
    store: Store,
    items: Vec<Indexed>,
    /// Shell icons for the rows being drawn: fetched on demand by a worker
    /// thread, cached with a cap (see [`Icons`]).
    icons: Icons,
    matcher: Matcher,
    input: String,
    results: Vec<Scored>,
    /// Open parameter prompt (P1-1); replaces the search box while it lives.
    prompt: Option<Prompt>,
    calc_result: Option<String>,
    selected: usize,
    /// Card opacity, `MXRUN_CARD_ALPHA` (0-255). **Default 255 = opaque**: a
    /// translucent card let the desktop bleed through and made the list tiring
    /// to read (reported 2026-09-19). 235 was the old look.
    card_alpha: u8,
    want_focus: bool,
    centered: bool,
    prev_visible: bool,
    /// When the window was last shown — focus-loss hiding waits out a short
    /// grace period so a failed SetForegroundWindow cannot cause a show/hide
    /// flicker.
    shown_at: Option<std::time::Instant>,
    // settings view
    view_settings: bool,
    open_settings: Arc<AtomicBool>,
    /// Tray menu asked for a blank add card.
    open_new: Arc<AtomicBool>,
    /// Paths handed over by another process (fill → add dialog).
    pending_adds: Arc<Mutex<Vec<String>>>,
    /// Open add / edit card. Replaces the whole window content while it lives.
    add: Option<AddForm>,
    /// Self-dismissing note (see [`Toast`]).
    toast: Option<Toast>,
    /// First-run question: "shall MxRun join the right-click menu?"
    ask_integration: bool,
    /// Manager view (`快捷项管理`): every item, filterable, with edit/delete.
    manage: bool,
    /// Tray menu asked for the manager.
    open_manage: Arc<AtomicBool>,
    /// Id armed by the first `Delete` — the confirmation, without a modal.
    pending_delete: Option<String>,
    /// Manager filter: `None` = everything, otherwise one side of the list.
    manage_source: Option<SourceFilter>,
    /// Auto-discovery (P0-4): shared with the scan thread.
    discovery: Arc<Mutex<DiscoveryState>>,
    /// Scan once the first frame is on screen; cleared afterwards.
    discovery_pending: Option<bool>, // Some(force)
    repair: Option<repair::Pending>,
    refresh_note: Option<(std::time::Instant, String)>,
    /// Last discovery outcome, for the settings page.
    discovery_note: String,
    /// `Ctrl+L`: show only recently used items (AltRun's 最近列表).
    recent_only: bool,
    /// The box holds a `=` expression: no list, just a result.
    calc_mode: bool,
    /// The user's theme choice (`theme` in the config table).
    theme: ThemeChoice,
    /// When the current summon animation started (`None` = settled).
    anim: Option<std::time::Instant>,
    /// Animation progress 0..1, and the window offset that goes with it.
    anim_t: f32,
    anim_dy: f32,
    /// One-shot flag for the `MXRUN_SELFTEST_RECTS` bookkeeping.
    logged_drag_rect: bool,
    /// Which row the pointer was over last frame — only for the faint hover
    /// tint. It deliberately does **not** move the selection.
    hover_row: Option<usize>,
    /// The list one keystroke ago (`ListSnapshot`) — what a trailing digit
    /// points at.
    prev_list: ListSnapshot,
    /// Set when the selection moved by keyboard, so the list can scroll it back
    /// into view (the launcher list scrolls now that eight rows no longer fit).
    scroll_selected: bool,
    /// This process was started *by* an add request (right-click → 发送到 while
    /// nothing was running). Only then does the "MxRun is now resident" note
    /// make sense.
    cold_start_add: bool,
    /// The note is shown once per process, not once per queued file.
    add_note_shown: bool,
    /// Window size the app last applied, so it only resizes on a mode change.
    applied_size: [f32; 2],
    capturing_hotkey: bool,
    pending_hotkey: Option<String>,
    hotkey_str: String,
    hotkey_manager: GlobalHotKeyManager,
    _tray: TrayIcon,
    status: String,
    /// Items whose target no longer exists, as of the last health check. Shown
    /// in the manager as a "失效" tag plus a one-click cleanup.
    broken_count: usize,
    /// Deadline for the silent start's window hunt (see the note in `update`).
    silent_until: Option<std::time::Instant>,
    /// The "已删除" panel is open (manager view).
    view_deleted: bool,
    /// Cached `deleted_sources()` for that panel — reading it per frame would
    /// scan the meta table during painting.
    deleted_rows: Vec<store::DeletedSource>,

    // ----- `@` file search (transient rows, never in the database) -----
    /// True while the box holds a `@` query: rows come from `file_rows`.
    file_mode: bool,
    /// Transient rows for the current `@` query.
    file_rows: Vec<Indexed>,
    /// The hits themselves, kept so the row actions know the path and whether it
    /// is a folder.
    file_hits: Vec<filesearch::FileHit>,
    /// Why the last file query failed (missing `es.exe`, timeout, …). Shown
    /// instead of an empty list: "nothing found" and "search is broken" must not
    /// look alike.
    file_error: Option<String>,
    /// The query `file_rows` answers — stale answers are dropped by comparing.
    file_answered: String,
    /// Query waiting out the debounce.
    file_pending: Option<(String, std::time::Instant)>,
    /// In-flight search: a background thread that cannot be cancelled, only
    /// ignored (the query it was asked for travels with the answer).
    file_job: Option<std::sync::mpsc::Receiver<(String, Result<(Vec<filesearch::FileHit>, filesearch::Engine), String>)>>,
    /// Where `es.exe` / `ae.exe` are; `es.exe` is asked first, `ae.exe` when it
    /// is missing or fails.
    search_tools: filesearch::SearchTools,
    /// Which tool answered the last file query (the status bar names `ae.exe`
    /// so a silent fallback is not a mystery).
    file_engine: Option<filesearch::Engine>,
    /// The settings page's 测试 verdicts, one per tool found.
    tool_checks: Vec<(filesearch::Engine, Result<String, String>)>,
    /// Probe running in the background for the settings page.
    tool_check_job: Option<std::sync::mpsc::Receiver<Vec<(filesearch::Engine, Result<String, String>)>>>,
    /// The settings page's manual-path boxes, kept across frames.
    es_path_edit: String,
    ae_path_edit: String,
    /// Noise-exclusion fragments and whether the filter is on (settings).
    file_exclusions: Vec<String>,
    file_exclusions_on: bool,
    /// How often MxRun opened each file (`frec:file:`), for the ranking.
    file_opened: std::collections::HashMap<String, u32>,
    /// One-off log of when the first frame rendered (cold-start breakdown).
    first_frame_logged: bool,
    /// The app mark on the settings page, uploaded the first time that page opens.
    logo: Option<egui::TextureHandle>,
}

impl MxRunApp {
    /// Build the app. Errors are returned as user-facing messages: startup
    /// failures are reported by a dialog in `main`, never by a panic (see the
    /// note on `windows_subsystem` above).
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        install_cjk_font(&cc.egui_ctx);

        let mut store = Store::open().map_err(|e| {
            format!(
                "无法打开数据文件 mxrun.redb：{e}\n\
                 （可能仍有另一个 MxRun 实例在运行，或文件被其他程序占用）"
            )
        })?;

        // Migration / load problems are logged instead of vanishing (v1 dropped
        // unparseable rows without a word).
        for w in &store.warnings {
            log_line(&format!("store: {w}"));
        }

        // Keep the Explorer entries pointing at *this* copy. A portable folder
        // that moved (or a USB stick with a new drive letter) would otherwise
        // leave menu items aiming at a path that no longer exists. Anything the
        // user never registered stays untouched — see `repair_if_registered`.
        for note in integrate::repair_if_registered() {
            log_line(&format!("integration: {note}"));
        }
        // Same for the autostart entry: portable means "the folder may move", and
        // a `Run` value pointing at a path that is gone would either be skipped
        // silently or complain at login.
        if let Some(exe) = current_exe_path()
            && integrate::repair_autostart(&exe)
        {
            log_line(&format!("autostart: repointed at {}", exe.display()));
        }
        log_line(&format!(
            "startup: data_dir={} portable={} integration(sendto={} menu={}) autostart={} silent={}",
            store::default_data_dir().display(),
            store::is_portable(),
            integrate::sendto_installed(),
            integrate::shell_menu_installed(),
            integrate::autostart_enabled(),
            silent_start()
        ));

        // Items added from a `.lnk` before 2026-10-13 have no start-in
        // directory, because the launcher did not read that field yet. Re-derive
        // it from the shortcut that is still sitting there — the user should not
        // have to right-click the same file twice for a bug fix to reach them.
        if let Some(note) = integrate::repair_missing_working_dirs(&mut store) {
            log_line(&format!("integration: {note}"));
        }

        // Give a list that already exists any seed rows it is missing. Deliberately
        // *after* the repair above and before the index is built; a row the user
        // deleted is left out (its tombstone is checked) and one they edited is
        // left untouched (its id is already there).
        let seeded = store::ensure_seed_items(&mut store);
        if !seeded.is_empty() {
            log_line(&format!("seed: added {}", seeded.join(", ")));
        }

        // A machine whose Explorer has never heard of MxRun gets asked once
        // (see `integrate::mark_integration_asked`). Skipped when the window is
        // opening for a right-click add — the user is busy with a card — and
        // when a script is driving us.
        let started_for_add = PENDING_PATHS.get().is_some_and(|p| !p.is_empty());
        let ask_integration = !started_for_add
            && !integrate::any_registered()
            && !integrate::integration_asked()
            && std::env::var("MXRUN_SELFTEST").is_err();
        if ask_integration {
            log_line("integration: nothing registered on this machine, asking");
        }

        // --- global hotkey (from config, default Alt+F1) ---
        let mut hotkey_str = store
            .get_config("hotkey")
            .filter(|s| parse_hotkey(s).is_some())
            .unwrap_or_else(|| DEFAULT_HOTKEY.to_string());
        let manager =
            GlobalHotKeyManager::new().map_err(|e| format!("无法初始化全局热键：{e}"))?;
        let mut startup_note: Option<String> = None;
        let registered = parse_hotkey(&hotkey_str)
            .map(|hk| manager.register(hk).is_ok())
            .unwrap_or(false);
        log_line(&format!("startup: hotkey={hotkey_str} registered={registered}"));
        // Which binary is this? Added after "typing @ closed the window" turned
        // out to be an *older* exe still resident in the tray (2026-09-19).
        log_line(&format!("startup: exe built {}", exe_build_stamp()));
        if !registered {
            // The configured hotkey is taken by another program (or invalid).
            // Falling back only helps when the default is a *different* hotkey:
            // on 2026-10-17 the original AltRun was running and held Alt+F1, so
            // the old code re-tried the very same combination and still claimed
            // "已回退为 Alt+F1". Report what actually happened instead.
            let fallback = if hotkey_str == DEFAULT_HOTKEY {
                None
            } else {
                parse_hotkey(DEFAULT_HOTKEY).filter(|hk| manager.register(*hk).is_ok())
            };
            startup_note = Some(match fallback {
                Some(_) => format!(
                    "快捷键 {hotkey_str} 注册失败（被其他程序占用），已回退为 {DEFAULT_HOTKEY}"
                ),
                None => format!(
                    "快捷键 {hotkey_str} 被其他程序占用（原版 AltRun 也默认用 Alt+F1），请在设置里换一个组合键"
                ),
            });
            if fallback.is_some() {
                hotkey_str = DEFAULT_HOTKEY.to_string();
            }
        }

        // --- system tray ---
        // Order follows AltRun's own menu (显示 / 快捷项管理 / 配置 / 退出).
        let menu = Menu::new();
        let toggle_item = MenuItem::new("显示 / 隐藏  MxRun", true, None);
        let manage_item = MenuItem::new("快捷项管理…", true, None);
        let new_item = MenuItem::new("新建条目…", true, None);
        let settings_item = MenuItem::new("设置", true, None);
        let quit_item = MenuItem::new("退出 MxRun", true, None);
        let _ = menu.append(&toggle_item);
        let _ = menu.append(&manage_item);
        let _ = menu.append(&new_item);
        let _ = menu.append(&settings_item);
        let _ = menu.append(&quit_item);
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("MxRun")
            .with_icon(build_tray_icon())
            .build()
            .map_err(|e| format!("无法创建托盘图标：{e}"))?;

        // --- background event thread: hotkey + tray events + the hand-off inbox ---
        // Must NOT live inside App::ui(): eframe sleeps while the window is
        // hidden, so ui() would stop running and the window could never be
        // re-shown (the original "hidden = dead" bug). The inbox is polled here
        // for the same reason — a request that arrives while the launcher is
        // hidden has to be able to bring it back.
        let ctx2 = cc.egui_ctx.clone();
        let toggle_id = toggle_item.id().clone();
        let manage_id = manage_item.id().clone();
        let new_id = new_item.id().clone();
        let settings_id = settings_item.id().clone();
        let quit_id = quit_item.id().clone();
        let open_settings = Arc::new(AtomicBool::new(false));
        let open_settings2 = open_settings.clone();
        let open_manage = Arc::new(AtomicBool::new(false));
        let open_manage2 = open_manage.clone();
        let open_new = Arc::new(AtomicBool::new(false));
        let open_new2 = open_new.clone();
        let pending_adds: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_adds2 = pending_adds.clone();
        std::thread::spawn(move || {
            let mut tick: u32 = 0;
            // Single click toggles the window (AltRun's behaviour), and a double
            // click must not toggle it twice — the second click inside this
            // window is swallowed.
            let mut last_tray_click: Option<std::time::Instant> = None;
            loop {
                let mut wake = false;

                for ev in GlobalHotKeyEvent::receiver().try_iter() {
                    if ev.state == HotKeyState::Pressed {
                        toggle_window(&ctx2);
                        wake = true;
                    }
                }
                for ev in TrayIconEvent::receiver().try_iter() {
                    if let TrayIconEvent::Click {
                        button: tray_icon::MouseButton::Left,
                        button_state: tray_icon::MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        let now = std::time::Instant::now();
                        let fresh = last_tray_click
                            .is_none_or(|t| now.duration_since(t) > Duration::from_millis(350));
                        if fresh {
                            last_tray_click = Some(now);
                            toggle_window(&ctx2);
                            wake = true;
                        }
                    }
                }
                for ev in MenuEvent::receiver().try_iter() {
                    if ev.id == toggle_id {
                        toggle_window(&ctx2);
                    } else if ev.id == manage_id {
                        open_manage2.store(true, Ordering::Relaxed);
                        show_window_sized(&ctx2, Some(MANAGER_SIZE));
                    } else if ev.id == new_id {
                        open_new2.store(true, Ordering::Relaxed);
                        show_window_sized(&ctx2, Some(ADD_SIZE));
                    } else if ev.id == settings_id {
                        open_settings2.store(true, Ordering::Relaxed);
                        show_window(&ctx2);
                    } else if ev.id == quit_id {
                        close_window();
                    }
                    wake = true;
                }

                // Another process asked us to add paths (or just to wake up).
                // Every other tick (100 ms) is plenty for a hand-off and keeps
                // an idle launcher from hammering the filesystem.
                tick = tick.wrapping_add(1);
                if tick % 2 == 0 {
                    for request in ipc::drain() {
                        match request {
                            ipc::Request::Add(paths) => {
                                log_line(&format!("handoff: received {} path(s)", paths.len()));
                                if let Ok(mut queue) = pending_adds2.lock() {
                                    queue.extend(paths);
                                }
                                // Show at dialog size *before* the frame is
                                // drawn: the card must never appear at launcher
                                // size first and then jump.
                                show_window_sized(&ctx2, Some(ADD_SIZE));
                            }
                            ipc::Request::Wake => show_window(&ctx2),
                        }
                        wake = true;
                    }
                }

                if wake {
                    ctx2.request_repaint();
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });

        let mut app = Self {
            items: Vec::new(),
            silent_until: None,
            broken_count: 0,
            view_deleted: false,
            deleted_rows: Vec::new(),
            file_mode: false,
            file_rows: Vec::new(),
            file_hits: Vec::new(),
            file_error: None,
            file_answered: String::new(),
            file_pending: None,
            file_job: None,
            search_tools: filesearch::SearchTools::discover(
                store.get_config("es_path").as_deref(),
                store.get_config("ae_path").as_deref(),
            ),
            file_engine: None,
            tool_checks: Vec::new(),
            tool_check_job: None,
            es_path_edit: store.get_config("es_path").unwrap_or_default().to_string(),
            ae_path_edit: store.get_config("ae_path").unwrap_or_default().to_string(),
            file_exclusions: store
                .get_config("file_exclude")
                .map(|s| split_exclusions(&s))
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| {
                    filesearch::DEFAULT_EXCLUSIONS
                        .iter()
                        .map(|s| s.to_string())
                        .collect()
                }),
            // On unless the user turned it off.
            file_exclusions_on: store
                .get_config("file_exclude_on")
                .map(|v| v != "0")
                .unwrap_or(true),
            file_opened: std::collections::HashMap::new(),
            icons: Icons::new(&cc.egui_ctx),
            matcher: Matcher::new(Config::DEFAULT),
            input: String::new(),
            results: Vec::new(),
            prompt: None,
            calc_result: None,
            selected: 0,
            theme: ThemeChoice::parse(
                &store
                    .get_config(THEME_KEY)
                    .unwrap_or_else(|| ThemeChoice::System.as_str().to_string()),
            ),
            card_alpha: std::env::var("MXRUN_CARD_ALPHA")
                .ok()
                .and_then(|v| v.parse().ok())
                // Opaque by default: at 235 the desktop showed through the card
                // and reading the list got tiring (reported 2026-09-19). The env
                // var stays as the knob for the visual work later on.
                .unwrap_or(255),
            want_focus: true,
            centered: false,
            prev_visible: true,
            // Start the grace period at launch: the window is shown on the first
            // frame, and focus-loss hiding must be armed for that first show too
            // (leaving it None here meant the check stayed dormant until the
            // window had been hidden and re-shown at least once).
            shown_at: Some(std::time::Instant::now()),
            view_settings: false,
            open_settings,
            open_new,
            pending_adds,
            add: None,
            toast: None,
            ask_integration,
            manage: false,
            open_manage,
            pending_delete: None,
            manage_source: None,
            discovery: Arc::new(Mutex::new(DiscoveryState::default())),
            // Auto-discovery is on by default (user's call, 2026-09-17); a
            // stored "0" turns it off. The first scan is deferred to the first
            // frame so it can never sit in front of startup.
            discovery_pending: (store.get_config(DISCOVERY_KEY).as_deref() != Some("0"))
                .then_some(false),
            discovery_note: String::new(),
            repair: None,
            refresh_note: None,
            recent_only: false,
            calc_mode: false,
            anim: None,
            anim_t: 1.0,
            anim_dy: 0.0,
            logged_drag_rect: false,
            hover_row: None,
            prev_list: ListSnapshot::default(),
            scroll_selected: false,
            cold_start_add: false,
            add_note_shown: false,
            applied_size: LAUNCHER_SIZE,
            capturing_hotkey: false,
            pending_hotkey: None,
            status: String::new(),
            first_frame_logged: false,
            logo: None,
            store,
            hotkey_manager: manager,
            hotkey_str,
            _tray: tray,
        };
        app.reset_status();
        if let Some(note) = startup_note {
            app.status = note;
        }
        app.rebuild_index(&cc.egui_ctx);
        // Files this launcher opened before: used by `@` mode's ranking and by
        // its "recently opened" list when the query is empty.
        app.file_opened = app.store.file_open_counts();
        app.refresh_search();

        // Where the card was last left (AltRun's WinTop/WinLeft): the hotkey
        // thread needs it, and it does not own the database, so hand it over
        // through the process-wide slot.
        let pos = stored_position(&app.store);
        set_remembered_position(pos);

        // Debug hook: answer the first-run question without a keyboard
        // (`MXRUN_SELFTEST_INTEGRATION=yes|no`) — pressing the card's button is
        // the only other way, and keys cannot be delivered from a script.
        if app.ask_integration {
            if let Ok(answer) = std::env::var("MXRUN_SELFTEST_INTEGRATION") {
                app.answer_integration(&cc.egui_ctx, answer.eq_ignore_ascii_case("yes"));
                log_line(&format!(
                    "selftest: answered the integration question {answer:?} -> {}",
                    app.status
                ));
            }
        }

        // Debug hook: force a discovery scan at startup regardless of the cache
        // (`MXRUN_SELFTEST_DISCOVER=force`), so the "deleted items stay deleted"
        // rule can be verified without clicking 现在扫一次.
        if let Ok(mode) = std::env::var("MXRUN_SELFTEST_DISCOVER") {
            app.discovery_pending = Some(mode == "force");
        }

        // Debug hook: type a string one character at a time through the same
        // code path a keyboard drives (`MXRUN_SELFTEST_TYPE=b#3`). Windows will
        // not deliver keys to a background window, so this is the only way to
        // verify the digit rules from a script — **it really runs items**, so
        // point it at a scratch profile only. Several specs can be chained with
        // `|` (`al2|lab1|q55`); the box is reset between them.
        if let Ok(spec) = std::env::var("MXRUN_SELFTEST_TYPE") {
            for spec in spec.split('|') {
                app.input.clear();
                app.prev_list = ListSnapshot::default();
                app.refresh_search();
                log_line(&format!("type: --- spec {spec:?} ---"));
                for ch in spec.chars() {
                    app.input.push(ch);
                    app.refresh_search();
                    app.after_query_change(&cc.egui_ctx);
                    log_line(&format!(
                        "type: {:?} -> {} rows | {} | calc={:?}",
                        app.input,
                        app.results.len(),
                        app.status,
                        app.calc_result
                    ));
                }
            }
        }

        // Debug hook: run row N the way a digit key does
        // (`MXRUN_SELFTEST_ROW=3` is what pressing `3` on an empty box does).
        // **It really runs the item**, so only point it at a scratch profile.
        if let Ok(spec) = std::env::var("MXRUN_SELFTEST_ROW")
            && let Ok(row) = spec.trim().parse::<usize>()
        {
            let title = app
                .results
                .get(row.saturating_sub(1))
                .map(|sc| app.items[sc.idx].item.title.clone());
            log_line(&format!(
                "selftest: row {row} -> {:?} ({} rows)",
                title,
                app.results.len()
            ));
            app.run_index(row.saturating_sub(1), &cc.egui_ctx);
            log_line(&format!("selftest: after row {row}: {}", app.status));
        }

        // Debug hook: open the settings view at startup
        // (`MXRUN_SELFTEST_SETTINGS=1`) — the only way to screenshot it without
        // clicking the tray menu.
        if std::env::var("MXRUN_SELFTEST_SETTINGS").is_ok() {
            app.open_settings.store(true, Ordering::Relaxed);
        }

        // Debug hook: switch to the recent list at startup
        // (`MXRUN_SELFTEST_RECENT=1`), the only way to check it from a script.
        if std::env::var("MXRUN_SELFTEST_RECENT").is_ok() {
            app.toggle_recent();
        }

        // Debug hook: place the card at a fixed spot and remember it, which is
        // what a real drag does (`MXRUN_SELFTEST_WINPOS=x,y`). The next start
        // must come back to that spot — the only way to verify the position
        // memory without a mouse.
        if let Ok(spec) = std::env::var("MXRUN_SELFTEST_WINPOS")
            && let Some((x, y)) = spec.split_once(',').and_then(|(x, y)| {
                Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
            })
        {
            app.store.set_config("win_x", &x.to_string());
            app.store.set_config("win_y", &y.to_string());
            set_remembered_position(Some((x, y)));
            log_line(&format!("window: position saved at {x},{y} (selftest)"));
        }

        // Debug hook: drive the manager and the delete flow without a keyboard
        // (`MXRUN_SELFTEST_MANAGE=1` opens it, `MXRUN_SELFTEST_DELETE=1` then
        // deletes the selected row — twice, the way the confirmation works).
        // **It really deletes**, so only ever point it at a scratch profile.
        if std::env::var("MXRUN_SELFTEST_MANAGE").is_ok() {
            // `MXRUN_SELFTEST_SOURCE=discovered|curated` narrows the manager
            // first, so a scripted delete can target an auto-discovered row.
            match std::env::var("MXRUN_SELFTEST_SOURCE").as_deref() {
                Ok("discovered") => app.manage_source = Some(SourceFilter::Discovered),
                Ok("curated") => app.manage_source = Some(SourceFilter::Curated),
                _ => {}
            }
            app.enter_manage(&cc.egui_ctx);
            log_line(&format!(
                "selftest: manage rows={} items={}",
                app.results.len(),
                app.items.len()
            ));
            if std::env::var("MXRUN_SELFTEST_DELETE").is_ok() && !app.results.is_empty() {
                let victim = app.results[app.selected].idx;
                let (id, title) = (
                    app.items[victim].item.id.clone(),
                    app.items[victim].item.title.clone(),
                );
                log_line(&format!("selftest: deleting {title:?} (id={id})"));
                let ctx = cc.egui_ctx.clone();
                app.request_delete(&ctx);
                log_line(&format!("selftest: armed -> {}", app.status));
                app.request_delete(&ctx);
                log_line(&format!("selftest: after delete -> {}", app.status));
                log_line(&format!(
                    "selftest: items now={} still_present={} tombstone={}",
                    app.items.len(),
                    app.items.iter().any(|i| i.item.id == id),
                    app.store
                        .deleted_sources()
                        .iter()
                        .any(|d| d.external_id == id
                            || format!("{}:{}", d.provider, d.external_id) == id)
                ));
            }
        }

        // Started with paths (right-click → 发送到, shell menu, or a drop on the
        // exe): open the card before the first frame, so the window is *born*
        // as the small card.
        if let Some(paths) = PENDING_PATHS.get() {
            app.cold_start_add = true;
            app.open_add(paths.clone());
            app.selftest_confirm_add(&cc.egui_ctx);
        }

        // Queue the icons for the rows the first frame will draw, *before* that
        // frame exists. The first shell icon call costs ~200 ms (it initialises
        // the shell imaging machinery), and eframe spends a similar amount of
        // time on its own init — overlapping the two means the icons are usually
        // ready by the time the window appears instead of popping in after it.
        app.prefetch_visible_icons();

        // --- debug hook: drive the search pipeline without keyboard input ---
        //
        // `MXRUN_SELFTEST=<query>` fills the search box at startup, runs the
        // real search, and logs what the list will show. `MXRUN_SELFTEST_EXEC=1`
        // additionally runs the first row (only safe for items that refuse to
        // run, e.g. ones needing input). It must run *after* the index is built.
        //
        // Why: keys cannot be delivered to the window from an automation
        // context (SendKeys targets whatever window has focus — see CLAUDE.md
        // pitfall 3), so this is how the search → list → execute path gets
        // verified without a human at the keyboard.
        if let Ok(query) = std::env::var("MXRUN_SELFTEST") {
            app.input = query.clone();
            app.refresh_search();
            // `@` mode answers asynchronously (a debounce plus a process), so a
            // test that read the list on this frame would always see zero rows
            // and "no matches" — which looks exactly like a broken feature. Wait
            // for the real answer instead, the same way the UI does.
            if app.file_mode {
                let ctx = cc.egui_ctx.clone();
                let deadline = std::time::Instant::now() + Duration::from_secs(4);
                while std::time::Instant::now() < deadline {
                    app.poll_file_search(&ctx);
                    if !app.file_rows.is_empty() || app.file_error.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if let Some(err) = &app.file_error {
                    log_line(&format!("selftest: file search error: {err}"));
                }
            }
            log_line(&format!("selftest: query={query:?} rows={}", app.results.len()));
            for (row, sc) in app.results.iter().enumerate() {
                let it = if app.file_mode {
                    &app.file_rows[sc.idx]
                } else {
                    &app.items[sc.idx]
                };
                let (category, needs_input) = match it.item.default_action() {
                    Some(a) => (a.effect.label(), it.item.wants_input()),
                    None => ("条目", false),
                };
                log_line(&format!(
                    "selftest: row{row} title={:?} category={category} needs_input={needs_input} launches={} score={:.1}",
                    it.item.title, it.launches, sc.score
                ));
            }
            if app.results.is_empty() {
                log_line("selftest: no matches");
            }
            if std::env::var("MXRUN_SELFTEST_EXEC").is_ok() {
                let ctx = cc.egui_ctx.clone();
                log_line("selftest: executing first row");
                app.execute_selected(&ctx);
                log_line(&format!("selftest: status={:?}", app.status));
                // `MXRUN_SELFTEST_PARAM` drives the parameter prompt as well:
                // the only way to exercise "typed parameter -> real command"
                // with no keyboard. It **does** run the command for real.
                if let Ok(param) = std::env::var("MXRUN_SELFTEST_PARAM") {
                    match app.prompt.as_mut() {
                        Some(p) => {
                            p.text = param;
                            p.refilter();
                            log_line(&format!(
                                "selftest: prompt open, history={} suggestions={}",
                                p.history.len(),
                                p.suggestions.len()
                            ));
                        }
                        None => log_line("selftest: MXRUN_SELFTEST_PARAM set, but no prompt opened"),
                    }
                    app.finish_prompt(&ctx);
                    log_line(&format!("selftest: after parameter status={:?}", app.status));
                }
                // `MXRUN_SELFTEST_EDIT=1` drives the F2 path: open the card on
                // the first row, change the command line, save. **It really
                // edits the database**, so only ever point it at a scratch
                // profile. Verifies the part the add path does not cover: the
                // id survives (and with it the launch count).
                if std::env::var("MXRUN_SELFTEST_EDIT").is_ok() {
                    if let Some(sc) = app.results.first() {
                        let before = app.items[sc.idx].item.clone();
                        log_line(&format!(
                            "selftest: editing {:?} (id={}, launches={})",
                            before.title, before.id, app.items[sc.idx].launches
                        ));
                        app.open_edit();
                        if let Some(form) = app.add.as_mut() {
                            form.command = format!("{} --mxrun-selftest", form.command);
                            log_line(&format!("selftest: card command={:?}", form.command));
                        } else {
                            log_line("selftest: card did not open (not an editable effect)");
                        }
                        for attempt in 1..=2 {
                            app.confirm_add(&ctx);
                            match app.add.as_ref() {
                                Some(form) => {
                                    log_line(&format!("selftest: card still open: {}", form.error))
                                }
                                None => break,
                            }
                            let _ = attempt;
                        }
                        let after = app
                            .items
                            .iter()
                            .find(|i| i.item.id == before.id)
                            .map(|i| i.item.clone());
                        match after {
                            Some(item) => log_line(&format!(
                                "selftest: after edit id={} title={:?} command={:?}",
                                item.id,
                                item.title,
                                action_command(item.default_action().unwrap_or(&item.actions[0]))
                            )),
                            None => log_line("selftest: edited item vanished"),
                        }
                        log_line(&format!("selftest: edit status={:?}", app.status));
                    }
                }
            }
        }
        Ok(app)
    }

    fn reset_status(&mut self) {
        self.status = format!(
            "{} 呼出 / 隐藏 · Enter/空格 执行 · Ctrl+数字 选行执行 · F2 编辑 · F5 刷新 · 设置见托盘菜单",
            self.hotkey_str
        );
    }

    /// Apply a new hotkey string: re-register live, persist to config.
    fn apply_hotkey(&mut self, new_hotkey: &str) {
        let Some(new_hk) = parse_hotkey(new_hotkey) else {
            self.status = format!("无效快捷键：{new_hotkey}");
            return;
        };
        let old = parse_hotkey(&self.hotkey_str);
        if let Some(old_hk) = old {
            let _ = self.hotkey_manager.unregister(old_hk);
        }
        match self.hotkey_manager.register(new_hk) {
            Ok(_) => {
                self.hotkey_str = new_hotkey.to_string();
                self.store.set_config("hotkey", new_hotkey);
                self.reset_status();
                self.status = format!("快捷键已更新为 {new_hotkey}，立即生效");
            }
            Err(e) => {
                // Roll back to the old hotkey.
                if let Some(old_hk) = old {
                    let _ = self.hotkey_manager.register(old_hk);
                }
                self.status = format!("注册失败（可能被占用）：{e}");
            }
        }
    }

    /// The row source for the current mode.
    ///
    /// `@` mode fills `file_rows` with **transient** items (one per file on disk,
    /// built fresh for each query and never written to the store) and points
    /// `results` at them. Everything downstream — selection, hover, `Ctrl+N`,
    /// Enter, highlighting — then works unchanged, because it only ever asks for
    /// "the row at this index".
    ///
    /// Falls back to the item list when the index is out of range instead of
    /// panicking: a mis-synced `results`/`file_rows` pair used to take the whole
    /// process down from inside the render loop (2026-09-19), and a launcher must
    /// not die because one frame was inconsistent.
    fn row(&self, idx: usize) -> &Indexed {
        if self.file_mode
            && let Some(row) = self.file_rows.get(idx)
        {
            return row;
        }
        match self.items.get(idx) {
            Some(row) => row,
            // Both lists are exhausted: hand back the first row so callers can
            // keep their signatures. Nothing draws it — `results` is what drives
            // the loop.
            None => self
                .items
                .first()
                .or_else(|| self.file_rows.first())
                .expect("at least one of the two row sources is populated"),
        }
    }

    fn rebuild_index(&mut self, _ctx: &egui::Context) {
        let t0 = std::time::Instant::now();
        let items = self.store.load_items().unwrap_or_default();
        self.items = index_items(items, &mut self.store);

        // Icons are no longer fetched here: warming all of them before the first
        // frame cost ~0.6 s at 59 items and grows linearly with the list. They
        // are now requested by the row renderer and prepared on a worker thread
        // (see `Icons`), so startup only pays for the index itself.
        log_line(&format!(
            "index: {} items built in {}ms",
            self.items.len(),
            t0.elapsed().as_millis()
        ));
    }

    /// What a keystroke in the search box means beyond "search".
    ///
    /// Called after `refresh_search`, so `self.results` is the list as the user
    /// sees it right now. Order matters: the explicit `#3` wins over the
    /// implicit trailing-digit rule, so `b#3` can never be read as "row 3 of
    /// whatever `b#` matches".
    fn after_query_change(&mut self, ctx: &egui::Context) {
        // File rows are not launcher items. A digit in a filename must never
        // dispatch the same index from the launcher's previous list.
        if self.file_mode || self.calc_mode {
            self.prev_list = ListSnapshot::default();
            return;
        }
        // 1) Explicit selector: `#3`, `b#3`.
        if self.input.contains('#') {
            let row = split_selector(self.input.trim()).1;
            if let Some(row) = row {
                self.run_selector(row, ctx);
                return;
            }
            // Mid-typing (`b#`): the list is already the right one, just say so.
            self.status = format!(
                "输入序号执行对应项（1..{}，0 = 第 10 项）· 再按一次退格可返回搜索",
                self.results.len()
            );
            self.snapshot_list();
            return;
        }

        // 2) AltRun's rule, adapted: a digit that did not help the search is a
        //    command.
        let prev = self.prev_list.clone();
        let same_as_prev = !prev.ids.is_empty()
            && prev.ids.len() == self.results.len()
            && prev.ids.iter().zip(&self.results).all(|(id, sc)| {
                self.items.get(sc.idx).is_some_and(|it| &it.item.id == id)
            });
        let verdict = digit_verdict(
            &self.input,
            &prev.input,
            prev.ids.len(),
            self.results.len(),
            same_as_prev,
        );
        match verdict {
            DigitVerdict::Run(row) => {
                let id = prev.ids.get(row).cloned();
                let title = id
                    .as_ref()
                    .and_then(|id| self.items.iter().find(|i| &i.item.id == id))
                    .map(|i| i.item.title.clone());
                log_line(&format!(
                    "digit: {:?} -> run row {} of {:?} ({} rows) [{:?}]",
                    self.input,
                    row + 1,
                    prev.input,
                    prev.ids.len(),
                    title
                ));
                if let Some(id) = id {
                    self.input = prev.input;
                    self.refresh_search();
                    self.run_item_id(&id, ctx);
                }
                self.prev_list = ListSnapshot::default();
                return;
            }
            DigitVerdict::NotADigit | DigitVerdict::NotAnAppend => {}
            other => {
                // Only worth a line when a digit was actually involved.
                if self.input.chars().last().is_some_and(|c| c.is_ascii_digit()) {
                    log_line(&format!(
                        "digit: {:?} -> keep input ({}; prev={:?} {} rows, now {} rows)",
                        self.input,
                        other.reason(),
                        prev.input,
                        prev.ids.len(),
                        self.results.len()
                    ));
                }
            }
        }
        self.snapshot_list();
    }

    /// Remember the list on screen, for the next keystroke's trailing digit.
    fn snapshot_list(&mut self) {
        let ids = self
            .results
            .iter()
            .filter_map(|sc| self.items.get(sc.idx).map(|it| it.item.id.clone()))
            .collect();
        self.prev_list = ListSnapshot {
            input: self.input.clone(),
            ids,
        };
    }

    /// `#N`: run the Nth row of what the list shows for the query before `#`.
    ///
    /// The current `self.results` are already that list — `refresh_search` uses
    /// the text before `#` as the query.
    fn run_selector(&mut self, row: usize, ctx: &egui::Context) {
        if row >= self.results.len() {
            self.status = format!("没有第 {} 项（当前 {} 项）", row + 1, self.results.len());
            log_line(&format!(
                "selector: {:?} -> no row {}",
                self.input,
                row + 1
            ));
            return;
        }
        let id = self.row(self.results[row].idx).item.id.clone();
        log_line(&format!(
            "selector: {:?} -> run row {} ({} rows shown)",
            self.input,
            row + 1,
            self.results.len()
        ));
        self.input = split_selector(self.input.trim()).0.to_owned();
        self.refresh_search();
        self.run_item_id(&id, ctx);
        self.prev_list = ListSnapshot::default();
    }

    /// Run an item by id — used by the digit rules, which point at a row of a
    /// list that may have been rebuilt (or emptied) since.
    fn run_item_id(&mut self, id: &str, ctx: &egui::Context) {
        if let Some(idx) = self.items.iter().position(|it| it.item.id == id) {
            self.select_id(id);
            self.execute_index(idx, ctx);
        }
    }

    /// Advance the summon animation one frame.
    ///
    /// Only ever runs for ~100ms after a summon, and asks for the frames it
    /// needs itself — the launcher must stay "no work while idle" (the wake
    /// latency budget is measured from the hotkey to the first frame, and this
    /// runs *after* that frame has already been painted).
    fn step_anim(&mut self, ctx: &egui::Context) {
        let Some(t0) = self.anim else {
            return;
        };
        let ms = anim_ms();
        let raw = (t0.elapsed().as_secs_f32() * 1000.0 / ms.max(1.0)).clamp(0.0, 1.0);
        // Ease-out cubic: quick off the mark, settles gently.
        let eased = 1.0 - (1.0 - raw).powi(3);
        self.anim_t = eased;
        self.anim_dy = (1.0 - eased) * ANIM_RISE;
        if raw >= 1.0 {
            self.anim = None;
            self.anim_dy = 0.0;
        } else {
            ctx.request_repaint();
        }
        // The rise: move the window while it fades, then land exactly on the
        // spot `show_window_sized` chose.
        if let (Some(hwnd), true) = (main_hwnd(), self.anim_dy > 0.3) {
            let size = applied_size_of(hwnd);
            let (x, y) = place_for(size);
            let target = y + self.anim_dy.round() as i32;
            if std::env::var_os("MXRUN_SELFTEST_RECTS").is_some() {
                log_line(&format!(
                    "anim: t={:.2} dy={:.1} -> y {target} (settles at {y})",
                    self.anim_t, self.anim_dy
                ));
            }
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    target,
                    size[0] as i32,
                    size[1] as i32,
                    SWP_NOACTIVATE,
                );
            }
        }
    }

    /// A quiet chip naming the current input mode, so a vanished list (the
    /// calculator) or a filtered one (the recent list) never looks like a bug.
    fn mode_chip(&self) -> Option<(&'static str, Color32)> {
        if self.calc_mode {
            return Some((Prefix::Calc.label(), pal().ok));
        }
        if self.file_mode {
            // Amber, not green: this mode reaches outside the launcher's own list.
            return Some((Prefix::Files.label(), pal().accent));
        }
        if self.recent_only {
            return Some(("最近列表", pal().accent));
        }
        if self.input.contains('#') {
            return Some((Prefix::RowSelector.label(), pal().accent));
        }
        None
    }

    /// Pull one item's statistics back out of the store.
    ///
    /// `bump_frecency` writes to the database, but the in-memory index holds its
    /// own copy — without this the launch count and the ranking weight stayed
    /// stale until the next restart.
    fn refresh_frecency(&mut self, id: &str) {
        let frec = self.store.get_frecency(id);
        if let Some(indexed) = self.items.iter_mut().find(|i| i.item.id == id) {
            indexed.launches = frec.count;
            indexed.frec_bonus = frecency_bonus(&frec);
            indexed.last_used = frec.last_used;
        }
    }

    /// Turn the current `@` query into rows.
    ///
    /// Three cases, in order:
    /// * no `es.exe` → one row that says so (never a silent empty list);
    /// * empty query → the files MxRun opened recently, from `frec:file:`;
    /// * anything else → whatever the background search last answered. A stale
    ///   answer (for an older query) is ignored, and a new query is only handed
    ///   to Everything after [`FILE_DEBOUNCE_MS`], so typing "report" is one
    ///   process, not six.
    fn refresh_file_rows(&mut self) {
        self.file_rows.clear();
        self.results.clear();
        let query = Prefix::Files.strip(&self.input).to_string();

        if !self.search_tools.any() {
            let msg = "找不到 es.exe 或 ae.exe —— 设置 → 文件搜索 里有下载和设置指引";
            self.file_error = Some(msg.to_string());
            self.file_hits.clear();
            // The status bar says it too: that is where the eye lands first.
            self.note_status(format!("文件搜索不可用：{msg}"));
            return;
        }

        if query.is_empty() {
            // Recently opened files: the launcher's own memory, no disk search.
            self.file_pending = None;
            self.file_error = None;
            // The list is about to stop being a search answer, so the "which
            // query do these hits belong to" marker has to be dropped with it.
            // Left behind, it made re-typing the query you searched last time
            // look *already answered*: the recents list stayed on screen under
            // "19 个结果" and no search was ever sent — the reported "clear the
            // box, type @hljy again, nothing happens, add a '-' and it works"
            // (2026-11-02). Only the dash changed the query, which is what
            // finally armed a search.
            self.file_answered.clear();
            let mut recent: Vec<(String, u32, u64)> = self
                .file_opened
                .iter()
                .map(|(path, count)| (path.clone(), *count, 0u64))
                .collect();
            recent.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            recent.truncate(FILE_ROWS);
            self.file_hits = recent
                .into_iter()
                .map(|(path, _, _)| filesearch::FileHit {
                    is_dir: std::path::Path::new(&path).is_dir(),
                    path,
                    modified: 0,
                })
                .collect();
            let status = if self.file_hits.is_empty() {
                format!("文件搜索 · 输入关键字开始搜索（{} 索引）", self.file_index_name())
            } else {
                format!("文件搜索 · 最近打开过的 {} 个文件", self.file_hits.len())
            };
            self.note_status(status);
        } else {
            // A query that is neither answered nor in flight needs its debounce
            // clock started. Doing it here as well as in `poll_file_search`
            // covers the frame where the input changed but the poll ran first.
            if self.file_answered != query && self.file_job.is_none() {
                // The previous query's failure says nothing about this one; a
                // stale error would be shown as this query's answer.
                self.file_error = None;
                match &self.file_pending {
                    Some((pending, _)) if *pending == query => {}
                    _ => self.file_pending = Some((query.clone(), std::time::Instant::now())),
                }
            }
            // One status for all three cases, derived from the state itself —
            // see `file_status`. Writing it from two places is what let the bar
            // stick on 搜索中… (2026-10-13).
            let status = self.file_status(&query);
            self.note_status(status);
            // The launcher can hand off a query directly, without first
            // showing bare '@'. Don't offer rows from a previous search.
            if self.file_answered != query {
                return;
            }
        }

        self.build_file_rows();
    }

    /// What the status bar says in `@` mode, derived from the search state.
    /// Whose index `@` mode searches, for the status texts: anything's when
    /// `ae.exe` answered last or is the only tool, Everything's otherwise.
    fn file_index_name(&self) -> &'static str {
        let ae = self.file_engine == Some(filesearch::Engine::Ae)
            || (self.search_tools.es.is_none() && self.search_tools.ae.is_some());
        if ae { "anything" } else { "Everything" }
    }

    fn file_status(&self, query: &str) -> String {
        if let Some(err) = &self.file_error {
            return format!("文件搜索失败：{err}");
        }
        if self.file_answered == query {
            return if self.file_hits.is_empty() {
                format!("没有匹配的文件（{} 索引里没找到）", self.file_index_name())
            } else if self.file_engine == Some(filesearch::Engine::Ae) && self.search_tools.es.is_some() {
                // es.exe is there but failed: say who stood in for it.
                format!("{} 个结果 · es.exe 不可用，来自 ae.exe · {}", self.file_hits.len(), Prefix::Files.hint())
            } else {
                format!("{} 个结果 · {}", self.file_hits.len(), Prefix::Files.hint())
            };
        }
        format!("文件搜索「{query}」· 搜索中…")
    }

    /// Assign the status bar and log a transition. The log line is not
    /// decoration: "the bar is stuck on 搜索中…" is only diagnosable if the
    /// frames that set it are visible (2026-10-13).
    fn note_status(&mut self, status: String) {
        if self.status != status {
            if self.file_mode {
                log_line(&format!("status: {:?} -> {:?}", self.status, status));
            }
            self.status = status;
        }
    }

    /// Rows for `self.file_hits`, as transient [`Indexed`] entries.
    ///
    /// Rows and their `Scored` index list are built **together and assigned
    /// together**. The previous version pushed onto `self.results` while
    /// `refresh_search` cleared it, so during typing the two could disagree: the
    /// list shrank to 7 hits while `results` still held indices from the previous
    /// 40-hit answer, and the renderer's `file_rows[sc.idx]` panicked with
    /// `the len is 7 but the index is 7` — killing the process on the spot
    /// (user report: "输入 @ever 就会退出", 2026-09-19).
    fn build_file_rows(&mut self) {
        let (rows, scores) = file_rows_for(&self.file_hits, &self.file_opened);
        self.file_rows = rows;
        self.results = scores;
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    /// Fire the debounced query and pick up finished answers. Called once per
    /// frame while `@` mode is on.
    fn poll_file_search(&mut self, ctx: &egui::Context) {
        // 1. Finished answers.
        if let Some(rx) = &self.file_job {
            match rx.try_recv() {
                Ok((query, result)) => {
                    self.file_job = None;
                    // Drop answers for text the user has already moved past.
                    if Prefix::Files.strip(&self.input) == query {
                        self.apply_file_result(query, result);
                    } else {
                        // ⚠️ The answer was for text that is already gone — drop it,
                        // **but re-arm the debounce for what is in the box now**.
                        //
                        // Without this, the current query is never sent: `file_pending`
                        // is only set from `refresh_file_rows`, which runs when the
                        // *input changes*, and the input is no longer changing while the
                        // user waits. The result was a status bar stuck on 搜索中… that
                        // only resolved after another keystroke or backspace
                        // (user report 2026-10-13: "打字打得快的话，状态栏会一直显示搜索中").
                        let current = Prefix::Files.strip(&self.input).to_string();
                        log_line(&format!(
                            "files: dropped stale {:?}, re-arming {:?}",
                            query, current
                        ));
                        self.file_pending = Some((current, std::time::Instant::now()));
                        ctx.request_repaint_after(Duration::from_millis(FILE_DEBOUNCE_MS));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.file_job = None;
                    self.file_error = Some("文件搜索线程意外结束".to_string());
                }
            }
        }
        // 2. The debounce clock.
        if self.file_job.is_none()
            && let Some((query, started)) = self.file_pending.clone()
            && started.elapsed() >= Duration::from_millis(FILE_DEBOUNCE_MS)
            && Prefix::Files.strip(&self.input) == query
        {
            self.file_pending = None;
            log_line(&format!("files: sending {:?}", query));
            self.start_file_search(ctx, query);
        }
        // While something is in flight, keep the frames coming so the answer is
        // picked up without another keystroke.
        if self.file_job.is_some() || self.file_pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Hand a query to a background thread: `es.exe` blocks for tens of
    /// milliseconds, which is far too long for the UI thread.
    fn start_file_search(&mut self, ctx: &egui::Context, query: String) {
        if !self.search_tools.any() {
            return;
        }
        let tools = self.search_tools.clone();
        let exclusions = self.file_exclusions.clone();
        let exclusions_on = self.file_exclusions_on;
        let opened = self.file_opened.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let q = query.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let result = filesearch::search(&tools, &q, FILE_ROWS, &exclusions, exclusions_on, &opened);
            // Timing matters for this feature: a query that takes seconds is what
            // makes keystrokes land "while a search is in flight" (2026-10-13).
            log_line(&format!(
                "files: worker {:?} took {}ms ({} hits via {})",
                q,
                t0.elapsed().as_millis(),
                result.as_ref().map(|(h, _)| h.len()).unwrap_or(0),
                result.as_ref().map(|(_, e)| e.exe_name()).unwrap_or("-")
            ));
            let _ = tx.send((q, result));
            ctx.request_repaint();
        });
        self.file_job = Some(rx);
    }

    fn apply_file_result(&mut self, query: String, result: Result<(Vec<filesearch::FileHit>, filesearch::Engine), String>) {
        match result {
            Ok((hits, engine)) => {
                log_line(&format!("files: {:?} -> {} hits ({})", query, hits.len(), engine.exe_name()));
                self.file_error = None;
                self.file_engine = Some(engine);
                self.file_hits = hits;
            }
            Err(why) => {
                log_line(&format!("files: {:?} failed: {why}", query));
                self.file_error = Some(why);
                self.file_hits.clear();
            }
        }
        self.file_answered = query;
        self.selected = 0;
        self.build_file_rows();
        // One derivation for the status text (`file_status`), not a second copy
        // of the same if/else: two writers is how the bar got stuck on 搜索中…
        // in the first place (2026-10-13).
        let status = self.file_status(&self.file_answered.clone());
        self.note_status(status);
    }

    /// Ask the icon worker for the icons of whatever the list currently shows.
    fn prefetch_visible_icons(&mut self) {
        let targets: Vec<String> = self
            .results
            .iter()
            .filter_map(|sc| self.row(sc.idx).item.icon_target().map(str::to_string))
            .collect();
        for target in targets {
            let _ = self.icons.get(&target);
        }
    }

    fn refresh_search(&mut self) {
        self.results.clear();
        self.calc_result = None;
        if (self.file_mode || self.calc_mode) && Prefix::of(&self.input).is_none() {
            self.reset_status();
        }
        // `=1+2`: the box is a calculator, so there is no list at all — and no
        // search, no digit rules, nothing that could hijack the expression.
        self.calc_mode = is_calc_mode(&self.input);
        // `@report`: rows come from Everything, not from the item list.
        self.file_mode = !self.calc_mode && !self.manage && is_file_mode(&self.input);
        if self.file_mode {
            self.refresh_file_rows();
            return;
        }
        if self.calc_mode {
            let expr = calc_expression(&self.input);
            self.calc_result = eval_calc(expr);
            self.status = if self.calc_result.is_some() {
                "计算器：回车不做任何事，Esc 清空".to_string()
            } else {
                "输入算式，例如 =1+2（支持 + - * / % ^ 与括号）".to_string()
            };
            return;
        }
        // `b#3`: everything from `#` on is a row selector, not search text, so
        // the list keeps showing what you are choosing from while you type it.
        let query = split_selector(self.input.trim()).0;
        let manage = self.manage;
        // The manager's "where did this come from" switch is a *view* of the
        // manager, not a launcher-wide setting. Applying it to normal searches
        // made items vanish the moment you typed: 2026-10-31, after the user
        // picked 自动发现 and then 清理失效, `hlc` returned only auto-discovered
        // rows while the empty box still listed `hlclient` right there.
        let filter = if manage { self.manage_source } else { None };
        let recent_only = self.recent_only;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if recent_only {
            // `Ctrl+L`: AltRun's 最近列表 — what has actually been used lately,
            // most recent first. Nothing used in the window means an empty list,
            // which is honest (and the status line says what the list is).
            for (idx, it) in self.items.iter().enumerate() {
                if is_recent(it.last_used, now) {
                    self.results.push(Scored {
                        idx,
                        score: it.last_used as f64,
                        // Not a search hit at all: this list is "what you used
                        // lately", so every row is as strong as every other.
                        strong: true,
                        hit_indices: Vec::new(),
                    });
                }
            }
        } else if query.is_empty() && manage {
            // Manager, no filter: every item there is, most used first — the
            // ones that were never launched pile up at the bottom, which is
            // exactly what you go looking for when tidying up.
            for (idx, it) in self.items.iter().enumerate() {
                if filter.is_some_and(|f| !f.matches(&it.item.source.provider)) {
                    continue;
                }
                self.results.push(Scored {
                    idx,
                    score: it.launches as f64,
                    strong: true,
                    hit_indices: Vec::new(),
                });
            }
        } else if query.is_empty() {
            // Idle: show everything ranked by frecency.
            for (idx, it) in self.items.iter().enumerate() {
                self.results.push(Scored {
                    idx,
                    score: it.frec_bonus,
                    strong: true,
                    hit_indices: Vec::new(),
                });
            }
        } else {
            let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
            let mut buf: Vec<char> = Vec::new();
            let mut idx_buf: Vec<u32> = Vec::new();
            for (idx, it) in self.items.iter().enumerate() {
                if filter.is_some_and(|f| !f.matches(&it.item.source.provider)) {
                    continue;
                }
                if let Some(sc) = rank_item(
                    idx,
                    it,
                    query,
                    &pattern,
                    &mut self.matcher,
                    &mut buf,
                    &mut idx_buf,
                ) {
                    self.results.push(sc);
                }
            }

            // Calculator: pure math expression.
            // (The calculator used to live here, evaluating any query that
            // looked like an expression. It moved behind the `=` prefix — see
            // `is_calc_mode` — because the bare-digit rules ate the leading
            // number of `1+2` from an empty box.)
        }
        // The sorting below has to know what "most recent" means for Ctrl+L.
        // A field slice, not `self.row(..)`: a method call captures all of `self`
        // and collides with the mutable borrow of `self.results`.
        let rows: &[Indexed] = if self.file_mode {
            &self.file_rows
        } else {
            &self.items
        };
        if recent_only {
            self.results.sort_by(|a, b| {
                rows[b.idx]
                    .last_used
                    .cmp(&rows[a.idx].last_used)
                    .then_with(|| rows[a.idx].item.title.cmp(&rows[b.idx].item.title))
            });
        } else if manage && query.is_empty() {
            // Same ordering as the score above, with the title as the tiebreak
            // so the list does not shuffle between frames.
            self.results.sort_by(|a, b| {
                let (la, lb) = (rows[a.idx].launches, rows[b.idx].launches);
                lb.cmp(&la)
                    .then_with(|| rows[a.idx].item.title.cmp(&rows[b.idx].item.title))
            });
        } else {
            self.results.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        // The manager is the place where seeing *everything* is the point: no
        // score gate and no eight-row cap, it scrolls instead.
        if !query.is_empty() && !manage && !recent_only {
            // Short queries mean "something *starting* with this": a one-letter
            // query fuzzy-matches most of a 200-item list (`e` hit 125 of them),
            // and the padding below the real matches is the noise a user
            // notices. Longer queries keep the fuzzy reach.
            if query.chars().count() < MIN_FUZZY_CHARS {
                self.results.retain(|sc| sc.strong);
            }
            apply_score_gate(&mut self.results);
        }
        if !manage {
            self.results.truncate(MAX_ROWS);
        }
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    fn execute_selected(&mut self, ctx: &egui::Context) {
        let Some(sc) = self.results.get(self.selected) else {
            return;
        };
        self.execute_index(sc.idx, ctx);
    }

    /// `Ctrl+C` in `@` mode: the file's full path (what you paste into another
    /// program, and the only sensible thing to copy from a file row).
    fn copy_file_path(&mut self) {
        let Some(hit) = self
            .results
            .get(self.selected)
            .and_then(|sc| self.file_hits.get(sc.idx))
            .cloned()
        else {
            return;
        };
        match exec::run(&file_stub_item(&hit.path), &Action::copy(&hit.path)) {
            exec::Outcome::Started => {
                log_line(&format!("files: copied path {:?}", hit.path));
                self.status = format!("已复制路径：{}", hit.path);
            }
            other => self.status = format!("复制失败：{other:?}"),
        }
    }

    /// `Enter` on a file row: hand it to the shell (a folder opens in Explorer,
    /// an `.exe`/`.lnk` runs, anything else opens in its default program) and
    /// count the open, so the next search ranks it higher.
    fn open_file_index(&mut self, idx: usize, ctx: &egui::Context) {
        let Some(hit) = self.file_hits.get(idx).cloned() else {
            return;
        };
        if std::env::var_os("MXRUN_SELFTEST_DRYRUN").is_some() {
            log_line(&format!("dryrun: would open file {:?}", hit.path));
            return;
        }
        match exec::run(&file_stub_item(&hit.path), &Action::open(&hit.path)) {
            exec::Outcome::Started => {
                // Remembered as a *file* open: `frec:file:<path>` is a separate
                // namespace from the item frecency, so the item list stays clean.
                self.store.bump_frecency(&format!("file:{}", hit.path));
                self.file_opened = self.store.file_open_counts();
                log_line(&format!("files: opened {:?}", hit.path));
                self.status = format!("已打开：{}", hit.path);
                self.input.clear();
                self.refresh_search();
                hide_window(ctx);
            }
            other => {
                log_line(&format!("files: open failed {:?} -> {other:?}", hit.path));
                self.status = format!("打开失败：{}", hit.path);
            }
        }
    }

    /// `Ctrl+Enter` on a file row: show it in Explorer with the file selected.
    fn reveal_file_index(&mut self, idx: usize) {
        let Some(hit) = self.file_hits.get(idx).cloned() else {
            return;
        };
        match exec::run(
            &file_stub_item(&hit.path),
            &Action::reveal(hit.path.clone()),
        ) {
            exec::Outcome::Started => {
                log_line(&format!("files: reveal {:?}", hit.path));
                self.status = format!("已在资源管理器中定位：{}", hit.path);
            }
            other => self.status = format!("定位失败：{other:?}"),
        }
    }

    /// `Ctrl+S` on a file row: keep it as a real entry.
    ///
    /// The bridge between the two halves of the launcher — a file you keep coming
    /// back to becomes a command with a keyword, through the same add form
    /// everything else uses.
    fn pin_file_index(&mut self, idx: usize) {
        let Some(hit) = self.file_hits.get(idx).cloned() else {
            return;
        };
        self.add = Some(AddForm::blank(&hit.path));
        // Say why the add form appeared with something already in it.
        self.status = format!("把「{}」固定成条目：确认关键字后保存", hit.path);
        self.want_focus = true;
        log_line(&format!("files: pin {:?}", hit.path));
    }

    /// Run the item at `self.items[idx]`.
    ///
    /// Split out from `execute_selected` because the digit rules point at a row
    /// of the list from one keystroke ago — a list that the current search may
    /// not contain any more (the digit usually kills it).
    fn execute_index(&mut self, idx: usize, ctx: &egui::Context) {
        // `@` mode: the row is a file, so "execute" means open it with the shell
        // and remember it (the memory lives under `frec:file:`, never in the item
        // list).
        if self.file_mode {
            self.open_file_index(idx, ctx);
            return;
        }
        let Some(indexed) = self.items.get(idx) else {
            return;
        };
        // Debug hook: decide everything, launch nothing
        // (`MXRUN_SELFTEST_DRYRUN=1`). Lets the digit rules be measured against
        // a real list without starting the programs in it.
        if std::env::var_os("MXRUN_SELFTEST_DRYRUN").is_some() {
            log_line(&format!("dryrun: would execute {:?}", indexed.item.title));
            self.input.clear();
            return;
        }
        let item = indexed.item.clone();
        if self.repairing_id() == Some(item.id.as_str()) {
            return;
        }
        self.repair = None;
        self.launch_item(ctx, item, None, false);
    }

    /// All launcher gestures and the parameter prompt meet here. Only the
    /// first attempt can queue a repair. Record usage only after success.
    fn launch_item(&mut self, ctx: &egui::Context, mut item: Item, mut prompt: Option<Prompt>, retry: bool) {
        let Some(action) = item.default_action().cloned() else { return };
        let typed = prompt.as_ref().map(Prompt::value);
        match exec::run_with_arg(&item, &action, typed.as_deref()) {
            exec::Outcome::Started => {
                if item.health == Health::Broken {
                    item.health = Health::Ok;
                    self.persist_launch_state(&item);
                }
                self.store.bump_frecency(&item.id);
                if let Some(value) = typed {
                    self.store.bump_param(&item.id, &value);
                }
                self.refresh_frecency(&item.id);
                log_line(&format!("execute: {} (retry={retry})", item.title));
                self.status = format!("已启动：{}", item.title);
                self.input.clear();
                self.refresh_search();
                hide_window(ctx);
            }
            exec::Outcome::NeedsInput => self.open_prompt(item, action),
            exec::Outcome::Missing(why) if !retry && action_command(&action).is_some() => {
                self.start_repair(ctx, item, prompt, why);
            }
            exec::Outcome::Missing(_) if retry => {
                item.health = Health::Broken;
                self.persist_launch_state(&item);
                self.reset_status();
            }
            exec::Outcome::Failed(why) | exec::Outcome::Missing(why) => {
                log_line(&format!("execute: failed: {} -> {why}", item.title));
                self.status = format!("执行失败：{} —— {why}", item.title);
                if let Some(p) = prompt.as_mut() {
                    p.item = item;
                    p.action = action;
                }
                self.prompt = prompt;
                self.want_focus = true;
            }
        }
    }

    fn persist_launch_state(&mut self, item: &Item) {
        if let Some(row) = self.items.iter_mut().find(|r| r.item.id == item.id) {
            row.item.health = item.health;
            if let Err(err) = self.store.upsert_item(&row.item) {
                log_line(&format!("health: save failed {err}"));
            }
        }
    }

    // ---------- delete / insert / reveal ----------

    /// `Delete` on the selected row.
    ///
    /// AltRun asked with a modal confirmation (`frmALTRun.pas:2233-2241`); the
    /// question is the same here, the modal is not: the first press arms it, the
    /// second one deletes, and any other key disarms. Same shape as the "keyword
    /// already in use" warning on the add card.
    fn request_delete(&mut self, ctx: &egui::Context) {
        let Some(sc) = self.results.get(self.selected) else {
            return;
        };
        let item = self.row(sc.idx).item.clone();

        if self.pending_delete.as_deref() != Some(item.id.as_str()) {
            self.pending_delete = Some(item.id.clone());
            self.status = format!("再按一次 Delete 删除「{}」（其它按键取消）", item.title);
            log_line(&format!("delete: confirm? {:?}", item.title));
            return;
        }

        self.pending_delete = None;
        match self.store.delete_item(&item) {
            Ok(()) => {
                log_line(&format!(
                    "delete: removed {:?} (id={}, provider={})",
                    item.title, item.id, item.source.provider
                ));
                self.status = format!("已删除：{}", item.title);
                self.rebuild_index(ctx);
                self.refresh_search();
            }
            Err(e) => {
                log_line(&format!("delete: failed: {e}"));
                self.status = format!("删除失败：{e}");
            }
        }
    }

    /// `Insert`: a blank card, the same one the right-click path uses.
    fn request_new(&mut self) {        log_line("add: open blank card (Insert)");
        self.add = Some(AddForm::blank(""));
        self.want_focus = true;
    }

    /// Remember where the card sits now (called after the user drags it).
    fn save_position(&mut self) {
        let Some((x, y)) = current_position() else {
            return;
        };
        self.store.set_config("win_x", &x.to_string());
        self.store.set_config("win_y", &y.to_string());
        set_remembered_position(Some((x, y)));
        log_line(&format!("window: position saved at {x},{y}"));
    }

    /// `Ctrl/Alt+N`, `;`, `'`: run the Nth row directly (AltRun's fastest way
    /// in once you know your list).
    fn run_index(&mut self, row: usize, ctx: &egui::Context) {
        if row >= self.results.len() {
            // Out of range is silent: the number of rows changes as you type,
            // and a scolding status line would be noise.
            return;
        }
        self.selected = row;
        self.scroll_selected = true;
        self.execute_selected(ctx);
    }

    /// `Ctrl+C`: put the selected item's command line on the clipboard.
    fn copy_command(&mut self) {
        let Some(sc) = self.results.get(self.selected) else {
            return;
        };
        let item = self.row(sc.idx).item.clone();
        let Some(command) = item.default_action().and_then(action_command) else {
            self.status = format!("「{}」是内建动作，没有命令行可复制", item.title);
            return;
        };
        let action = Action::copy(command);
        match exec::run(&item, &action) {
            exec::Outcome::Started => {
                log_line(&format!("copy: command line of {:?}", item.title));
                self.status = format!("已复制命令行：{}", truncate_chars(command, 60));
            }
            exec::Outcome::NeedsInput => {}
            exec::Outcome::Failed(why) | exec::Outcome::Missing(why) => {
                self.status = format!("复制失败：{why}");
            }
        }
    }

    /// The row's command line, if it has one (menu: 复制命令行; the file-only
    /// entries are hidden when it does not).
    fn row_command(&self, idx: usize) -> Option<String> {
        let item = &self.row(idx).item;
        item.default_action()
            .and_then(action_command)
            .map(str::to_string)
    }

    /// The row's on-disk path, if it points at one that exists.
    ///
    /// Deliberately stricter than `icon_target`: a URL, a `shell:AppsFolder`
    /// UWP entry or a CLSID has no property sheet and nothing to reveal, so
    /// those menu entries simply do not appear.
    fn row_existing_path(&self, idx: usize) -> Option<String> {
        let target = self.row(idx).item.icon_target()?.to_string();
        let path = icon_source(&target)?;
        path.exists().then(|| path.to_string_lossy().into_owned())
    }

    /// Menu: 文件属性 — the shell's own property sheet.
    ///
    /// Three steps, and the order is what makes it work (2026-10-14):
    /// 1. **take the foreground for our card** — Windows only lets the process
    ///    that currently owns the foreground hand it on, and a hotkey wake-up
    ///    leaves us without it, so the sheet would open *behind* other windows;
    /// 2. open the sheet with the card as its `owner`;
    /// 3. **hide the card** — same as every other action ("execute and get out of
    ///    the way"). The sheet is not destroyed by that: an owned window is
    ///    hidden with its owner and returns with it, so Alt+F1 brings back both.
    fn show_properties(&mut self, path: &str, ctx: &egui::Context) {
        let hwnd = main_hwnd();
        if let Some(h) = hwnd {
            force_foreground(h);
        }
        let outcome = exec::show_properties(path, hwnd);
        match outcome {
            exec::Outcome::Started => {
                log_line(&format!("props: {path}"));
                self.status = format!("已打开属性：{path}");
                hide_window(ctx);
            }
            exec::Outcome::NeedsInput => {}
            exec::Outcome::Failed(why) | exec::Outcome::Missing(why) => {
                log_line(&format!("props: failed {path} -> {why}"));
                self.status = format!("打不开属性：{why}");
            }
        }
    }

    /// `Ctrl+L`: show only what has been used recently (AltRun's 最近列表),
    /// most recent first. Pressing it again goes back to the normal list.
    fn toggle_recent(&mut self) {
        self.recent_only = !self.recent_only;
        self.selected = 0;
        self.refresh_search();
        if self.recent_only {
            self.status = "最近列表：只看最近 7 天用过的（再按 Ctrl+L 返回）".to_string();
        } else {
            self.reset_status();
        }
        log_line(&format!(
            "list: recent_only={} rows={}",
            self.recent_only,
            self.results.len()
        ));
    }

    /// `Ctrl+D`: open the folder the selected item lives in, with the file
    /// selected — AltRun's "打开所在目录".
    fn reveal_selected(&mut self) {        let Some(sc) = self.results.get(self.selected) else {
            return;
        };
        let item = self.row(sc.idx).item.clone();
        let Some(target) = item.icon_target() else {
            self.status = format!("「{}」没有可定位的文件", item.title);
            return;
        };
        let Some(path) = icon_source(&target) else {
            self.status = format!("「{}」没有可定位的文件", item.title);
            return;
        };
        if !path.exists() {
            self.status = format!("找不到：{}", path.display());
            return;
        }
        let action = Action::reveal(path.to_string_lossy().into_owned());
        match exec::run(&item, &action) {
            exec::Outcome::Started => {
                log_line(&format!("reveal: {} -> {}", item.title, path.display()));
                self.status = format!("已在资源管理器中定位：{}", path.display());
            }
            exec::Outcome::NeedsInput => {}
            exec::Outcome::Failed(why) | exec::Outcome::Missing(why) => {
                log_line(&format!("reveal: failed: {why}"));
                self.status = format!("定位失败：{why}");
            }
        }
    }

    /// Resize the window when the mode changes (launcher vs the small card).
    /// The hand-off path sizes the window itself before showing it, so this is
    /// usually a no-op — but it is what puts the launcher back to full size
    /// after a right-click add.
    fn apply_window_size(&mut self, ctx: &egui::Context) {
        let want = if self.add.is_some() || self.toast.is_some() || self.ask_integration {
            ADD_SIZE
        } else if self.manage {
            MANAGER_SIZE
        } else if self.view_settings {
            SETTINGS_SIZE
        } else if self.file_mode {
            // `@` mode gets a taller card: the whole point of searching the disk
            // is seeing several answers at once (user's choice, 2026-09-19).
            file_card_size()
        } else {
            LAUNCHER_SIZE
        };
        if want == self.applied_size {
            return;
        }
        self.applied_size = want;
        let Some(hwnd) = main_hwnd() else {
            return;
        };
        // A mode change resizes the card but must not move it back to the
        // middle: once the user has dragged it somewhere, that is where it
        // lives (clamped, in case the size change would hang it off-screen).
        let (x, y) = place_for(want);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                want[0] as i32,
                want[1] as i32,
                SWP_NOACTIVATE,
            );
        }
        ctx.request_repaint();
    }

    /// Start the auto-discovery scan on a background thread, if one is due.
    ///
    /// Deliberately called from the first `ui()` frame: the scan costs ~300 ms
    /// of COM work on the first run, and the cold-start budget is 255 ms — it
    /// must never be in front of the window. The thread owns its own `Store`
    /// handle (redb allows one writer at a time, so it only writes at the very
    /// end, in a single transaction).
    fn spawn_discovery(
        &mut self,
        ctx: egui::Context,
        force: bool,
        input: discover::ScanInput,
        state: Arc<Mutex<DiscoveryState>>,
    ) {
        {
            let mut guard = match state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if guard.running {
                return;
            }
            guard.running = true;
            guard.forced = force;
        }
        log_line(&format!("discover: scan started (force={force})"));
        std::thread::spawn(move || {
            // Filesystem + COM only (see `discover::ScanInput`): the database
            // belongs to the UI thread.
            let output = discover::collect(&input, force);
            let mut guard = match state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            guard.running = false;
            guard.output = Some(output);
            drop(guard);
            ctx.request_repaint();
        });
    }

    /// Pick up a finished scan: write what it found (this thread owns the
    /// store), rebuild the index and say so in the status line.
    ///
    /// No toast on purpose: a scan can finish at any moment, and stealing the
    /// window while somebody is typing would be worse than a sentence they read
    /// the next time they look.
    fn receive_discovery(&mut self, ctx: &egui::Context) {
        let output = {
            let mut guard = match self.discovery.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            guard.output.take()
        };
        let Some(output) = output else {
            return;
        };
        let selected = if self.manage {
            self.results.get(self.selected).and_then(|r| self.items.get(r.idx)).map(|i| i.item.id.clone())
        } else {
            self.selected_launcher_item().map(|item| item.id.clone())
        };
        let report = discover::apply(&mut self.store, output);
        log_line(&format!("discover: {}", report.summary()));
        self.discovery_note = report.human();
        self.rebuild_index(ctx);
        self.broken_count = self.items.iter().filter(|i| i.item.health == Health::Broken).count();
        self.refresh_search();
        if let Some(id) = selected {
            self.select_id(&id);
        }
        if !self.file_mode && !self.calc_mode && !self.manage {
            self.snapshot_list();
        }
        if report.forced {
            self.icons.invalidate();
            let note = format!("刷新完成 · 新增 {} 项 · 修复 {} 项 · 仍有 {} 项失效",
                report.added, report.repaired, self.broken_count);
            log_line(&note);
            self.refresh_note = Some((std::time::Instant::now() + Duration::from_secs(4), note));
        } else if report.added > 0 || report.repaired > 0 {
            self.status = format!("{} · 可在设置里关闭，或在快捷项管理里清理", self.discovery_note);
        }
    }

    /// Get rid of the note and the window together.
    fn dismiss_toast(&mut self, ctx: &egui::Context) {
        if self.toast.take().is_some() {
            self.apply_window_size(ctx);
            hide_window(ctx);
        }
    }

    /// Answer the first-run question and act on it.
    ///
    /// Either answer marks the machine as asked: nagging on every start would be
    /// worse than never offering, and the settings page can still turn the
    /// entries on later.
    fn answer_integration(&mut self, ctx: &egui::Context, yes: bool) {
        self.ask_integration = false;
        integrate::mark_integration_asked();
        if yes {
            let sendto = integrate::install_sendto();
            let menu = integrate::install_shell_menu();
            self.status = match (&sendto, &menu) {
                (Ok(_), Ok(n)) => format!("已加入右键菜单（{n} 处）和「发送到」"),
                (Err(e), _) | (_, Err(e)) => format!("注册失败：{e}"),
            };
            log_line(&format!("integration: first-run answer=yes, status={:?}", self.status));
        } else {
            self.status = "好的，随时可以在设置里加入右键菜单".to_string();
            log_line("integration: first-run answer=no");
        }
        self.apply_window_size(ctx);
        self.want_focus = true;
    }

}

impl eframe::App for MxRunApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Follow the system theme: re-read it on every summon (cheap registry
        // read, no idle polling — the launcher must stay asleep while hidden).
        apply_theme_choice(self.theme);
        apply_card_style(&ctx);
        self.step_anim(&ctx);

        // Alt+F4 / the system close button hide the launcher instead of exiting
        // it — AltRun's own behaviour (docs/AltRun交互规格.md), and the only
        // sane one for a resident launcher: exiting takes the tray icon and the
        // global hotkey with it, so the user has no way back short of finding
        // the exe. The tray's 退出 sets QUITTING and closes for real.
        if ctx.input(|i| i.viewport().close_requested()) && !QUITTING.load(Ordering::Relaxed) {
            log_line("hide: close requested (Alt+F4) -> hiding, not exiting");
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_window(&ctx);
            return;
        }

        // Pick up any icons the worker finished since the last frame.
        self.icons.drain(&ctx);

        // `@` mode: fire the debounced query and collect what came back. Only
        // while the mode is on — the launcher must not do this work otherwise.
        if self.file_mode {
            self.poll_file_search(&ctx);
        }

        // One line saying when the window was actually up: cold start is now
        // dominated by eframe/GL/font initialisation, not by our data.
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            log_line(&format!("frame: first at {}us", us_since_start()));
        }

        // E1a probe: first frame after a show request -> report the wake latency.
        let t0 = WAKE_T0_US.swap(0, Ordering::Relaxed);
        if t0 != 0 {
            log_line(&format!(
                "wake: {}us (hotkey -> first ui frame)",
                us_since_start().saturating_sub(t0)
            ));
        }

        // Center the window on the very first frame (initial launch) — unless we
        // were started by the autostart entry, which asks for a **silent** start:
        // it lands in the tray, and the hotkey is how you get it. Throwing the
        // launcher over whatever the user was doing at login is the classic
        // autostart sin (and AltRun did not do it either).
        if !self.centered {
            self.centered = true;
            if silent_start() {
                // Started by the autostart entry: hide explicitly rather than just
                // not showing. `with_visible(false)` and skipping `show_window` were
                // both not enough — something in the startup path still ended up
                // presenting the window, and "it pops up at login" is the one thing
                // a silent start must never do.
                hide_window(&ctx);
            } else {
                show_window(&ctx);
            }
            if let Some(hwnd) = main_hwnd() {
                apply_backdrop(hwnd, &std::env::var("MXRUN_BACKDROP").unwrap_or_default());
                apply_round_corners(hwnd);
            }
            // Worth a line: "silent" is a promise to the user at login, and the
            // first version of it did not hold (something still presented the
            // window), so the log states what actually happened.
            log_line(&format!(
                "startup: cold start silent={} visible_after={}",
                silent_start(),
                window_visible()
            ));
            // Cold start gets the same fade-in as a summon: the window is not
            // transitioning from hidden here, so the block below would miss it.
            self.anim = (anim_ms() > 0.0).then(std::time::Instant::now);
        }

        // Re-assert the silent start.
        //
        // Hiding once is not enough: eframe/winit presents the window itself once
        // creation finishes — about half a second after our first frame, with no
        // call of ours involved (measured). And the target has to be found by
        // enumerating windows, because the class/title lookup names a *hidden*
        // helper in this process (measured: ten top-level windows, one visible).
        //
        // Guarded by `WINDOW_VISIBLE`, which is our record of what the user asked
        // for: a summon flips it and this stops at once. Frames are requested only
        // during this short hunt, so an idle silent start costs nothing after it.
        if silent_start() && !window_visible() {
            if window_on_screen() {
                hide_all_our_windows();
                log_line("startup: silent start re-hid a window eframe presented");
            }
            if self.silent_until.is_none() {
                self.silent_until = Some(std::time::Instant::now() + Duration::from_secs(3));
            }
            if self.silent_until.is_some_and(|t| std::time::Instant::now() < t) {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        // Tray menu asked for the settings view.
        if self.open_settings.swap(false, Ordering::Relaxed) {
            self.view_settings = true;
        }
        // Tray menu asked for a blank add card.
        if self.open_new.swap(false, Ordering::Relaxed) {
            self.add = Some(AddForm::blank(""));
            self.want_focus = true;
        }
        // Tray menu asked for the manager.
        if self.open_manage.swap(false, Ordering::Relaxed) {
            self.enter_manage(&ctx);
        }

        // Paths handed over by another process (right-click → 发送到, shell menu,
        // or a second launch with a path).
        self.receive_pending_adds(&ctx);

        // A finished auto-discovery scan changed the list.
        // A launch repair takes priority over a scan of the same snapshot.
        if self.repair.is_none() {
            self.receive_discovery(&ctx);
        }

        // Auto-discovery starts once the window is actually up (see
        // `spawn_discovery`): never in front of the first frame.
        if self.first_frame_logged
            && self.discovery_pending.is_some()
            && self.discovery.lock().is_ok_and(|g| !g.running && g.output.is_none())
            && let Some(force) = self.discovery_pending.take()
        {
            // The snapshot the worker needs is read here, on the thread that
            // owns the store: one load_items plus one range query.
            let input = discover::read_input(&mut self.store);
            self.spawn_discovery(ctx.clone(), force, input, self.discovery.clone());
        }

        // The card is a different-sized window; keep it in step with the mode.
        self.apply_window_size(&ctx);

        // The after-add note dismisses itself (and takes the window with it).
        if let Some(toast) = self.toast.as_ref() {
            let left = toast.until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                log_line("add: note elapsed, hiding");
                self.dismiss_toast(&ctx);
                return;
            }
            // Wake up exactly when it is due, instead of relying on the 250 ms
            // focus poll.
            ctx.request_repaint_after(left);
        }

        // Re-focus the input box whenever the window transitions hidden -> visible
        // (the background thread can't touch app state).
        let visible = window_visible();
        if visible && !self.prev_visible {
            self.repair = None;
            self.refresh_note = None;
            self.want_focus = true;
            self.shown_at = Some(std::time::Instant::now());
            // A fresh summon has not had the focus yet: the "hide when focus is
            // lost" rule below must not fire before it does, or a card that
            // Windows refuses to foreground (see `force_foreground`) would hide
            // itself 300 ms later — the "typing @ closes the window" report.
            FOCUS_EVER_HELD.store(false, Ordering::Relaxed);
            // Start the summon animation (fade + a small rise).
            self.anim = (anim_ms() > 0.0).then(std::time::Instant::now);
        }
        if !visible && self.prev_visible {
            // Just got hidden — by the hotkey, Esc, or focus loss. AltRun clears
            // the box on hide too (actHideExecute), so the next summon starts
            // from a clean slate instead of a stale query.
            self.input.clear();
            self.selected = 0;
            // An open prompt dies with the window as well: coming back to a
            // half-typed parameter for a command the user has moved on from
            // would be worse than starting over.
            if self.prompt.take().is_some() {
                log_line("prompt: dropped with the window");
            }
            // Same for the add / edit card, and it matters more here: a card is
            // usually a right-click the user has already walked away from, and
            // leaving it armed means the next hotkey press greets them with a
            // half-filled form instead of the launcher. The pre-fill is free to
            // recreate — just right-click the file again.
            if self.add.take().is_some() {
                log_line("add: dropped with the window");
                self.apply_window_size(&ctx);
            }
            // The note goes with the window too (it was about the window).
            self.toast = None;
            // An unanswered first-run question is not lost, just postponed: the
            // marker is only written when the user actually answers, so the next
            // start asks again.
            if self.ask_integration {
                log_line("integration: first-run question postponed (window hidden)");
                self.ask_integration = false;
                self.apply_window_size(&ctx);
            }
            self.refresh_search();
        }
        self.prev_visible = visible;

        // Focus-loss detection needs a frame to run in, and egui idles when
        // there is nothing to redraw — without this the check below simply
        // never executes while the window sits open and untouched. Ask for a
        // periodic wake-up only while visible (hidden costs nothing); 250ms is
        // short enough that dismissal still feels instant to a human.
        if visible {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // AltRun: losing focus hides immediately (docs/AltRun交互规格.md §6).
        // Skipped while the settings view is open — that state lives in this
        // window, unlike AltRun's separate modal dialogs — and for a moment
        // after showing, in case SetForegroundWindow has not landed yet.
        //
        // `MXRUN_KEEP_OPEN=1` disables this hiding entirely so the window can be
        // screenshotted from an automation context: a process started in the
        // background cannot take the foreground, so the window used to vanish
        // after ~300 ms and no picture of the UI could be taken (see
        // docs/开发进度.md §7 pitfall 12).
        let keep_open = std::env::var("MXRUN_KEEP_OPEN").is_ok();
        // Remember that the card really did have the focus, and only hide on
        // *losing* it. Without this, a card that Windows refused to foreground
        // (see `force_foreground`) hid itself 300 ms after appearing, which the
        // user experienced as "typing `@` closes the window" (2026-09-19).
        if visible && foreground_is_ours() {
            FOCUS_EVER_HELD.store(true, Ordering::Relaxed);
        }
        if visible
            && !keep_open
            && !self.view_settings
            && FOCUS_EVER_HELD.load(Ordering::Relaxed)
            && self
                .shown_at
                .is_some_and(|t| t.elapsed() > Duration::from_millis(300))
            && !foreground_is_ours()
        {
            // Say **who** took the foreground: "lost focus" alone left a user's
            // report ("typing @ closes the window") undiagnosable, because the
            // thief is usually another program entirely (2026-09-19).
            log_line(&format!("hide: lost focus — {}", foreground_report()));
            hide_window(&ctx);
            return;
        }
        if !visible {
            self.repair = None;
            self.pending_delete = None;
        }
        if !self.manage && self.pending_delete.is_some()
            && (ctx.input(|i| i.events.iter().any(|e| matches!(e,
                egui::Event::Key { key, pressed: true, .. } if *key != Key::Delete)))
                || self.selected_launcher_item().map(|i| &i.id) != self.pending_delete.as_ref())
        {
            self.pending_delete = None;
            self.reset_status();
        }
        if !self.view_settings && !self.ask_integration && self.toast.is_none()
            && self.add.is_none() && self.prompt.is_none() && !self.file_mode && !self.calc_mode
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F5)) {
            self.request_refresh(&ctx);
        }
        if self.repair.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)
            || i.key_pressed(Key::Delete) || i.key_pressed(Key::F2)
            || i.key_pressed(Key::Insert)) {
            self.repair = None;
        }
        // Global key handling (order matters: settings capture eats keys first,
        // then the add card, then the parameter prompt — each owns the keyboard
        // while it is open).
        if self.view_settings {
            if !self.capturing_hotkey
                && (ctx.input(|i| i.key_pressed(Key::Escape))
                    || ctx.input(|i| i.key_pressed(Key::F2)))
            {
                self.view_settings = false;
                self.pending_hotkey = None;
                self.reset_status();
            }
        } else if self.ask_integration {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
                self.answer_integration(&ctx, true);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
                self.answer_integration(&ctx, false);
                return;
            }
        } else if self.add.is_some() {
            if self.handle_add_keys(&ctx) {
                return;
            }
        } else if self.toast.is_some() {
            // Esc (or Enter) gets rid of the note early; it is only a note.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
            {
                self.dismiss_toast(&ctx);
                return;
            }
        } else if self.manage {
            if self.handle_manage_keys(&ctx) {
                return;
            }
        } else if self.prompt.is_some() {
            if self.handle_prompt_keys(&ctx) {
                return;
            }
        } else {
            // Esc, two stages (AltRun §1.1): clear the box first, dismiss only
            // when there is nothing left to clear.
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                if self.input.is_empty() {
                    hide_window(&ctx);
                    return;
                }
                self.input.clear();
                self.selected = 0;
                self.refresh_search();
                // egui surrenders a text box's focus on Escape, so without this
                // the next keystroke went nowhere (reported 2026-09-19).
                self.want_focus = true;
                ctx.request_repaint();
            }
            // Space runs the selected item (AltRun §1.2). consume_key takes the
            // keystroke away from the text box so a space never reaches the
            // query — AltRun does the same, and it has no multi-word search
            // either. Trade-off: two-word queries are no longer typeable.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Space)) {
                self.execute_selected(&ctx);
                return;
            }
            // F2 edits the selected item — AltRun's own binding
            // (docs/AltRun交互规格.md §1). The settings page it used to open
            // lives in the tray menu now, which is where AltRun kept its 配置
            // dialog as well.
            if ctx.input(|i| i.key_pressed(Key::F2)) {
                self.open_edit();
            }
            // Insert = 新建快捷项 (AltRun §1), Delete = 删除当前项 with a
            // confirmation, Ctrl+D = 打开所在目录 (our Reveal action).
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Insert)) {
                self.request_new();
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
                self.request_delete(&ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::D)) {
                self.reveal_selected();
                return;
            }
            // Check the modified Enter before plain Enter. While the new
            // query is pending there is no selected row to act on.
            if self.file_mode {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Enter)) {
                    if let Some(row) = self.results.get(self.selected) {
                        self.reveal_file_index(row.idx);
                    }
                    return;
                }
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::S)) {
                    if let Some(row) = self.results.get(self.selected) {
                        self.pin_file_index(row.idx);
                    }
                    return;
                }
            }
            if ctx.input(|i| i.key_pressed(Key::Enter)) {
                // A `=` expression is not an item to add and has nothing to run.
                if self.calc_mode {
                    return;
                }
                // Nothing matched: offer to add it, the way AltRun did
                // ("无此项 "%s", 添加它?"). This is the launcher's own way in,
                // next to the right-click one.
                if !self.file_mode && self.results.is_empty() && !self.input.trim().is_empty() {
                    let seed = self.input.trim().to_string();
                    log_line(&format!("add: open for unmatched query {seed:?}"));
                    self.add = Some(AddForm::blank(&seed));
                    self.want_focus = true;
                    return;
                }
                self.execute_selected(&ctx);
                return;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !self.results.is_empty() {
                self.selected = (self.selected + 1) % self.results.len().max(1);
                self.scroll_selected = true;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && !self.results.is_empty() {
                self.selected =
                    (self.selected + self.results.len() - 1) % self.results.len().max(1);
                self.scroll_selected = true;
            }
            // Tab / Shift+Tab walk the list like ↓ / ↑ (AltRun's binding).
            // Only here in the launcher: inside the cards Tab is how you move
            // between the fields, so it must not be eaten.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab))
                && !self.results.is_empty()
            {
                self.selected = (self.selected + 1) % self.results.len().max(1);
                self.scroll_selected = true;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, Key::Tab))
                && !self.results.is_empty()
            {
                self.selected =
                    (self.selected + self.results.len() - 1) % self.results.len().max(1);
                self.scroll_selected = true;
            }
            // Ctrl/Alt+digit runs the Nth row; `;` and `'` are AltRun's own
            // shortcuts for the second and third (they sit right next to the
            // numbers on the keyboard it was written for).
            if let Some(row) = consume_digit(&ctx) {
                self.run_index(row, &ctx);
                return;
            }
            // A bare digit does the same **while the box is empty** — summon,
            // see your list, press 3. Typing anything turns digits back into
            // text (`bare_digit_row`).
            if let Some(row) = consume_bare_digit(&ctx, self.input.trim().is_empty()) {
                self.run_index(row, &ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Semicolon)) {
                self.run_index(SEMICOLON_ROW, &ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Quote)) {
                self.run_index(QUOTE_ROW, &ctx);
                return;
            }
            // Ctrl+C copies the selected item's command line, Ctrl+L switches
            // to the recently used list (both from AltRun's key table).
            // In `@` mode Ctrl+C means "copy this file's full path" — the same
            // gesture, the thing that is on screen.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::C)) {
                if self.file_mode {
                    self.copy_file_path();
                } else {
                    self.copy_command();
                }
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::L)) {
                self.toggle_recent();
                return;
            }
            // Safety net: whatever the box lost its focus to (a click on a row,
            // a context menu, an Escape egui handled before we could claim it),
            // the next thing you type still goes into the search box. Without
            // this the launcher looked frozen until you clicked the box — the
            // exact complaint that came in on 2026-09-19.
            if ctx.memory(|m| m.focused()).is_none() && !ctx.any_popup_open() {
                let typed: String = ctx.input(|i| {
                    i.events
                        .iter()
                        .filter_map(|e| match e {
                            egui::Event::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect()
                });
                if !typed.is_empty() && !typed.chars().all(char::is_control) {
                    log_line(&format!("focus: recovered typed text {typed:?}"));
                    self.input.push_str(&typed);
                    self.selected = 0;
                    self.refresh_search();
                    self.after_query_change(&ctx);
                }
                self.want_focus = true;
            }
        }

        let panel = egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                pal().card.r(),
                pal().card.g(),
                pal().card.b(),
                (self.card_alpha as f32 * self.anim_t) as u8,
            ))
            .corner_radius(egui::CornerRadius::same(CARD_RADIUS))
            .inner_margin(egui::Margin::same(18))
            // The hairline fades with everything else, or an empty card would
            // still show its outline at the start of the fade.
            .stroke(egui::Stroke::new(
                1.0,
                Color32::from_rgba_premultiplied(
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                ),
            ));

        egui::CentralPanel::default()
            .frame(panel)
            .show(ui, |ui| {
                // Fade the *contents* too: the frame's own alpha is handled
                // above, and `set_opacity` covers everything drawn inside.
                ui.set_opacity(self.anim_t);
                // Dragging the card moves the window: the OS runs its own move
                // loop (`drag_window`), which is why the position can be saved
                // the moment the call returns. Registered before the views so
                // that text fields and buttons — added later and therefore on
                // top — keep their own drag behaviour (text selection).
                //
                // The rect is the *whole window*, not `ui.max_rect()`: with the
                // card now full of content (search box, a list that fills the
                // card, the status strip), the frame's 18px margin was the only
                // thing left to grab, which read as "there is nowhere to drag"
                // (reported 2026-09-19).
                let bg = ui.interact(
                    ctx.content_rect(),
                    ui.id().with("card-drag"),
                    egui::Sense::drag(),
                );
                // Rect bookkeeping for the "where can I drag?" question: the
                // handle must cover the whole card, not just the content area.
                if std::env::var_os("MXRUN_SELFTEST_RECTS").is_some() && !self.logged_drag_rect {
                    self.logged_drag_rect = true;
                    log_line(&format!(
                        "layout: drag handle {:?}, window {:?}, content clip {:?}",
                        bg.rect,
                        ctx.content_rect(),
                        ui.clip_rect()
                    ));
                }
                if bg.drag_started()
                    && let Some(hwnd) = main_hwnd()
                {
                    drag_window(hwnd);
                    self.save_position();
                }

                if self.view_settings {
                    self.render_settings(ui);
                } else {
                    self.render_search(ui, &ctx);
                }
            });

        self.poll_repair(&ctx);
        // A `@` query armed *this* frame still needs its debounce clock to
        // advance, and `refresh_file_rows` runs long after `poll_file_search` at
        // the top of this function, so nothing has scheduled a frame to carry it
        // over the 120 ms line. Without this the search fires only when something
        // else wakes the loop — the next keystroke (which is why adding `-`
        // "made it work"; user report 2026-10-31) or the 250 ms visible-window
        // timer. One line: keep the loop awake while a file query is in flight.
        if self.file_mode && (self.file_pending.is_some() || self.file_job.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Action, Item, seed_items};

    /// The row menu is derived, not hand-written twice (`row_menu`), so an entry
    /// that cannot work for a row is **absent** rather than present-and-useless.
    #[test]
    fn row_menu_only_offers_what_works_for_that_row() {
        let full = row_menu(RowKind::Result, true, true);
        assert_eq!(
            full,
            vec![
                MenuAction::Edit,
                MenuAction::Delete,
                MenuAction::Reveal,
                MenuAction::Properties,
                MenuAction::CopyCommand,
            ]
        );
        // A 内建动作 ("显示桌面"): no command line to copy, no file to show
        // properties for.
        let builtin = row_menu(RowKind::Result, false, false);
        assert_eq!(
            builtin,
            vec![MenuAction::Edit, MenuAction::Delete, MenuAction::Reveal]
        );
        // A URL: a command line exists, a property sheet does not — which is why
        // 属性 is gated on the path *existing*, not on the target being a string.
        let url = row_menu(RowKind::Result, true, false);
        assert!(url.contains(&MenuAction::CopyCommand));
        assert!(!url.contains(&MenuAction::Properties));
        // Both lists offer the same set today; the parameter exists for future
        // divergence and this assertion is what would notice it.
        assert_eq!(row_menu(RowKind::Manager, true, true), full);
        // Every entry carries its shortcut in the label — discovery is the whole
        // reason these entries exist.
        for a in &full {
            assert!(!a.label().is_empty());
        }
        let mut labels: Vec<&str> = full.iter().map(|a| a.label()).collect();
        labels.sort_unstable();
        let before = labels.len();
        labels.dedup();
        assert_eq!(labels.len(), before, "two entries share a label");
    }

    /// Build an indexed item the way `rebuild_index` does, without egui.
    fn index_for(item: Item) -> Indexed {
        let base = item.haystack();
        Indexed {
            title_chars: item.title.chars().count(),
            keywords_lower: item.keywords.iter().map(|k| k.to_lowercase()).collect(),
            searchable: base.to_lowercase(),
            item,
            frec_bonus: 0.0,
            last_used: 0,
            launches: 0,
        }
    }

    #[test]
    fn qq_digit_uses_the_previous_order_and_respects_a_new_match() {
        let mut items = seed_items().into_iter();
        let mut shortcut = |name: &str| {
            let mut item = items.next().unwrap();
            item.title = name.into();
            item.keywords = vec![name.into()];
            index_for(item)
        };
        let rows = [shortcut("QQ音乐"), shortcut("QQ")];
        let previous = rank_all(&rows, "qq", MAX_ROWS);
        assert_eq!(previous[0].0, "QQ");
        assert_eq!(previous[1].0, "QQ音乐");
        assert_eq!(digit_verdict("qq2", "qq", previous.len(), 0, false), DigitVerdict::Run(1));
        assert_ne!(digit_verdict("qq2", "qq", previous.len(), 1, false), DigitVerdict::Run(1));
    }

    #[test]
    #[ignore = "manual search timing on deterministic synthetic data"]
    fn search_timing() {
        let seed = seed_items().into_iter().next().unwrap();
        let rows: Vec<_> = (0..1000).map(|i| {
            let mut item = seed.clone();
            item.title = format!("应用 {i} - Tool {i}");
            item.keywords = vec![format!("app{i}")];
            index_for(item)
        }).collect();
        let mut samples = Vec::new();
        for _ in 0..11 {
            let started = std::time::Instant::now();
            for query in ["a", "ap", "app42", "工具", "tool", "xyz", "应用"] {
                std::hint::black_box(rank_all(&rows, query, MAX_ROWS));
            }
            samples.push(started.elapsed().as_micros());
        }
        samples.sort_unstable();
        eprintln!("1000 items / 7 queries: median {} us", samples[5]);
    }

    /// The launch counter is what fills the right-hand side of a row.
    #[test]
    fn launch_label_hides_zero_and_counts_the_rest() {
        assert_eq!(launch_label(0), None, "unused rows stay clean");
        assert_eq!(launch_label(1).as_deref(), Some("启动 1 次"));
        assert_eq!(launch_label(42).as_deref(), Some("启动 42 次"));
    }

    /// Imported rows carry no description, so the second line falls back to
    /// what the item actually runs — otherwise half the row is blank.
    /// Diagnostic, not a test: rank a fixed query list against a *copy* of a real
    /// database and print the rows. This is how the "search noise" question gets
    /// answered with numbers.
    ///
    /// ```text
    /// mkdir %TEMP%\diag  &  copy %APPDATA%\MxRun\mxrun.redb %TEMP%\diag\
    /// set MXRUN_DIAG_DIR=%TEMP%\diag
    /// cargo test -- --ignored --nocapture diag_ranking
    /// ```
    #[test]
    #[ignore = "diagnostic: needs MXRUN_DIAG_DIR pointing at a copied data directory"]
    fn diag_ranking() {
        let Ok(dir) = std::env::var("MXRUN_DIAG_DIR") else {
            eprintln!("set MXRUN_DIAG_DIR to a directory holding a copied mxrun.redb");
            return;
        };
        let mut store = Store::open_at(std::path::PathBuf::from(&dir)).expect("open copy");
        let items = index_items(store.load_items().unwrap_or_default(), &mut store);
        let queries: Vec<String> = std::env::var("MXRUN_DIAG_QUERIES")
            .map(|s| s.split(',').map(|q| q.trim().to_string()).collect())
            .unwrap_or_else(|_| {
                ["c", "a", "e", "s", "ch", "chr", "ch", "计算", "jsj", "py", "st", "se"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            });
        println!("\n=== {} items ===", items.len());
        // `MXRUN_DIAG_DUPES=1` answers a different question: which items share a
        // title (the shape that showed two identical `Settings` rows).
        if std::env::var_os("MXRUN_DIAG_DUPES").is_some() {
            let mut by_title: std::collections::HashMap<String, Vec<&Indexed>> =
                std::collections::HashMap::new();
            for it in &items {
                by_title
                    .entry(it.item.title.trim().to_lowercase())
                    .or_default()
                    .push(it);
            }
            let mut dupes: Vec<_> = by_title.iter().filter(|(_, v)| v.len() > 1).collect();
            dupes.sort_by_key(|(t, _)| (*t).clone());
            println!("\n-- titles appearing more than once: {} --", dupes.len());
            for (title, group) in dupes {
                println!("{title:?}");
                for it in group {
                    println!(
                        "    id={:<44} provider={:<10} target={}",
                        truncate_chars(&it.item.id, 42),
                        it.item.source.provider,
                        truncate_chars(it.item.icon_target().unwrap_or("(none)"), 56)
                    );
                }
            }
            return;
        }
        for q in queries {
            let raw = {
                let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
                let mut matcher = Matcher::new(Config::DEFAULT);
                let mut buf: Vec<char> = Vec::new();
                let mut idx: Vec<u32> = Vec::new();
                items
                    .iter()
                    .enumerate()
                    .filter(|(i, it)| {
                        rank_item(*i, it, &q, &pattern, &mut matcher, &mut buf, &mut idx).is_some()
                    })
                    .count()
            };
            let strong = {
                let toks: Vec<&str> = vec![];
                let _ = toks;
                let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
                let mut matcher = Matcher::new(Config::DEFAULT);
                let mut buf: Vec<char> = Vec::new();
                let mut idx: Vec<u32> = Vec::new();
                items
                    .iter()
                    .enumerate()
                    .filter(|(i, it)| {
                        rank_item(*i, it, &q, &pattern, &mut matcher, &mut buf, &mut idx)
                            .is_some_and(|sc| sc.strong)
                    })
                    .count()
            };
            let shown = rank_all(&items, &q, 8);
            println!(
                "\nquery {q:?}  (matched {raw}, token-start {strong}, shown {})",
                shown.len()
            );
            for (i, (title, score, sc_strong)) in shown.iter().enumerate() {
                println!(
                    "   {}. {:<28} {score:>8.1} {:<8} {}",
                    i + 1,
                    truncate_chars(title, 26),
                    if *sc_strong { "start" } else { "fuzzy" },
                    target_of(&items, title)
                );
            }
        }
    }

    /// Which file an item points at (for the ranking diagnostic).
    fn target_of(items: &[Indexed], title: &str) -> String {
        items
            .iter()
            .find(|it| it.item.title == title)
            .and_then(|it| it.item.icon_target())
            .map(|t| truncate_chars(t, 58))
            .unwrap_or_default()
    }

    /// The short-query rule rests on one predicate, so pin it down.
    #[test]
    fn token_start_rule() {
        let hay = "character map 系统应用 charmap";
        assert!(is_token_start(hay, "c"));
        assert!(is_token_start(hay, "ch"));
        assert!(is_token_start(hay, "cha"), "prefix of the first word");
        // Not a word start — and this is the case the rule exists for:
        // "character" is c-h-a-r, so `chr` is a *scattered* match. It still
        // scores as a fuzzy hit, it just is not a "starts with".
        assert!(!is_token_start(hay, "chr"));
        assert!(is_token_start(hay, "map"), "prefix of a later word");
        assert!(is_token_start(hay, "系统"), "a CJK title is one word");
        assert!(!is_token_start(hay, "ar"), "inside a word is not a word start");
        assert!(!is_token_start(hay, "racter"));
        assert!(!is_token_start(hay, ""), "an empty query matches nothing");
        // Pinyin syllables are separate tokens, so initials keep working:
        // `计算器` becomes "计算器 calc jisuanqi jsq", where `j` is a word start.
        let pinyin = "计算器 calc jisuanqi jsq";
        assert!(is_token_start(pinyin, "j"));
        assert!(is_token_start(pinyin, "js"));
        assert!(is_token_start(pinyin, "calc"));
        assert!(!is_token_start(pinyin, "sj"));
    }

    /// The digit-modifier rule, which a real bug made necessary: `Shift+2` types
    /// `@` (the file-search prefix on this keyboard) and used to run row 2,
    /// because egui's `consume_key(Modifiers::NONE, Key::Num2)` also matches
    /// events that carry *extra* modifiers.
    #[test]
    fn shift_digits_are_text_not_commands() {
        use egui::Modifiers;
        // A bare digit: typeable, and (with an empty box) a row selector.
        assert!(!modifier_is_clean_digit_command(&Modifiers::NONE));
        // Shift+2 / Shift+3 / Shift+1 produce `@`, `#`, `!`: text, never a row.
        assert!(!modifier_is_clean_digit_command(&Modifiers::SHIFT));
        assert!(!modifier_is_clean_digit_command(&(Modifiers::CTRL | Modifiers::SHIFT)));
        assert!(!modifier_is_clean_digit_command(&(Modifiers::ALT | Modifiers::SHIFT)));
        assert!(!modifier_is_clean_digit_command(&Modifiers::COMMAND));
        // The two AltRun-intended forms still count.
        assert!(modifier_is_clean_digit_command(&Modifiers::CTRL));
        assert!(modifier_is_clean_digit_command(&Modifiers::ALT));
    }

    /// The `@` row builder must keep rows and their index list in step, and must
    /// not accumulate across rebuilds.
    ///
    /// This is the regression test for a real crash: `build_file_rows` used to
    /// *push* onto `results` while `refresh_search` cleared it, so typing
    /// `@ever` left indices from the previous 40-hit answer in a 7-row list and
    /// the renderer panicked with `the len is 7 but the index is 7`, killing the
    /// process (user report, 2026-09-19).
    #[test]
    fn file_rows_and_scores_stay_in_step() {
        let hit = |name: &str| filesearch::FileHit {
            path: format!(r"D:\files\{name}"),
            is_dir: false,
            modified: 1_700_000_000,
        };
        let opened = std::collections::HashMap::new();

        // A wide answer…
        let wide: Vec<filesearch::FileHit> = (0..40).map(|i| hit(&format!("a{i}.txt"))).collect();
        let (rows, scores) = file_rows_for(&wide, &opened);
        assert_eq!(rows.len(), 40);
        assert_eq!(scores.len(), rows.len(), "one score per row");
        assert!(scores.iter().all(|sc| sc.idx < rows.len()), "indices in range");

        // …followed by a narrow one: every index must point into the *new* rows.
        let narrow: Vec<filesearch::FileHit> = (0..7).map(|i| hit(&format!("b{i}.txt"))).collect();
        let (rows, scores) = file_rows_for(&narrow, &opened);
        assert_eq!(rows.len(), 7);
        assert_eq!(scores.len(), 7, "no leftovers from the previous answer");
        for sc in &scores {
            assert!(
                sc.idx < rows.len(),
                "index {} would panic on a {}-row list",
                sc.idx,
                rows.len()
            );
        }
        // The row content follows the hits, and the open-count is carried in.
        assert!(rows[0].item.title.starts_with('b'), "new hits, not old ones");

        let mut opened = std::collections::HashMap::new();
        opened.insert(r"D:\files\b3.txt".to_string(), 5u32);
        let (rows, _) = file_rows_for(&narrow, &opened);
        assert_eq!(rows[3].launches, 5, "opened-before count reaches the row");
        assert_eq!(rows[0].launches, 0);

        // An empty answer is a valid, empty pair.
        let (rows, scores) = file_rows_for(&[], &opened);
        assert!(rows.is_empty() && scores.is_empty());
    }

    /// The prefix table is the one place that decides which mode the box is in,
    /// so its rules are pinned down here: only a **leading** character counts,
    /// and each mode strips exactly its own prefix.
    #[test]
    fn prefix_rules() {
        assert_eq!(Prefix::of("=1+2"), Some(Prefix::Calc));
        assert_eq!(
            Prefix::of("  =1+2"),
            Some(Prefix::Calc),
            "leading space forgiven"
        );
        assert_eq!(Prefix::of("@report"), Some(Prefix::Files));
        assert_eq!(Prefix::of("report"), None);
        assert_eq!(Prefix::of(""), None);
        // `#` is a suffix, not a mode: `b#3` stays an ordinary search.
        assert_eq!(Prefix::of("b#3"), None);
        assert_eq!(Prefix::RowSelector.label(), "按序号选行");

        assert_eq!(Prefix::Calc.strip("  = 1 + 2 "), "1 + 2");
        assert_eq!(Prefix::Files.strip("@report"), "report");
        assert_eq!(Prefix::Files.strip("@"), "");
        assert_eq!(Prefix::Files.strip("  @  季度报告 "), "季度报告");

        assert!(is_calc_mode("=2*3"));
        assert!(!is_calc_mode("@2*3"), "a file query is not a calculation");
        assert!(is_file_mode("@报告"));
        assert!(!is_file_mode("=1+2"));
        assert!(!is_file_mode("报告"));
        // A `@` that is not leading is just text.
        assert!(!is_file_mode("mail@example.com"));

        assert!(Prefix::Calc.hint().starts_with("计算器"));
        assert!(Prefix::Files.hint().contains("Ctrl+Enter"));
    }

    /// The exclusion list is stored `;`-separated but edited one per line, and
    /// pasting either shape has to work.
    #[test]
    fn exclusion_list_round_trips() {
        let list: Vec<String> = vec![r"\node_modules\".into(), r"\.git\".into()];
        let stored = join_exclusions(&list);
        assert_eq!(stored, r"\node_modules\;\.git\");
        assert_eq!(split_exclusions(&stored), list, "semicolons split it");
        assert_eq!(
            split_exclusions(&exclusions_for_edit(&list)),
            list,
            "and so do line breaks"
        );
        // Blank lines and stray spaces are dropped, not stored as patterns.
        assert_eq!(
            split_exclusions("  \n\\a\\  \n\n;\\b\\\n"),
            vec![r"\a\".to_string(), r"\b\".to_string()]
        );
        assert!(split_exclusions("").is_empty());
    }

    #[test]
    fn path_detail_keeps_both_ends() {
        // Short enough: shown complete, no elision at all.
        assert_eq!(folder_of(r"D:\a\report.md"), r"D:\a");
        let medium = r"D:\work\MxRun\src\main.rs";
        assert_eq!(folder_of(medium), r"D:\work\MxRun\src", "complete path kept");

        // Past the budget: the drive *and* the immediate parent both survive, the
        // middle is what gets dropped. (The first version kept only the last three
        // parts, which is what the user noticed: "why is the path incomplete?",
        // 2026-09-19.)
        let edge = r"R:\roaming\AppData\Local\Google\Chrome\User Data\Default\Network\Persistent\Cookies.db";
        let shown = folder_of(edge);
        assert!(shown.starts_with(r"R:\"), "the drive stays: {shown}");
        assert!(
            shown.ends_with(r"Network\Persistent"),
            "the parent stays: {shown}"
        );
        assert!(shown.contains('…'), "the middle is what got dropped: {shown}");
        assert!(
            shown.chars().count() <= PATH_DETAIL_CHARS,
            "and it still fits one line: {shown}"
        );

        // A path with nothing to elide in the middle falls back to a tail cut.
        let odd = format!(r"D:\{}", "x".repeat(200));
        assert!(elide_path(&odd, 40).chars().count() <= 40);

        // Empty path: no panic, no output.
        assert_eq!(folder_of(""), "");
    }

    /// `Health::Broken` is only useful if the check is honest: it must catch a
    /// missing target, and must never accuse something it cannot verify.
    #[test]
    fn health_check_rules() {
        let mk = |effect: Effect| Item {
            id: "t".to_string(),
            title: "t".to_string(),
            subtitle: String::new(),
            keywords: vec![],
            actions: vec![Action {
                label: String::new(),
                effect,
            }],
            arg: Default::default(),
            launch: Default::default(),
            working_dir: None,
            source: Default::default(),
            health: Health::Unknown,
        };

        let here = std::env::current_exe().expect("current exe");
        assert_eq!(
            health_of(&mk(Effect::Open {
                target: here.to_string_lossy().into_owned()
            })),
            Health::Ok
        );
        assert_eq!(
            health_of(&mk(Effect::Open {
                target: r"R:\nowhere\ghost.exe".to_string()
            })),
            Health::Broken
        );
        // Quoted path plus arguments: the path is what counts.
        assert_eq!(
            health_of(&mk(Effect::Run {
                line: format!("\"{}\" --flag", here.display())
            })),
            Health::Ok
        );
        // A bare command, found through PATH.
        assert_eq!(
            health_of(&mk(Effect::Open {
                target: "cmd".to_string()
            })),
            Health::Ok
        );
        // An **unquoted** program path containing spaces, followed by arguments:
        // `python.exe -m pkg` from a shortcut. Calling this 失效 is a false alarm
        // — the task starts fine (measured on the user's own entry, 2026-10-13).
        let python = r"C:\Program Files\Python312\python.exe";
        if std::path::Path::new(python).is_file() {
            assert_eq!(
                health_of(&mk(Effect::Run {
                    line: format!("{python} -m frontends.tui_v3")
                })),
                Health::Ok,
                "an unquoted path with spaces must not be cut at the first space"
            );
            assert!(head_token_resolves(&format!("{python} -m frontends.tui_v3")));
            assert!(!head_token_resolves(r"C:\Program Files\NoSuchThing\x.exe -m y"));
        }
        assert_eq!(
            health_of(&mk(Effect::Run {
                line: "cmd /k echo hi".to_string()
            })),
            Health::Ok
        );
        // Things with no file behind them are never called broken: shell
        // namespace (UWP apps, CLSIDs), URLs, unexpanded variables.
        for target in [
            r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "https://example.com",
            r"%WINDIR%\notepad.exe",
        ] {
            assert_eq!(
                health_of(&mk(Effect::Open {
                    target: target.to_string()
                })),
                Health::Ok,
                "{target} must not be called broken"
            );
        }
        assert_eq!(
            health_of(&mk(Effect::Builtin {
                verb: BuiltinVerb::HideForegroundWindow
            })),
            Health::Ok
        );
        // A directory is a fine target too (the "open a folder" kind of entry).
        let dir = std::env::temp_dir();
        assert_eq!(
            health_of(&mk(Effect::Open {
                target: dir.to_string_lossy().into_owned()
            })),
            Health::Ok
        );
    }

    #[test]
    fn deleted_when_reads_like_a_person_wrote_it() {
        let now = unix_now_secs();
        assert_eq!(deleted_when(0), "", "no timestamp, nothing to say");
        assert_eq!(deleted_when(now - 5), "5 秒前");
        assert_eq!(deleted_when(now - 120), "2 分钟前");
        assert_eq!(deleted_when(now - 7200), "2 小时前");
        assert_eq!(deleted_when(now - 172_800), "2 天前");
    }

    /// The "no match → add it" rule and the UWP dedupe share one idea: names are
    /// compared case- and whitespace-insensitively.
    #[test]
    fn row_detail_falls_back_to_the_target() {
        let mut item = Item {
            title: "Steam".into(),
            actions: vec![Action::run(r"C:\Program Files\Steam\Steam.exe -tcp")],
            ..Default::default()
        };
        assert_eq!(row_detail(&item), r"C:\Program Files\Steam\Steam.exe -tcp");
        item.subtitle = "游戏平台".into();
        assert_eq!(row_detail(&item), "游戏平台", "an explicit subtitle wins");

        let long = Item {
            title: "x".into(),
            actions: vec![Action::open("D".repeat(200))],
            ..Default::default()
        };
        assert!(
            row_detail(&long).chars().count() <= 64,
            "long targets are truncated so the row cannot grow sideways"
        );
    }

    fn score(items: &[Indexed], query: &str) -> Vec<(String, f64)> {
        let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut idx_buf = Vec::new();
        let mut out: Vec<(String, f64)> = items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| {
                rank_item(i, it, query, &pattern, &mut matcher, &mut buf, &mut idx_buf)
            })
            .map(|sc| (items[sc.idx].item.title.clone(), sc.score))
            .collect();
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    /// A keyword hit must outrank a fuzzy title hit — this is what makes the
    /// imported trigger words (`stea`, `myip`) behave like AltRun's.
    #[test]
    fn exact_keyword_beats_fuzzy_title() {
        let steam = Item {
            id: "a".into(),
            title: "Steam 客户端".into(),
            keywords: vec!["stea".into()],
            actions: vec![Action::run("steam.exe")],
            ..Default::default()
        };
        // A title that fuzzy-matches "stea" just as well, but has no keyword.
        let other = Item {
            id: "b".into(),
            title: "steamcmd 工具".into(),
            actions: vec![Action::run("steamcmd.exe")],
            ..Default::default()
        };
        let idx = vec![index_for(steam), index_for(other)];
        let ranked = score(&idx, "stea");
        assert_eq!(ranked[0].0, "Steam 客户端", "keyword match must win: {ranked:?}");
        assert!(ranked[0].1 > 1000.0, "bonus applied: {ranked:?}");
    }

    /// A keyword that is not in the title at all must still be reachable —
    /// this is the `myip` / `b` case from the imported AltRun list.
    #[test]
    fn keyword_only_match_is_reachable() {
        let item = Item {
            id: "c".into(),
            title: "我的IP地址".into(),
            keywords: vec!["myip".into()],
            actions: vec![Action::run("nslookup")],
            ..Default::default()
        };
        let ranked = score(&[index_for(item)], "myip");
        assert_eq!(ranked.len(), 1, "trigger word must be searchable");
    }

    /// Prefix/contains tiers keep their order: exact > prefix > contains.
    #[test]
    fn keyword_tiers_rank_in_order() {
        let mk = |id: &str, title: &str, kw: &str| {
            index_for(Item {
                id: id.into(),
                title: title.into(),
                keywords: vec![kw.into()],
                actions: vec![Action::run("x.exe")],
                ..Default::default()
            })
        };
        let idx = vec![mk("1", "包含的", "xxabxx"), mk("2", "前缀的", "abxx"), mk("3", "精确的", "ab")];
        let ranked = score(&idx, "ab");
        let titles: Vec<&str> = ranked.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(titles, vec!["精确的", "前缀的", "包含的"], "got {ranked:?}");
    }

    /// The demo items must be findable by the keyword a user would type.
    #[test]
    fn seed_items_are_searchable_by_keyword() {        let idx: Vec<Indexed> = seed_items().into_iter().map(index_for).collect();
        for (query, expected) in [("calc", "计算器"), ("notepad", "记事本"), ("bing", "Bing")] {
            let ranked = score(&idx, query);
            assert_eq!(ranked[0].0, expected, "query {query} -> {ranked:?}");
        }
    }

    /// The icon path has to cope with every shape a command target takes.
    #[test]
    fn icon_source_handles_command_shapes() {
        // Bare name resolved through PATH (how the bundled demo commands look).
        assert!(icon_source("cmd.exe").is_some(), "bare name via PATH");
        // Absolute path with arguments, quoted.
        let quoted = icon_source(r#""C:\Windows\System32\notepad.exe" -foo"#);
        assert!(quoted.is_some(), "quoted path with arguments");
        assert!(quoted.unwrap().ends_with("notepad.exe"));
        // A directory.
        assert!(icon_source(r"C:\Windows").is_some(), "directory");
        // URLs and junk have no icon behind them.
        assert!(icon_source("https://github.com").is_none(), "url");
        assert!(icon_source("").is_none(), "empty");
        assert!(icon_source(r"C:\definitely\missing\nope.exe").is_none());
        // Bare names without an extension still resolve (PATHEXT), and so do
        // environment variables once expanded — both shapes come straight out
        // of the AltRun list (`nslookup`, `%WINDIR%`).
        assert!(icon_source("nslookup").is_some(), "bare name, no extension");
        assert!(icon_source("mspaint").is_some(), "bare name, no extension");
        assert!(
            icon_source("cmd /k {p}").is_some(),
            "command line whose head is a bare name"
        );
        assert!(
            icon_source(r"shutdown /s /t 5").is_some(),
            "system tool with arguments"
        );
        let windir = exec::expand_env("%WINDIR%");
        assert!(icon_source(&windir).is_some(), "expanded %WINDIR%");
    }

    // ---- parameter prompt (P1-1) ------------------------------------------

    fn history(entries: &[(&str, u32)]) -> Vec<(String, u32)> {
        entries.iter().map(|(v, n)| (v.to_string(), *n)).collect()
    }

    fn prompt_with(entries: &[(&str, u32)], run_line: bool) -> Prompt {
        let item = Item {
            id: "p".into(),
            title: "百度搜索".into(),
            keywords: vec!["b".into()],
            actions: vec![Action::open("http://www.baidu.com/s?wd=")],
            ..Default::default()
        };
        let mut action = item.default_action().cloned().unwrap();
        if run_line {
            action.effect = Effect::Builtin { verb: BuiltinVerb::RunInput };
        }
        Prompt::new(item, action, history(entries))
    }

    #[test]
    fn history_filter_is_case_insensitive_and_keeps_order() {
        let h = history(&[("Rust 教程", 3), ("egui notes", 2), ("rust weekly", 1)]);
        assert_eq!(filter_history(&h, ""), vec![0, 1, 2], "empty query: all of it");
        assert_eq!(filter_history(&h, "  "), vec![0, 1, 2], "blank query too");
        assert_eq!(filter_history(&h, "rust"), vec![0, 2], "order = use count");
        assert_eq!(filter_history(&h, "RUST"), vec![0, 2], "case-insensitive");
        assert_eq!(filter_history(&h, "gui"), vec![1], "substring, not prefix");
        assert!(filter_history(&h, "没有这个").is_empty());
    }

    /// Enter uses the typed text until a suggestion is highlighted.
    #[test]
    fn prompt_value_prefers_the_highlighted_suggestion() {
        let mut p = prompt_with(&[("rust", 5), ("egui", 1)], false);
        assert_eq!(p.value(), "", "nothing typed yet");

        p.text = "  my own query  ".into();
        p.refilter();
        assert_eq!(p.value(), "my own query", "typed text is trimmed");
        assert_eq!(p.suggestions.len(), 0, "no history matches");

        // Down highlights the first suggestion of the list, and that is what
        // Enter then runs; the typed text is left alone.
        p.text.clear();
        p.refilter();
        p.move_cursor(1);
        assert_eq!(p.cursor, Some(0));
        assert_eq!(p.value(), "rust");
        p.move_cursor(1);
        assert_eq!(p.value(), "egui");
        // Clamped, not wrapped: holding Down must not jump back to the top.
        p.move_cursor(1);
        assert_eq!(p.value(), "egui");

        // Typing again drops the highlight.
        p.text = "ru".into();
        p.refilter();
        assert_eq!(p.cursor, None);
        assert_eq!(p.suggestions, vec![0]);
        assert_eq!(p.value(), "ru");
    }

    #[test]
    fn prompt_cursor_stays_none_without_history() {
        let mut p = prompt_with(&[], false);
        p.move_cursor(1);
        assert_eq!(p.cursor, None);
        assert_eq!(p.value(), "");
        assert!(p.history.is_empty());
        assert_eq!(p.empty_hint(), "请输入参数（Esc 返回）");
    }

    /// `运行` takes the text as the command line itself, and says so.
    #[test]
    fn run_input_prompt_is_recognised() {
        let p = prompt_with(&[], true);
        assert!(p.run_line);
        assert_eq!(p.empty_hint(), "输入要运行的命令（Esc 返回）");
        let q = prompt_with(&[], false);
        assert!(!q.run_line, "a search template is not a command line");
    }

    // ---- add / edit card --------------------------------------------------

    /// A dropped path arrives with all three fields filled in.
    #[test]
    fn add_card_prefills_from_the_path() {
        let form = AddForm::from_path(r"C:\Tools\My App.exe", vec![]);
        assert_eq!(form.keyword, "My App");
        assert_eq!(form.title, "My App");
        assert_eq!(form.command, r"C:\Tools\My App.exe");
        assert_eq!(form.origin, AddOrigin::External);
        assert!(!form.is_editing());
        assert_eq!(form.confirm_label(), "添加");
    }

    /// F2 fills the same card from the item, and remembers what it is editing.
    #[test]
    fn add_card_edits_an_existing_item() {
        let item = Item {
            id: "x".into(),
            title: "GitHub".into(),
            // Imported rows can carry several trigger words; only the first is
            // on the card, the rest must survive (the confirm path keeps them).
            keywords: vec!["gh".into(), "github".into()],
            actions: vec![Action::run(r"C:\Tools\gh.exe --fast")],
            source: store::Source { provider: "manual".into(), external_id: "c:\\tools\\gh.exe".into() },
            ..Default::default()
        };
        let form = AddForm::from_item(item.clone()).expect("a command line is editable");
        assert_eq!(form.keyword, "gh");
        assert_eq!(form.title, "GitHub");
        assert_eq!(form.command, r"C:\Tools\gh.exe --fast");
        assert_eq!(form.origin, AddOrigin::Launcher);
        assert!(form.is_editing());
        assert_eq!(form.confirm_label(), "保存");
        assert_eq!(form.editing.as_ref().map(|i| i.keywords.len()), Some(2));
    }

    /// Items whose effect is not a command line cannot be edited here — better
    /// to say so than to show an empty box that would overwrite the verb.
    #[test]
    fn add_card_refuses_builtin_effects() {
        let item = Item {
            id: "x".into(),
            title: "显示桌面".into(),
            actions: vec![Action { label: "默认".into(), effect: Effect::Builtin { verb: BuiltinVerb::MinimizeAll } }],
            ..Default::default()
        };
        assert!(AddForm::from_item(item).is_none());
    }

    /// The "no match → add it" entry seeds the card with what was typed.
    #[test]
    fn blank_card_seeds_the_query() {
        let form = AddForm::blank("my thing");
        assert_eq!(form.keyword, "my thing");
        assert_eq!(form.title, "my thing");
        assert!(form.command.is_empty(), "the user supplies the command");
        assert_eq!(form.origin, AddOrigin::Launcher);
        assert!(form.source_path.is_empty(), "no source path to show");
    }

    // ---- keyboard flow (P1: AltRun's key table) ---------------------------

    /// The rule that keeps digit-named items reachable: bare digits are search
    /// text, never a command…
    #[test]
    fn bare_digits_stay_search_text() {
        for key in [Key::Num1, Key::Num7, Key::Num0] {
            assert_eq!(digit_row(key, false, false), None, "{key:?} must be typeable");
        }
        // …and with a modifier they pick a row, 1-based on screen, 0-based here.
        assert_eq!(digit_row(Key::Num1, true, false), Some(0));
        assert_eq!(digit_row(Key::Num1, false, true), Some(0), "Alt works too");
        assert_eq!(digit_row(Key::Num9, true, false), Some(8));
        // The tenth row is `0`, exactly as AltRun's index column printed it.
        assert_eq!(digit_row(Key::Num0, true, false), Some(9));
        // Anything that is not a digit is not our business.
        assert_eq!(digit_row(Key::A, true, false), None);
        assert_eq!(digit_row(Key::F2, true, false), None);
    }

    /// …except with an empty box, where a bare digit runs the row it names.
    #[test]
    fn bare_digits_run_a_row_only_on_an_empty_box() {
        assert_eq!(bare_digit_row(Key::Num3, true), Some(2), "empty box: run row 3");
        assert_eq!(bare_digit_row(Key::Num1, true), Some(0));
        assert_eq!(bare_digit_row(Key::Num0, true), Some(9));
        // The moment there is text in the box, digits belong to the query.
        for key in [Key::Num1, Key::Num3, Key::Num0] {
            assert_eq!(bare_digit_row(key, false), None, "{key:?} must be typeable");
        }
        assert_eq!(bare_digit_row(Key::A, true), None);
        assert_eq!(bare_digit_row(Key::Enter, true), None);
    }

    // ---- AltRun's trailing-digit rule, adapted to a fuzzy matcher ---------

    /// The happy paths: the digit did not help the search, so it is a command.
    #[test]
    fn trailing_digit_runs_a_row_of_the_previous_list() {
        // `steam` showed 5 rows and `steam3` matches nothing (AltRun's case).
        assert_eq!(
            digit_verdict("steam3", "steam", 5, 0, false),
            DigitVerdict::Run(2)
        );
        // Or the digit changed nothing at all — what a fuzzy matcher needs,
        // because it rarely returns zero (`pycharm6` still matches `pycharm64`).
        assert_eq!(
            digit_verdict("pycharm6", "pycharm", 8, 8, true),
            DigitVerdict::Run(5)
        );
        // `0` is the tenth row, as AltRun's index column printed it.
        assert_eq!(
            digit_verdict("steam0", "steam", 10, 0, false),
            DigitVerdict::Run(9)
        );
    }

    /// …and every guard that keeps the rule from eating a number the user is
    /// typing.
    #[test]
    fn digit_rules_keep_their_guardrails() {
        // The digit is filtering for real (`b` 8 rows → `b3` 2 rows).
        assert_eq!(
            digit_verdict("b3", "b", 8, 2, false),
            DigitVerdict::DigitFilters
        );
        // A name with digits in it: the prefix already carries one, so the user
        // is typing `pycharm64`, not picking row 4.
        assert_eq!(
            digit_verdict("pycharm64", "pycharm6", 1, 1, true),
            DigitVerdict::PrefixHasDigit
        );
        // AltRun's second guard: the previous list never reached that row.
        assert_eq!(
            digit_verdict("godot4", "godot", 2, 0, false),
            DigitVerdict::NoSuchRow
        );
        // The empty box is its own rule (`consume_bare_digit`).
        assert_eq!(
            digit_verdict("3", "", 8, 8, true),
            DigitVerdict::NoPreviousList
        );
        // The character was not appended to what the previous list was built
        // from (paste, backspace, a click elsewhere).
        assert_eq!(
            digit_verdict("steam3", "stea", 5, 0, false),
            DigitVerdict::NotAnAppend
        );
        // No digit involved.
        assert_eq!(
            digit_verdict("steam", "stea", 8, 5, false),
            DigitVerdict::NotADigit
        );
        // The previous query matched nothing, so there is no list to point at.
        assert_eq!(
            digit_verdict("zz3", "zz", 0, 0, false),
            DigitVerdict::NoPreviousList
        );
    }

    /// `=N` — the calculator, behind its own prefix.
    #[test]
    fn calculator_prefix() {
        assert!(is_calc_mode("=1+2"));
        assert!(is_calc_mode("  = 1 + 2"), "leading space is forgiven");
        assert!(!is_calc_mode("1+2"), "no prefix, no calculator");
        assert!(is_calc_mode("=x"), "still the calculator, just a bad expression");
        assert!(!is_calc_mode(""));

        assert_eq!(calc_expression("=1+2"), "1+2");
        assert_eq!(calc_expression("= 1 + 2 "), "1 + 2");
        assert_eq!(calc_expression("="), "");
        assert_eq!(calc_expression("1+2"), "", "not in calc mode");

        // The whole point: expressions that start with a digit work now, which
        // the bare-digit rules made impossible without a prefix.
        assert_eq!(eval_calc("1+2").as_deref(), Some("3"));
        assert_eq!(eval_calc("(1+2)*3").as_deref(), Some("9"));
        assert_eq!(eval_calc("2^10").as_deref(), Some("1024"));
        assert_eq!(eval_calc("7%4").as_deref(), Some("3"));
        assert_eq!(eval_calc(""), None, "an empty expression is not a number");
        assert_eq!(eval_calc("hello"), None);
        assert_eq!(eval_calc("1/0"), None, "division by zero has no answer");
        // Division must not be integer division (`100/8` was `12`).
        assert_eq!(eval_calc("100/8").as_deref(), Some("12.5"));
        assert_eq!(eval_calc("10/4").as_deref(), Some("2.5"));
        assert_eq!(eval_calc("8/2").as_deref(), Some("4"), "no trailing .0");
        // Float noise is trimmed, tiny values are not rounded away.
        assert_eq!(eval_calc("0.1+0.2").as_deref(), Some("0.3"));
        assert_eq!(eval_calc("1e-15").as_deref(), Some("0.000000000000001"));
    }

    /// `#N` — the explicit way, which works no matter what the search does.
    #[test]
    fn explicit_row_selector() {
        assert_eq!(split_selector("b#3"), ("b", Some(2)));
        assert_eq!(split_selector("#3"), ("", Some(2)), "the whole list");
        assert_eq!(split_selector("#1"), ("", Some(0)));
        assert_eq!(split_selector("#0"), ("", Some(9)), "0 is the tenth row");
        assert_eq!(split_selector("#12"), ("", Some(11)), "two digits are fine");
        // Still typing it: the list stays put, nothing fires.
        assert_eq!(split_selector("b#"), ("b", None));
        assert_eq!(split_selector("b#x"), ("b", None));
        assert_eq!(split_selector("a#2b"), ("a", None), "not a pure number");
        // No selector at all: the search box is just a search box.
        assert_eq!(split_selector("plain"), ("plain", None));
        assert_eq!(split_selector(""), ("", None));
    }

    /// `;` and `'` are AltRun's second and third rows.
    #[test]
    fn punctuation_rows_match_the_original() {
        assert_eq!(SEMICOLON_ROW, 1, "`;` is the 2nd row on screen");
        assert_eq!(QUOTE_ROW, 2, "`'` is the 3rd row on screen");
    }

    /// `Ctrl+L`: "recently used" means *used*, inside a week.
    #[test]
    fn recent_list_window() {
        let now = 1_800_000_000u64;
        assert!(is_recent(now, now), "just launched");
        assert!(is_recent(now - RECENT_WINDOW_SECS, now), "at the edge");
        assert!(!is_recent(now - RECENT_WINDOW_SECS - 1, now), "one second too old");
        assert!(!is_recent(0, now), "never launched is not recent");
        // A clock that jumped backwards (NTP, DST, a manual fix) must not hide
        // what was just used: a "future" timestamp stays recent.
        assert!(is_recent(now + 10_000, now));
    }
}
