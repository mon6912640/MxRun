use crate::input::Prefix;
use crate::search::{Indexed, Scored};
use crate::ui::forms::AddForm;
use crate::ui::rows::truncate_chars;
use crate::window::hide_window;
use crate::{
    Action, ArgSpec, Duration, Health, Item, LaunchMode, MxRunApp, Source, egui, exec, filesearch,
    log_line,
};

/// A path that fits one line: complete while it can be, elided in the **middle**
/// when it cannot.
///
/// The first version kept only the last three components (`…\EdgeCore\Optimized`),
/// which threw away where the file actually lives — the user asked "why is the
/// path incomplete?" (2026-09-19) and he was right: for finding a file, the drive
/// and the top level matter as much as the immediate parent.
///
/// Middle elision keeps both ends: `C:\…\Microsoft\Edge\Optimized`. The complete
/// path is still one hover away (see the row's tooltip).
pub(crate) fn elide_path(path: &str, max_chars: usize) -> String {
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    let parts: Vec<&str> = path.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        return truncate_chars(path, max_chars);
    }
    let head = parts[0]; // drive or UNC root
    // Add components from the end until the budget is gone, then join.
    let mut tail: Vec<&str> = Vec::new();
    let mut used = head.chars().count() + 3; // "…\" around the ellipsis
    for part in parts[1..].iter().rev() {
        let cost = part.chars().count() + 1;
        if used + cost > max_chars {
            break;
        }
        used += cost;
        tail.push(part);
    }
    if tail.is_empty() {
        return truncate_chars(path, max_chars);
    }
    tail.reverse();
    let joined = format!("{head}\\…\\{}", tail.join("\\"));
    // Hard cap last: one component can be long all by itself (a Chrome extension
    // id, a version folder), and the row must stay one line whatever happens.
    truncate_chars(&joined, max_chars)
}

/// How many characters a file row's folder line may use.
///
/// Measured against the card, not guessed: the row's detail line gets ~500 px and
/// the font is 12 px, so ~72 characters is where it stops wrapping. The first
/// attempt used 92 and the screenshot showed exactly the ragged two-line rows the
/// elision exists to prevent (2026-09-19).
pub(crate) const PATH_DETAIL_CHARS: usize = 72;

/// Short label for a file row: AltRun's command categories ("应用") say nothing
/// about a `.dll` or a `.sqlite` — those are just files.
pub(crate) fn file_category(is_dir: bool) -> (&'static str, &'static str) {
    if is_dir {
        ("📁", "文件夹")
    } else {
        ("📄", "文件")
    }
}

/// The folder a file lives in, ready for a row's detail line.
pub(crate) fn folder_of(path: &str) -> String {
    let parent = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    elide_path(&parent, PATH_DETAIL_CHARS)
}

/// The folder a file lives in, shortened from the left so the interesting end
/// (the last two levels) survives: `…\Network\Reporting`.
///
/// `exec::run` takes an `Item` because most effects need one, but opening a path
/// only needs the action. This keeps the file rows out of the item model while
/// still going through the one execution path.
pub(crate) fn file_stub_item(path: &str) -> Item {
    Item {
        id: format!("file:{path}"),
        title: path.to_string(),
        subtitle: String::new(),
        keywords: Vec::new(),
        actions: Vec::new(),
        arg: ArgSpec::default(),
        launch: LaunchMode::Normal,
        working_dir: None,
        source: Source {
            provider: "file".to_string(),
            external_id: path.to_string(),
        },
        health: Health::Ok,
    }
}

