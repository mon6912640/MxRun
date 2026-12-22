use crate::{
    SCORE_GATE, discover,
    store::{Item, Store, frecency_bonus},
};
#[cfg(test)]
use nucleo_matcher::{
    Config,
    pattern::{CaseMatching, Normalization},
};
use nucleo_matcher::{Matcher, Utf32Str, pattern::Pattern};
use pinyin::ToPinyin;

// ---------- search data structures ----------

/// A command enriched for searching: pinyin-expanded haystack + frecency.
pub(crate) struct Indexed {
    pub(crate) item: Item,
    /// title + subtitle + keywords + full pinyin + pinyin initials (lowercased)
    pub(crate) searchable: String,
    /// char length of `item.title` (highlight boundary)
    pub(crate) title_chars: usize,
    /// lowercased trigger words, precomputed for the keyword weighting
    pub(crate) keywords_lower: Vec<String>,
    pub(crate) frec_bonus: f64,
    /// How many times this item has been launched (shown in the row).
    pub(crate) launches: u32,
    /// Unix seconds of the last launch — the `Ctrl+L` recent list sorts on it.
    pub(crate) last_used: u64,
}

pub(crate) struct Scored {
    pub(crate) idx: usize,
    pub(crate) score: f64,
    /// The query hits a *token start* in the searchable text (`chrome` for
    /// `chr`, `calc` for `c`) rather than being scattered through it
    /// (`c`…`o`…`c`…`o`…`s` in "Cocos Dashboard"). Short queries only accept
    /// these; see [`MIN_FUZZY_CHARS`].
    pub(crate) strong: bool,
    /// char indices into `item.title` to highlight (may be empty)
    pub(crate) hit_indices: Vec<u32>,
}

/// Score one indexed item against an already-parsed pattern.
///
/// Kept as a free function so the ranking rules (including trigger-word
/// weighting) can be unit-tested without an egui context.
pub(crate) fn rank_item(
    idx: usize,
    it: &Indexed,
    query: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
    idx_buf: &mut Vec<u32>,
) -> Option<Scored> {
    // Match the display title for highlighting, and the pinyin-expanded
    // haystack for reach; take the better score.
    buf.clear();
    idx_buf.clear();
    let title_score = pattern.indices(Utf32Str::new(&it.item.title, buf), matcher, idx_buf);
    let hits = if title_score.is_some() {
        idx_buf.clone()
    } else {
        Vec::new()
    };

    buf.clear();
    let hay_score = pattern.score(Utf32Str::new(&it.searchable, buf), matcher);

    let (base, hits) = match (title_score, hay_score) {
        (Some(s), hs) => {
            let s = s as f64;
            let alt = hs.map(|x| x as f64 * 0.9).unwrap_or(0.0);
            if s >= alt {
                (s, hits)
            } else {
                (alt, Vec::new())
            }
        }
        (None, Some(s)) => (s as f64 * 0.9, Vec::new()),
        (None, None) => return None,
    };

    // Trigger words outrank fuzzy title hits: typing `stea` must put Steam
    // first even when other titles fuzzy-match just as well.
    let q = query.trim().to_lowercase();
    let keyword_bonus = it
        .keywords_lower
        .iter()
        .map(|k| {
            if *k == q {
                1000.0
            } else if k.starts_with(&q) {
                400.0
            } else if k.contains(&q) {
                200.0
            } else {
                0.0
            }
        })
        .fold(0.0, f64::max);

    Some(Scored {
        idx,
        score: base + keyword_bonus + it.frec_bonus,
        strong: is_token_start(&it.searchable, &q),
        hit_indices: hits,
    })
}

/// Does `query` sit at the start of some word in `haystack`?
///
/// The searchable text is lowercase with the fields — and the per-syllable
/// pinyin — separated by spaces, so "a word start" is exactly what a user means
/// by "starts with": `chr` is a word start in "chrome", not in "cocos dashboard".
/// Cheap (a handful of comparisons per item) and pure enough to test.
pub(crate) fn is_token_start(haystack: &str, query: &str) -> bool {
    if query.is_empty() {
        return false;
    }
    if haystack.starts_with(query) {
        return true;
    }
    haystack
        .match_indices(' ')
        .any(|(i, _)| haystack[i + 1..].starts_with(query))
}

