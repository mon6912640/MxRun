use crate::health::icon_source;
use crate::ui::forms::{AddForm, Prompt, action_command};
use crate::ui::rows::truncate_chars;
use crate::window::{
    current_position, force_foreground, hide_window, main_hwnd, set_remembered_position,
};
use crate::{Action, Health, Item, MxRunApp, egui, exec, log_line};

impl MxRunApp {
    pub(crate) fn execute_selected(&mut self, ctx: &egui::Context) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
            return;
        };
        self.execute_index(sc.idx, ctx);
    }

    /// Run the item at `self.items[idx]`.
    ///
    /// Split out from `execute_selected` because the digit rules point at a row
    /// of the list from one keystroke ago — a list that the current search may
    /// not contain any more (the digit usually kills it).
    pub(super) fn execute_index(&mut self, idx: usize, ctx: &egui::Context) {
        // `@` mode: the row is a file, so "execute" means open it with the shell
        // and remember it (the memory lives under `frec:file:`, never in the item
        // list).
        if self.files.active {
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
            self.list.input.clear();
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
    pub(crate) fn launch_item(
        &mut self,
        ctx: &egui::Context,
        mut item: Item,
        mut prompt: Option<Prompt>,
        retry: bool,
    ) {
        let Some(action) = item.default_action().cloned() else {
            return;
        };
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
                self.list.input.clear();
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

    pub(super) fn persist_launch_state(&mut self, item: &Item) {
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
    pub(crate) fn request_delete(&mut self, ctx: &egui::Context) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
            return;
        };
        let item = self.row(sc.idx).item.clone();

        if self.list.pending_delete.as_deref() != Some(item.id.as_str()) {
            self.list.pending_delete = Some(item.id.clone());
            self.status = format!("再按一次 Delete 删除「{}」（其它按键取消）", item.title);
            log_line(&format!("delete: confirm? {:?}", item.title));
            return;
        }

        self.list.pending_delete = None;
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
    pub(crate) fn request_new(&mut self) {
        log_line("add: open blank card (Insert)");
        self.add = Some(AddForm::blank(""));
        self.want_focus = true;
    }

    /// Remember where the card sits now (called after the user drags it).
    pub(crate) fn save_position(&mut self) {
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
    pub(super) fn run_index(&mut self, row: usize, ctx: &egui::Context) {
        if row >= self.list.results.len() {
            // Out of range is silent: the number of rows changes as you type,
            // and a scolding status line would be noise.
            return;
        }
        self.list.selected = row;
        self.list.scroll_selected = true;
        self.execute_selected(ctx);
    }

    /// `Ctrl+C`: put the selected item's command line on the clipboard.
    pub(crate) fn copy_command(&mut self) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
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
    pub(crate) fn row_command(&self, idx: usize) -> Option<String> {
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
    pub(crate) fn row_existing_path(&self, idx: usize) -> Option<String> {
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
    pub(crate) fn show_properties(&mut self, path: &str, ctx: &egui::Context) {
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
    pub(super) fn toggle_recent(&mut self) {
        self.list.recent_only = !self.list.recent_only;
        self.list.selected = 0;
        self.refresh_search();
        if self.list.recent_only {
            self.status = "最近列表：只看最近 7 天用过的（再按 Ctrl+L 返回）".to_string();
        } else {
            self.reset_status();
        }
        log_line(&format!(
            "list: recent_only={} rows={}",
            self.list.recent_only,
            self.list.results.len()
        ));
    }

    /// `Ctrl+D`: open the folder the selected item lives in, with the file
    /// selected — AltRun's "打开所在目录".
    pub(crate) fn reveal_selected(&mut self) {
        let Some(sc) = self.list.results.get(self.list.selected) else {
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
}
