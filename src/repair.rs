//! Resolve broken Start Menu entries on a worker. Only the UI thread writes
//! to redb or starts a process, after validating that the request is current.
use crate::{Effect, HIDE_EPOCH, Health, Item, MxRunApp, Prompt, discover, integrate};
use eframe::egui;
use std::{
    path::Path,
    sync::{atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

pub fn custom_key(id: &str) -> String {
    format!("manual-command:{id}")
}

// Old databases have no edit flag. Require the same executable and the same
// installation tree after removing version directories (e.g. app-1.2.3).
fn install_path(path: &Path) -> Option<Vec<String>> {
    if !path.is_absolute()
        || path.to_str()?.starts_with(r"\\")
        || !path.extension()?.eq_ignore_ascii_case("exe")
    {
        return None;
    }
    let stem = path.file_stem()?.to_str()?.to_lowercase();
    let mut dirs = path.parent()?.iter().peekable();
    let mut parts = Vec::new();
    while let Some(part) = dirs.next() {
        let part = part.to_str()?.to_lowercase();
        if part == ".." {
            return None;
        }
        // Some installers add a directory named <exe stem><dotted version>
        // directly above the executable. Keep every other directory intact.
        let v = part
            .strip_prefix("app-")
            .or_else(|| part.strip_prefix('v'))
            .or_else(|| {
                part.strip_prefix(&stem)
                    .filter(|v| dirs.peek().is_none() && v.contains('.'))
            })
            .unwrap_or(&part);
        if !v.is_empty()
            && v.split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        parts.push(part);
    }
    parts.push(path.file_name()?.to_str()?.to_lowercase());
    (parts.len() >= 4).then_some(parts)
}

/// The original shortcut is the only source of a replacement. Never search
/// by filename or adopt a new command-line tail.
fn replacement(item: &Item, roots: &[std::path::PathBuf]) -> Option<Item> {
    if !discover::is_shortcut_provider(&item.source.provider) {
        return None;
    }
    let link = Path::new(&item.source.external_id);
    if !link.extension()?.eq_ignore_ascii_case("lnk")
        || !roots
            .iter()
            .any(|root| link.starts_with(root.to_string_lossy().to_lowercase()))
        || link
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let cmd = crate::action_command(item.default_action()?)?;
    let lower = cmd.to_ascii_lowercase();
    let end = lower.match_indices(".exe").find_map(|(i, _)| {
        let tail = &cmd[i + 4..];
        (tail.is_empty() || tail.starts_with(['"', ' '])).then_some(i + 4)
    })?;
    let old = Path::new(cmd[..end].trim_start_matches('"'));
    if !matches!(old.try_exists(), Ok(false)) {
        return None;
    }
    let key = install_path(old)?;
    let next = integrate::resolve_lnk(link)?;
    if install_path(&next)? != key || !next.is_file() || discover::is_system_tool(&next) {
        return None;
    }
    let mut fixed = item.clone();
    let command = match &mut fixed.actions.first_mut()?.effect {
        Effect::Open { target } => target,
        Effect::Run { line } => line,
        _ => return None,
    };
    command.replace_range(usize::from(cmd.starts_with('"'))..end, next.to_str()?);
    // A shortcut's "start in" is commonly the version directory too. Keep
    // custom directories, never adopt an unrelated working directory.
    if let Some(dir) = &item.working_dir
        && old
            .parent()?
            .to_str()?
            .eq_ignore_ascii_case(dir.trim_end_matches(['\\', '/']))
    {
        fixed.working_dir = Some(next.parent()?.to_str()?.to_owned());
    }
    fixed.health = Health::Ok;
    Some(fixed)
}

pub fn check(item: &Item, roots: &[std::path::PathBuf]) -> Item {
    let health = crate::health_of(item);
    if health == Health::Broken
        && let Some(fixed) = replacement(item, roots)
    {
        return fixed;
    }
    Item {
        health,
        ..item.clone()
    }
}

pub struct Pending {
    original: Item,
    query: String,
    epoch: u64,
    since: Instant,
    answer: mpsc::Receiver<Item>,
    why: String,
    prompt: Option<Prompt>,
}

impl Pending {
    fn current(&self, query: &str, selected: Option<&Item>, epoch: u64) -> bool {
        self.epoch == epoch
            && self.query == query
            && selected.is_some_and(|row| row == &self.original)
    }
}

impl MxRunApp {
    pub(super) fn repairing_id(&self) -> Option<&str> {
        self.repair.as_ref().map(|p| p.original.id.as_str())
    }

    pub(super) fn selected_launcher_item(&self) -> Option<&Item> {
        if self.files.active
            || self.calc_mode
            || self.manager.active
            || self.add.is_some()
            || self.prompt.is_some()
            || self.settings.visible
            || self.ask_integration
            || self.toast.is_some()
        {
            return None;
        }
        self.items
            .get(self.list.results.get(self.list.selected)?.idx)
            .map(|r| &r.item)
    }

    pub(super) fn select_id(&mut self, id: &str) {
        if let Some(row) = self.list
            .results
            .iter()
            .position(|r| self.items.get(r.idx).is_some_and(|i| i.item.id == id))
        {
            self.list.selected = row;
            self.list.scroll_selected = true;
        }
    }

    pub(super) fn start_repair(
        &mut self,
        ctx: &egui::Context,
        item: Item,
        prompt: Option<Prompt>,
        why: String,
    ) {
        let (tx, answer) = mpsc::channel();
        let original = item.clone();
        let ctx = ctx.clone();
        self.select_id(&item.id);
        self.want_focus = true;
        self.list.pending_delete = None;
        self.status_note = None;
        self.repair = Some(Pending {
            original,
            answer,
            prompt,
            why,
            since: Instant::now(),
            epoch: HIDE_EPOCH.load(Ordering::Relaxed),
            query: self.list.input.clone(),
        });
        ctx.request_repaint_after(Duration::from_millis(200));
        ctx.request_repaint();
        std::thread::spawn(move || {
            let result = check(&item, &discover::shortcut_roots());
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub(super) fn repairing(&self, id: &str) -> bool {
        self.repair
            .as_ref()
            .is_some_and(|p| p.original.id == id && p.since.elapsed() >= Duration::from_millis(200))
    }

    // Run *after* the keyboard, text edit and row clicks, including on a
    // frame on which both the worker reply and a change of mind arrived.
    pub(super) fn poll_repair(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.repair.take() else {
            return;
        };
        if !pending.current(
            &self.list.input,
            self.selected_launcher_item(),
            HIDE_EPOCH.load(Ordering::Relaxed),
        ) || !crate::window_visible()
            || !crate::foreground_is_ours()
            || ctx.any_popup_open()
        {
            crate::log_line("repair: cancelled");
            return;
        }
        let mut result = match pending.answer.try_recv() {
            Ok(row) => row,
            Err(mpsc::TryRecvError::Empty) => {
                self.repair = Some(pending);
                return;
            }
            Err(_) => {
                self.status = pending.why;
                ctx.request_repaint();
                return;
            }
        };
        ctx.request_repaint();
        let old = pending.original;
        let idx = self.list.results[self.list.selected].idx;
        if result.actions != old.actions && self.store.meta(&custom_key(&old.id)).is_some() {
            result = Item {
                health: Health::Broken,
                ..old.clone()
            };
        }
        let fixed = result.actions != old.actions;
        if !fixed && result.health != Health::Broken {
            self.status = format!("执行失败：{} —— {}", old.title, pending.why);
            self.prompt = pending.prompt;
            self.want_focus = true;
            return;
        }
        if result != old
            && let Err(err) = self.store.upsert_item(&result)
        {
            self.status = format!("无法保存修复结果：{err}");
            return;
        }
        self.items[idx].item = result.clone();
        if !fixed {
            crate::log_line(&format!("repair: no replacement for {}", old.title));
            self.reset_status();
            return;
        }
        crate::log_line(&format!("repair: updated {}", old.title));
        if pending.epoch != HIDE_EPOCH.load(Ordering::Relaxed) || !crate::foreground_is_ours() {
            return;
        }
        self.launch_item(ctx, result, pending.prompt, true);
    }
}

pub(super) fn action_bar(
    ui: &mut egui::Ui,
    status: &str,
    scanning: bool,
    confirm: bool,
) -> Option<egui::Key> {
    use egui::{Key, RichText};
    let mut action = None;
    ui.horizontal_centered(|ui| {
        ui.label(
            RichText::new(status)
                .size(12.0)
                .color(crate::pal().text_dim),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let delete = if confirm { "确认删除" } else { "删除" };
            if ui
                .small_button(RichText::new(delete).color(crate::pal().danger))
                .clicked()
            {
                action = Some(Key::Delete);
            }
            if ui.small_button("F2 编辑").clicked() {
                action = Some(Key::F2);
            }
            if ui
                .add_enabled(!scanning, egui::Button::new("F5 重新查找").small())
                .clicked()
            {
                action = Some(Key::F5);
            }
        });
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Action, Source, Store};
    use std::{fs, path::PathBuf};

    struct Fixture {
        root: PathBuf,
        old: Item,
        next: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "mxrun-repair-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let previous = root.join(r"Music Player\21.30\Player.exe");
            let next = root.join(r"Music Player\21.31\Player.exe");
            let link = root.join("音乐.lnk");
            fs::create_dir_all(next.parent().unwrap()).unwrap();
            fs::write(&next, b"test only").unwrap();
            integrate::create_lnk(&next, &link, None).unwrap();
            let old = Item {
                id: "startmenu:music".into(),
                source: Source {
                    provider: discover::PROVIDER.into(),
                    external_id: link.to_string_lossy().to_lowercase(),
                },
                title: "我的音乐".into(),
                keywords: vec!["qqyy".into(), "yy".into()],
                working_dir: Some(previous.parent().unwrap().to_string_lossy().into()),
                actions: vec![Action::open(previous.to_string_lossy())],
                ..Default::default()
            };
            Self { root, old, next }
        }

        fn scan(&self) -> discover::ScanOutput {
            let updated = check(&self.old, std::slice::from_ref(&self.root));
            assert_eq!(updated.health, Health::Ok);
            assert_eq!(updated.icon_target(), self.next.to_str());
            assert_eq!(
                updated.working_dir.as_deref(),
                self.next.parent().unwrap().to_str()
            );
            let mut out = discover::ScanOutput::default();
            out.changes.push((self.old.clone(), updated));
            out
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Windows can keep the short-lived test executable locked until
            // the child exits, even after CreateProcessW succeeded.
            for _ in 0..50 {
                if fs::remove_dir_all(&self.root).is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn missing_exe_is_not_resolved_by_a_shorter_directory() {
        let mut f = Fixture::new();
        fs::create_dir(f.root.join("Program Files")).unwrap();
        let old = f.root.join(r"Program Files (x86)\Vendor\Player\Player.exe");
        f.old.actions = vec![Action::open(old.to_string_lossy())];
        assert_eq!(crate::health_of(&f.old), Health::Broken);
        assert!(!crate::head_token_resolves(&format!(
            "{} --play",
            old.display()
        )));
        f.old.actions = vec![Action::open(f.root.join("Program Files").to_string_lossy())];
        assert_eq!(crate::health_of(&f.old), Health::Ok);
    }

    #[test]
    fn upgrade_can_introduce_an_app_named_version_folder() {
        let mut f = Fixture::new();
        let dir = f.root.join(r"Program Files (x86)\Vendor\Player");
        let old = dir.join("Player.exe");
        f.next = dir.join(r"Player2292.00.57.56\Player.exe");
        fs::create_dir_all(f.next.parent().unwrap()).unwrap();
        fs::write(&f.next, b"test only").unwrap();
        integrate::create_lnk(&f.next, &f.root.join("音乐.lnk"), None).unwrap();
        f.old.actions = vec![Action::open(old.to_string_lossy())];
        f.old.working_dir = None;
        let fixed = check(&f.old, std::slice::from_ref(&f.root));
        assert_eq!(fixed.icon_target(), f.next.to_str());
        assert_eq!(fixed.health, Health::Ok);
        for different in [
            r"Other2292.00\Player.exe",
            r"PlayerBeta\Player.exe",
            r"Player2292.00\Other.exe",
            r"Other\Player2292.00\Player.exe",
        ] {
            assert_ne!(install_path(&old), install_path(&dir.join(different)));
        }
    }

    #[test]
    #[ignore = "requires MXRUN_TEST_LNK and MXRUN_TEST_OLD_EXE after an application upgrade"]
    fn verify_installed_upgrade_without_launching() {
        let link = std::env::var("MXRUN_TEST_LNK").unwrap();
        let previous = std::env::var("MXRUN_TEST_OLD_EXE").unwrap();
        let expected = integrate::resolve_lnk(Path::new(&link)).unwrap();
        assert!(expected.is_file());
        let old = Item {
            actions: vec![Action::open(previous)],
            source: Source {
                provider: discover::PROVIDER.into(),
                external_id: link.to_lowercase(),
            },
            ..Default::default()
        };
        assert_eq!(crate::health_of(&old), Health::Broken);
        let fixed = check(&old, &discover::shortcut_roots());
        assert_eq!(fixed.icon_target(), expected.to_str());
        assert_eq!(crate::health_of(&fixed), Health::Ok);
    }

    #[test]
    fn version_upgrade_preserves_id_title_keywords_counts_and_history() {
        let f = Fixture::new();
        let mut store = Store::open_at(f.root.join("data")).unwrap();
        store.upsert_item(&f.old).unwrap();
        store.bump_frecency(&f.old.id);
        store.bump_param(&f.old.id, "demo");
        let report = discover::apply(&mut store, f.scan());
        assert_eq!(report.repaired, 1);
        let items = store.load_items().unwrap();
        let item = items.iter().find(|i| i.id == f.old.id).unwrap();
        assert_eq!(items.iter().filter(|i| i.source == f.old.source).count(), 1);
        assert_eq!(item.icon_target(), f.next.to_str());
        assert_eq!(item.id, f.old.id);
        assert_eq!(item.title, f.old.title);
        assert_eq!(item.keywords, f.old.keywords);
        assert_eq!(store.get_frecency(&item.id).count, 1);
        assert_eq!(store.param_history(&item.id, 1)[0].0, "demo");
    }

    #[test]
    fn desktop_shortcuts_can_be_repaired_from_their_own_link() {
        let f = Fixture::new();
        let mut old = f.old.clone();
        old.source.provider = discover::DESKTOP_PROVIDER.into();

        let fixed = check(&old, std::slice::from_ref(&f.root));
        assert_eq!(fixed.health, Health::Ok);
        assert_eq!(fixed.icon_target(), f.next.to_str());
    }

    #[test]
    fn concurrent_edit_delete_and_custom_commands_win_over_scan() {
        let f = Fixture::new();
        let mut store = Store::open_at(f.root.join("data")).unwrap();
        let mut edited = f.old.clone();
        edited.title = "new".into();
        store.upsert_item(&edited).unwrap();
        assert_eq!(discover::apply(&mut store, f.scan()).repaired, 0);
        assert!(store.load_items().unwrap().contains(&edited));
        store.upsert_item(&f.old).unwrap();
        store.set_meta(&custom_key(&f.old.id), "1");
        assert_eq!(discover::apply(&mut store, f.scan()).repaired, 0);
        assert!(
            store
                .load_items()
                .unwrap()
                .iter()
                .any(|i| i.id == f.old.id && i.actions == f.old.actions)
        );
        store.delete_item(&f.old).unwrap();
        discover::apply(&mut store, f.scan());
        assert!(!store.load_items().unwrap().iter().any(|i| i.id == f.old.id));
    }

    #[test]
    fn original_link_and_matching_installation_are_required() {
        let f = Fixture::new();
        let roots = std::slice::from_ref(&f.root);
        assert!(replacement(&f.old, &[]).is_none());
        let mut manual = f.old.clone();
        manual.source.provider = "manual".into();
        assert!(replacement(&manual, roots).is_none());
        let mut other = f.old.clone();
        other.actions = vec![Action::open(
            f.root.join("Other/Player.exe").to_string_lossy(),
        )];
        assert!(replacement(&other, roots).is_none());
        other.actions = vec![Action::open(
            f.root.join("Music Player/Other.exe").to_string_lossy(),
        )];
        assert!(replacement(&other, roots).is_none());
        fs::remove_file(&f.next).unwrap();
        assert_eq!(check(&f.old, roots).health, Health::Broken);
    }

    #[test]
    fn missing_launch_then_repair_preserves_prompt_and_working_directory() {
        use crate::exec::{self, Outcome};
        use crate::store::{ArgSource, InsertMode, LaunchMode};
        let mut f = Fixture::new();
        let old = f.old.icon_target().unwrap();
        let before = exec::run(&f.old, f.old.default_action().unwrap());
        assert!(matches!(before, Outcome::Missing(_)), "{before:?}");
        f.old.actions = vec![Action::run(format!(r#""{old}" /d /c exit {{p}}"#))];
        f.old.arg.source = ArgSource::Prompt;
        f.old.arg.insert = InsertMode::Replace;
        f.old.launch = LaunchMode::Hidden;
        let run = |item: &Item| exec::run_with_arg(item, item.default_action().unwrap(), Some("0"));
        let first = run(&f.old);
        assert!(matches!(first, Outcome::Missing(_)), "{first:?}");
        // Use Windows' own command interpreter in an isolated version directory.
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        fs::copy(cmd, &f.next).unwrap();
        let updated = check(&f.old, std::slice::from_ref(&f.root));
        assert_eq!(updated.health, Health::Ok);
        assert!(updated.icon_target().unwrap().ends_with("/d /c exit {p}"));
        assert_eq!(run(&updated), Outcome::Started);
    }

    #[test]
    fn broken_row_controls_dispatch_and_disable_refresh_during_scan() {
        use egui::{Event, Key, Modifiers, Pos2, Rect, pos2, vec2};
        let ctx = egui::Context::default();
        crate::install_cjk_font(&ctx);
        let frame = |pos: Option<Pos2>, scanning| {
            let mut action = None;
            let mut events = vec![];
            if let Some(pos) = pos {
                events.push(Event::PointerMoved(pos));
                for pressed in [true, false] {
                    events.push(Event::PointerButton {
                        pos,
                        pressed,
                        button: egui::PointerButton::Primary,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 40.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    action = action_bar(ui, "启动路径不存在", scanning, false);
                },
            );
            for shape in &out.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let center = text.visual_bounding_rect().center().y;
                    assert!((center - 20.0).abs() <= 1.0, "{center}");
                }
            }
            out.textures_delta.clear();
            action
        };
        frame(None, false);
        for (x, key) in [(625., Key::Delete), (578., Key::F2), (510., Key::F5)] {
            assert_eq!(frame(Some(pos2(x, 20.)), false), Some(key));
        }
        assert_eq!(frame(Some(pos2(510., 20.)), true), None);
    }

    #[test]
    fn changed_query_selection_or_hidden_window_invalidates_retry() {
        let original = Item {
            id: "a".into(),
            ..Default::default()
        };
        let other = Item {
            id: "b".into(),
            ..Default::default()
        };
        let pending = Pending {
            original: original.clone(),
            query: "qq".into(),
            epoch: 10,
            since: Instant::now(),
            answer: mpsc::channel().1,
            why: String::new(),
            prompt: None,
        };
        assert!(pending.current("qq", Some(&original), 10));
        assert!(!pending.current("qqy", Some(&original), 10));
        assert!(!pending.current("qq", Some(&other), 10));
        assert!(!pending.current("qq", Some(&original), 11));
        assert!(!pending.current("qq", None, 10));
    }
}