/// Queries this short only accept token-start matches. One or two letters is a
/// "find me something starting with this" gesture; letting them fuzzy-match
/// everywhere is what filled the list with noise (125 of 198 items matched `e`,
/// 2026-09-19). Measured with the diagnostic: at 3, `e` drops from eight rows to
/// six all-real ones and `ch`/`py` lose their scattered filler, while the
/// hand-written one- and two-letter keywords (`b`, `g`, `zd`) still match as
/// token starts and stay.
pub(crate) const MIN_FUZZY_CHARS: usize = 3;

/// Drop the long tail of weak fuzzy matches (see [`SCORE_GATE`]). Expects a
/// sorted list; a zero best score means nothing matched strongly, so nothing is
/// dropped.
pub(crate) fn apply_score_gate(results: &mut Vec<Scored>) {
    let Some(best) = results.first().map(|s| s.score) else {
        return;
    };
    if best <= 0.0 {
        return;
    }
    let floor = best * SCORE_GATE;
    results.retain(|s| s.score >= floor);
}

/// Build the searchable index for a list of items.
///
/// Free function (not a method) so the ranking can be measured and tested
/// without a window: the diagnostic below drives it directly on a copy of a real
/// database, which is how the "noise" question gets answered with numbers rather
/// than taste.
pub(crate) fn index_items(items: Vec<Item>, store: &mut Store) -> Vec<Indexed> {
    items
        .into_iter()
        .map(|item| {
            let base = item.haystack();
            let mut full = String::new();
            let mut initials = String::new();
            for ch in base.chars() {
                let mut buf = [0u8; 4];
                let s: &str = ch.encode_utf8(&mut buf);
                if let Some(py) = s.to_pinyin().next().flatten() {
                    let plain = py.plain();
                    full.push_str(plain);
                    full.push(' ');
                    if let Some(c) = plain.chars().next() {
                        initials.push(c);
                    }
                }
            }
            let searchable = if initials.is_empty() {
                base.to_lowercase()
            } else {
                format!("{} {} {}", base.to_lowercase(), full, initials)
            };
            let frec = store.get_frecency(&item.id);
            Indexed {
                title_chars: item.title.chars().count(),
                keywords_lower: item
                    .keywords
                    .iter()
                    .map(|k| k.trim().to_lowercase())
                    .filter(|k| !k.is_empty())
                    .collect(),
                item,
                searchable,
                frec_bonus: frecency_bonus(&frec),
                launches: frec.count,
                last_used: frec.last_used,
            }
        })
        .collect()
}

/// Rank `items` for `query` exactly the way the launcher does, and return the
/// top rows with their scores. Used by the diagnostic and the tests — the point
/// is that it cannot drift from what the UI does.
#[cfg(test)]
pub(crate) fn rank_all(items: &[Indexed], query: &str, limit: usize) -> Vec<(String, f64, bool)> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buf: Vec<char> = Vec::new();
    let mut idx_buf: Vec<u32> = Vec::new();
    let mut scored: Vec<Scored> = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        if let Some(sc) = rank_item(
            idx,
            it,
            query,
            &pattern,
            &mut matcher,
            &mut buf,
            &mut idx_buf,
        ) {
            scored.push(sc);
        }
    }
    let before_gate = scored.len();
    apply_score_gate(&mut scored);
    // Mirror the launcher: short queries drop scattered matches.
    if query.chars().count() < MIN_FUZZY_CHARS {
        scored.retain(|sc| sc.strong);
    }
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    let _ = before_gate;
    scored
        .into_iter()
        .take(limit)
        .map(|sc| (items[sc.idx].item.title.clone(), sc.score, sc.strong))
        .collect()
}

/// The manager's "where did this come from" filter. Auto-discovered items are
/// the ones worth reviewing in bulk, so they get their own switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceFilter {
    /// Hand-made, imported, and the demo rows.
    Curated,
    /// Found by the Start Menu scan.
    Discovered,
}

impl SourceFilter {
    pub(crate) fn matches(self, provider: &str) -> bool {
        match self {
            SourceFilter::Discovered => discover::is_discovered_provider(provider),
            SourceFilter::Curated => !discover::is_discovered_provider(provider),
        }
    }
}

/// How far back the `Ctrl+L` recent list looks.
pub(crate) const RECENT_WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

/// Was this item used inside the recent window? Never-used items (`last_used`
/// 0) are not "recent" — AltRun's LatestList only ever held real launches.
///
/// A timestamp in the *future* counts as recent on purpose: clocks jump
/// backwards (NTP, DST, a manual fix), and that must not empty the list of
/// things the user just launched.
pub(crate) fn is_recent(last_used: u64, now: u64) -> bool {
    last_used > 0 && now.saturating_sub(last_used) <= RECENT_WINDOW_SECS
}
