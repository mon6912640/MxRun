use crate::input::{
    DigitVerdict, ListSnapshot, Prefix, calc_expression, digit_verdict, eval_calc, is_calc_mode,
    is_file_mode, split_selector,
};
use crate::search::{
    Indexed, MIN_FUZZY_CHARS, Scored, apply_score_gate, index_items, is_recent, rank_item,
};
use crate::{
    CaseMatching, MAX_ROWS, MxRunApp, Normalization, Pattern, egui, frecency_bonus, log_line,
};

impl MxRunApp {
    /// The row source for the current mode.
    ///
    /// `@` mode fills `file_rows` with **transient** items (one per file on disk,
    /// built fresh for each query and never written to the store) and points
    /// `results` at them. Everything downstream — selection, hover, `Ctrl+N`,
    /// Enter, highlighting — then works unchanged, because it only ever asks for
    /// "the row at this index".
    ///
    /// Falls back to the item list when the index is out of range instead of
    /// panicking: a mis-synced `results`/`file_rows` pair used to take the whole
    /// process down from inside the render loop (2026-09-19), and a launcher must
    /// not die because one frame was inconsistent.
    pub(crate) fn row(&self, idx: usize) -> &Indexed {
        if self.files.active
            && let Some(row) = self.files.rows.get(idx)
        {
            return row;
        }
        match self.items.get(idx) {
            Some(row) => row,
            // Both lists are exhausted: hand back the first row so callers can
            // keep their signatures. Nothing draws it — `results` is what drives
            // the loop.
            None => self
                .items
                .first()
                .or_else(|| self.files.rows.first())
                .expect("at least one of the two row sources is populated"),
        }
    }

    pub(crate) fn rebuild_index(&mut self, _ctx: &egui::Context) {
        let t0 = std::time::Instant::now();
        let items = self.store.load_items().unwrap_or_default();
        self.items = index_items(items, &mut self.store);
        self.count_manager_items();
        if self.manager.active {
            self.manager.deleted_rows = self.store.deleted_sources();
        }

        // Icons are no longer fetched here: warming all of them before the first
        // frame cost ~0.6 s at 59 items and grows linearly with the list. They
        // are now requested by the row renderer and prepared on a worker thread
        // (see `Icons`), so startup only pays for the index itself.
        log_line(&format!(
            "index: {} items built in {}ms",
            self.items.len(),
            t0.elapsed().as_millis()
        ));
    }