/// Build `@` mode's transient rows **and** the index list that points at them.
///
/// One function for both, deliberately: they are two halves of the same fact, and
/// keeping them in step by hand is what produced an index-out-of-bounds panic in
/// the render loop (see [`MxRunApp::build_file_rows`]). Pure, so the invariant is
/// covered by a test.
pub(crate) fn file_rows_for(
    hits: &[filesearch::FileHit],
    opened: &std::collections::HashMap<String, u32>,
) -> (Vec<Indexed>, Vec<Scored>) {
    let rows: Vec<Indexed> = hits
        .iter()
        .enumerate()
        .map(|(i, hit)| {
            let name = std::path::Path::new(&hit.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| hit.path.clone());
            let item = Item {
                // Transient by construction: this id never reaches the store, it
                // only has to be unique among these rows.
                id: format!("file:{i}:{}", hit.path),
                title: name,
                // The folder, not the whole path: the file name is already the
                // title, and a full path wraps to two lines, which makes every row
                // a different height.
                subtitle: folder_of(&hit.path),
                keywords: vec![hit.path.clone()],
                actions: vec![Action::open(&hit.path)],
                arg: ArgSpec::default(),
                launch: LaunchMode::Normal,
                working_dir: None,
                source: Source {
                    provider: "file".to_string(),
                    external_id: hit.path.clone(),
                },
                health: Health::Ok,
            };
            Indexed {
                searchable: item.haystack().to_lowercase(),
                title_chars: item.title.chars().count(),
                keywords_lower: vec![hit.path.to_lowercase()],
                frec_bonus: 0.0,
                launches: opened.get(&hit.path).copied().unwrap_or(0),
                last_used: hit.modified,
                item,
            }
        })
        .collect();
    let scores: Vec<Scored> = (0..rows.len())
        .map(|idx| Scored {
            idx,
            // Everything already ranked; the row order *is* the ranking.
            score: (rows.len() - idx) as f64,
            strong: true,
            hit_indices: Vec::new(),
        })
        .collect();
    (rows, scores)
}

/// Noise-exclusion fragments are stored as one config string. `;` separates them
/// on disk (the fragments themselves contain `\`), but the settings box shows one
/// per line — and accepts both, so a paste of either shape works.
const EXCLUSION_SEP: char = ';';

