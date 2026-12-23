//! Shared application state, startup and cross-page operations.
#[cfg(test)]
mod smoke;
mod state;
use state::*;
mod actions;
mod diagnostics;
mod frame;
mod query;

use crate::file_mode::split_exclusions;
use crate::icons::Icons;
use crate::input::Prefix;
use crate::search::Indexed;
use crate::ui::forms::{AddForm, Prompt, Toast};
use crate::ui::theme::{THEME_KEY, ThemeChoice, install_cjk_font, pal};
use crate::window::{
    anim_ms, applied_size_of, hide_window, main_hwnd, place_for, set_remembered_position,
    stored_position,
};
use crate::{
    ADD_SIZE, ANIM_RISE, Arc, Color32, Config, DEFAULT_HOTKEY, DISCOVERY_KEY, Duration,
    GlobalHotKeyManager, LAUNCHER_SIZE, MANAGER_SIZE, Matcher, Mutex, PENDING_PATHS, SETTINGS_SIZE,
    Store, TrayIcon, current_exe_path, discover, egui, exe_build_stamp, file_card_size, filesearch,
    integrate, log_line, parse_hotkey, repair, silent_start, store, tray,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Where the last discovery run ended up, shared with the UI thread.
#[derive(Default)]
pub(crate) struct DiscoveryState {
    pub(crate) forced: bool,
    /// `None` until a scan finishes.
    output: Option<discover::ScanOutput>,
    /// Set while a scan is running, so a second one is not started.
    pub(crate) running: bool,
}

/// OS resources live for as long as the real desktop application.
pub(crate) struct Desktop {
    pub(crate) hotkeys: GlobalHotKeyManager,
    _tray: TrayIcon,
}

pub(crate) struct MxRunApp {
    pub(crate) files: FilesState,
    pub(crate) settings: SettingsState,
    pub(crate) manager: ManagerState,
    pub(crate) list: ListState,
    pub(crate) store: Store,
    pub(crate) items: Vec<Indexed>,
    /// Shell icons for the rows being drawn: fetched on demand by a worker
    /// thread, cached with a cap (see [`Icons`]).
    pub(crate) icons: Icons,
    matcher: Matcher,
    /// Open parameter prompt (P1-1); replaces the search box while it lives.
    pub(crate) prompt: Option<Prompt>,
    pub(crate) calc_result: Option<String>,
    /// Card opacity, `MXRUN_CARD_ALPHA` (0-255). **Default 255 = opaque**: a
    /// translucent card let the desktop bleed through and made the list tiring
    /// to read (reported 2026-09-19). 235 was the old look.
    card_alpha: u8,
    pub(crate) want_focus: bool,
    centered: bool,
    prev_visible: bool,
    /// When the window was last shown — focus-loss hiding waits out a short
    /// grace period so a failed SetForegroundWindow cannot cause a show/hide
    /// flicker.
    shown_at: Option<std::time::Instant>,
    pub(crate) requests: tray::Requests,
    /// Open add / edit card. Replaces the whole window content while it lives.
    pub(crate) add: Option<AddForm>,
    /// Self-dismissing note (see [`Toast`]).
    pub(crate) toast: Option<Toast>,
    /// First-run question: "shall MxRun join the right-click menu?"
    pub(crate) ask_integration: bool,

    /// Auto-discovery (P0-4): shared with the scan thread.
    pub(crate) discovery: Arc<Mutex<DiscoveryState>>,
    /// Scan once the first frame is on screen; cleared afterwards.
    pub(crate) discovery_pending: Option<bool>, // Some(force)
    pub(crate) repair: Option<repair::Pending>,
    pub(crate) status_note: Option<(std::time::Instant, String)>,
    /// Last discovery outcome, for the settings page.
    pub(crate) discovery_note: String,
    /// The box holds a `=` expression: no list, just a result.
    pub(crate) calc_mode: bool,
    /// The user's theme choice (`theme` in the config table).
    pub(crate) theme: ThemeChoice,
    /// When the current summon animation started (`None` = settled).
    anim: Option<std::time::Instant>,
    /// Animation progress 0..1, and the window offset that goes with it.
    anim_t: f32,
    anim_dy: f32,
    /// One-shot flag for the `MXRUN_SELFTEST_RECTS` bookkeeping.
    logged_drag_rect: bool,
    /// This process was started *by* an add request (right-click → 发送到 while
    /// nothing was running). Only then does the "MxRun is now resident" note
    /// make sense.
    pub(crate) cold_start_add: bool,
    /// The note is shown once per process, not once per queued file.
    pub(crate) add_note_shown: bool,
    /// Window size the app last applied, so it only resizes on a mode change.
    applied_size: [f32; 2],
    pub(crate) hotkey_str: String,
    pub(crate) desktop: Option<Desktop>,
    pub(crate) status: String,
    /// Items whose target no longer exists, as of the last health check. Shown
    /// in the manager as a "失效" tag plus a one-click cleanup.
    pub(crate) broken_count: usize,
    /// Deadline for the silent start's window hunt (see the note in `update`).
    silent_until: Option<std::time::Instant>,

    /// Where `es.exe` / `ae.exe` are; `es.exe` is asked first, `ae.exe` when it
    /// is missing or fails.
    pub(crate) search_tools: filesearch::SearchTools,
    /// Noise-exclusion fragments and whether the filter is on (settings).
    pub(crate) file_exclusions: Vec<String>,
    pub(crate) file_exclusions_on: bool,
    /// One-off log of when the first frame rendered (cold-start breakdown).
    first_frame_logged: bool,
    /// The app mark on the settings page, uploaded the first time that page opens.
    pub(crate) logo: Option<egui::TextureHandle>,
}

impl MxRunApp {
    /// Build the app. Errors are returned as user-facing messages: startup
    /// failures are reported by a dialog in `main`, never by a panic (see the
    /// note on `windows_subsystem` above).
    pub(crate) fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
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
        let manager = GlobalHotKeyManager::new().map_err(|e| format!("无法初始化全局热键：{e}"))?;
        let mut startup_note: Option<String> = None;
        let registered = parse_hotkey(&hotkey_str)
            .map(|hk| manager.register(hk).is_ok())
            .unwrap_or(false);
        log_line(&format!(
            "startup: hotkey={hotkey_str} registered={registered}"
        ));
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

        let (tray, requests) = tray::install(&cc.egui_ctx)?;

        let desktop = Desktop {
            hotkeys: manager,
            _tray: tray,
        };
        let mut app = Self::from_store(
            &cc.egui_ctx,
            store,
            Some((desktop, requests)),
            hotkey_str,
            ask_integration,
        );
        if let Some(note) = startup_note {
            app.status = note;
        }

        // The hotkey thread needs the last position before the first wake.
        set_remembered_position(stored_position(&app.store));
        app.run_startup_checks(cc);
        Ok(app)
    }

    fn from_store(
        ctx: &egui::Context,
        store: Store,
        native: Option<(Desktop, tray::Requests)>,
        hotkey_str: String,
        ask_integration: bool,
    ) -> Self {
        let (desktop, requests) = native.unzip();
        let mut app = Self {
            files: FilesState::default(),
            settings: SettingsState {
                portable: store::is_portable(),
                es_path_edit: store.get_config("es_path").unwrap_or_default().to_string(),
                ae_path_edit: store.get_config("ae_path").unwrap_or_default().to_string(),
                ..Default::default()
            },
            manager: ManagerState::default(),
            list: ListState::default(),
            items: Vec::new(),
            silent_until: None,
            broken_count: 0,
            search_tools: filesearch::SearchTools::discover(
                store.get_config("es_path").as_deref(),
                store.get_config("ae_path").as_deref(),
            ),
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
            icons: Icons::new(ctx),
            matcher: Matcher::new(Config::DEFAULT),
            prompt: None,
            calc_result: None,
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
            requests: requests.unwrap_or_default(),
            add: None,
            toast: None,
            ask_integration,
            discovery: Arc::new(Mutex::new(DiscoveryState::default())),
            // Auto-discovery is on by default (user's call, 2026-09-17); a
            // stored "0" turns it off. The first scan is deferred to the first
            // frame so it can never sit in front of startup.
            discovery_pending: (store.get_config(DISCOVERY_KEY).as_deref() != Some("0"))
                .then_some(false),
            discovery_note: String::new(),
            repair: None,
            status_note: None,
            calc_mode: false,
            anim: None,
            anim_t: 1.0,
            anim_dy: 0.0,
            logged_drag_rect: false,
            cold_start_add: false,
            add_note_shown: false,
            applied_size: LAUNCHER_SIZE,
            status: String::new(),
            first_frame_logged: false,
            logo: None,
            store,
            desktop,
            hotkey_str,
        };
        app.reset_status();
        app.rebuild_index(ctx);
        // Files this launcher opened before: used by `@` mode's ranking and by
        // its "recently opened" list when the query is empty.
        app.files.opened = app.store.file_open_counts();
        app.refresh_search();

        app
    }

    pub(crate) fn reset_status(&mut self) {
        if self.manager.active || self.settings.visible {
            self.status.clear();
            return;
        }
        self.status = format!("{} 呼出 / 隐藏", self.hotkey_str);
    }

    pub(crate) fn show_status_note(&mut self, note: String) {
        if self.manager.active || self.settings.visible {
            self.status.clear();
        } else if self.files.active {
            let query = Prefix::Files.strip(&self.list.input);
            self.status = self.file_status(query);
        } else if self.list.recent_only {
            self.status = "最近列表：只看最近 7 天用过的（再按 Ctrl+L 返回）".to_string();
        } else if self.list.input.contains('#') {
            self.status = format!(
                "输入序号执行对应项（1..{}，0 = 第 10 项）· 再按一次退格可返回搜索",
                self.list.results.len()
            );
        } else {
            self.reset_status();
        }

        self.status_note = Some((
            std::time::Instant::now() + Duration::from_secs(3),
            note,
        ));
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
    pub(crate) fn mode_chip(&self) -> Option<(&'static str, Color32)> {
        if self.calc_mode {
            return Some((Prefix::Calc.label(), pal().ok));
        }
        if self.files.active {
            // Amber, not green: this mode reaches outside the launcher's own list.
            return Some((Prefix::Files.label(), pal().accent));
        }
        if self.list.recent_only {
            return Some(("最近列表", pal().accent));
        }
        if self.list.input.contains('#') {
            return Some((Prefix::RowSelector.label(), pal().accent));
        }
        None
    }

    /// Resize the window when the mode changes (launcher vs the small card).
    /// The hand-off path sizes the window itself before showing it, so this is
    /// usually a no-op — but it is what puts the launcher back to full size
    /// after a right-click add.
    pub(crate) fn apply_window_size(&mut self, ctx: &egui::Context) {
        let want = if self.add.is_some() || self.toast.is_some() || self.ask_integration {
            ADD_SIZE
        } else if self.settings.visible || self.manager.active {
            // SetWindowPos uses physical pixels. Keep the table columns and
            // controls at their logical width under Windows display scaling.
            let size = if self.settings.visible {
                SETTINGS_SIZE
            } else {
                MANAGER_SIZE
            };
            size.map(|v| (v * ctx.pixels_per_point()).round())
        } else if self.files.active {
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
        self.manager.health_job = None;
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
        let selected = if self.manager.active || (self.settings.visible && !self.files.active) {
            self.list
                .results
                .get(self.list.selected)
                .and_then(|r| self.items.get(r.idx))
                .map(|i| i.item.id.clone())
        } else {
            self.selected_launcher_item().map(|item| item.id.clone())
        };
        self.manager.health_job = None;
        let report = discover::apply(&mut self.store, output);
        log_line(&format!("discover: {}", report.summary()));
        self.discovery_note = report.human();
        self.rebuild_index(ctx);

        self.refresh_search();
        if let Some(id) = selected {
            self.select_id(&id);
        }
        if !self.files.active && !self.calc_mode && !self.manager.active {
            self.snapshot_list();
        }
        if report.forced {
            self.icons.invalidate();
            let note = format!(
                "刷新完成 · 新增 {} 项 · 修复 {} 项 · 仍有 {} 项失效",
                report.added, report.repaired, self.broken_count
            );
            if self.settings.visible || self.manager.active {
                self.status = note.clone();
            }
            log_line(&note);
            self.status_note = Some((std::time::Instant::now() + Duration::from_secs(4), note));
        } else if report.added > 0 || report.repaired > 0 {
            self.status = format!(
                "{} · 可在设置里关闭，或在快捷项管理里清理",
                self.discovery_note
            );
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
    pub(crate) fn answer_integration(&mut self, ctx: &egui::Context, yes: bool) {
        self.ask_integration = false;
        integrate::mark_integration_asked();
        if yes {
            let sendto = integrate::install_sendto();
            let menu = integrate::install_shell_menu();
            self.status = match (&sendto, &menu) {
                (Ok(_), Ok(n)) => format!("已加入右键菜单（{n} 处）和「发送到」"),
                (Err(e), _) | (_, Err(e)) => format!("注册失败：{e}"),
            };
            log_line(&format!(
                "integration: first-run answer=yes, status={:?}",
                self.status
            ));
        } else {
            self.status = "好的，随时可以在设置里加入右键菜单".to_string();
            log_line("integration: first-run answer=no");
        }
        self.apply_window_size(ctx);
        self.want_focus = true;
    }
}
