use crate::{Action, BuiltinVerb, Effect, Item, integrate};

// ---------------------------------------------------------------------------
// Parameter prompt (P1-1)
// ---------------------------------------------------------------------------

/// An open parameter prompt.
///
/// AltRun popped a modal dialog here (`frmParam`: a combobox holding the
/// parameter history). MxRun keeps the two stages — pick the command, then say
/// what to give it — but not the second window: the top box *becomes* the
/// parameter field and the list becomes the suggestion list, so the window
/// never changes size and nothing steals focus (see `docs/开发进度.md` §4).
pub(crate) struct Prompt {
    /// The command being launched, cloned: while the prompt is open the result
    /// list is no longer what is on screen, so an index into it would be a trap.
    pub(crate) item: Item,
    pub(crate) action: Action,
    /// Parameter history for this item, `(value, uses)`, already sorted by use
    /// count. Loaded once when the prompt opens, so typing never touches the
    /// database.
    pub(crate) history: Vec<(String, u32)>,
    /// Indices into `history` matching what is typed right now.
    pub(crate) suggestions: Vec<usize>,
    /// Highlighted suggestion (Up/Down). `None` = "use what I typed".
    pub(crate) cursor: Option<usize>,
    /// What the user typed.
    pub(crate) text: String,
    /// True when the text *is* the command line ([`BuiltinVerb::RunInput`]).
    pub(crate) run_line: bool,
}

impl Prompt {
    pub(crate) fn new(item: Item, action: Action, history: Vec<(String, u32)>) -> Self {
        let run_line = matches!(
            action.effect,
            Effect::Builtin {
                verb: BuiltinVerb::RunInput
            }
        );
        let mut prompt = Self {
            item,
            action,
            history,
            suggestions: Vec::new(),
            cursor: None,
            text: String::new(),
            run_line,
        };
        prompt.refilter();
        prompt
    }

    /// Recompute the suggestions after the text changed. Typing also drops the
    /// highlight: it means "I want my own text, not a remembered one".
    pub(crate) fn refilter(&mut self) {
        self.suggestions = filter_history(&self.history, &self.text);
        self.cursor = None;
    }

    /// What Enter will use: the highlighted suggestion, else the typed text.
    pub(crate) fn value(&self) -> String {
        match self.cursor.and_then(|i| self.suggestions.get(i)) {
            Some(&h) => self.history[h].0.clone(),
            None => self.text.trim().to_string(),
        }
    }

    pub(crate) fn move_cursor(&mut self, delta: isize) {
        if self.suggestions.is_empty() {
            self.cursor = None;
            return;
        }
        let last = self.suggestions.len() as isize - 1;
        self.cursor = Some(match self.cursor {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, last) as usize,
        });
    }

    pub(crate) fn empty_hint(&self) -> &'static str {
        if self.run_line {
            "输入要运行的命令（Esc 返回）"
        } else {
            "请输入参数（Esc 返回）"
        }
    }
}

/// Indices of the history entries containing `query`, case-insensitively.
/// An empty query keeps everything (the store already sorted by use count).
pub(crate) fn filter_history(history: &[(String, u32)], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    history
        .iter()
        .enumerate()
        .filter(|(_, (value, _))| q.is_empty() || value.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect()
}

// ---------------------------------------------------------------------------
// Add / edit card (the way items get in)
// ---------------------------------------------------------------------------

/// Where the card came from — it decides what happens when it closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddOrigin {
    /// Right-click / 发送到 / `MxRun.exe "<path>"`. The launcher was never on
    /// screen, so confirming or cancelling leaves nothing behind (AltRun's
    /// "不打扰", `docs/AltRun交互规格.md` §11).
    External,
    /// Opened from the launcher itself (F2): closing returns to the list.
    Launcher,
}

/// The command line behind an action, when it has one. `None` for the effects
/// that are not a command (builtin verbs, clipboard, reveal) — those cannot be
/// meaningfully edited as text.
pub(crate) fn action_command(action: &Action) -> Option<&str> {
    match &action.effect {
        Effect::Open { target } => Some(target),
        Effect::Run { line } => Some(line),
        _ => None,
    }
}

