//! Exercise the actual page handlers without registering a hotkey or touching the user's store.
use crate::{
    DEFAULT_HOTKEY, Key, MAX_ROWS, MxRunApp, SourceFilter, Store, egui, install_cjk_font, store,
    unix_now_secs,
};

#[test]
fn expired_status_note_returns_to_the_launcher_hint() {
    let dir = std::env::temp_dir().join(format!(
        "mxrun-status-test-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&dir).unwrap();
    let _cleanup = Scratch(dir.clone());
    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    let render = |app: &mut MxRunApp| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, crate::LAUNCHER_SIZE.into());
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let frame = egui::Frame::new()
            .inner_margin(app.card_margin())
            .stroke((1.0, egui::Color32::GRAY));
        let mut bar = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                bar = app.render_status_bar(ui);
            });
        });
        output.textures_delta.clear();
        // Measure against the card edge, including any leftover bottom margin.
        let center = (bar.top() + screen.bottom()) / 2.0;
        let mut labels = Vec::new();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                let bounds = text.visual_bounding_rect();
                assert!((bounds.center().y - center).abs() <= 1.0, "{bounds:?} vs {center}");
                assert_eq!(text.galley.rows.len(), 1);
                labels.push(text.galley.text().to_owned());
            }
        }
        (bar, labels)
    };

    let message = format!("已复制路径：{}文件.txt", "目录/".repeat(40));
    app.show_status_note(message.clone());
    let (active, labels) = render(&mut app);
    assert_eq!(labels, [message]);
    app.status_note.as_mut().unwrap().0 = std::time::Instant::now();
    let (idle, labels) = render(&mut app);
    assert_eq!(idle, active);
    assert_eq!(labels.len(), 2);
    assert!(labels.iter().any(|label| label.contains("呼出 / 隐藏")));
    assert!(labels.iter().any(|label| label.contains("1-8 直接启动")));
}