pub(crate) fn split_exclusions(raw: &str) -> Vec<String> {
    raw.split([EXCLUSION_SEP, '\n', '\r'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// One per line, which is what the settings text box wants.
pub(crate) fn exclusions_for_edit(list: &[String]) -> String {
    list.join("\n")
}

pub(crate) fn join_exclusions(list: &[String]) -> String {
    list.join(&EXCLUSION_SEP.to_string())
}

/// How long the box waits after the last keystroke before asking Everything —
/// long enough that typing "report" is one query, short enough to feel instant.
pub(crate) const FILE_DEBOUNCE_MS: u64 = 120;

/// Rows `@` mode shows at once. Deliberately **not** `MAX_ROWS`: the user asked
/// for file results to be capped independently (2026-09-19), because scrolling a
/// long list is the point of searching the disk.
pub(crate) const FILE_ROWS: usize = 40;

/// How many rows the card is tall in `@` mode (the user picked a taller card for
/// file search, 2026-09-19).
pub(crate) const FILE_CARD_ROWS: usize = 14;

/// How tall one row really is — measured, not guessed.
///
/// The first `file_card_size` assumed 35 px per row, so the card that was supposed
/// to show 14 rows showed about nine and a half — visible in the user's own
/// `@ever` screenshot (2026-09-19). 51 px is what a row takes: a 17 px title, a
/// 12 px detail line, the frame's margins and the gap between rows.
pub(crate) const ROW_HEIGHT: f32 = 51.0;

/// Everything above and below the list: the title strip, the search box and the
/// status line. Measured the same way as [`ROW_HEIGHT`] — at 115 the fourteenth
/// row was clipped by the status bar, at 132 the last row still was.
pub(crate) const LIST_CHROME: f32 = 168.0;

impl MxRunApp {
    /// Turn the current `@` query into rows.
    ///
    /// Three cases, in order:
    /// * no `es.exe` → one row that says so (never a silent empty list);
    /// * empty query → the files MxRun opened recently, from `frec:file:`;
    /// * anything else → whatever the background search last answered. A stale
    ///   answer (for an older query) is ignored, and a new query is only handed
    ///   to Everything after [`FILE_DEBOUNCE_MS`], so typing "report" is one
    ///   process, not six.
    pub(crate) fn refresh_file_rows(&mut self) {
        self.files.rows.clear();
        self.list.results.clear();
        let query = Prefix::Files.strip(&self.list.input).to_string();

        if !self.search_tools.any() {
            let msg = "找不到 es.exe 或 ae.exe —— 设置 → 文件搜索 里有下载和设置指引";
            self.files.error = Some(msg.to_string());
            self.files.hits.clear();
            // The status bar says it too: that is where the eye lands first.
            self.note_status(format!("文件搜索不可用：{msg}"));
            return;
        }

        if query.is_empty() {
            // Recently opened files: the launcher's own memory, no disk search.
            self.files.pending = None;
            self.files.error = None;
            // The list is about to stop being a search answer, so the "which
            // query do these hits belong to" marker has to be dropped with it.
            // Left behind, it made re-typing the query you searched last time
            // look *already answered*: the recents list stayed on screen under
            // "19 个结果" and no search was ever sent — the reported "clear the
            // box, type @hljy again, nothing happens, add a '-' and it works"
            // (2026-11-02). Only the dash changed the query, which is what
            // finally armed a search.
            self.files.answered.clear();
            let mut recent: Vec<(String, u32, u64)> = self
                .files
                .opened
                .iter()
                .map(|(path, count)| (path.clone(), *count, 0u64))
                .collect();
            recent.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            recent.truncate(FILE_ROWS);
            self.files.hits = recent
                .into_iter()
                .map(|(path, _, _)| filesearch::FileHit {
                    is_dir: std::path::Path::new(&path).is_dir(),
                    path,
                    modified: 0,
                })
                .collect();
            let status = if self.files.hits.is_empty() {
                format!(
                    "文件搜索 · 输入关键字开始搜索（{} 索引）",
                    self.file_index_name()
                )
            } else {
                format!("文件搜索 · 最近打开过的 {} 个文件", self.files.hits.len())
            };
            self.note_status(status);
        } else {
            // A query that is neither answered nor in flight needs its debounce
            // clock started. Doing it here as well as in `poll_file_search`
            // covers the frame where the input changed but the poll ran first.
            if self.files.answered != query && self.files.job.is_none() {
                // The previous query's failure says nothing about this one; a
                // stale error would be shown as this query's answer.
                self.files.error = None;
                match &self.files.pending {
                    Some((pending, _)) if *pending == query => {}
                    _ => self.files.pending = Some((query.clone(), std::time::Instant::now())),
                }
            }
            // One status for all three cases, derived from the state itself —
            // see `file_status`. Writing it from two places is what let the bar
            // stick on 搜索中… (2026-10-13).
            let status = self.file_status(&query);
            self.note_status(status);
            // The launcher can hand off a query directly, without first
            // showing bare '@'. Don't offer rows from a previous search.
            if self.files.answered != query {
                return;
            }
        }

        self.build_file_rows();
    }

    /// What the status bar says in `@` mode, derived from the search state.
    /// Whose index `@` mode searches, for the status texts: anything's when
    /// `ae.exe` answered last or is the only tool, Everything's otherwise.
    pub(crate) fn file_index_name(&self) -> &'static str {
        let ae = self.files.engine == Some(filesearch::Engine::Ae)
            || (self.search_tools.es.is_none() && self.search_tools.ae.is_some());
        if ae { "anything" } else { "Everything" }
    }

    pub(crate) fn file_status(&self, query: &str) -> String {
        if let Some(err) = &self.files.error {
            return format!("文件搜索失败：{err}");
        }
        if self.files.answered == query {
            return if self.files.hits.is_empty() {
                format!("没有匹配的文件（{} 索引里没找到）", self.file_index_name())
            } else if self.files.engine == Some(filesearch::Engine::Ae)
                && self.search_tools.es.is_some()
            {
                // es.exe is there but failed: say who stood in for it.
                format!(
                    "{} 个结果 · es.exe 不可用，来自 ae.exe · {}",
                    self.files.hits.len(),
                    Prefix::Files.hint()
                )
            } else {
                format!(
                    "{} 个结果 · {}",
                    self.files.hits.len(),
                    Prefix::Files.hint()
                )
            };
        }
        format!("文件搜索「{query}」· 搜索中…")
    }

    /// Assign the status bar and log a transition. The log line is not
    /// decoration: "the bar is stuck on 搜索中…" is only diagnosable if the
    /// frames that set it are visible (2026-10-13).
    pub(crate) fn note_status(&mut self, status: String) {
        if self.status != status {
            if self.files.active {
                log_line(&format!("status: {:?} -> {:?}", self.status, status));
            }
            self.status = status;
        }
    }

    /// Rows for `self.files.hits`, as transient [`Indexed`] entries.
    ///
    /// Rows and their `Scored` index list are built **together and assigned
    /// together**. The previous version pushed onto `self.list.results` while
    /// `refresh_search` cleared it, so during typing the two could disagree: the
    /// list shrank to 7 hits while `results` still held indices from the previous
    /// 40-hit answer, and the renderer's `file_rows[sc.idx]` panicked with
    /// `the len is 7 but the index is 7` — killing the process on the spot
    /// (user report: "输入 @ever 就会退出", 2026-09-19).
    pub(crate) fn build_file_rows(&mut self) {
        let (rows, scores) = file_rows_for(&self.files.hits, &self.files.opened);
        self.files.rows = rows;
        self.list.results = scores;
        self.list.selected = self
            .list
            .selected
            .min(self.list.results.len().saturating_sub(1));
    }

    /// Fire the debounced query and pick up finished answers. Called once per
    /// frame while `@` mode is on.
    pub(crate) fn poll_file_search(&mut self, ctx: &egui::Context) {
        // 1. Finished answers.
        if let Some(rx) = &self.files.job {
            match rx.try_recv() {
                Ok((query, result)) => {
                    self.files.job = None;
                    // Drop answers for text the user has already moved past.
                    if Prefix::Files.strip(&self.list.input) == query {
                        self.apply_file_result(query, result);
                    } else {
                        // ⚠️ The answer was for text that is already gone — drop it,
                        // **but re-arm the debounce for what is in the box now**.
                        //
                        // Without this, the current query is never sent: `file_pending`
                        // is only set from `refresh_file_rows`, which runs when the
                        // *input changes*, and the input is no longer changing while the
                        // user waits. The result was a status bar stuck on 搜索中… that
                        // only resolved after another keystroke or backspace
                        // (user report 2026-10-13: "打字打得快的话，状态栏会一直显示搜索中").
                        let current = Prefix::Files.strip(&self.list.input).to_string();
                        log_line(&format!(
                            "files: dropped stale {:?}, re-arming {:?}",
                            query, current
                        ));
                        self.files.pending = Some((current, std::time::Instant::now()));
                        ctx.request_repaint_after(Duration::from_millis(FILE_DEBOUNCE_MS));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.files.job = None;
                    self.files.error = Some("文件搜索线程意外结束".to_string());
                }
            }
        }
        // 2. The debounce clock.
        if self.files.job.is_none()
            && let Some((query, started)) = self.files.pending.clone()
            && started.elapsed() >= Duration::from_millis(FILE_DEBOUNCE_MS)
            && Prefix::Files.strip(&self.list.input) == query
        {
            self.files.pending = None;
            log_line(&format!("files: sending {:?}", query));
            self.start_file_search(ctx, query);
        }
        // While something is in flight, keep the frames coming so the answer is
        // picked up without another keystroke.
        if self.files.job.is_some() || self.files.pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Hand a query to a background thread: `es.exe` blocks for tens of
    /// milliseconds, which is far too long for the UI thread.
    pub(crate) fn start_file_search(&mut self, ctx: &egui::Context, query: String) {
        if !self.search_tools.any() {
            return;
        }
        let tools = self.search_tools.clone();
        let exclusions = self.file_exclusions.clone();
        let exclusions_on = self.file_exclusions_on;
        let opened = self.files.opened.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let q = query.clone();
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let result =
                filesearch::search(&tools, &q, FILE_ROWS, &exclusions, exclusions_on, &opened);
            // Timing matters for this feature: a query that takes seconds is what
            // makes keystrokes land "while a search is in flight" (2026-10-13).
            log_line(&format!(
                "files: worker {:?} took {}ms ({} hits via {})",
                q,
                t0.elapsed().as_millis(),
                result.as_ref().map(|(h, _)| h.len()).unwrap_or(0),
                result.as_ref().map(|(_, e)| e.exe_name()).unwrap_or("-")
            ));
            let _ = tx.send((q, result));
            ctx.request_repaint();
        });
        self.files.job = Some(rx);
    }

    pub(crate) fn apply_file_result(
        &mut self,
        query: String,
        result: Result<(Vec<filesearch::FileHit>, filesearch::Engine), String>,
    ) {
        match result {
            Ok((hits, engine)) => {
                log_line(&format!(
                    "files: {:?} -> {} hits ({})",
                    query,
                    hits.len(),
                    engine.exe_name()
                ));
                self.files.error = None;
                self.files.engine = Some(engine);
                self.files.hits = hits;
            }
            Err(why) => {
                log_line(&format!("files: {:?} failed: {why}", query));
                self.files.error = Some(why);
                self.files.hits.clear();
            }
        }
        self.files.answered = query;
        self.list.selected = 0;
        self.build_file_rows();
        // One derivation for the status text (`file_status`), not a second copy
        // of the same if/else: two writers is how the bar got stuck on 搜索中…
        // in the first place (2026-10-13).
        let status = self.file_status(&self.files.answered.clone());
        self.note_status(status);
    }

    /// `Ctrl+C` in `@` mode: the file's full path (what you paste into another
    /// program, and the only sensible thing to copy from a file row).
    pub(crate) fn copy_file_path(&mut self) {
        let Some(hit) = self
            .list
            .results
            .get(self.list.selected)
            .and_then(|sc| self.files.hits.get(sc.idx))
            .cloned()
        else {
            return;
        };
        match exec::run(&file_stub_item(&hit.path), &Action::copy(&hit.path)) {
            exec::Outcome::Started => {
                log_line(&format!("files: copied path {:?}", hit.path));
                self.status = format!("已复制路径：{}", hit.path);
            }
            other => self.status = format!("复制失败：{other:?}"),
        }
    }

    /// `Enter` on a file row: hand it to the shell (a folder opens in Explorer,
    /// an `.exe`/`.lnk` runs, anything else opens in its default program) and
    /// count the open, so the next search ranks it higher.
    pub(crate) fn open_file_index(&mut self, idx: usize, ctx: &egui::Context) {
        let Some(hit) = self.files.hits.get(idx).cloned() else {
            return;
        };
        if std::env::var_os("MXRUN_SELFTEST_DRYRUN").is_some() {
            log_line(&format!("dryrun: would open file {:?}", hit.path));
            return;
        }
        match exec::run(&file_stub_item(&hit.path), &Action::open(&hit.path)) {
            exec::Outcome::Started => {
                // Remembered as a *file* open: `frec:file:<path>` is a separate
                // namespace from the item frecency, so the item list stays clean.
                self.store.bump_frecency(&format!("file:{}", hit.path));
                self.files.opened = self.store.file_open_counts();
                log_line(&format!("files: opened {:?}", hit.path));
                self.status = format!("已打开：{}", hit.path);
                self.list.input.clear();
                self.refresh_search();
                hide_window(ctx);
            }
            other => {
                log_line(&format!("files: open failed {:?} -> {other:?}", hit.path));
                self.status = format!("打开失败：{}", hit.path);
            }
        }
    }

    /// `Ctrl+Enter` on a file row: show it in Explorer with the file selected.
    pub(crate) fn reveal_file_index(&mut self, idx: usize) {
        let Some(hit) = self.files.hits.get(idx).cloned() else {
            return;
        };
        match exec::run(
            &file_stub_item(&hit.path),
            &Action::reveal(hit.path.clone()),
        ) {
            exec::Outcome::Started => {
                log_line(&format!("files: reveal {:?}", hit.path));
                self.status = format!("已在资源管理器中定位：{}", hit.path);
            }
            other => self.status = format!("定位失败：{other:?}"),
        }
    }

    /// `Ctrl+S` on a file row: keep it as a real entry.
    ///
    /// The bridge between the two halves of the launcher — a file you keep coming
    /// back to becomes a command with a keyword, through the same add form
    /// everything else uses.
    pub(crate) fn pin_file_index(&mut self, idx: usize) {
        let Some(hit) = self.files.hits.get(idx).cloned() else {
            return;
        };
        self.add = Some(AddForm::blank(&hit.path));
        // Say why the add form appeared with something already in it.
        self.status = format!("把「{}」固定成条目：确认关键字后保存", hit.path);
        self.want_focus = true;
        log_line(&format!("files: pin {:?}", hit.path));
    }
}