/// The add / edit card: the same three fields AltRun's `frmShortCut`
/// pre-filled (关键字 / 名称 / 命令行), in the same window instead of a second
/// one.
pub(crate) struct AddForm {
    pub(crate) origin: AddOrigin,
    /// The item being changed (F2). `None` = creating a new one.
    pub(crate) editing: Option<Item>,
    /// The path this came in as. Identity for re-adds: same file, same row.
    pub(crate) source_path: String,
    /// Paths still waiting behind this one (a multi-file right-click).
    pub(crate) queue: Vec<String>,
    pub(crate) keyword: String,
    pub(crate) title: String,
    pub(crate) command: String,
    /// Select the prefilled keyword once on the card's first frame so typing
    /// immediately replaces it (e.g. turning `snow_shot` into a short trigger
    /// without deleting it first). Never re-applied on later Tab/mouse focus.
    pub(crate) select_keyword_on_open: bool,
    /// The first Enter on a colliding keyword only warns; the second replaces.
    pub(crate) overwrite_asked: bool,
    /// Why the last attempt was refused.
    pub(crate) error: String,
}

impl AddForm {
    /// A new item derived from a path (the right-click / 发送到 flow).
    pub(crate) fn from_path(path: &str, queue: Vec<String>) -> Self {
        let item = integrate::item_from_path(path);
        let command = item
            .default_action()
            .and_then(action_command)
            .unwrap_or_default()
            .to_string();
        Self {
            origin: AddOrigin::External,
            editing: None,
            source_path: path.to_string(),
            queue,
            keyword: item.keywords.first().cloned().unwrap_or(item.title.clone()),
            title: item.title.clone(),
            command,
            select_keyword_on_open: true,
            overwrite_asked: false,
            error: String::new(),
        }
    }

    /// An empty card, seeded with the query that matched nothing — AltRun's
    /// other way in ("无此项 "%s", 添加它?", `frmALTRun.pas:748-752`).
    pub(crate) fn blank(seed: &str) -> Self {
        Self {
            origin: AddOrigin::Launcher,
            editing: None,
            source_path: String::new(),
            queue: Vec::new(),
            keyword: seed.to_string(),
            title: seed.to_string(),
            command: String::new(),
            select_keyword_on_open: true,
            overwrite_asked: false,
            error: String::new(),
        }
    }

    /// The same card, filled in from an existing item (F2 编辑). `None` when the
    /// item has no editable command line (builtin verb, clipboard copy…).
    pub(crate) fn from_item(item: Item) -> Option<Self> {
        let command = action_command(item.default_action()?)?.to_string();
        Some(Self {
            origin: AddOrigin::Launcher,
            source_path: item.source.external_id.clone(),
            keyword: item
                .keywords
                .first()
                .cloned()
                .unwrap_or_else(|| item.title.clone()),
            title: item.title.clone(),
            command,
            editing: Some(item),
            queue: Vec::new(),
            select_keyword_on_open: true,
            overwrite_asked: false,
            error: String::new(),
        })
    }

    pub(crate) fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// "添加" or "保存", depending on what the card is doing.
    pub(crate) fn confirm_label(&self) -> &'static str {
        if self.is_editing() {
            "保存"
        } else {
            "添加"
        }
    }

    pub(crate) fn heading(&self) -> &'static str {
        if self.is_editing() {
            "✎ 编辑快捷项"
        } else {
            "＋ 添加快捷项"
        }
    }
}

/// A short note that shows itself for a couple of seconds and then takes the
/// window away with it.
///
/// Used for the one case where the add flow leaves something behind that the
/// user did not ask for: MxRun was **not** running, so the right-click started
/// it, and after the item is stored the process stays resident in the tray with
/// the hotkey registered (`docs/开发进度.md` §2.11). AltRun simply exited there;
/// the user asked for "stay resident, but say so".
pub(crate) struct Toast {
    /// When it should disappear.
    pub(crate) until: std::time::Instant,
    pub(crate) title: String,
    pub(crate) body: String,
}