#[test]
fn page_switches_keep_commands_and_selection_local() {
    let dir = std::env::temp_dir().join(format!(
        "mxrun-page-test-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    std::fs::create_dir(&dir).unwrap();
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Scratch(dir.clone());
    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let mut store = Store::open_at(dir.clone()).unwrap();
    store::ensure_seed_items(&mut store);
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.search_tools = Default::default();
    let original = app.items.len();
    assert!(original > 0);

    let frame = |app: &mut MxRunApp, key: Option<Key>| {
        let events = key
            .map(|key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .into_iter()
            .collect();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                if app.settings.visible {
                    crate::SETTINGS_SIZE.into()
                } else {
                    crate::MANAGER_SIZE.into()
                },
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            if app.settings.visible {
                app.render_settings(ui);
            } else {
                if app.manager.active {
                    app.handle_manage_keys(&ctx);
                }
                app.render_search(ui, &ctx);
            }
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
    };

    frame(&mut app, None);
    use crate::ui::settings::Page;
    app.open_settings();
    for page in [
        Page::General,
        Page::Appearance,
        Page::Files,
        Page::Discovery,
        Page::Integration,
        Page::Shortcuts,
        Page::About,
    ] {
        app.settings.page = page;
        frame(&mut app, None);
    }
    app.enter_manage(&ctx);
    app.list.input = "cmd".into();
    app.refresh_search();
    app.open_settings();
    assert_eq!(app.settings.page, Page::About);
    app.leave_settings();
    assert!(app.manager.active);
    assert_eq!(app.list.input, "cmd");
    app.leave_manage();
    assert!(app.settings.visible);
    app.leave_settings();
    app.list.recent_only = true;
    app.enter_manage(&ctx);
    assert_eq!(app.list.results.len(), original);
    frame(&mut app, None);
    app.manager.show_deleted = true;
    for key in [Key::Delete, Key::Delete, Key::F2, Key::Enter] {
        frame(&mut app, Some(key));
        assert!(app.add.is_none() && app.list.pending_delete.is_none());
    }
    assert_eq!(app.store.load_items().unwrap().len(), original);
    app.manager.source = Some(SourceFilter::Discovered);
    frame(&mut app, Some(Key::Escape));
    assert!(!app.manager.active && app.list.recent_only);
    app.list.recent_only = false;
    app.refresh_search();
    assert_eq!(app.list.results.len(), original.min(MAX_ROWS));
    app.list.input = "=1+2".into();
    app.refresh_search();
    assert_eq!(app.calc_result.as_deref(), Some("3"));
    app.list.input = "@report".into();
    app.refresh_search();
    assert!(app.files.active && !app.calc_mode);
}

#[test]
fn filtered_cleanup_is_atomic_reversible_and_does_not_block_rediscovery() {
    use crate::{Action, Health, Item};
    let dir = std::env::temp_dir().join(format!(
        "mxrun-cleanup-test-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    std::fs::create_dir(&dir).unwrap();
    let ctx = egui::Context::default();
    let store = Store::open_at(dir.clone()).unwrap();
    let broken = |id: &str| {
        let mut item = Item {
            id: id.into(),
            title: id.into(),
            health: Health::Broken,
            actions: vec![Action::open(format!("D:/fixtures/{id}/gone.exe"))],
            ..Default::default()
        };
        item.source.provider = "manual".into();
        item.source.external_id = id.into();
        item
    };
    let one = broken("first");
    let two = broken("second");
    store.upsert_item(&one).unwrap();
    store.upsert_item(&two).unwrap();
    store.bump_frecency(&one.id);
    store.bump_param(&one.id, "arg");
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.enter_manage(&ctx);
    app.manager.broken_only = true;
    app.manager.sort = Some((crate::ui::manager::Column::Title, true));
    app.refresh_search();
    assert_eq!(app.items[app.list.results[0].idx].item.id, "second");
    let mut stale = two.clone();
    stale.title = "changed".into();
    assert!(app.store.clean_broken(&[one.clone(), stale]).is_err());
    assert!(app.store.load_items().unwrap().contains(&one));
    assert!(app.store.deleted_sources().is_empty());
    app.list.input = "/FIXTURES/first/".into();
    app.refresh_search();
    let filtered: Vec<_> = app
        .list
        .results
        .iter()
        .map(|r| app.items[r.idx].item.clone())
        .collect();
    assert_eq!(filtered, vec![one.clone()]);
    app.store.clean_broken(&filtered).unwrap();
    assert!(!app.store.is_deleted("manual", "first"));
    assert!(app.store.load_items().unwrap().contains(&two));
    let deleted = app.store.deleted_sources();
    assert_eq!(deleted.len(), 1);
    let row = &deleted[0];
    assert!(
        app.store
            .restore_deleted(&row.provider, &row.external_id)
            .unwrap()
    );
    assert!(app.store.load_items().unwrap().contains(&one));
    assert_eq!(app.store.get_frecency(&one.id).count, 1);
    assert_eq!(app.store.param_history(&one.id, 1)[0].0, "arg");
    app.store.clean_broken(&filtered).unwrap();
    let mut fresh = one.clone();
    fresh.title = "new".into();
    app.store.upsert_item(&fresh).unwrap();
    assert!(
        app.store
            .restore_deleted(&row.provider, &row.external_id)
            .is_err()
    );
    assert!(app.store.load_items().unwrap().contains(&fresh));
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn discovery_row_stays_still_on_hover_and_during_scan() {
    use crate::ui::{settings::Page, theme::apply_card_style};
    let dir = std::env::temp_dir().join(format!(
        "mxrun-discovery-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.open_settings();
    app.settings.page = Page::Discovery;
    app.broken_count = 3;
    app.discovery_note =
        "已扫描快捷方式：没有新应用（这次检查了 2 个快捷方式，149 个没变化，用时 587ms）".into();
    for scale in [1., 1.25, 1.5] {
        ctx.set_pixels_per_point(scale);
        let mut frame = |x, busy: bool| {
            app.discovery_pending = busy.then_some(true);
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    crate::SETTINGS_SIZE.into(),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(x, 173.))],
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                apply_card_style(&ctx);
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().stroke((1., egui::Color32::WHITE)))
                    .show(ui, |ui| app.render_settings(ui));
            });
            out.textures_delta.clear();
            let text_pos = |prefix: &str| {
                out.shapes
                    .iter()
                    .find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text().starts_with(prefix) => Some(t.pos),
                        _ => None,
                    })
                    .unwrap()
            };
            (
                text_pos("扫描"),
                text_pos("已扫描快捷方式"),
                text_pos("按真实路径"),
            )
        };
        frame(50., false);
        let idle = frame(50., false);
        for x in [220., 255., 255., 255., 275., 493., 764., 50.] {
            assert_eq!(frame(x, false), idle, "scale={scale}, pointer x={x}");
        }
        let scanning = frame(220., true);
        assert_eq!(scanning.1, idle.1);
        assert_eq!(scanning.2, idle.2);
    }
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn launcher_title_actions_restore_search_selection_and_focus() {
    use egui::{Event, Modifiers, PointerButton, pos2};
    let dir = std::env::temp_dir().join(format!(
        "mxrun-title-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.search_tools = Default::default();
    for title in ["Nav Alpha", "Nav Beta"] {
        app.store
            .upsert_item(&crate::Item {
                id: title.into(),
                title: title.into(),
                actions: vec![crate::Action::open("calc.exe")],
                ..Default::default()
            })
            .unwrap();
    }
    app.rebuild_index(&ctx);
    app.list.input = "nav".into();
    app.refresh_search();
    assert!(app.list.results.len() > 1);
    app.list.selected = 1;
    let selected = app.selected_launcher_item().unwrap().id.clone();
    app.want_focus = true;
    let frame = |app: &mut MxRunApp, events: Vec<Event>| {
        let size = if app.settings.visible {
            crate::SETTINGS_SIZE
        } else if app.manager.active {
            crate::MANAGER_SIZE
        } else {
            crate::LAUNCHER_SIZE
        };
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let settings = app.settings.visible;
            let manager = app.manager.active;
            let consumed = if settings {
                app.handle_settings_keys(&ctx)
            } else if manager {
                app.handle_manage_keys(&ctx)
            } else {
                app.launcher_navigation(&ctx)
            };
            if consumed {
                return;
            }
            let panel = egui::Frame::new()
                .stroke((1., egui::Color32::WHITE))
                .inner_margin(if manager || settings { 0 } else { 18 });
            egui::CentralPanel::default().frame(panel).show(ui, |ui| {
                if settings {
                    app.render_settings(ui);
                } else {
                    app.render_search(ui, &ctx);
                }
            });
        });
        out.textures_delta.clear();
    };
    let key = |key, modifiers| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    };
    frame(&mut app, vec![]);
    let focus = ctx.memory(|m| m.focused()).unwrap();
    for (key_code, x, manager) in [(Key::M, 614., true), (Key::Comma, 647., false)] {
        for mouse in [true, false] {
            if mouse {
                let pos = pos2(x, 26.);
                for pressed in [true, false] {
                    frame(
                        &mut app,
                        vec![
                            Event::PointerMoved(pos),
                            Event::PointerButton {
                                pos,
                                button: PointerButton::Primary,
                                pressed,
                                modifiers: Modifiers::NONE,
                            },
                        ],
                    );
                }
            } else {
                frame(&mut app, vec![key(key_code, Modifiers::CTRL)]);
            }
            assert_eq!(app.manager.active, manager);
            assert_eq!(app.settings.visible, !manager);
            frame(&mut app, vec![]);
            if manager {
                assert!(app.list.input.is_empty());
                app.list.input = "cmd".into();
                app.refresh_search();
            }
            frame(&mut app, vec![key(Key::Escape, Modifiers::NONE)]);
            frame(&mut app, vec![]);
            assert!(!app.manager.active && !app.settings.visible);
            assert_eq!(app.list.input, "nav");
            assert_eq!(app.selected_launcher_item().unwrap().id, selected);
            assert_eq!(ctx.memory(|m| m.focused()), Some(focus));
        }
    }
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn virtual_rows_follow_keyboard_and_escape_cancels_cleanup() {
    use crate::{Action, Health, Item, ui::manager::Dialog};
    let dir = std::env::temp_dir().join(format!(
        "mxrun-scroll-test-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let items: Vec<_> = (0..500)
        .map(|n| Item {
            id: format!("row-{n}"),
            title: format!("test-row-{n:03}"),
            health: Health::Broken,
            actions: vec![Action::open(format!("D:/absent/{n}.exe"))],
            ..Default::default()
        })
        .collect();
    store.save_items(&items);
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.enter_manage(&ctx);
    app.manager.broken_only = true;
    app.refresh_search();
    let frame = |app: &mut MxRunApp, key: Option<Key>| {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::MANAGER_SIZE.into(),
            )),
            ..Default::default()
        };
        if let Some(key) = key {
            raw.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut out = ctx.run_ui(raw, |ui| {
            app.handle_manage_keys(&ctx);
            app.render_manager(ui);
        });
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with("test-row-") => {
                    Some(t.galley.text().to_owned())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let first = frame(&mut app, None);
    assert!(first.len() < 10 && first.contains(&"test-row-000".to_string()));
    app.list.selected = 498;
    assert!(frame(&mut app, Some(Key::ArrowDown)).contains(&"test-row-499".to_string()));
    app.list.selected = 1;
    assert!(frame(&mut app, Some(Key::ArrowUp)).contains(&"test-row-000".to_string()));
    app.manager.dialog = Some(Dialog::Clean(items[..2].to_vec()));
    frame(&mut app, None);
    frame(&mut app, Some(Key::Escape));
    assert!(app.manager.active && app.manager.dialog.is_none());
    assert!(app.store.deleted_sources().is_empty());
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}


/// Prefilled keyword is selected once on open (typing replaces it immediately),
/// and never re-selected when focus leaves the box and comes back via Tab.
#[test]
fn add_card_selects_prefilled_keyword_once() {
    use crate::ui::forms::AddForm;
    use egui::Event;

    let dir = std::env::temp_dir().join(format!(
        "mxrun-add-select-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&dir).unwrap();
    let _cleanup = Scratch(dir.clone());

    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.search_tools = Default::default();
    app.add = Some(AddForm::from_path(
        r"C:\Tools\SnowShot\snow_shot.exe",
        vec![],
    ));
    assert_eq!(app.add.as_ref().unwrap().keyword, "snow_shot");

    let frame = |app: &mut MxRunApp, events: Vec<Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::ADD_SIZE.into(),
            )),
            events,
            ..Default::default()
        };
        let margin = app.card_margin();
        let mut out = ctx.run_ui(raw, |ui| {
            let consumed = app.handle_add_keys(&ctx);
            if consumed {
                return;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().inner_margin(margin))
                .show(ui, |ui| {
                    app.render_search(ui, &ctx);
                });
        });
        out.textures_delta.clear();
        out.shapes
    };

    // Frame 1: keyword is focused and its whole prefilled text is selected.
    let shapes = frame(&mut app, vec![]);
    let keyword_id = ctx.memory(|m| m.focused()).expect("keyword focused");
    let state = egui::TextEdit::load_state(&ctx, keyword_id).expect("text edit state");
    let range = state.cursor.char_range().expect("selection set").as_sorted_char_range();
    assert_eq!((range.start.0, range.end.0), (0, 9));

    // The three captions render on one line each, inside the card, above buttons.
    let text_rect = |needle: &str| {
        shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == needle => {
                    Some(egui::Rect::from_min_size(t.pos, t.galley.size()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing caption {needle:?}"))
    };
    let buttons_top = text_rect("取消").top().min(text_rect("添加").top());
    for caption in [
        "用来搜它的暗号，权重最高；与已有快捷项重名时会提示覆盖",
        "列表里显示的名字，也能被搜到；留空自动填关键字",
        "回车实际运行的程序或命令（可带启动参数），不参与主界面搜索",
    ] {
        let r = text_rect(caption);
        assert!(r.height() < 20.0, "caption wrapped onto two lines: {caption}");
        assert!(r.right() <= crate::ADD_SIZE[0] - 18.0, "caption overflows right edge");
        assert!(r.bottom() < buttons_top, "caption overlaps bottom buttons");
    }

    // Left labels render on one line, left of the caption column, aligned with
    // the input box (not centred between input and caption).
    for (label, caption, min_w) in [
        (
            "关键字",
            "用来搜它的暗号，权重最高；与已有快捷项重名时会提示覆盖",
            36.0,
        ),
        ("名称", "列表里显示的名字，也能被搜到；留空自动填关键字", 24.0),
        (
            "命令行",
            "回车实际运行的程序或命令（可带启动参数），不参与主界面搜索",
            36.0,
        ),
    ] {
        let r = text_rect(label);
        let cap = text_rect(caption);
        assert!(r.width() >= min_w, "label squeezed narrow: {label} ({r:?})");
        assert!(r.height() < 22.0, "label wrapped vertically: {label} ({r:?})");
        assert!(r.right() <= cap.left() - 4.0, "label overlaps input column");
        let dy = cap.center().y - r.center().y;
        assert!(
            (21.0..=30.0).contains(&dy),
            "label not aligned with input box for {label}: dy={dy:.1}"
        );
    }

    // All three input boxes share the exact same left and right x coordinates.
    let mut input_rects: Vec<egui::Rect> = shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect.width() > 300.0 && r.rect.height() < 40.0 => {
                Some(r.rect)
            }
            _ => None,
        })
        .collect();
    input_rects.sort_by(|a, b| a.top().total_cmp(&b.top()));
    assert_eq!(input_rects.len(), 3, "expected 3 input frames: {input_rects:?}");
    for r in &input_rects[1..] {
        assert!((r.left() - input_rects[0].left()).abs() < 0.01, "input left edges misaligned: {input_rects:?}");
        assert!((r.right() - input_rects[0].right()).abs() < 0.01, "input right edges misaligned: {input_rects:?}");
    }

    // Primary button is large and filled with the accent colour.
    assert!(
        shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Rect(r) if r.rect.width() >= 104.0 && r.rect.height() >= 32.0
                && r.fill == crate::ui::theme::pal().accent)),
        "accent primary button of expected size missing"
    );

    // Frame 2: typing immediately replaces the whole keyword.
    frame(&mut app, vec![Event::Text("sns".into())]);
    assert_eq!(app.add.as_ref().unwrap().keyword, "sns");
    assert_eq!(app.add.as_ref().unwrap().title, "snow_shot");

    // Frames 3-4: focus leaves the keyword box and later comes back to it.
    ctx.memory_mut(|m| m.surrender_focus(keyword_id));
    frame(&mut app, vec![]);
    assert_ne!(ctx.memory(|m| m.focused()), Some(keyword_id));
    ctx.memory_mut(|m| m.request_focus(keyword_id));
    frame(&mut app, vec![]);
    assert_eq!(ctx.memory(|m| m.focused()), Some(keyword_id));

    // Frame 5: typing after returning must NOT overwrite the whole keyword.
    frame(&mut app, vec![Event::Text("2".into())]);
    assert_eq!(app.add.as_ref().unwrap().keyword.chars().count(), 4);
}


/// Idle status bar promotes bare digits (empty vs non-empty box) without a
/// tooltip, and the search box placeholder advertises bare-digit launch. The
/// tail strings of both hints must survive without elision/truncation.
#[test]
fn bare_digit_hints_render_without_truncation() {
    let dir = std::env::temp_dir().join(format!(
        "mxrun-digit-hint-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&dir).unwrap();
    let _cleanup = Scratch(dir.clone());

    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.search_tools = Default::default();
    for name in ["Alpha", "Beta"] {
        app.store
            .upsert_item(&crate::Item {
                id: name.into(),
                title: name.into(),
                actions: vec![crate::Action::open("calc.exe")],
                ..Default::default()
            })
            .unwrap();
    }
    app.rebuild_index(&ctx);

    let frame_texts = |app: &mut MxRunApp| {
        app.reset_status();
        app.status_note = None;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::LAUNCHER_SIZE.into(),
            )),
            ..Default::default()
        };
        let margin = app.card_margin();
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().inner_margin(margin))
                .show(ui, |ui| {
                    app.render_search(ui, &ctx);
                });
        });
        out.textures_delta.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    app.list.input.clear();
    app.refresh_search();
    let empty = frame_texts(&mut app);
    assert!(
        empty.iter().any(|t| t.contains("搜索应用、拼音，或直接按 1-8 启动…")),
        "placeholder missing: {empty:?}"
    );
    assert!(
        empty.iter().any(|t| t.contains("1-8 直接启动") && t.contains("F5 刷新")),
        "empty status hint missing or truncated: {empty:?}"
    );

    app.list.input = "al".into();
    app.refresh_search();
    let typed = frame_texts(&mut app);
    assert!(
        typed.iter().any(|t| t.contains("Enter 执行") && t.ends_with("#N 指定序号")),
        "typed status hint missing or truncated: {typed:?}"
    );
    assert!(
        !typed.iter().any(|t| t.contains("1-8 直接启动")),
        "empty hint leaked into typed state: {typed:?}"
    );
}


