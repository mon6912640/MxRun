use crate::input::ListSnapshot;
use crate::search::SourceFilter;
use crate::ui::forms::action_command;
use crate::window::set_remembered_position;
use crate::{Duration, MxRunApp, Ordering, PENDING_PATHS, log_line};

impl MxRunApp {
    pub(super) fn run_startup_checks(&mut self, cc: &eframe::CreationContext<'_>) {
        // Debug hook: answer the first-run question without a keyboard
        // (`MXRUN_SELFTEST_INTEGRATION=yes|no`) — pressing the card's button is
        // the only other way, and keys cannot be delivered from a script.
        if self.ask_integration {
            if let Ok(answer) = std::env::var("MXRUN_SELFTEST_INTEGRATION") {
                self.answer_integration(&cc.egui_ctx, answer.eq_ignore_ascii_case("yes"));
                log_line(&format!(
                    "selftest: answered the integration question {answer:?} -> {}",
                    self.status
                ));
            }
        }

        // Debug hook: force a discovery scan at startup regardless of the cache
        // (`MXRUN_SELFTEST_DISCOVER=force`), so the "deleted items stay deleted"
        // rule can be verified without clicking 现在扫一次.
        if let Ok(mode) = std::env::var("MXRUN_SELFTEST_DISCOVER") {
            self.discovery_pending = Some(mode == "force");
        }

        // Debug hook: type a string one character at a time through the same
        // code path a keyboard drives (`MXRUN_SELFTEST_TYPE=b#3`). Windows will
        // not deliver keys to a background window, so this is the only way to
        // verify the digit rules from a script — **it really runs items**, so
        // point it at a scratch profile only. Several specs can be chained with
        // `|` (`al2|lab1|q55`); the box is reset between them.
        if let Ok(spec) = std::env::var("MXRUN_SELFTEST_TYPE") {
            for spec in spec.split('|') {
                self.list.input.clear();
                self.list.prev_list = ListSnapshot::default();
                self.refresh_search();
                log_line(&format!("type: --- spec {spec:?} ---"));
                for ch in spec.chars() {
                    self.list.input.push(ch);
                    self.refresh_search();
                    self.after_query_change(&cc.egui_ctx);
                    log_line(&format!(
                        "type: {:?} -> {} rows | {} | calc={:?}",
                        self.list.input,
                        self.list.results.len(),
                        self.status,
                        self.calc_result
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
            let title = self
                .list
                .results
                .get(row.saturating_sub(1))
                .map(|sc| self.items[sc.idx].item.title.clone());
            log_line(&format!(
                "selftest: row {row} -> {:?} ({} rows)",
                title,
                self.list.results.len()
            ));
            self.run_index(row.saturating_sub(1), &cc.egui_ctx);
            log_line(&format!("selftest: after row {row}: {}", self.status));
        }

        // Debug hook: open the settings view at startup
        // (`MXRUN_SELFTEST_SETTINGS=1`) — the only way to screenshot it without
        // clicking the tray menu.
        if std::env::var("MXRUN_SELFTEST_SETTINGS").is_ok() {
            self.requests.settings.store(true, Ordering::Relaxed);
        }

        // Debug hook: switch to the recent list at startup
        // (`MXRUN_SELFTEST_RECENT=1`), the only way to check it from a script.
        if std::env::var("MXRUN_SELFTEST_RECENT").is_ok() {
            self.toggle_recent();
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
            self.store.set_config("win_x", &x.to_string());
            self.store.set_config("win_y", &y.to_string());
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
                Ok("discovered") => self.manager.source = Some(SourceFilter::Discovered),
                Ok("curated") => self.manager.source = Some(SourceFilter::Curated),
                _ => {}
            }
            self.enter_manage(&cc.egui_ctx);
            log_line(&format!(
                "selftest: manage rows={} items={}",
                self.list.results.len(),
                self.items.len()
            ));
            if std::env::var("MXRUN_SELFTEST_DELETE").is_ok() && !self.list.results.is_empty() {
                let victim = self.list.results[self.list.selected].idx;
                let (id, title) = (
                    self.items[victim].item.id.clone(),
                    self.items[victim].item.title.clone(),
                );
                log_line(&format!("selftest: deleting {title:?} (id={id})"));
                let ctx = cc.egui_ctx.clone();
                self.request_delete(&ctx);
                log_line(&format!("selftest: armed -> {}", self.status));
                self.request_delete(&ctx);
                log_line(&format!("selftest: after delete -> {}", self.status));
                log_line(&format!(
                    "selftest: items now={} still_present={} tombstone={}",
                    self.items.len(),
                    self.items.iter().any(|i| i.item.id == id),
                    self.store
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
            self.cold_start_add = true;
            self.open_add(paths.clone());
            self.selftest_confirm_add(&cc.egui_ctx);
        }

        // Queue the icons for the rows the first frame will draw, *before* that
        // frame exists. The first shell icon call costs ~200 ms (it initialises
        // the shell imaging machinery), and eframe spends a similar amount of
        // time on its own init — overlapping the two means the icons are usually
        // ready by the time the window appears instead of popping in after it.
        self.prefetch_visible_icons();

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
            self.list.input = query.clone();
            self.refresh_search();
            // `@` mode answers asynchronously (a debounce plus a process), so a
            // test that read the list on this frame would always see zero rows
            // and "no matches" — which looks exactly like a broken feature. Wait
            // for the real answer instead, the same way the UI does.
            if self.files.active {
                let ctx = cc.egui_ctx.clone();
                let deadline = std::time::Instant::now() + Duration::from_secs(4);
                while std::time::Instant::now() < deadline {
                    self.poll_file_search(&ctx);
                    if !self.files.rows.is_empty() || self.files.error.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if let Some(err) = &self.files.error {
                    log_line(&format!("selftest: file search error: {err}"));
                }
            }
            log_line(&format!(
                "selftest: query={query:?} rows={}",
                self.list.results.len()
            ));
            for (row, sc) in self.list.results.iter().enumerate() {
                let it = if self.files.active {
                    &self.files.rows[sc.idx]
                } else {
                    &self.items[sc.idx]
                };
                let (category, needs_input) = match it.item.default_action() {
                    Some(a) => (a.effect.label(), it.item.wants_input()),
                    None => ("快捷项", false),
                };
                log_line(&format!(
                    "selftest: row{row} title={:?} category={category} needs_input={needs_input} launches={} score={:.1}",
                    it.item.title, it.launches, sc.score
                ));
            }
            if self.list.results.is_empty() {
                log_line("selftest: no matches");
            }
            if std::env::var("MXRUN_SELFTEST_EXEC").is_ok() {
                let ctx = cc.egui_ctx.clone();
                log_line("selftest: executing first row");
                self.execute_selected(&ctx);
                log_line(&format!("selftest: status={:?}", self.status));
                // `MXRUN_SELFTEST_PARAM` drives the parameter prompt as well:
                // the only way to exercise "typed parameter -> real command"
                // with no keyboard. It **does** run the command for real.
                if let Ok(param) = std::env::var("MXRUN_SELFTEST_PARAM") {
                    match self.prompt.as_mut() {
                        Some(p) => {
                            p.text = param;
                            p.refilter();
                            log_line(&format!(
                                "selftest: prompt open, history={} suggestions={}",
                                p.history.len(),
                                p.suggestions.len()
                            ));
                        }
                        None => {
                            log_line("selftest: MXRUN_SELFTEST_PARAM set, but no prompt opened")
                        }
                    }
                    self.finish_prompt(&ctx);
                    log_line(&format!(
                        "selftest: after parameter status={:?}",
                        self.status
                    ));
                }
                // `MXRUN_SELFTEST_EDIT=1` drives the F2 path: open the card on
                // the first row, change the command line, save. **It really
                // edits the database**, so only ever point it at a scratch
                // profile. Verifies the part the add path does not cover: the
                // id survives (and with it the launch count).
                if std::env::var("MXRUN_SELFTEST_EDIT").is_ok() {
                    if let Some(sc) = self.list.results.first() {
                        let before = self.items[sc.idx].item.clone();
                        log_line(&format!(
                            "selftest: editing {:?} (id={}, launches={})",
                            before.title, before.id, self.items[sc.idx].launches
                        ));
                        self.open_edit();
                        if let Some(form) = self.add.as_mut() {
                            form.command = format!("{} --mxrun-selftest", form.command);
                            log_line(&format!("selftest: card command={:?}", form.command));
                        } else {
                            log_line("selftest: card did not open (not an editable effect)");
                        }
                        for attempt in 1..=2 {
                            self.confirm_add(&ctx);
                            match self.add.as_ref() {
                                Some(form) => {
                                    log_line(&format!("selftest: card still open: {}", form.error))
                                }
                                None => break,
                            }
                            let _ = attempt;
                        }
                        let after = self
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
                        log_line(&format!("selftest: edit status={:?}", self.status));
                    }
                }
            }
        }
    }
}
