use eframe::egui::{self, Key};

/// Which row a digit key asks for, given the modifiers that are held.
///
/// **A bare digit is never a command.** Digits are how you search for the items
/// that have them in their name — `360安全卫士`, `7-Zip`, `1password` — and a
/// launcher that swallowed `7` would make those unreachable. AltRun drew the
/// same line: its number keys only fire with `Alt` or `Ctrl`
/// (`frmALTRun.pas:1566`).
///
/// The tenth row is `0`, exactly as AltRun printed it in its index column.
pub(crate) fn digit_row(key: Key, ctrl: bool, alt: bool) -> Option<usize> {
    use egui::Key::*;
    if !ctrl && !alt {
        return None;
    }
    Some(match key {
        Num1 => 0,
        Num2 => 1,
        Num3 => 2,
        Num4 => 3,
        Num5 => 4,
        Num6 => 5,
        Num7 => 6,
        Num8 => 7,
        Num9 => 8,
        Num0 => 9,
        _ => return None,
    })
}

/// A bare digit runs a row **only while the search box is empty**.
///
/// With text in the box, digits are search text — `python 3.12`, `3.12`, `win
/// 11` all have to be typeable. The empty-box half is the same idea as AltRun's
/// "space with an empty box runs the first item": with nothing typed, a key is
/// a command; once you are typing, it is input.
///
/// Cost, measured before choosing it: no item in the real lists starts with a
/// digit (0 of 175 Start Menu shortcuts, 0 of 72 curated keywords), so nothing
/// becomes unreachable — and a digit-leading query can still be found by any
/// of its later characters ("zip" finds 7-Zip).
pub(crate) fn bare_digit_row(key: Key, input_is_empty: bool) -> Option<usize> {
    if !input_is_empty {
        return None;
    }
    digit_row(key, true, false)
}

/// `;` runs the second row and `'` the third — AltRun's own shortcuts
/// (`frmALTRun.pas:1588-1594`), kept as they were. The price is that neither
/// character can be typed into the search box; AltRun's keywords were always
/// plain identifiers, and so are the user's.
pub(crate) const SEMICOLON_ROW: usize = 1;
pub(crate) const QUOTE_ROW: usize = 2;

/// Which row a `Ctrl`/`Alt` + digit asks for, reading the keyboard. Our own
/// keys are *consumed* so the digits never reach the search box.
pub(crate) fn consume_digit(ctx: &egui::Context) -> Option<usize> {
    let mut found = None;
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            if found.is_some() {
                return true;
            }
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            if !modifier_is_clean_digit_command(modifiers) {
                return true;
            }
            let Some(row) = digit_row(*key, modifiers.ctrl, modifiers.alt) else {
                return true;
            };
            found = Some(row);
            false
        });
    });
    found
}

/// May this key event be read as a row-selector command?
///
/// `Ctrl`/`Alt` only, and **never with Shift**. The reason is not taste: egui's
/// `Modifiers::matches_logically` only checks the modifiers the *pattern* asks
/// for, so `consume_key(Modifiers::NONE, Key::Num2)` happily matched `Shift+2` —
/// which on this keyboard types `@`, the file-search prefix. Typing `@` ran row 2
/// and the prefix was unreachable; `#` (`Shift+3`) and `!@#$%^&*()` were the same
/// bug waiting (user report, 2026-09-19). Filtering on the real modifier set here
/// is the fix; the digits that *are* text must reach the box as text.
pub(crate) fn modifier_is_clean_digit_command(modifiers: &egui::Modifiers) -> bool {
    // On Windows egui sets both ctrl and command for a physical Ctrl key.
    if modifiers.shift || modifiers.mac_cmd || (modifiers.command && !modifiers.ctrl) {
        return false;
    }
    modifiers.ctrl || modifiers.alt
}