/// Cheat sheet opens via `open_help`, renders all four groups inside the
/// settings card without overflowing, and Esc returns to the launcher.
#[test]
fn help_page_renders_and_esc_returns() {
    use crate::ui::settings::Page;
    use egui::Event;

    let dir = std::env::temp_dir().join(format!(
        "mxrun-help-{}-{}",
        std::process::id(),
        unix_now_secs()
    ));
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    std::fs::create_dir(&dir).unwrap();
    let _cleanup = Scratch(dir.clone());

    let ctx = egui::Context::default();
    install_cjk_font(&ctx);
    let store = Store::open_at(dir.clone()).unwrap();
    let mut app = MxRunApp::from_store(&ctx, store, None, DEFAULT_HOTKEY.into(), false);
    app.search_tools = Default::default();
    app.list.input = "keep-me".into();
    app.open_help();
    assert!(app.settings.visible && app.settings.page == Page::Shortcuts);

    let render = |app: &mut MxRunApp, events: Vec<Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                crate::SETTINGS_SIZE.into(),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = app.handle_settings_keys(&ctx);
            egui::CentralPanel::default().show(ui, |ui| {
                app.render_settings(ui);
            });
        });
        out.textures_delta.clear();
        out.shapes
    };

    let shapes = render(&mut app, vec![]);
    let mut owned: Vec<(String, egui::Rect)> = Vec::new();
    for s in &shapes {
        if let egui::Shape::Text(t) = &s.shape {
            owned.push((
                t.galley.text().to_owned(),
                egui::Rect::from_min_size(t.pos, t.galley.size()),
            ));
        }
    }
    for title in ["数字选行", "常用按键", "列表与窗口", "模式与文件搜索"] {
        assert!(
            owned.iter().any(|(txt, _)| txt == title),
            "missing cheat group {title}: {owned:?}"
        );
    }
    for needle in ["空框 1-8", "Ctrl/Alt+数字", "Ctrl+S", "Ctrl+F"] {
        assert!(
            owned.iter().any(|(txt, _)| txt.contains(needle)),
            "missing cheat row {needle}"
        );
    }
    // Footnotes and descriptions must not overflow the content area width or
    // drop below the card bottom (would mean a scrollbar / clipping).
    for (txt, r) in &owned {
        if txt.contains("F5：") || txt.contains("只输 @：") {
            assert!(
                r.bottom() <= crate::SETTINGS_SIZE[1] - 6.0 && r.right() <= 784.0,
                "footnote overflows card or viewport: {txt} ({r:?})"
            );
        }
        if txt.contains("原词无数字") || txt.contains("Ctrl+Enter") {
            assert!(
                r.right() <= 784.0,
                "description overflows content width: {txt} ({r:?})"
            );
        }
    }
    let _ = render(
        &mut app,
        vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(!app.settings.visible, "Esc did not close help page");
    assert_eq!(app.list.input, "keep-me", "help page clobbered search query");
}
