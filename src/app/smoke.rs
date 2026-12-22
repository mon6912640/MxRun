//! Exercise the actual page handlers without registering a hotkey or touching the user's store.
use crate::{
    DEFAULT_HOTKEY, Key, MAX_ROWS, MxRunApp, SourceFilter, Store, egui, install_cjk_font, store,
    unix_now_secs,
};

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
                egui::vec2(880.0, 560.0),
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
    app.settings.visible = true;
    frame(&mut app, None);
    app.settings.visible = false;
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