/// The same for a bare digit with an empty search box (`bare_digit_row`).
///
/// "Bare" now means what it says: no Shift, no Ctrl, no Alt — the key really does
/// type that digit. Anything else is text (or another shortcut) and is left alone.
pub(crate) fn consume_bare_digit(ctx: &egui::Context, input_is_empty: bool) -> Option<usize> {
    if !input_is_empty {
        return None;
    }
    let mut found = None;
    ctx.input_mut(|i| {
        i.events.retain(|event| {
            if found.is_some() {
                return true;
            }
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            // `@` is `Shift+2` here: it must stay text, or the file-search prefix
            // can never be typed.
            if modifiers.shift || modifiers.ctrl || modifiers.alt || modifiers.command {
                return true;
            }
            let Some(row) = bare_digit_row(*key, input_is_empty) else {
                return true;
            };
            found = Some(row);
            false
        });
        // Swallow the character too, so the box does not flash the digit before
        // the row runs (`execute` clears the box anyway).
        if found.is_some() {
            i.events.retain(|event| {
                !matches!(event, egui::Event::Text(t) if t.len() == 1 && t.chars().all(|c| c.is_ascii_digit()))
            });
        }
    });
    found
}

/// The calculator's mode prefix: `=1+2`.
/// It used to be implicit (any query that looked like an expression got
/// evaluated), which the bare-digit rules then broke — from an empty box the
/// leading `1` of `1+2` runs row 1 instead of being typed. A prefix fixes that
/// and gives the calculator a discoverable way in.
pub(crate) const CALC_PREFIX: char = '=';

/// `@`: file search through Everything (`es.exe`), or anything (`ae.exe`) when
/// `es.exe` is missing or fails.
pub(crate) const FILE_PREFIX: char = '@';

/// A leading character that switches the box into a **mode** instead of a plain
/// search.
///
/// A table (2026-09-19) because there are three of them and the checks had begun
/// to scatter. `#` is special — not a mode but a *suffix* on an ordinary query
/// (`b#3`) — so it is only described here, handled by `split_selector`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Prefix {
    /// `=1+2` → evaluate instead of searching.
    Calc,
    /// `@report` → search the disk instead of the list.
    Files,
    /// `b#3` → run row 3 of whatever `b` matches.
    RowSelector,
}

impl Prefix {
    pub(crate) fn ch(self) -> char {
        match self {
            Prefix::Calc => CALC_PREFIX,
            Prefix::Files => FILE_PREFIX,
            Prefix::RowSelector => '#',
        }
    }

    /// The mode a leading character selects, if any.
    pub(crate) fn of(input: &str) -> Option<Prefix> {
        match input.trim_start().chars().next()? {
            CALC_PREFIX => Some(Prefix::Calc),
            FILE_PREFIX => Some(Prefix::Files),
            _ => None,
        }
    }

    /// Everything after the prefix.
    pub(crate) fn strip(self, input: &str) -> &str {
        input
            .trim_start()
            .strip_prefix(self.ch())
            .unwrap_or("")
            .trim()
    }

    /// Short label for the title-strip chip.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Prefix::Calc => "计算器",
            Prefix::Files => "文件搜索",
            Prefix::RowSelector => "按序号选行",
        }
    }

    /// One line for the status bar, so each mode explains itself.
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Prefix::Calc => "计算器 · 回车复制结果 · 退格删掉 = 返回搜索",
            Prefix::Files => {
                "文件搜索 · Enter 打开 · Ctrl+Enter 所在目录 · Ctrl+C 复制路径 · Ctrl+S 固定成快捷项"
            }
            Prefix::RowSelector => "",
        }
    }
}

/// Is the box in calculator mode? Leading space is forgiven, nothing else.
pub(crate) fn is_calc_mode(input: &str) -> bool {
    Prefix::of(input) == Some(Prefix::Calc)
}

/// Is the box searching the disk?
pub(crate) fn is_file_mode(input: &str) -> bool {
    Prefix::of(input) == Some(Prefix::Files)
}

