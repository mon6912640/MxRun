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

mod app;
use app::MxRunApp;
mod search;
mod health;
mod input;
mod file_mode;
use search::*;
use health::*;
use input::*;
use file_mode::*;
mod hotkey;
mod tray;
mod window;
use hotkey::{parse_hotkey, capture_hotkey};
use window::*;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, SetLastError};
use windows::core::PCWSTR;
use windows::Win32::UI::WindowsAndMessaging::*;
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

use windows::Win32::System::Threading::CreateMutexW;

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

#[cfg(test)]
mod tests;
