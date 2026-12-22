use crate::{
    exec,
    store::{Effect, Health, Item},
};

/// Turn a launcher command's target into a path the shell can produce an icon
/// for. Handles the shapes that appear in real command lists: a bare name
/// ("calc.exe"), a quoted path with arguments, an unquoted path with
/// arguments. Returns None for things with no file behind them (URLs).
/// Resolve a bare command name against PATH the way the shell would,
/// honouring PATHEXT. Imported AltRun rows carry bare names with no extension
/// (`nslookup`, `mspaint`) and command lines whose head is a bare name
/// (`cmd /k %p`), neither of which is a path.
pub(crate) fn resolve_in_path(name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains(['\\', '/']) {
        return None;
    }
    // Memoised: the health check asks about the same handful of bare commands
    // (`calc`, `notepad`, `cmd`) over and over, and each miss costs every PATH
    // entry × every PATHEXT extension — that alone made the first check 2.5 ms
    // per item.
    thread_local! {
        static CACHE: std::cell::RefCell<
            std::collections::HashMap<String, Option<std::path::PathBuf>>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    if let Some(hit) = CACHE.with(|c| c.borrow().get(name).cloned()) {
        return hit;
    }
    let found = resolve_in_path_uncached(name);
    CACHE.with(|c| c.borrow_mut().insert(name.to_string(), found.clone()));
    found
}

fn resolve_in_path_uncached(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    for dir in std::env::split_paths(&path) {
        let direct = dir.join(name);
        if direct.is_file() {
            return Some(direct);
        }
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub(crate) fn icon_source(target: &str) -> Option<std::path::PathBuf> {
    let t = target.trim();
    if t.is_empty() {
        return None;
    }
    // Shell namespace paths have no file behind them but the shell still knows
    // how to image them — this is how a UWP app's logo is obtained
    // (`shell:AppsFolder\<AUMID>`). Passing them through unchanged is the whole
    // trick; `exists()` would always say no.
    if t.get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("shell:"))
    {
        return Some(std::path::PathBuf::from(t));
    }
    // "C:\path with spaces\app.exe" -arg
    if let Some(rest) = t.strip_prefix('"') {
        let end = rest.find('"')?;
        let p = std::path::PathBuf::from(&rest[..end]);
        return p.exists().then_some(p);
    }
    // Exact path, or path + arguments: try the whole string first so paths with
    // spaces survive, then the part before the first space.
    let whole = std::path::Path::new(t);
    if whole.exists() {
        return Some(whole.to_path_buf());
    }
    if let Some((head, _)) = t.split_once(' ') {
        let p = std::path::Path::new(head);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        // `cmd /k %p` — the head is a bare command name, not a path.
        if let Some(found) = resolve_in_path(head) {
            return Some(found);
        }
    }
    resolve_in_path(t)
}

/// Does this item still point at something that exists?
///
/// `Health::Broken` existed from the start but nothing ever set it, so the
/// manager could not tell a working entry from one whose program had been
/// uninstalled. Rules, in the order they are checked:
///
/// * a built-in verb or a clipboard grab has no path at all → `Ok`;
/// * shell namespace targets (`shell:AppsFolder\…`, `::{CLSID}`), URLs and
///   unexpanded variables cannot be checked cheaply → `Ok` (never cry wolf);
/// * a path (quoted or with arguments) that exists → `Ok`, otherwise the head
///   token gets one more chance through `PATH` (`calc`, `notepad`);
/// * anything else → `Broken`.
pub(crate) fn health_of(item: &Item) -> Health {
    let Some(action) = item.default_action() else {
        return Health::Unknown;
    };
    let target = match &action.effect {
        Effect::Builtin { .. } | Effect::Copy { .. } => return Health::Ok,
        Effect::Open { target } | Effect::Reveal { path: target } => target.clone(),
        Effect::Run { line } => line.clone(),
    };
    let expanded = exec::expand_env(&target);
    let t = expanded.trim();
    if t.is_empty() {
        return Health::Unknown;
    }
    let lower = t.to_lowercase();
    // Not a filesystem path: the shell, the browser or a variable decides.
    if lower.starts_with("shell:")
        || lower.starts_with("::")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("www.")
        || t.contains('%')
    {
        return Health::Ok;
    }
    match icon_source(t) {
        Some(path) if path.is_file() || path.is_dir() => Health::Ok,
        Some(_) => Health::Broken,
        // No path shape at all (an unquoted command line, say): try the head of
        // the command before calling it broken.
        //
        // ⚠️ Longest prefix first, **not** the text before the first space: an
        // unquoted `C:\Program Files\Python312\python.exe -m pkg` would otherwise
        // be cut at `C:\Program`, resolve nowhere, and be reported as 失效
        // (measured 2026-10-13 on the user's own entry — a false alarm, since the
        // same task does start). A path that exists only as a *prefix* of an
        // unquoted command line is not something to execute, which is exactly
        // why this is the health *check* and not the executor.
        None => {
            if head_token_resolves(t) {
                Health::Ok
            } else {
                Health::Broken
            }
        }
    }
}

/// Does the command line start with something that exists — a path, or a bare
/// name found on `PATH`?
///
/// Tries the whole string first, then sheds one space-separated token at a time
/// (right to left) so paths with spaces survive. Same shape as [`icon_source`],
/// kept as its own function so the two can be unit-tested apart.
pub(crate) fn head_token_resolves(command: &str) -> bool {
    let t = command.trim();
    if std::path::Path::new(t).exists() {
        return true;
    }
    let mut end = t.len();
    while let Some(cut) = t[..end].rfind(' ') {
        let head = t[..cut].trim();
        if !head.is_empty() {
            // The full target can be a directory. A shortened prefix must be
            // a file: "Program Files" can coexist with "Program Files (x86)".
            if std::path::Path::new(head).is_file() || resolve_in_path(head).is_some() {
                return true;
            }
        }
        end = cut;
    }
    false
}