/// The expression to evaluate: everything after the prefix.
pub(crate) fn calc_expression(input: &str) -> &str {
    Prefix::Calc.strip(input)
}

/// Evaluate a calculator expression, formatted the way the list shows it.
///
/// `evalexpr` does *integer* arithmetic when both sides are integers, so
/// `100/8` came out as `12` — which is not what a calculator should say. When
/// the expression divides, the literals are turned into floats first
/// (`100/8` → `100.0/8.0` → `12.5`). Everything else keeps exact integer math,
/// which also stops `2^10` from printing as `1024.0000000000002`.
pub(crate) fn eval_calc(expr: &str) -> Option<String> {
    if expr.is_empty() {
        return None;
    }
    let source = if expr.contains('/') {
        floatify(expr)
    } else {
        expr.to_string()
    };
    let value = evalexpr::eval(&source).ok()?;
    let n = value.as_number().ok()?;
    // `1/0` is `inf` once the literals are floats; a calculator says "no"
    // rather than printing `inf`. Same for NaN.
    if !n.is_finite() {
        return None;
    }
    Some(format_number(n, expr.contains('/') || expr.contains('.')))
}

/// Rewrite numeric literals as floats: `100/8` → `100.0/8.0`.
fn floatify(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len() + 8);
    let mut digits = String::new();
    for c in expr.chars() {
        if c.is_ascii_digit() || c == '.' {
            digits.push(c);
            continue;
        }
        push_literal(&mut digits, &mut out);
        out.push(c);
    }
    push_literal(&mut digits, &mut out);
    out
}

fn push_literal(digits: &mut String, out: &mut String) {
    if digits.is_empty() {
        return;
    }
    out.push_str(digits);
    if !digits.contains('.') {
        out.push_str(".0");
    }
    digits.clear();
}

/// Print a number the way a person would: `3`, not `3.0`; `0.3`, not
/// `0.30000000000000004`.
fn format_number(n: f64, float_math: bool) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    if !float_math {
        return format!("{n}");
    }
    let trimmed = format!("{n:.10}");
    let trimmed = trimmed.trim_end_matches('0').trim_end_matches('.');
    // Rounding to ten decimals must not turn a tiny non-zero number into `0`.
    if trimmed.is_empty() || trimmed == "-" || trimmed.parse::<f64>() == Ok(0.0) {
        format!("{n}")
    } else {
        trimmed.to_string()
    }
}

/// What a trailing digit in the search box means.
///
/// AltRun's rule was "a trailing character that kills the search is a command,
/// not input" (`frmALTRun.pas:1411-1470`): digit = the Nth row of the list you
/// were just looking at, space = the row you had highlighted. We keep the idea
/// but adapt the trigger to a fuzzy matcher, which almost never returns nothing
/// (measured: even `zz` returns eight rows) — so "the digit changed nothing"
/// counts as well as "the digit killed the list".
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DigitVerdict {
    /// Run this zero-based row of the *previous* list.
    Run(usize),
    /// Not a digit at the end — nothing to decide.
    NotADigit,
    /// The prefix is not what the previous list was built from: the input
    /// changed by more than one appended character (paste, delete, a click).
    NotAnAppend,
    /// The digit is part of a name that has digits in it (`pycharm64`, `x64`,
    /// `Python 3.12`): the user is *typing* a number, not picking a row.
    PrefixHasDigit,
    /// The digit is doing real filtering (`b` → `b3` went 8 rows → 2).
    DigitFilters,
    /// The previous list did not reach that row (AltRun's second guard).
    NoSuchRow,
    /// There was no previous list to point at.
    NoPreviousList,
}

