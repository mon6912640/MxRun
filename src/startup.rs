//! Process entry, command-line actions, single-instance checks and eframe setup.
use crate::icons::{com_init_thread, icon_pixels, window_icon};
use crate::window::PROC_START;
use crate::{
    ADD_SIZE, Duration, LAUNCHER_SIZE, MxRunApp, PENDING_PATHS, Store, egui, exec, filesearch,
    import, install_panic_logger, integrate, ipc, log_line, silent_start, store,
};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, SetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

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
                &format!("{}\n来源：{}", report.summary(), cli.path.display()),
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
        integrate::install_shell_menu()
            .map(|n| format!("已注册 {n} 处右键菜单（文件 / 目录 / 目录空白处）"))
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
        if install {
            "MxRun 右键集成"
        } else {
            "MxRun 移除右键集成"
        },
        failed,
    );
    true
}

pub(crate) fn run() -> eframe::Result<()> {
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
                                Some(store::Effect::Builtin { verb }) => {
                                    format!("builtin:{verb:?}")
                                }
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
