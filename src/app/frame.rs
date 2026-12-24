use crate::input::{QUOTE_ROW, SEMICOLON_ROW, consume_bare_digit, consume_digit};
use crate::ui::forms::AddForm;
use crate::ui::theme::{apply_card_style, apply_theme_choice, pal};
use crate::window::{
    CARD_RADIUS, FOCUS_EVER_HELD, QUITTING, WAKE_T0_US, anim_ms, apply_backdrop,
    apply_round_corners, drag_window, foreground_is_ours, hide_silent_card, hide_window, main_hwnd,
    show_window, us_since_start, window_visible,
};
use crate::{
    Color32, Duration, Key, MxRunApp, Ordering, discover, egui, foreground_report, log_line,
    silent_start,
};

impl MxRunApp {
    pub(super) fn card_margin(&self) -> egui::Margin {
        let small_card = self.add.is_some() || self.toast.is_some() || self.ask_integration;
        if !small_card && (self.settings.visible || self.manager.active) {
            return egui::Margin::ZERO;
        }
        // The launcher footer owns all the space down to the card border.
        egui::Margin {
            bottom: if small_card || self.prompt.is_some() { 18 } else { 0 },
            ..egui::Margin::same(18)
        }
    }
}

impl eframe::App for MxRunApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Follow the system theme: re-read it on every summon (cheap registry
        // read, no idle polling — the launcher must stay asleep while hidden).
        apply_theme_choice(self.theme);
        apply_card_style(&ctx);
        self.step_anim(&ctx);

        // Alt+F4 / the system close button hide the launcher instead of exiting
        // it — AltRun's own behaviour (docs/AltRun交互规格.md), and the only
        // sane one for a resident launcher: exiting takes the tray icon and the
        // global hotkey with it, so the user has no way back short of finding
        // the exe. The tray's 退出 sets QUITTING and closes for real.
        if ctx.input(|i| i.viewport().close_requested()) && !QUITTING.load(Ordering::Relaxed) {
            log_line("hide: close requested (Alt+F4) -> hiding, not exiting");
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_window(&ctx);
            return;
        }

        // Pick up any icons the worker finished since the last frame.
        self.icons.drain(&ctx);

        // `@` mode: fire the debounced query and collect what came back. Only
        // while the mode is on — the launcher must not do this work otherwise.
        if self.files.active {
            self.poll_file_search(&ctx);
        }

        // One line saying when the window was actually up: cold start is now
        // dominated by eframe/GL/font initialisation, not by our data.
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            log_line(&format!("frame: first at {}us", us_since_start()));
        }

        // E1a probe: first frame after a show request -> report the wake latency.
        let t0 = WAKE_T0_US.swap(0, Ordering::Relaxed);
        if t0 != 0 {
            log_line(&format!(
                "wake: {}us (hotkey -> first ui frame)",
                us_since_start().saturating_sub(t0)
            ));
        }

        // Center the window on the very first frame (initial launch) — unless we
        // were started by the autostart entry, which asks for a **silent** start:
        // it lands in the tray, and the hotkey is how you get it. Throwing the
        // launcher over whatever the user was doing at login is the classic
        // autostart sin (and AltRun did not do it either).
        if !self.centered {
            self.centered = true;
            if silent_start() {
                // Started by the autostart entry: hide explicitly rather than just
                // not showing. `with_visible(false)` and skipping `show_window` were
                // both not enough — something in the startup path still ended up
                // presenting the window, and "it pops up at login" is the one thing
                // a silent start must never do.
                hide_window(&ctx);
                self.silent_until = Some(std::time::Instant::now() + Duration::from_secs(3));
            } else {
                show_window(&ctx);
            }
            if let Some(hwnd) = main_hwnd() {
                apply_backdrop(hwnd, &std::env::var("MXRUN_BACKDROP").unwrap_or_default());
                apply_round_corners(hwnd);
            }
            // Worth a line: "silent" is a promise to the user at login, and the
            // first version of it did not hold (something still presented the
            // window), so the log states what actually happened.
            log_line(&format!(
                "startup: cold start silent={} visible_after={}",
                silent_start(),
                window_visible()
            ));
            // Cold start gets the same fade-in as a summon: the window is not
            // transitioning from hidden here, so the block below would miss it.
            self.anim = (anim_ms() > 0.0).then(std::time::Instant::now);
        }

        // Re-assert the silent start.
        //
        // Limit the startup watch to the initial hide. A user summon ends it
        // permanently, even if the user hides the window again immediately.
        if let Some(until) = self.silent_until {
            if window_visible() || std::time::Instant::now() >= until {
                self.silent_until = None;
            } else {
                hide_silent_card();
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        // Tray menu asked for the settings view.
        if self.requests.settings.swap(false, Ordering::Relaxed) {
            self.open_settings();
        }
        // Tray menu asked for the shortcut cheat sheet.
        if self.requests.help.swap(false, Ordering::Relaxed) {
            self.open_help();
        }
        // Tray menu asked for a blank add card.
        if self.requests.new_item.swap(false, Ordering::Relaxed) {
            if self.settings.visible {
                self.leave_settings();
            }
            self.add = Some(AddForm::blank(""));
            self.want_focus = true;
        }
        // Tray menu asked for the manager.
        if self.requests.manage.swap(false, Ordering::Relaxed) {
            self.enter_manage(&ctx);
        }

        // Paths handed over by another process (right-click → 发送到, shell menu,
        // or a second launch with a path).
        self.receive_pending_adds(&ctx);

        // A finished auto-discovery scan changed the list.
        // A launch repair takes priority over a scan of the same snapshot.
        if self.repair.is_none() {
            self.receive_discovery(&ctx);
            self.poll_health();
        }

        // Auto-discovery starts once the window is actually up (see
        // `spawn_discovery`): never in front of the first frame.
        if self.first_frame_logged
            && self.discovery_pending.is_some()
            && self
                .discovery
                .lock()
                .is_ok_and(|g| !g.running && g.output.is_none())
            && let Some(force) = self.discovery_pending.take()
        {
            // The snapshot the worker needs is read here, on the thread that
            // owns the store: one load_items plus one range query.
            let input = discover::read_input(&mut self.store);
            self.spawn_discovery(ctx.clone(), force, input, self.discovery.clone());
        }

        // The card is a different-sized window; keep it in step with the mode.
        self.apply_window_size(&ctx);

        // The after-add note dismisses itself (and takes the window with it).
        if let Some(toast) = self.toast.as_ref() {
            let left = toast
                .until
                .saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                log_line("add: note elapsed, hiding");
                self.dismiss_toast(&ctx);
                return;
            }
            // Wake up exactly when it is due, instead of relying on the 250 ms
            // focus poll.
            ctx.request_repaint_after(left);
        }

        // Re-focus the input box whenever the window transitions hidden -> visible
        // (the background thread can't touch app state).
        let visible = window_visible();
        if visible && !self.prev_visible {
            self.repair = None;
            self.status_note = None;
            self.want_focus = true;
            self.shown_at = Some(std::time::Instant::now());
            // A fresh summon has not had the focus yet: the "hide when focus is
            // lost" rule below must not fire before it does, or a card that
            // Windows refuses to foreground (see `force_foreground`) would hide
            // itself 300 ms later — the "typing @ closes the window" report.
            FOCUS_EVER_HELD.store(false, Ordering::Relaxed);
            // Start the summon animation (fade + a small rise).
            self.anim = (anim_ms() > 0.0).then(std::time::Instant::now);
        }
        if !visible && self.prev_visible {
            // Just got hidden — by the hotkey, Esc, or focus loss. AltRun clears
            // the box on hide too (actHideExecute), so the next summon starts
            // from a clean slate instead of a stale query.
            self.manager.clear_hidden_query();
            self.list.input.clear();
            self.list.selected = 0;
            // An open prompt dies with the window as well: coming back to a
            // half-typed parameter for a command the user has moved on from
            // would be worse than starting over.
            if self.prompt.take().is_some() {
                log_line("prompt: dropped with the window");
            }
            // Same for the add / edit card, and it matters more here: a card is
            // usually a right-click the user has already walked away from, and
            // leaving it armed means the next hotkey press greets them with a
            // half-filled form instead of the launcher. The pre-fill is free to
            // recreate — just right-click the file again.
            if self.add.take().is_some() {
                log_line("add: dropped with the window");
                self.apply_window_size(&ctx);
            }
            // The note goes with the window too (it was about the window).
            self.toast = None;
            // An unanswered first-run question is not lost, just postponed: the
            // marker is only written when the user actually answers, so the next
            // start asks again.
            if self.ask_integration {
                log_line("integration: first-run question postponed (window hidden)");
                self.ask_integration = false;
                self.apply_window_size(&ctx);
            }
            self.refresh_search();
            // Successful launches hide the card before their status can be read.
            // Start the next summon with a fresh hint rather than that old result.
            self.reset_status();
        }
        self.prev_visible = visible;

        // Focus-loss detection needs a frame to run in, and egui idles when
        // there is nothing to redraw — without this the check below simply
        // never executes while the window sits open and untouched. Ask for a
        // periodic wake-up only while visible (hidden costs nothing); 250ms is
        // short enough that dismissal still feels instant to a human.
        if visible {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // AltRun: losing focus hides immediately (docs/AltRun交互规格.md §6).
        // Skipped while the settings view is open — that state lives in this
        // window, unlike AltRun's separate modal dialogs — and for a moment
        // after showing, in case SetForegroundWindow has not landed yet.
        //
        // `MXRUN_KEEP_OPEN=1` disables this hiding entirely so the window can be
        // screenshotted from an automation context: a process started in the
        // background cannot take the foreground, so the window used to vanish
        // after ~300 ms and no picture of the UI could be taken (see
        // docs/开发进度.md §7 pitfall 12).
        let keep_open = std::env::var("MXRUN_KEEP_OPEN").is_ok();
        // Remember that the card really did have the focus, and only hide on
        // *losing* it. Without this, a card that Windows refused to foreground
        // (see `force_foreground`) hid itself 300 ms after appearing, which the
        // user experienced as "typing `@` closes the window" (2026-09-19).
        if visible && foreground_is_ours() {
            FOCUS_EVER_HELD.store(true, Ordering::Relaxed);
        }
        if visible
            && !keep_open
            && !self.settings.visible
            && FOCUS_EVER_HELD.load(Ordering::Relaxed)
            && self
                .shown_at
                .is_some_and(|t| t.elapsed() > Duration::from_millis(300))
            && !foreground_is_ours()
        {
            // Say **who** took the foreground: "lost focus" alone left a user's
            // report ("typing @ closes the window") undiagnosable, because the
            // thief is usually another program entirely (2026-09-19).
            log_line(&format!("hide: lost focus — {}", foreground_report()));
            hide_window(&ctx);
            return;
        }
        if !visible {
            self.repair = None;
            self.list.pending_delete = None;
            self.manager.dialog = None;
        }
        if !self.manager.active
            && self.list.pending_delete.is_some()
            && (ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(e,
                egui::Event::Key { key, pressed: true, .. } if *key != Key::Delete)
                })
            }) || self.selected_launcher_item().map(|i| &i.id)
                != self.list.pending_delete.as_ref())
        {
            self.list.pending_delete = None;
            self.reset_status();
        }
        if !self.settings.visible
            && self.manager.dialog.is_none()
            && !self.ask_integration
            && self.toast.is_none()
            && self.add.is_none()
            && self.prompt.is_none()
            && !self.files.active
            && !self.calc_mode
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::F5))
        {
            self.request_refresh(&ctx);
        }
        if self.repair.is_some()
            && ctx.input(|i| {
                i.key_pressed(Key::Escape)
                    || i.key_pressed(Key::Delete)
                    || i.key_pressed(Key::F2)
                    || i.key_pressed(Key::Insert)
            })
        {
            self.repair = None;
        }
        // Global key handling (order matters: settings capture eats keys first,
        // then the add card, then the parameter prompt — each owns the keyboard
        // while it is open).
        if self.settings.visible
            && self.add.is_none()
            && self.toast.is_none()
            && !self.ask_integration
        {
            if self.handle_settings_keys(&ctx) {
                return;
            }
        } else if self.ask_integration {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter)) {
                self.answer_integration(&ctx, true);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
                self.answer_integration(&ctx, false);
                return;
            }
        } else if self.add.is_some() {
            if self.handle_add_keys(&ctx) {
                return;
            }
        } else if self.toast.is_some() {
            // Esc (or Enter) gets rid of the note early; it is only a note.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
            {
                self.dismiss_toast(&ctx);
                return;
            }
        } else if self.manager.active {
            if self.handle_manage_keys(&ctx) {
                return;
            }
        } else if self.prompt.is_some() {
            if self.handle_prompt_keys(&ctx) {
                return;
            }
        } else {
            if self.launcher_navigation(&ctx) {
                return;
            }
            // Esc, two stages (AltRun §1.1): clear the box first, dismiss only
            // when there is nothing left to clear.
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                if self.list.input.is_empty() {
                    hide_window(&ctx);
                    return;
                }
                self.list.input.clear();
                self.list.selected = 0;
                self.refresh_search();
                // egui surrenders a text box's focus on Escape, so without this
                // the next keystroke went nowhere (reported 2026-09-19).
                self.want_focus = true;
                ctx.request_repaint();
            }
            // Space runs the selected item (AltRun §1.2). consume_key takes the
            // keystroke away from the text box so a space never reaches the
            // query — AltRun does the same, and it has no multi-word search
            // either. Trade-off: two-word queries are no longer typeable.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Space)) {
                self.execute_selected(&ctx);
                return;
            }
            // F2 remains dedicated to editing the selected item.
            if ctx.input(|i| i.key_pressed(Key::F2)) {
                self.open_edit();
            }
            // Insert = 新建快捷项 (AltRun §1), Delete = 删除当前项 with a
            // confirmation, Ctrl+D = 打开所在目录 (our Reveal action).
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Insert)) {
                self.request_new();
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Delete)) {
                self.request_delete(&ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::D)) {
                self.reveal_selected();
                return;
            }
            // Check the modified Enter before plain Enter. While the new
            // query is pending there is no selected row to act on.
            if self.files.active {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::Enter)) {
                    if let Some(row) = self.list.results.get(self.list.selected) {
                        self.reveal_file_index(row.idx);
                    }
                    return;
                }
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::S)) {
                    if let Some(row) = self.list.results.get(self.list.selected) {
                        self.pin_file_index(row.idx);
                    }
                    return;
                }
            }
            if ctx.input(|i| i.key_pressed(Key::Enter)) {
                // A `=` expression is not an item to add and has nothing to run.
                if self.calc_mode {
                    return;
                }
                // Nothing matched: offer to add it, the way AltRun did
                // ("无此项 "%s", 添加它?"). This is the launcher's own way in,
                // next to the right-click one.
                if !self.files.active
                    && self.list.results.is_empty()
                    && !self.list.input.trim().is_empty()
                {
                    let seed = self.list.input.trim().to_string();
                    log_line(&format!("add: open for unmatched query {seed:?}"));
                    self.add = Some(AddForm::blank(&seed));
                    self.want_focus = true;
                    return;
                }
                self.execute_selected(&ctx);
                return;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !self.list.results.is_empty() {
                self.list.selected = (self.list.selected + 1) % self.list.results.len().max(1);
                self.list.scroll_selected = true;
            }
            if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && !self.list.results.is_empty() {
                self.list.selected = (self.list.selected + self.list.results.len() - 1)
                    % self.list.results.len().max(1);
                self.list.scroll_selected = true;
            }
            // Tab / Shift+Tab walk the list like ↓ / ↑ (AltRun's binding).
            // Only here in the launcher: inside the cards Tab is how you move
            // between the fields, so it must not be eaten.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab))
                && !self.list.results.is_empty()
            {
                self.list.selected = (self.list.selected + 1) % self.list.results.len().max(1);
                self.list.scroll_selected = true;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, Key::Tab))
                && !self.list.results.is_empty()
            {
                self.list.selected = (self.list.selected + self.list.results.len() - 1)
                    % self.list.results.len().max(1);
                self.list.scroll_selected = true;
            }
            // Ctrl/Alt+digit runs the Nth row; `;` and `'` are AltRun's own
            // shortcuts for the second and third (they sit right next to the
            // numbers on the keyboard it was written for).
            if let Some(row) = consume_digit(&ctx) {
                self.run_index(row, &ctx);
                return;
            }
            // A bare digit does the same **while the box is empty** — summon,
            // see your list, press 3. Typing anything turns digits back into
            // text (`bare_digit_row`).
            if let Some(row) = consume_bare_digit(&ctx, self.list.input.trim().is_empty()) {
                self.run_index(row, &ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Semicolon)) {
                self.run_index(SEMICOLON_ROW, &ctx);
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Quote)) {
                self.run_index(QUOTE_ROW, &ctx);
                return;
            }
            // Ctrl+C copies the selected item's command line, Ctrl+L switches
            // to the recently used list (both from AltRun's key table).
            // In `@` mode Ctrl+C means "copy this file's full path" — the same
            // gesture, the thing that is on screen.
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::C)) {
                if self.files.active {
                    self.copy_file_path();
                } else {
                    self.copy_command();
                }
                return;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, Key::L)) {
                self.toggle_recent();
                return;
            }
            // Safety net: whatever the box lost its focus to (a click on a row,
            // a context menu, an Escape egui handled before we could claim it),
            // the next thing you type still goes into the search box. Without
            // this the launcher looked frozen until you clicked the box — the
            // exact complaint that came in on 2026-09-19.
            if ctx.memory(|m| m.focused()).is_none() && !ctx.any_popup_open() {
                let typed: String = ctx.input(|i| {
                    i.events
                        .iter()
                        .filter_map(|e| match e {
                            egui::Event::Text(t) => Some(t.as_str()),
                            _ => None,
                        })
                        .collect()
                });
                if !typed.is_empty() && !typed.chars().all(char::is_control) {
                    log_line(&format!("focus: recovered typed text {typed:?}"));
                    self.list.input.push_str(&typed);
                    self.list.selected = 0;
                    self.refresh_search();
                    self.after_query_change(&ctx);
                }
                self.want_focus = true;
            }
        }

        let panel = egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(
                pal().card.r(),
                pal().card.g(),
                pal().card.b(),
                (self.card_alpha as f32 * self.anim_t) as u8,
            ))
            .corner_radius(egui::CornerRadius::same(CARD_RADIUS))
            .inner_margin(self.card_margin())
            // The hairline fades with everything else, or an empty card would
            // still show its outline at the start of the fade.
            .stroke(egui::Stroke::new(
                1.0,
                Color32::from_rgba_premultiplied(
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                    (pal().stroke_alpha * self.anim_t) as u8,
                ),
            ));

        egui::CentralPanel::default().frame(panel).show(ui, |ui| {
            // Fade the *contents* too: the frame's own alpha is handled
            // above, and `set_opacity` covers everything drawn inside.
            ui.set_opacity(self.anim_t);
            // Dragging the card moves the window: the OS runs its own move
            // loop (`drag_window`), which is why the position can be saved
            // the moment the call returns. Registered before the views so
            // that text fields and buttons — added later and therefore on
            // top — keep their own drag behaviour (text selection).
            //
            // The rect is the *whole window*, not `ui.max_rect()`: with the
            // card now full of content (search box, a list that fills the
            // card, the status strip), the frame's 18px margin was the only
            // thing left to grab, which read as "there is nowhere to drag"
            // (reported 2026-09-19).
            let bg = ui.interact(
                ctx.content_rect(),
                ui.id().with("card-drag"),
                egui::Sense::drag(),
            );
            // Rect bookkeeping for the "where can I drag?" question: the
            // handle must cover the whole card, not just the content area.
            if std::env::var_os("MXRUN_SELFTEST_RECTS").is_some() && !self.logged_drag_rect {
                self.logged_drag_rect = true;
                log_line(&format!(
                    "layout: drag handle {:?}, window {:?}, content clip {:?}",
                    bg.rect,
                    ctx.content_rect(),
                    ui.clip_rect()
                ));
            }
            if bg.drag_started()
                && let Some(hwnd) = main_hwnd()
            {
                drag_window(hwnd);
                self.save_position();
            }

            if self.settings.visible
                && self.add.is_none()
                && self.toast.is_none()
                && !self.ask_integration
            {
                self.render_settings(ui);
            } else {
                self.render_search(ui, &ctx);
            }
        });

        self.poll_repair(&ctx);
        // A `@` query armed *this* frame still needs its debounce clock to
        // advance, and `refresh_file_rows` runs long after `poll_file_search` at
        // the top of this function, so nothing has scheduled a frame to carry it
        // over the 120 ms line. Without this the search fires only when something
        // else wakes the loop — the next keystroke (which is why adding `-`
        // "made it work"; user report 2026-10-31) or the 250 ms visible-window
        // timer. One line: keep the loop awake while a file query is in flight.
        if self.files.active && (self.files.pending.is_some() || self.files.job.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
}