/// Decide what a trailing digit means. Pure, so the rules can be tested without
/// a keyboard (which Windows makes impossible to automate here).
///
/// - `input` — the search box as it is now
/// - `prev_input` — the search box as it was one keystroke ago
/// - `prev_rows` — how many rows that list showed
/// - `cur_rows` — how many rows the list shows now
/// - `same_as_prev` — the current rows are the very same items as before
pub(crate) fn digit_verdict(
    input: &str,
    prev_input: &str,
    prev_rows: usize,
    cur_rows: usize,
    same_as_prev: bool,
) -> DigitVerdict {
    let Some(digit) = input.chars().last().and_then(|c| c.to_digit(10)) else {
        return DigitVerdict::NotADigit;
    };
    // The digit has to be the one character that was just appended, otherwise
    // the "previous list" is not the list this digit was typed against.
    let prefix = &input[..input.len() - 1];
    if prefix != prev_input {
        return DigitVerdict::NotAnAppend;
    }
    if prefix.is_empty() {
        // The empty box is its own rule (`consume_bare_digit`): the list on
        // screen is the one to count rows in.
        return DigitVerdict::NoPreviousList;
    }
    // Safety belt the original did not need: in a fuzzy matcher the digit the
    // user is *typing* usually does not change anything either (`pycharm` →
    // `pycharm6` still matches `pycharm64`), and 19 of 177 titles here contain
    // digits. A prefix that already has one is a name being typed.
    if prefix.chars().any(|c| c.is_ascii_digit()) {
        return DigitVerdict::PrefixHasDigit;
    }
    if prev_rows == 0 {
        return DigitVerdict::NoPreviousList;
    }
    // AltRun: the digit killed the search. Ours: or it changed nothing at all.
    if cur_rows > 0 && !same_as_prev {
        return DigitVerdict::DigitFilters;
    }
    // `0` is the tenth row, exactly as AltRun's index column printed it.
    let row = if digit == 0 { 10 } else { digit as usize };
    if prev_rows < row {
        return DigitVerdict::NoSuchRow;
    }
    DigitVerdict::Run(row - 1)
}

/// The explicit selector: `b#3` = the third row of the results for `b`, `#3` =
/// the third row of the whole list. Returns the query to search for and, once a
/// digit follows the `#`, the zero-based row it names.
///
/// `#` is a *mode marker*, not a key binding: both characters are still typed
/// normally, we just stop treating everything from `#` on as search text. The
/// cost is that `#` cannot start a query (nothing in the real lists does).
pub(crate) fn split_selector(input: &str) -> (&str, Option<usize>) {
    let Some((query, sel)) = input.split_once('#') else {
        return (input, None);
    };
    // `#` alone, or `#x`: the selector is being typed (or was a typo). The query
    // half still drives the list, which is what makes `b#3` readable while you
    // type it.
    let digits: String = sel.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() || digits.len() != sel.len() {
        return (query, None);
    }
    match digits.parse::<usize>() {
        // 1-based on screen; `0` is the tenth row, like everywhere else here.
        Ok(0) => (query, Some(9)),
        Ok(n) => (query, Some(n - 1)),
        Err(_) => (query, None),
    }
}

/// The list as it was one keystroke ago — AltRun's `m_LastShortCutPointerList`
/// (`frmALTRun.pas:2350`), which is what its digit and space commands point at.
///
/// Kept by item **id**, not by index: deleting an item shifts every index after
/// it, and firing at the wrong row is exactly the kind of bug that is invisible
/// until it launches something embarrassing.
#[derive(Clone, Default)]
pub(crate) struct ListSnapshot {
    /// The search box's text when this list was built.
    pub(crate) input: String,
    /// Visible rows, in display order.
    pub(crate) ids: Vec<String>,
}

/// What the last keystroke decided, for the log.
impl DigitVerdict {
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            DigitVerdict::Run(_) => "run",
            DigitVerdict::NotADigit => "not-a-digit",
            DigitVerdict::NotAnAppend => "not-an-append",
            DigitVerdict::PrefixHasDigit => "prefix-has-digit",
            DigitVerdict::DigitFilters => "digit-filters",
            DigitVerdict::NoSuchRow => "no-such-row",
            DigitVerdict::NoPreviousList => "no-previous-list",
        }
    }
}
