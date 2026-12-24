use crate::{ADD_SIZE, MANAGER_SIZE, build_tray_icon, ipc, log_line, window::*};
use eframe::egui;
use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tray_icon::{
    TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};

#[derive(Clone, Default)]
pub(crate) struct Requests {
    pub(crate) settings: Arc<AtomicBool>,
    pub(crate) help: Arc<AtomicBool>,
    pub(crate) manage: Arc<AtomicBool>,
    pub(crate) new_item: Arc<AtomicBool>,
    pub(crate) paths: Arc<Mutex<Vec<String>>>,
}

pub(crate) fn install(ctx: &egui::Context) -> Result<(TrayIcon, Requests), String> {
    // --- system tray ---
    // Order follows AltRun's own menu (显示 / 快捷项管理 / 配置 / 退出).
    let menu = Menu::new();
    let toggle_item = MenuItem::new("显示 / 隐藏  MxRun", true, None);
    let manage_item = MenuItem::new("快捷项管理…", true, None);
    let new_item = MenuItem::new("新建快捷项…", true, None);
    let settings_item = MenuItem::new("设置", true, None);
    let help_item = MenuItem::new("快捷键速查…", true, None);
    let quit_item = MenuItem::new("退出 MxRun", true, None);
    let _ = menu.append(&toggle_item);
    let _ = menu.append(&manage_item);
    let _ = menu.append(&new_item);
    let _ = menu.append(&settings_item);
    let _ = menu.append(&help_item);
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
    let ctx2 = ctx.clone();
    let toggle_id = toggle_item.id().clone();
    let manage_id = manage_item.id().clone();
    let new_id = new_item.id().clone();
    let settings_id = settings_item.id().clone();
    let help_id = help_item.id().clone();
    let quit_id = quit_item.id().clone();
    let requests = Requests::default();
    let inbox = requests.clone();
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
                    inbox.manage.store(true, Ordering::Relaxed);
                    show_window_sized(&ctx2, Some(MANAGER_SIZE));
                } else if ev.id == new_id {
                    inbox.new_item.store(true, Ordering::Relaxed);
                    show_window_sized(&ctx2, Some(ADD_SIZE));
                } else if ev.id == settings_id {
                    inbox.settings.store(true, Ordering::Relaxed);
                    show_window(&ctx2);
                } else if ev.id == help_id {
                    inbox.help.store(true, Ordering::Relaxed);
                    show_window_sized(&ctx2, Some(crate::SETTINGS_SIZE));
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
                            if let Ok(mut queue) = inbox.paths.lock() {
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
    Ok((tray, requests))
}