    /// What a keystroke in the search box means beyond "search".
    ///
    /// Called after `refresh_search`, so `self.list.results` is the list as the user
    /// sees it right now. Order matters: the explicit `#3` wins over the
    /// implicit trailing-digit rule, so `b#3` can never be read as "row 3 of
    /// whatever `b#` matches".
    pub(crate) fn after_query_change(&mut self, ctx: &egui::Context) {
        // File rows are not launcher items. A digit in a filename must never
        // dispatch the same index from the launcher's previous list.
        if self.files.active || self.calc_mode {
            self.list.prev_list = ListSnapshot::default();
            return;
        }
        // 1) Explicit selector: `#3`, `b#3`.
        if self.list.input.contains('#') {
            let row = split_selector(self.list.input.trim()).1;
            if let Some(row) = row {
                self.run_selector(row, ctx);
                return;
            }
            // Mid-typing (`b#`): the list is already the right one, just say so.
            self.status = format!(
                "输入序号执行对应项（1..{}，0 = 第 10 项）· 再按一次退格可返回搜索",
                self.list.results.len()
            );
            self.snapshot_list();
            return;
        }

        // 2) AltRun's rule, adapted: a digit that did not help the search is a
        //    command.
        let prev = self.list.prev_list.clone();
        let same_as_prev = !prev.ids.is_empty()
            && prev.ids.len() == self.list.results.len()
            && prev
                .ids
                .iter()
                .zip(&self.list.results)
                .all(|(id, sc)| self.items.get(sc.idx).is_some_and(|it| &it.item.id == id));
        let verdict = digit_verdict(
            &self.list.input,
            &prev.input,
            prev.ids.len(),
            self.list.results.len(),
            same_as_prev,
        );
        match verdict {
            DigitVerdict::Run(row) => {
                let id = prev.ids.get(row).cloned();
                let title = id
                    .as_ref()
                    .and_then(|id| self.items.iter().find(|i| &i.item.id == id))
                    .map(|i| i.item.title.clone());
                log_line(&format!(
                    "digit: {:?} -> run row {} of {:?} ({} rows) [{:?}]",
                    self.list.input,
                    row + 1,
                    prev.input,
                    prev.ids.len(),
                    title
                ));
                if let Some(id) = id {
                    self.list.input = prev.input;
                    self.refresh_search();
                    self.run_item_id(&id, ctx);
                }
                self.list.prev_list = ListSnapshot::default();
                return;
            }
            DigitVerdict::NotADigit | DigitVerdict::NotAnAppend => {}
            other => {
                // Only worth a line when a digit was actually involved.
                if self
                    .list
                    .input
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_digit())
                {
                    log_line(&format!(
                        "digit: {:?} -> keep input ({}; prev={:?} {} rows, now {} rows)",
                        self.list.input,
                        other.reason(),
                        prev.input,
                        prev.ids.len(),
                        self.list.results.len()
                    ));
                }
            }
        }
        self.snapshot_list();
    }

    /// Remember the list on screen, for the next keystroke's trailing digit.
    pub(crate) fn snapshot_list(&mut self) {
        let ids = self
            .list
            .results
            .iter()
            .filter_map(|sc| self.items.get(sc.idx).map(|it| it.item.id.clone()))
            .collect();
        self.list.prev_list = ListSnapshot {
            input: self.list.input.clone(),
            ids,
        };
    }

    /// `#N`: run the Nth row of what the list shows for the query before `#`.
    ///
    /// The current `self.list.results` are already that list — `refresh_search` uses
    /// the text before `#` as the query.
    pub(super) fn run_selector(&mut self, row: usize, ctx: &egui::Context) {
        if row >= self.list.results.len() {
            self.status = format!(
                "没有第 {} 项（当前 {} 项）",
                row + 1,
                self.list.results.len()
            );
            log_line(&format!(
                "selector: {:?} -> no row {}",
                self.list.input,
                row + 1
            ));
            return;
        }
        let id = self.row(self.list.results[row].idx).item.id.clone();
        log_line(&format!(
            "selector: {:?} -> run row {} ({} rows shown)",
            self.list.input,
            row + 1,
            self.list.results.len()
        ));
        self.list.input = split_selector(self.list.input.trim()).0.to_owned();
        self.refresh_search();
        self.run_item_id(&id, ctx);
        self.list.prev_list = ListSnapshot::default();
    }

    /// Run an item by id — used by the digit rules, which point at a row of a
    /// list that may have been rebuilt (or emptied) since.
    pub(super) fn run_item_id(&mut self, id: &str, ctx: &egui::Context) {
        if let Some(idx) = self.items.iter().position(|it| it.item.id == id) {
            self.select_id(id);
            self.execute_index(idx, ctx);
        }
    }
    /// Pull one item's statistics back out of the store.
    ///
    /// `bump_frecency` writes to the database, but the in-memory index holds its
    /// own copy — without this the launch count and the ranking weight stayed
    /// stale until the next restart.
    pub(super) fn refresh_frecency(&mut self, id: &str) {
        let frec = self.store.get_frecency(id);
        if let Some(indexed) = self.items.iter_mut().find(|i| i.item.id == id) {
            indexed.launches = frec.count;
            indexed.frec_bonus = frecency_bonus(&frec);
            indexed.last_used = frec.last_used;
        }
    }

    /// Ask the icon worker for the icons of whatever the list currently shows.
    pub(super) fn prefetch_visible_icons(&mut self) {
        let targets: Vec<String> = self
            .list
            .results
            .iter()
            .filter_map(|sc| self.row(sc.idx).item.icon_target().map(str::to_string))
            .collect();
        for target in targets {
            let _ = self.icons.get(&target);
        }
    }

    pub(crate) fn refresh_search(&mut self) {
        self.list.results.clear();
        self.calc_result = None;
        if (self.files.active || self.calc_mode) && Prefix::of(&self.list.input).is_none() {
            self.reset_status();
        }
        // `=1+2`: the box is a calculator, so there is no list at all — and no
        // search, no digit rules, nothing that could hijack the expression.
        self.calc_mode = !self.manager.active && is_calc_mode(&self.list.input);
        // `@report`: rows come from Everything, not from the item list.
        self.files.active =
            !self.calc_mode && !self.manager.active && is_file_mode(&self.list.input);
        if self.files.active {
            self.refresh_file_rows();
            return;
        }
        if self.calc_mode {
            let expr = calc_expression(&self.list.input);
            self.calc_result = eval_calc(expr);
            self.status = if self.calc_result.is_some() {
                "计算器：回车不做任何事，Esc 清空".to_string()
            } else {
                "输入算式，例如 =1+2（支持 + - * / % ^ 与括号）".to_string()
            };
            return;
        }
        // `b#3`: everything from `#` on is a row selector, not search text, so
        // the list keeps showing what you are choosing from while you type it.
        let manage = self.manager.active;
        let query = if manage {
            self.list.input.trim()
        } else {
            split_selector(self.list.input.trim()).0
        };
        let path_query = manage.then(|| query.to_lowercase());
        // The manager's "where did this come from" switch is a *view* of the
        // manager, not a launcher-wide setting. Applying it to normal searches
        // made items vanish the moment you typed: 2026-10-31, after the user
        // picked 自动发现 and then 清理失效, `hlc` returned only auto-discovered
        // rows while the empty box still listed `hlclient` right there.
        let filter = self.manager.filter();
        let recent_only = self.list.recent_only;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if recent_only {
            // `Ctrl+L`: AltRun's 最近列表 — what has actually been used lately,
            // most recent first. Nothing used in the window means an empty list,
            // which is honest (and the status line says what the list is).
            for (idx, it) in self.items.iter().enumerate() {
                if is_recent(it.last_used, now) {
                    self.list.results.push(Scored {
                        idx,
                        score: it.last_used as f64,
                        // Not a search hit at all: this list is "what you used
                        // lately", so every row is as strong as every other.
                        strong: true,
                        hit_indices: Vec::new(),
                    });
                }
            }
        } else if query.is_empty() && manage {
            // Manager, no filter: every item there is, most used first — the
            // ones that were never launched pile up at the bottom, which is
            // exactly what you go looking for when tidying up.
            for (idx, it) in self.items.iter().enumerate() {
                if filter.is_some_and(|f| !f.matches(&it.item.source.provider)) {
                    continue;
                }
                self.list.results.push(Scored {
                    idx,
                    score: it.launches as f64,
                    strong: true,
                    hit_indices: Vec::new(),
                });
            }
        } else if query.is_empty() {
            // Idle: show everything ranked by frecency.
            for (idx, it) in self.items.iter().enumerate() {
                self.list.results.push(Scored {
                    idx,
                    score: it.frec_bonus,
                    strong: true,
                    hit_indices: Vec::new(),
                });
            }
        } else {
            let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
            let mut buf: Vec<char> = Vec::new();
            let mut idx_buf: Vec<u32> = Vec::new();
            for (idx, it) in self.items.iter().enumerate() {
                if filter.is_some_and(|f| !f.matches(&it.item.source.provider)) {
                    continue;
                }
                if let Some(sc) = rank_item(
                    idx,
                    it,
                    query,
                    &pattern,
                    &mut self.matcher,
                    &mut buf,
                    &mut idx_buf,
                ) {
                    self.list.results.push(sc);
                } else if let Some(q) = &path_query
                    && it
                        .item
                        .icon_target()
                        .is_some_and(|s| s.to_lowercase().contains(q))
                {
                    self.list.results.push(Scored {
                        idx,
                        score: 0.,
                        strong: false,
                        hit_indices: vec![],
                    });
                }
            }

            // Calculator: pure math expression.
            // (The calculator used to live here, evaluating any query that
            // looked like an expression. It moved behind the `=` prefix — see
            // `is_calc_mode` — because the bare-digit rules ate the leading
            // number of `1+2` from an empty box.)
        }
        // The sorting below has to know what "most recent" means for Ctrl+L.
        // A field slice, not `self.row(..)`: a method call captures all of `self`
        // and collides with the mutable borrow of `self.list.results`.
        let rows: &[Indexed] = if self.files.active {
            &self.files.rows
        } else {
            &self.items
        };
        if manage && self.manager.broken_only {
            self.list
                .results
                .retain(|sc| rows[sc.idx].item.health == crate::Health::Broken);
        }
        if manage && let Some((column, desc)) = self.manager.sort {
            self.list.results.sort_by(|a, b| {
                let (a, b) = (&rows[a.idx], &rows[b.idx]);
                let order = column.compare(a, b);
                (if desc { order.reverse() } else { order })
                    .then_with(|| a.item.title.cmp(&b.item.title))
            });
        } else if recent_only {
            self.list.results.sort_by(|a, b| {
                rows[b.idx]
                    .last_used
                    .cmp(&rows[a.idx].last_used)
                    .then_with(|| rows[a.idx].item.title.cmp(&rows[b.idx].item.title))
            });
        } else if manage && query.is_empty() {
            // Same ordering as the score above, with the title as the tiebreak
            // so the list does not shuffle between frames.
            self.list.results.sort_by(|a, b| {
                let (la, lb) = (rows[a.idx].launches, rows[b.idx].launches);
                lb.cmp(&la)
                    .then_with(|| rows[a.idx].item.title.cmp(&rows[b.idx].item.title))
            });
        } else {
            self.list.results.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        // The manager is the place where seeing *everything* is the point: no
        // score gate and no eight-row cap, it scrolls instead.
        if !query.is_empty() && !manage && !recent_only {
            // Short queries mean "something *starting* with this": a one-letter
            // query fuzzy-matches most of a 200-item list (`e` hit 125 of them),
            // and the padding below the real matches is the noise a user
            // notices. Longer queries keep the fuzzy reach.
            if query.chars().count() < MIN_FUZZY_CHARS {
                self.list.results.retain(|sc| sc.strong);
            }
            apply_score_gate(&mut self.list.results);
        }
        if !manage {
            self.list.results.truncate(MAX_ROWS);
        }
        self.list.selected = self
            .list
            .selected
            .min(self.list.results.len().saturating_sub(1));
    }
}
