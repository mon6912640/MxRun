use crate::{egui, Store, log_line, foreground_report, exec, ANIM_MS_DEFAULT};
use std::sync::atomic::{AtomicBool, Ordering};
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
    HWND, LPARAM, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};

use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);
pub(crate) static HIDE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MAIN_HWND: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

// --- E1a wake-latency probe (temporary instrumentation) ---
//
// A launcher's real hot path is "hidden -> visible", not cold start: the user
// presses the hotkey dozens of times a day. This measures how long that takes,
// from the moment we decide to show the window to the first frame egui
// actually renders — i.e. how long eframe takes to wake from its sleep.
pub(crate) static PROC_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
pub(crate) static WAKE_T0_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Microseconds since the process started. `main` anchors the clock so both the
/// wake probe and the icon timings share one origin (lazily initialising it here
/// would make whichever caller ran first read 0).
pub(crate) fn us_since_start() -> u64 {
    PROC_START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

pub(crate) fn window_visible() -> bool {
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
pub(crate) fn main_hwnd() -> Option<HWND> {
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

pub(crate) fn show_window(ctx: &egui::Context) {
    show_window_sized(ctx, None);
}

/// Show the window, optionally at a given size.
///
/// The size matters for the hand-off path: the add card must be small from its
/// very first frame. The window's own size is otherwise owned by the app (see
/// `MxRunApp::apply_window_size`), which is why `None` keeps it untouched.
pub(crate) fn show_window_sized(ctx: &egui::Context, size: Option<[f32; 2]>) {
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
pub(crate) fn force_foreground(hwnd: HWND) {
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

pub(crate) fn remembered_position() -> Option<(i32, i32)> {
    WINDOW_POS.lock().ok().and_then(|p| *p)
}

pub(crate) fn set_remembered_position(pos: Option<(i32, i32)>) {
    if let Ok(mut slot) = WINDOW_POS.lock() {
        *slot = pos;
    }
}

/// The stored position (AltRun's `WinTop`/`WinLeft`), read from the config.
pub(crate) fn stored_position(store: &Store) -> Option<(i32, i32)> {
    let x = store.get_config("win_x")?.parse::<i32>().ok()?;
    let y = store.get_config("win_y")?.parse::<i32>().ok()?;
    Some((x, y))
}

/// Where a window of this size should go: the remembered spot if there is one,
/// otherwise centred at 1/3 height. Always clamped into the screen, so a
/// remembered position from a monitor that is no longer attached cannot leave
/// the card invisible.
pub(crate) fn place_for(size: [f32; 2]) -> (i32, i32) {
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let (w, h) = (size[0] as i32, size[1] as i32);
    match remembered_position() {
        Some((x, y)) => (x.clamp(0, (sw - w).max(0)), y.clamp(0, (sh - h).max(0))),
        None => ((sw - w) / 2, (sh - h) / 3),
    }
}

/// Where the card is right now, straight from the window manager.
pub(crate) fn current_position() -> Option<(i32, i32)> {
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
pub(crate) fn drag_window(hwnd: HWND) {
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

pub(crate) fn hide_window(_ctx: &egui::Context) {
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
pub(crate) fn apply_backdrop(hwnd: HWND, mode: &str) {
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
pub(crate) static DWM_ROUNDED: AtomicBool = AtomicBool::new(false);

/// Our own corner radius.
///
/// **Deliberately the same as Win11's `DWMWCP_ROUND`** (8px): the two arcs then
/// coincide instead of leaving a crescent of desktop between them — which is
/// exactly what "the wallpaper bleeds into the corner" was (user, 2026-09-19).
/// Painting it even when DWM is doing the clipping also means we cannot end up
/// with square corners if DWM decides not to round a transparent window.
pub(crate) const CARD_RADIUS: u8 = 8;

/// Ask DWM for its own rounded corners (Win11 22H2+) and remember the answer.
///
/// On Win11 this is also what gets the window its drop shadow (which a
/// PrintWindow capture cannot show, so it needs a human eye).
///
/// `MXRUN_ROUND=0` turns it off (the corners then come from `CARD_RADIUS`).
pub(crate) fn apply_round_corners(hwnd: HWND) {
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
pub(crate) fn anim_ms() -> f32 {
    std::env::var("MXRUN_ANIM_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(ANIM_MS_DEFAULT)
}

/// The window's current size in points — used to re-place it during the rise.
pub(crate) fn applied_size_of(hwnd: HWND) -> [f32; 2] {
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
pub(crate) static FOCUS_EVER_HELD: AtomicBool = AtomicBool::new(false);

pub(crate) fn foreground_is_ours() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return true; // no foreground window mid-switch: don't misread it as a blur
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    pid == std::process::id()
}

pub(crate) fn toggle_window(ctx: &egui::Context) {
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
pub(crate) static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn close_window() {
    QUITTING.store(true, Ordering::Relaxed);
    if let Some(hwnd) = main_hwnd() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Is any of this process's top-level windows on screen right now?
///
/// Asks Windows by **enumerating windows**, not by looking up "the main window":
/// started with `--tray`, this process owns ten top-level windows (nine helpers
/// plus the card), and the class/title lookup behind [`main_hwnd`] was pointing at
/// a hidden helper — so both the hide and the check were aimed at the wrong window
/// (measured 2026-09-19: `visible_after=false` in the log while an enumeration
/// showed `class=W visible=True`).
pub(crate) fn window_on_screen() -> bool {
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
pub(crate) fn hide_all_our_windows() {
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
