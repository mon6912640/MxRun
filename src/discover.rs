//! App auto-discovery (P0-4): Start Menu and Desktop shortcuts plus Store apps.
//!
//! Measured on the machine this was written for: 193 shortcuts (175 `.lnk` +
//! 18 `.url`) in the two Start Menu folders, and resolving one `.lnk` to its
//! target costs ~1.8 ms (a COM round trip). So a full scan is ~300 ms — nothing
//! on a background thread, but far too much to put in front of the first frame.
//! Hence:
//!
//! * the scan runs **after** the first frame, on its own thread;
//! * it is **incremental**: each shortcut's `(mtime, size)` is remembered, and
//!   an unchanged file is never resolved again (a repeat start costs ~5 ms);
//! * it never touches an item that already exists — including the user's 59
//!   hand-curated ones — and it refuses to resurrect anything the user deleted.
//!
//! Deduplication is by **resolved target path**, not by name (the design doc's
//! warning): the user's `chrome` entry and a scanned "Google Chrome" are the
//! same `chrome.exe`, and both must not end up in the list.
//!
//! UWP apps live in `shell:AppsFolder`: they have no shortcut on disk and no
//! `.exe` to point at, so they are enumerated separately and launched through
//! their AUMID (`shell:AppsFolder\<AUMID>`). Measured here: 217 entries in
//! ~670 ms, of which 43 are UWP (the rest are the desktop apps again — the
//! folder is a superset). The `!` in the AUMID
//! (`Microsoft.WindowsCalculator_8wekyb3d8bbwe!App`) is what tells them apart.

use crate::integrate;
use crate::store::{Action, ArgSpec, Health, Item, LaunchMode, Source, Store};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Provider name for everything found on disk.
pub const PROVIDER: &str = "startmenu";

/// Provider name for shortcuts found on the current or public Desktop.
pub const DESKTOP_PROVIDER: &str = "desktop";

/// Provider name for UWP / Store apps.
pub const UWP_PROVIDER: &str = "uwp";

/// The shell namespace folder that lists every launchable app entry.
const APPS_FOLDER: &str = "shell:AppsFolder";

/// Prefix a UWP item's launch target carries.
const UWP_TARGET_PREFIX: &str = "shell:AppsFolder\\";

/// Is this provider one of ours (something a scan put in the list)?
///
/// The manager's "自动发现" filter and bulk delete use this for every source.
pub fn is_discovered_provider(provider: &str) -> bool {
    is_shortcut_provider(provider) || provider == UWP_PROVIDER
}

/// Is this provider backed by a `.lnk` file that can be resolved or repaired?
pub fn is_shortcut_provider(provider: &str) -> bool {
    provider == PROVIDER || provider == DESKTOP_PROVIDER
}

/// Bump when the filtering rules change: the cache key includes it, so a new
/// rule set re-examines the shortcuts instead of trusting old decisions.
///
/// **gen 2 (2026-10-14)**: titles now come from the shell's localised display
/// name instead of the `.lnk` file stem. That is a *naming* change, and without
/// the bump every already-scanned shortcut would keep its English file name
/// forever (`unchanged()` short-circuits before the name is ever computed).
const SCAN_GEN: u32 = 2;

/// Names that are never what somebody wants in a launcher, in three flavours
/// because vendors name things differently:
///
/// * **prefix** terms: an uninstaller is "Uninstall X", "UninstallFoo",
///   "UninstallMyth.Cool" — the trailing side is anybody's guess, the leading
///   side is not;
/// * **substring** terms: CJK has no word boundaries, and "卸载百度网盘" is junk
///   wherever the marker sits;
/// * **word** terms: "Ryzen Master Help Guide" is junk while "HelpDesk Pro" is
///   a real application, so these need boundaries on both sides. Plurals are
///   listed explicitly — no stemming, no surprises.
const JUNK_PREFIXES: &[&str] = &["uninstall", "unins", "remove", "卸载", "反安装"];

const JUNK_SUBSTRINGS: &[&str] = &[
    "卸载", "反安装", "帮助", "说明", "文档", "官网", "主页", "更新", "升级", "修复", "补丁",
    "许可", "激活", "关于", "新闻",
];

const JUNK_WORDS: &[&str] = &[
    "help", "readme", "documentation", "docs", "manual", "manuals",
    "website", "homepage", "online",
    "update", "updates", "upgrade", "upgrades", "repair", "patch", "patches",
    "license", "licence", "licenses", "eula",
    "about", "news", "changelog", "notes",
];

/// What one scan did, for the log, the status line and the settings page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ScanReport {
    pub repaired: usize,
    pub forced: bool,
    /// Shortcut files examined (not the cached ones).
    pub seen: usize,
    /// Unchanged since the last scan, skipped without a COM call.
    pub cached: usize,
    pub skipped_junk: usize,
    pub skipped_web: usize,
    pub skipped_missing: usize,
    /// System / maintenance tools the scan refuses to add (see is_system_tool).
    pub skipped_system: usize,
    /// Already in the list (the user's own entry, or an earlier scan).
    pub existing: usize,
    /// Removed by the user before — a tombstone keeps them out.
    pub tombstoned: usize,
    pub added: usize,
    /// UWP entries the shell reported (before filtering).
    pub uwp_seen: usize,
    /// UWP apps already in the list by name.
    pub uwp_existing: usize,
    /// How long the AppsFolder enumeration took, in milliseconds.
    pub uwp_millis: u128,
    /// Duplicate UWP entries dropped because a desktop item had the same name.
    pub removed_duplicates: usize,
    /// Stored system tools dropped because today's rules filter them out.
    pub removed_filtered: usize,
    /// Ambiguously named entries that got a folder hint appended.
    pub renamed_ambiguous: usize,
    /// Entries whose name was refreshed to the shell's current localised name.
    pub retitled: usize,
    /// How long the scan took, in milliseconds.
    pub millis: u128,
}

/// Re-read the shell's name for entries whose title **is still the scanned
/// name**, and update it when the shell now says something else.
///
/// Needed because [`Store::insert_scanned`] deliberately never touches an item
/// that already exists — "the user may have renamed it, changed its keyword, or
/// edited its command line, and a periodic scan must not undo that". That rule is
/// right, but it also means a change to the *naming rule* can never reach a list
/// that was already scanned (2026-10-14: titles moved from the `.lnk` file stem
/// to the shell's localised display name, so `Task Manager` should become
/// 任务管理器).
///
/// The safety test is exact equality rather than a flag, and it needs no new
/// field: **a title that still equals the first keyword is untouched by the
/// user** — editing a row changes the title and leaves the keyword, which is
/// exactly the signal to keep hands off.
///
/// Everything else about the item (id, actions, arg spec, launch mode, source,
/// health, and therefore its launch count) is preserved: the clone is edited in
/// place and written back in one transaction.
///
/// **No shell calls in here** (2026-10-17). This pass used to ask the shell for
/// every item's display name, one call per item; it runs on the UI thread, where
/// such a call costs ~120 ms instead of the ~1.8 ms it costs on the scan thread
/// (the UI thread is a blocked STA, so every call has to re-enter it). With 100
/// items that was a **12 s freeze right after startup** — the window looked
/// alive but rendered nothing and swallowed input, which is what made three
/// key/mouse self-tests fail. The names now come from the scan
/// (`ScanOutput::names`); an item the scan did not look at simply keeps its
/// title.
pub fn refresh_localised_titles(
    store: &mut Store,
    names: &std::collections::HashMap<String, String>,
) -> usize {
    if names.is_empty() {
        return 0;
    }
    let items = store.load_items().unwrap_or_default();
    let mut updates: Vec<Item> = Vec::new();
    for item in items {
        // Only what a scan put there, and only if the user never renamed it.
        if !is_discovered_provider(&item.source.provider) {
            continue;
        }
        if item.keywords.first().map(String::as_str) != Some(item.title.as_str()) {
            continue;
        }
        let Some(fresh) = names.get(&item.source.external_id) else {
            continue;
        };
        let fresh = fresh.trim().to_string();
        if fresh.is_empty() || fresh == item.title {
            continue;
        }
        let old = item.title.clone();
        let mut updated = item;
        // Keywords are replaced, not appended: this title *is* the keyword
        // (that is how it passed the guard above).
        updated.keywords = vec![fresh.clone()];
        updated.title = fresh;
        crate::log_line(&format!("discover: retitled {old:?} -> {:?}", updated.title));
        updates.push(updated);
    }
    store.save_items(&updates);
    updates.len()
}

impl ScanReport {
    /// One line for the log.
    pub fn summary(&self) -> String {
        format!(
            "seen={} cached={} added={} existing={} tombstoned={} dropped(dupes={} filtered={}) renamed={} retitled={} skipped(junk={} web={} missing={} system={}) uwp(seen={} existing={} in {}ms) in {}ms",
            self.seen,
            self.cached,
            self.added,
            self.existing,
            self.tombstoned,
            self.removed_duplicates,
            self.removed_filtered,
            self.renamed_ambiguous,
            self.retitled,
            self.skipped_junk,
            self.skipped_web,
            self.skipped_missing,
            self.skipped_system,
            self.uwp_seen,
            self.uwp_existing,
            self.uwp_millis,
            self.millis
        )
    }

    /// Wording for the status line / settings page.
    pub fn human(&self) -> String {
        if self.repaired > 0 {
            return format!("已扫描快捷方式，新增 {} 项，修复 {} 项", self.added, self.repaired);
        }
        if self.added == 0 {
            // This used to print "现有 N 个", which read as "the list has N
            // items" — it is really how many the scan already knew about, so a
            // cached re-scan showed "没有新应用（现有 2 个）" on a 157-item list
            // (spotted in a screenshot, 2026-09-17). Say what was examined.
            format!(
                "已扫描快捷方式：没有新应用（这次检查了 {} 个快捷方式，{} 个没变化，用时 {}ms）",
                self.seen, self.cached, self.millis
            )
        } else {
            format!(
                "自动发现 {} 个应用（快捷方式 {} + Windows 应用 {}；跳过 {} 个卸载/帮助类、{} 个网页快捷方式）",
                self.added,
                self.added.saturating_sub(self.uwp_added()),
                self.uwp_added(),
                self.skipped_junk,
                self.skipped_web
            )
        }
    }

    /// How many of the added items came from `shell:AppsFolder`.
    fn uwp_added(&self) -> usize {
        // `added` counts both passes; the settings page only needs a rough split,
        // and the exact number is in the log line.
        self.uwp_seen.saturating_sub(self.uwp_existing)
    }
}

/// The two Start Menu folders: the user's own and the machine-wide one.
///
/// Order matters: the user's shortcuts win, so a name they created themselves
/// takes precedence over the vendor's.
pub fn start_menu_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(programdata) = std::env::var_os("ProgramData") {
        roots.push(
            PathBuf::from(programdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    roots
}

/// The current user's redirected Desktop and the shared Desktop.
pub fn desktop_roots() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_PublicDesktop};

    let mut roots: Vec<PathBuf> = Vec::new();
    for folder_id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        if let Some(root) = known_folder_path(folder_id)
            && root.is_dir()
            && !roots
                .iter()
                .any(|known| normalize(known) == normalize(&root))
        {
            roots.push(root);
        }
    }
    roots
}

fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};

    let path = unsafe { SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0), None) }.ok()?;
    if path.is_null() {
        return None;
    }
    let result = unsafe { path.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    result
}

/// All shortcut locations used by discovery, in precedence order.
pub fn shortcut_roots() -> Vec<PathBuf> {
    scan_roots().into_iter().map(|(_, root)| root).collect()
}

fn scan_roots() -> Vec<(&'static str, PathBuf)> {
    let mut roots = start_menu_roots()
        .into_iter()
        .map(|root| (PROVIDER, root))
        .collect::<Vec<_>>();
    for desktop in desktop_roots() {
        if !roots
            .iter()
            .any(|(_, known)| normalize(known) == normalize(&desktop))
        {
            roots.push((DESKTOP_PROVIDER, desktop));
        }
    }
    roots
}

/// Everything a scan needs from the database, read up front on the UI thread.
///
/// The scan itself cannot open the store: redb keeps an exclusive lock on the
/// file, and a second `Store` in the worker thread fails with
/// "another program has locked a portion of the file" (measured, 2026-09-17).
/// So the worker does filesystem and COM work only, and the UI thread applies
/// the result — which is also the only thread allowed to write.
#[derive(Default)]
pub struct ScanInput {
    /// Filesystem checks and deduplication use this snapshot on the worker.
    pub existing: Vec<Item>,
    /// `scan:` cache entries: shortcut path -> `gen:mtime:size`.
    pub cache: std::collections::HashMap<String, String>,
}

/// What a scan produced: items to add, cache entries to store, what happened.
#[derive(Default)]
pub struct ScanOutput {
    pub(crate) changes: Vec<(Item, Item)>,
    pub items: Vec<Item>,
    pub cache_updates: Vec<(String, String)>,
    /// `external_id` -> the name the shell shows for it.
    ///
    /// Filled for **every** shortcut and UWP entry the scan looked at, including
    /// the ones it skipped as duplicates or filtered, because
    /// [`refresh_localised_titles`] needs those names too. Carrying them over
    /// from here is what keeps that pass free of shell calls: the same lookup on
    /// the UI thread costs ~120 ms each there (it has to re-enter the blocked
    /// STA), and 100 of them froze the app for 12 s right after startup
    /// (measured 2026-10-17).
    pub names: std::collections::HashMap<String, String>,
    pub report: ScanReport,
}

/// Read what the scan needs. Cheap: one `load_items` plus one range query.
pub fn read_input(store: &mut Store) -> ScanInput {
    ScanInput {
        existing: store.load_items().unwrap_or_default(),
        cache: store.scan_cache(),
    }
}

/// One entry from `shell:AppsFolder`: the name a user sees, and the parsing name
/// (which is an AUMID for UWP apps and a plain path for desktop ones).
struct AppEntry {
    name: String,
    parsing: String,
}

struct ShellDisplayName(windows::core::PWSTR);

impl Drop for ShellDisplayName {
    fn drop(&mut self) {
        use windows::Win32::System::Com::CoTaskMemFree;

        unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast())) };
    }
}

fn shell_display_name(
    item: &windows::Win32::UI::Shell::IShellItem,
    kind: windows::Win32::UI::Shell::SIGDN,
) -> Option<String> {
    let allocated = unsafe { item.GetDisplayName(kind).ok()? };
    let allocated = ShellDisplayName(allocated);
    unsafe { allocated.0.to_string().ok() }
}

/// Is this parsing name a UWP / Store app?
///
/// UWP AUMIDs are `PackageFamilyName!ApplicationId`; desktop entries in the same
/// folder are ordinary paths. Pure, so the rule can be tested.
fn is_uwp_aumid(parsing: &str) -> bool {
    parsing.contains('!') && !parsing.contains('\\') && !parsing.contains('/')
}

/// Enumerate `shell:AppsFolder`. COM work only — no database, no UI.
fn enumerate_apps_folder() -> Vec<AppEntry> {
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName,
        SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
    };
    use windows::core::PCWSTR;

    crate::integrate::ensure_com();
    let wide: Vec<u16> = APPS_FOLDER.encode_utf16().chain(std::iter::once(0)).collect();
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
        else {
            crate::log_line("discover: shell:AppsFolder could not be opened");
            return out;
        };
        let Ok(enumerator) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems)
        else {
            crate::log_line("discover: shell:AppsFolder could not be enumerated");
            return out;
        };
        loop {
            let mut slot: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enumerator.Next(&mut slot, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = slot[0].take() else { break };
            let (Some(name), Some(parsing)) = (
                shell_display_name(&item, SIGDN_NORMALDISPLAY),
                shell_display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING),
            ) else {
                continue;
            };
            if name.trim().is_empty() || parsing.trim().is_empty() {
                continue;
            }
            out.push(AppEntry { name, parsing });
        }
    }
    out
}

/// What the shell calls this file — **localised**, and often quite different
/// from its name on disk.
///
/// This matters more than it looks. A Start Menu shortcut is stored under its
/// *English* file name on every Windows build, and the localisation lives in the
/// shell's display name:
///
/// ```text
/// 文件名     : Task Manager.lnk
/// 系统显示名 : 任务管理器
/// ```
///
/// Discovery used `file_stem`, so the item was titled `Task Manager` with only
/// that as a keyword — typing 任务管理器 found nothing, even though the shortcut
/// the user sees in their Start Menu *is* called 任务管理器 (2026-10-14). The UWP
/// pass already read `SIGDN_NORMALDISPLAY`; this brings the Start Menu pass in
/// line with it.
///
/// Falls back to the file stem: a display name can be empty, and a `.lnk` whose
/// shell item cannot be created is still worth offering by its file name.
fn display_name_for(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    use windows::core::PCWSTR;

    let from_shell = (|| {
        crate::integrate::ensure_com();
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let item = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
                .ok()?;
            let name = shell_display_name(&item, SIGDN_NORMALDISPLAY)?;
            let name = name.trim().to_string();
            (!name.is_empty()).then_some(name)
        }
    })();
    from_shell.or_else(|| {
        path.file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
    })
}


fn uwp_item_for(name: &str, aumid: &str) -> Item {
    let command = format!("{UWP_TARGET_PREFIX}{aumid}");
    Item {
        id: String::new(), // filled in by the store: `uwp:<aumid>`
        title: name.to_string(),
        subtitle: String::new(),
        keywords: vec![name.to_string()],
        actions: vec![Action::open(&command)],
        arg: ArgSpec::default(),
        launch: LaunchMode::Normal,
        // A UWP app is launched by AUMID through the shell: it has no working
        // directory of its own.
        working_dir: None,
        source: Source {
            provider: UWP_PROVIDER.to_string(),
            external_id: aumid.to_lowercase(),
        },
        health: Health::Unknown,
    }
}

/// Was this UWP app already in the list by *name*?
///
/// UWP entries cannot be deduped by path — there is no path, only an AUMID — but
/// the same app often exists already: either the user typed it in, or the Start
/// Menu scan found the `.exe` shim that launches it (`calc` → 计算器). Comparing
/// names is the heuristic the design doc called for.
fn title_taken(name: &str, taken: &std::collections::HashSet<String>) -> bool {
    taken.contains(&normalize_name(name))
}

fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Remove UWP duplicates that a **non**-UWP item already covers by name.
///
/// The scan no longer creates these (the UWP pass now knows the names the Start
/// Menu pass just found), but lists written before that fix still hold them —
/// the ranking diagnostic showed two `Settings` rows. Deleting **without** a
/// tombstone is deliberate: if the user later removes the desktop entry, the app
/// should be discoverable again on the next scan.
pub fn cleanup_duplicate_titles(store: &mut Store) -> usize {
    let items = store.load_items().unwrap_or_default();
    let mut desktop_titles: std::collections::HashSet<String> = std::collections::HashSet::new();
    for item in &items {
        if item.source.provider != UWP_PROVIDER {
            desktop_titles.insert(normalize_name(&item.title));
        }
    }
    let mut removed = 0;
    for item in &items {
        if item.source.provider == UWP_PROVIDER && desktop_titles.contains(&normalize_name(&item.title))
        {
            crate::log_line(&format!(
                "discover: dropping duplicate UWP entry {:?} (a desktop entry has the same name)",
                item.title
            ));
            if store.delete_item_by_id(&item.id).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Windows tools people actually launch from a launcher.
///
/// Everything else in `%WINDIR%\System32` / `SysWOW64` is a console, a debugger
/// or a vendor diagnostic that nobody types into a launcher: the scan used to
/// add `Application Verifier`, `Event Viewer`, `services`, `Steps Recorder`,
/// `System Information`, `ODBC Data Sources`, `Windows App Cert Kit` — and they
/// took the *top* of short queries (see the ranking diagnostic in
/// `docs/开发进度.md` §2.29). An allow-list is the manageable direction: a
/// blacklist of Windows' own tools never ends.
///
/// A user who does want one of them adds it by hand; manual entries are never
/// filtered.
const WINDOWS_TOOLS_TO_KEEP: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "wt",
    "notepad",
    "calc",
    "mspaint",
    "explorer",
    "control",
    "taskmgr",
    "snippingtool",
    "osk",
    "magnify",
    "charmap",
    "dxdiag",
];

/// Should the scan skip this target as a system / maintenance tool?
///
/// Three rules, all measured against a real Start Menu (§2.29):
/// * `.msc` / `.cpl` — console snap-ins and control-panel applets;
/// * anything under `\Windows\Installer\` — MSI cache leftovers that only
///   trigger a repair;
/// * `System32` / `SysWOW64` files that are not on [`WINDOWS_TOOLS_TO_KEEP`].
///
/// Pure (path in, decision out), so the rules can be tested.
pub(crate) fn is_system_tool(target: &Path) -> bool {
    let lower = target.to_string_lossy().to_lowercase();
    let ext = target
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext == "msc" || ext == "cpl" {
        return true;
    }
    if lower.contains(r"\windows\installer\") {
        return true;
    }
    // Windows Kits is the SDK: App Cert Kit, Performance Analyzer, gflags and
    // friends. Same allow-list treatment.
    let in_windows_dirs = lower.contains(r"\windows\system32\")
        || lower.contains(r"\windows\syswow64\")
        || lower.contains(r"\windows\winsxs\")
        || lower.contains(r"\windows kits\");
    if !in_windows_dirs {
        return false;
    }
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    !WINDOWS_TOOLS_TO_KEEP.contains(&stem.as_str())
}

/// Drop discovered items that today's rules would never have added.
///
/// The filter above only protects *new* scans; lists written before it keep
/// their `Application Verifier`, `Event Viewer`, `services.msc` and friends —
/// and those are exactly the rows that were taking the top of short queries.
/// This is the self-healing half.
///
/// Two guard rails: only items a shortcut scan put there — a manual or
/// imported entry is never touched — and only ones **never launched** — if the
/// user actually uses one of them from MxRun, it stays.
pub fn cleanup_filtered_discovered(store: &mut Store) -> usize {
    let items = store.load_items().unwrap_or_default();
    let mut removed = 0;
    for item in &items {
        if !is_shortcut_provider(&item.source.provider) {
            continue;
        }
        if store.get_frecency(&item.id).count > 0 {
            continue;
        }
        let Some(target) = item.default_action().and_then(crate::action_command) else {
            continue;
        };
        if !is_system_tool(Path::new(&target)) {
            continue;
        }
        crate::log_line(&format!(
            "discover: dropping {:?} — a system tool today's rules filter out",
            item.title
        ));
        if store.delete_item_by_id(&item.id).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Give discovered items that share a name a hint of where they came from.
///
/// `Settings` is the real case (2026-09-19): TortoiseGit and TortoiseSVN both
/// ship a shortcut by that name, so the manager showed two identical rows. The
/// Start Menu folder a shortcut lives in is the natural disambiguator, and it is
/// recoverable from the stored `external_id` (the `.lnk` path), so this repairs
/// existing lists too.
///
/// Idempotent: a title that already carries a hint is left alone, so running it
/// after every scan cannot grow `Settings · TortoiseGit · TortoiseGit`.
pub fn disambiguate_titles(store: &mut Store) -> usize {
    let items = store.load_items().unwrap_or_default();
    let mut groups: std::collections::HashMap<String, Vec<&Item>> = std::collections::HashMap::new();
    for item in &items {
        if is_shortcut_provider(&item.source.provider) {
            groups
                .entry(normalize_name(&item.title))
                .or_default()
                .push(item);
        }
    }
    let mut renamed = 0usize;
    for (_, group) in groups.iter().filter(|(_, g)| g.len() > 1) {
        for item in group {
            if item.title.contains(" · ") {
                continue; // already disambiguated by an earlier run
            }
            let Some(hint) = folder_hint(&item.source.external_id) else {
                continue;
            };
            if normalize_name(&hint) == normalize_name(&item.title) {
                continue; // the folder says nothing new
            }
            let mut updated: Item = (*item).clone();
            updated.title = format!("{} · {}", item.title.trim(), hint);
            if store.upsert_item(&updated).is_ok() {
                renamed += 1;
                crate::log_line(&format!(
                    "discover: {:?} -> {:?} (name was ambiguous)",
                    item.title, updated.title
                ));
            }
        }
    }
    renamed
}

/// The Start Menu folder a `.lnk` path sits in, as a disambiguation hint.
fn folder_hint(lnk_path: &str) -> Option<String> {
    let path = Path::new(lnk_path);
    let folder = path.parent()?.file_name()?.to_string_lossy().into_owned();
    // Generic containers say nothing useful.
    const GENERIC: &[&str] = &[
        "programs",
        "start menu",
        "desktop",
        "public desktop",
        "programdata",
        "microsoft",
        "windows",
    ];
    if GENERIC.contains(&folder.to_lowercase().as_str()) {
        return None;
    }
    Some(folder)
}

/// Scan Start Menu and Desktop shortcuts: filesystem + COM work only.
pub fn collect(input: &ScanInput, force: bool) -> ScanOutput {
    let started = std::time::Instant::now();
    let mut out = ScanOutput::default();
    out.report.forced = force;
    let roots = scan_roots();
    let repair_roots = roots
        .iter()
        .map(|(_, root)| root.clone())
        .collect::<Vec<_>>();
    let mut seen_targets = known_targets(&input.existing);
    // A stale executable can disappear even if the .lnk timestamp did
    // not change. Check old entries independently of the shortcut cache.
    for old in &input.existing {
        let updated = crate::repair::check(old, &repair_roots);
        if updated != *old {
            out.changes.push((old.clone(), updated));
        }
    }
    let mut fresh: Vec<Item> = Vec::new();

    for (provider, root) in roots {
        walk(&root, &mut |path| {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();

            // Web shortcuts are out of scope: this launcher opens files and
            // apps, and vendor links add noise to automatic discovery.
            if ext == "url" {
                out.report.skipped_web += 1;
                return;
            }
            if ext != "lnk" {
                return;
            }

            // Resolve shell display names only for shortcuts. Desktop folders
            // can contain many ordinary files that need no COM calls.
            let Some(name) = display_name_for(&path) else {
                return;
            };

            // Keep the name even when the item is skipped below (junk / cached /
            // duplicate / filtered): `refresh_localised_titles` looks up names
            // here instead of asking the shell on the UI thread. Keyed exactly
            // like `Item::source.external_id` (see `item_for`).
            out.names
                .insert(path.to_string_lossy().to_lowercase(), name.clone());

            // Cheap checks before the 1.8 ms COM call.
            if is_junk_name(&name) {
                out.report.skipped_junk += 1;
                remember(&mut out, &path);
                return;
            }
            if !force && unchanged(input, &path) {
                out.report.cached += 1;
                return;
            }

            out.report.seen += 1;
            remember(&mut out, &path);

            let Some(target) = integrate::resolve_lnk(&path) else {
                out.report.skipped_missing += 1;
                return;
            };
            if !target.is_file() || !is_launchable(&target) {
                out.report.skipped_missing += 1;
                return;
            }
            if is_system_tool(&target) {
                out.report.skipped_system += 1;
                return;
            }
            let key = normalize(&target);
            if !seen_targets.insert(key) {
                // The same executable is already in the list — either the
                // user's own entry or another shortcut for it.
                out.report.existing += 1;
                return;
            }

            fresh.push(item_for(&name, &target, &path, provider));
        });
    }

    out.report.millis = started.elapsed().as_millis();

    // --- UWP / Store apps (shell:AppsFolder) ---
    //
    // A second pass with its own provider tag: no shortcut on disk, no `.exe`,
    // launched by AUMID. Dedupe is by name here (there is no path to compare) —
    // the same app usually already exists as the user's own entry or as the
    // `.exe` shim the Start Menu scan found.
    let uwp_started = std::time::Instant::now();
    // Names to avoid: what the list already has, **plus what this same scan just
    // found in the shortcut folders**. Missing the second half put two `Settings` rows
    // in the list — one from a shortcut, one from the Store (spotted in the
    // ranking diagnostic, 2026-09-19).
    let mut titles: std::collections::HashSet<String> = input
        .existing
        .iter()
        .map(|item| normalize_name(&item.title))
        .chain(fresh.iter().map(|item| normalize_name(&item.title)))
        .collect();
    for entry in enumerate_apps_folder() {
        if !is_uwp_aumid(&entry.parsing) {
            continue;
        }
        // Same map as the Start Menu pass, same reason (see the walk above).
        out.names
            .insert(entry.parsing.to_lowercase(), entry.name.clone());
        out.report.uwp_seen += 1;
        if is_junk_name(&entry.name) {
            out.report.skipped_junk += 1;
            continue;
        }
        if title_taken(&entry.name, &titles) {
            out.report.uwp_existing += 1;
            continue;
        }
        titles.insert(normalize_name(&entry.name));
        fresh.push(uwp_item_for(&entry.name, &entry.parsing));
    }
    out.report.uwp_millis = uwp_started.elapsed().as_millis();

    out.items = fresh;
    out
}

/// Store what the scan found. Runs on the thread that owns the `Store`.
pub fn apply(store: &mut Store, mut out: ScanOutput) -> ScanReport {
    let started = std::time::Instant::now();
    if !out.changes.is_empty() {
        let current = store.load_items().unwrap_or_default();
        let mut health_updates = Vec::new();
        for (old, mut updated) in out.changes {
            if !current.contains(&old) {
                continue; // deleted, edited or already repaired during the scan
            }
            if old.actions != updated.actions {
                if store.meta(&crate::repair::custom_key(&old.id)).is_some() {
                    updated = Item { health: Health::Broken, ..old };
                } else {
                    // Preserve the user's title/keywords across this repair.
                    out.names.remove(&old.source.external_id);
                    match store.upsert_item(&updated) {
                        Ok(()) => out.report.repaired += 1,
                        Err(e) => crate::log_line(&format!("repair: save failed {e}")),
                    }
                    continue;
                }
            }
            health_updates.push(updated);
        }
        store.save_items(&health_updates);
    }
    store.set_meta_many(&out.cache_updates);
    match store.insert_scanned(std::mem::take(&mut out.items)) {
        Ok((added, existing, tombstoned)) => {
            out.report.added = added;
            out.report.existing += existing;
            out.report.tombstoned = tombstoned;
        }
        Err(e) => {
            crate::log_line(&format!("discover: writing failed: {e}"));
        }
    }
    out.report.removed_duplicates = cleanup_duplicate_titles(store);
    out.report.removed_filtered += cleanup_filtered_discovered(store);
    out.report.renamed_ambiguous = disambiguate_titles(store);
    // After disambiguation: the fresh name is the plain one, and the folder hint
    // (if any) is appended by the pass above.
    out.report.retitled = refresh_localised_titles(store, &out.names);
    // This number was missing exactly when it mattered: the pass above ran on
    // the UI thread and took 12 s without a single log line to show for it.
    crate::log_line(&format!(
        "discover: apply in {}ms",
        started.elapsed().as_millis()
    ));
    out.report
}

/// Scan and store in one call — what a caller that already owns a `Store` uses
/// (the tests, and any future "rescan" button that runs on this thread).
#[allow(dead_code)]
pub fn scan(store: &mut Store, force: bool) -> ScanReport {
    let input = read_input(store);
    let out = collect(&input, force);
    apply(store, out)
}

/// Every path that is already covered by an item in the list.
///
/// `pub(crate)` for the tests: the dedupe rule is the part that must not rot.
fn known_targets(items: &[Item]) -> std::collections::HashSet<String> {
    let mut set = std::collections::HashSet::new();
    for item in items {
        // Only the launch target matters; an item that opens a URL or runs a
        // builtin verb has no path to collide with.
        if let Some(action) = item.default_action()
            && let Some(target) = crate::action_command(action)
        {
            if target.contains("://") || target.starts_with("::") {
                continue;
            }
            if let Some(path) = crate::icon_source(target) {
                set.insert(normalize(&path));
            }
        }
    }
    set
}

/// The item a Start Menu or Desktop shortcut becomes.
fn item_for(name: &str, target: &Path, lnk: &Path, provider: &str) -> Item {
    // The command line, not the bare exe: a shortcut may carry
    // arguments (`chrome.exe --app=…`), and AltRun keeps them
    // (`untUtilities.pas:881-887`). `target` stays the *path*, because that is
    // what identity, dedupe and the system-tool filter are about.
    let command = integrate::resolve_lnk_command(lnk)
        .unwrap_or_else(|| target.to_string_lossy().into_owned());
    Item {
        id: String::new(), // filled in by the store from the shortcut source
        title: name.to_string(),
        subtitle: String::new(),
        // AltRun's rule for anything that comes in from outside: the keyword is
        // the name, and the name is the keyword.
        keywords: vec![name.to_string()],
        actions: vec![Action::open(&command)],
        arg: ArgSpec::default(),
        launch: LaunchMode::Normal,
        // Start Menu and Desktop shortcuts can both set "start in".
        working_dir: integrate::lnk_working_dir(lnk),
        source: Source {
            provider: provider.to_string(),
            external_id: lnk.to_string_lossy().to_lowercase(),
        },
        health: Health::Unknown,
    }
}

/// Is this something a launcher should offer? Documents, drivers and archives
/// that a vendor dropped in the Start Menu are not.
fn is_launchable(target: &Path) -> bool {
    const OK: &[&str] = &["exe", "com", "bat", "cmd", "ps1", "lnk", "msc", "cpl", "jar"];
    target
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .is_some_and(|e| OK.contains(&e.as_str()))
}

/// Names nobody wants in a launcher: uninstallers, help files, vendor links.
fn is_junk_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    // All-hex names are internal ids that leaked into the menu.
    if lower.len() >= 8 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if JUNK_PREFIXES.iter().any(|t| lower.starts_with(t)) {
        return true;
    }
    if JUNK_SUBSTRINGS.iter().any(|t| lower.contains(t)) {
        return true;
    }
    JUNK_WORDS.iter().any(|t| contains_word(&lower, t))
}

/// Does `name` contain `term` as a whole word ("help" but not "HelpDesk")?
fn contains_word(name: &str, term: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = name[from..].find(term) {
        let start = from + pos;
        let end = start + term.len();
        let left_ok = start == 0
            || !name[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        let right_ok = end == name.len()
            || !name[end..].chars().next().is_some_and(|c| c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

/// Comparable form of a path: expanded, unquoted, lower-cased.
///
/// Case is irrelevant on Windows and `%WINDIR%` must not make the same file
/// look like two — the user's imported `myip` points at `nslookup` while the
/// Start Menu shortcut points at `C:\Windows\System32\nslookup.exe`.
pub(crate) fn normalize(path: &Path) -> String {
    let expanded = crate::exec::expand_env(&path.to_string_lossy());
    expanded
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_lowercase()
}

/// Walk a directory tree, calling `visit` for every file. Missing roots are
/// fine (a fresh profile has no Start Menu folder yet).
fn walk(dir: &Path, visit: &mut impl FnMut(PathBuf)) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, visit);
        } else if path.is_file() {
            visit(path);
        }
    }
}

/// Did this file change since we last looked at it?
fn unchanged(input: &ScanInput, path: &Path) -> bool {
    let Some(stamp) = stamp_of(path) else {
        return false;
    };
    input
        .cache
        .get(&cache_key(path))
        .is_some_and(|v| v == &format!("{SCAN_GEN}:{stamp}"))
}

/// Note the file's stamp so the next scan can skip it without a COM call.
fn remember(out: &mut ScanOutput, path: &Path) {
    if let Some(stamp) = stamp_of(path) {
        out.cache_updates
            .push((cache_key(path), format!("{SCAN_GEN}:{stamp}")));
    }
}

fn stamp_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{mtime}:{}", meta.len()))
}

fn cache_key(path: &Path) -> String {
    format!("scan:{}", path.to_string_lossy().to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("mxrun-disc-{tag}-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// UWP entries: what counts as one, what an item looks like, and the name
    /// dedupe that keeps a second copy of the same app out of the list.
    #[test]
    fn uwp_rules() {
        // Every discovery source must answer yes here, or the manager's
        // "自动发现" filter files scanned apps under "手工 / 导入".
        assert!(is_discovered_provider(PROVIDER));
        assert!(is_discovered_provider(DESKTOP_PROVIDER));
        assert!(is_discovered_provider(UWP_PROVIDER));
        assert!(is_shortcut_provider(PROVIDER));
        assert!(is_shortcut_provider(DESKTOP_PROVIDER));
        assert!(!is_shortcut_provider(UWP_PROVIDER));
        assert!(!is_discovered_provider("manual"));
        assert!(!is_discovered_provider("legacy"));

        // UWP AUMIDs are `Family!App`; desktop entries in the same folder are
        // ordinary paths and must not be mistaken for apps.
        assert!(is_uwp_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(is_uwp_aumid("Microsoft.WindowsStore_8wekyb3d8bbwe!App"));
        assert!(!is_uwp_aumid(r"C:\Program Files\Google\Chrome\chrome.exe"));
        assert!(!is_uwp_aumid("notepad"));

        let item = uwp_item_for("计算器", "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        assert_eq!(item.title, "计算器");
        assert_eq!(item.keywords, vec!["计算器".to_string()]);
        assert_eq!(item.source.provider, UWP_PROVIDER);
        // The store fills `id` from the source; the external id is the AUMID,
        // lowercased so a case change cannot produce a second item.
        assert_eq!(
            item.source.external_id,
            "microsoft.windowscalculator_8wekyb3d8bbwe!app"
        );
        assert_eq!(
            item.default_action()
                .and_then(crate::action_command)
                .as_deref(),
            Some(r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            "UWP apps launch through their AUMID"
        );

        // Name dedupe: whatever the list already has by title is not added again
        // (the user's own `计算器`, or the `calc.exe` shim the menu scan found).
        let mut taken = std::collections::HashSet::new();
        taken.insert(normalize_name(" 计算器 "));
        assert!(title_taken("计算器", &taken));
        assert!(title_taken("  计算器 ", &taken));
        assert!(!title_taken("照片", &taken));
    }

    /// A UWP entry that a desktop item already covers by name gets dropped — and
    /// dropped *without* a tombstone, so it can come back if the user removes the
    /// desktop entry later.
    #[test]
    fn duplicate_titles_are_cleaned_up() {
        let dir = temp_dir("dup-cleanup");
        let mut store = Store::open_at(dir.clone()).expect("store");

        let mut desktop = uwp_item_for("Settings", "ignored");
        desktop.id = "startmenu:test-settings".to_string();
        desktop.source.provider = PROVIDER.to_string();
        desktop.source.external_id = r"c:\windows\settings.lnk".to_string();
        desktop.title = "Settings".to_string();
        let mut duplicate = uwp_item_for("Settings", "Microsoft.Windows.Settings_abc!App");
        duplicate.id = "uwp:test-settings".to_string();
        let mut keeper = uwp_item_for("照片", "Microsoft.Windows.Photos_abc!App");
        keeper.id = "uwp:test-photos".to_string();
        store.upsert_item(&desktop).expect("insert desktop");
        store.upsert_item(&duplicate).expect("insert uwp dup");
        store.upsert_item(&keeper).expect("insert uwp keeper");

        assert_eq!(cleanup_duplicate_titles(&mut store), 1, "one duplicate");
        let left: Vec<String> = store
            .load_items()
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert!(left.contains(&"Settings".to_string()), "the desktop one stays");
        assert!(left.contains(&"照片".to_string()), "an unrelated UWP app stays");
        assert!(
            !store.is_deleted(&duplicate.source.provider, &duplicate.source.external_id),
            "no tombstone: it may return"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    /// System / maintenance tools stay out of the list; the ones people actually
    /// launch stay in.
    #[test]
    fn system_tools_are_filtered() {
        let p = |s: &str| PathBuf::from(s);
        // Consoles and control-panel applets.
        assert!(is_system_tool(&p(r"C:\WINDOWS\system32\eventvwr.msc")));
        assert!(is_system_tool(&p(r"C:\WINDOWS\system32\services.msc")));
        assert!(is_system_tool(&p(r"C:\WINDOWS\system32\joy.cpl")));
        // MSI cache leftovers: launching one only triggers a repair.
        assert!(is_system_tool(&p(
            r"C:\WINDOWS\Installer\{BC1FA5CF-A36F-4C61-9638-09D0B431B00D}\foo.exe"
        )));
        // Windows' own directories: only the allow-list survives.
        assert!(is_system_tool(&p(r"C:\Windows\System32\appverif.exe")));
        assert!(is_system_tool(&p(r"C:\Windows\SysWOW64\AMDBugReportTool.exe")));
        assert!(is_system_tool(&p(r"C:\WINDOWS\system32\psr.exe")));
        assert!(is_system_tool(&p(r"C:\WINDOWS\system32\msinfo32.exe")));
        assert!(!is_system_tool(&p(r"C:\Windows\System32\cmd.exe")));
        assert!(!is_system_tool(&p(r"C:\Windows\System32\notepad.exe")));
        assert!(!is_system_tool(&p(r"C:\Windows\System32\calc.exe")));
        assert!(!is_system_tool(&p(r"C:\Windows\explorer.exe")));
        // Everything outside Windows' directories is untouched — this rule must
        // never eat a normal application.
        assert!(!is_system_tool(&p(
            r"C:\Program Files\Google\Chrome\chrome.exe"
        )));
        assert!(!is_system_tool(&p(
            r"C:\Program Files\AMD\CNext\RadeonSoftware.exe"
        )));
        assert!(!is_system_tool(&p(r"S:\games\Steam\Steam.exe")));
        assert!(!is_system_tool(&p(r"R:\apps\AltRun\Bin\AltRun.exe")));
    }

    /// Two apps with the same name (TortoiseGit's and TortoiseSVN's `Settings`)
    /// get told apart by the Start Menu folder they came from — and running the
    /// pass twice must not keep appending to the name.
    #[test]
    fn ambiguous_names_get_a_folder_hint() {
        let dir = temp_dir("disambiguate");
        let mut store = Store::open_at(dir.clone()).expect("store");

        let mk = |id: &str, lnk: &str| {
            let mut item = uwp_item_for("Settings", "ignored");
            item.id = id.to_string();
            item.source.provider = PROVIDER.to_string();
            item.source.external_id = lnk.to_string();
            item
        };
        let a = mk("startmenu:a", r"R:\Menu\TortoiseGit\Settings.lnk");
        let b = mk("startmenu:b", r"R:\Menu\TortoiseSVN\Settings.lnk");
        let lone = {
            let mut item = mk("startmenu:c", r"R:\Menu\TortoiseGit\Steam.lnk");
            item.title = "Steam".to_string();
            item
        };
        store.upsert_item(&a).unwrap();
        store.upsert_item(&b).unwrap();
        store.upsert_item(&lone).unwrap();

        assert_eq!(disambiguate_titles(&mut store), 2, "both rows are ambiguous");
        let titles: Vec<String> = store
            .load_items()
            .unwrap()
            .into_iter()
            .map(|i| i.title)
            .collect();
        assert!(titles.contains(&"Settings · TortoiseGit".to_string()));
        assert!(titles.contains(&"Settings · TortoiseSVN".to_string()));
        assert!(
            titles.contains(&"Steam".to_string()),
            "an unambiguous name is left alone"
        );

        // Second run: nothing left to do, and no `· TortoiseGit · TortoiseGit`.
        assert_eq!(disambiguate_titles(&mut store), 0);
        assert!(
            store
                .load_items()
                .unwrap()
                .iter()
                .all(|i| !i.title.contains(" · TortoiseGit · "))
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    /// The folder hint must not fire on the generic containers, or every scanned
    /// item in `Programs` would get a pointless suffix.
    #[test]
    fn folder_hint_ignores_generic_folders() {
        assert_eq!(
            folder_hint(r"R:\roaming\Microsoft\Windows\Start Menu\Programs\Steam.lnk"),
            None
        );
        assert_eq!(
            folder_hint(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\TortoiseGit\Settings.lnk"),
            Some("TortoiseGit".to_string())
        );
        assert_eq!(folder_hint(""), None);
    }

    #[test]
    fn junk_names_are_recognised_without_eating_real_apps() {
        for name in [
            "Uninstall PixPin",
            "卸载百度网盘",
            "UninstallMyth.Cool",   // vendor style: no separator at all
            "Ryzen Master Help Guide",
            "Website",
            "Python 3.12 Manuals (64-bit)",
            "Check for Updates",
            "关于我们",
            "Release Notes",
            "308046B0AF4A39CB",     // an internal id that leaked into the menu
            "Remove Foo",
            "Foo 更新程序",
        ] {
            assert!(is_junk_name(name), "{name} should be filtered");
        }
        for name in [
            "Google Chrome",
            "Visual Studio Code",
            "HelpDesk Pro",  // "help" inside a word
            "UpdateHub",     // "update" inside a word
            "Notesmith",     // "notes" inside a word
            "Steam",
            "Node.js",
            "Godot Engine",
            "Everything",
        ] {
            assert!(!is_junk_name(name), "{name} should survive");
        }
    }

    #[test]
    fn paths_compare_case_and_variable_insensitively() {
        assert_eq!(
            normalize(Path::new(r"C:\Windows\System32\Notepad.EXE")),
            normalize(Path::new(r"c:\windows\system32\notepad.exe"))
        );
        assert_eq!(
            normalize(Path::new(r"C:/Windows/notepad.exe")),
            normalize(Path::new(r"C:\Windows\notepad.exe"))
        );
        // `%WINDIR%` expands, so an imported item and a scanned shortcut agree.
        let windir = std::env::var("WINDIR").expect("WINDIR is always set");
        assert_eq!(
            normalize(Path::new(r"%WINDIR%\notepad.exe")),
            normalize(&PathBuf::from(windir).join("notepad.exe"))
        );
    }

    #[test]
    fn only_launchable_files_count() {
        assert!(is_launchable(Path::new(r"C:\x\app.exe")));
        assert!(is_launchable(Path::new(r"C:\x\tool.bat")));
        assert!(!is_launchable(Path::new(r"C:\x\readme.txt")));
        assert!(!is_launchable(Path::new(r"C:\x\guide.chm")));
        assert!(!is_launchable(Path::new(r"C:\x\data.zip")));
    }

    /// The shortcut a scan creates carries the source that makes re-scans
    /// idempotent and keeps the frecency counter out of it.
    #[test]
    fn items_carry_a_stable_source() {
        let item = item_for(
            "Google Chrome",
            Path::new(r"C:\Apps\chrome.exe"),
            Path::new(r"C:\Menu\Chrome.lnk"),
            PROVIDER,
        );
        assert_eq!(item.title, "Google Chrome");
        assert_eq!(item.keywords, vec!["Google Chrome"]);
        assert_eq!(item.source.provider, PROVIDER);
        assert_eq!(item.source.external_id, r"c:\menu\chrome.lnk");
        assert!(!item.wants_input());
        assert_eq!(item.arg, ArgSpec::default(), "no argument, no encoding");

        let desktop_item = item_for(
            "Visual Studio Code",
            Path::new(r"C:\Apps\Code.exe"),
            Path::new(r"R:\Desktop\Code.lnk"),
            DESKTOP_PROVIDER,
        );
        assert_eq!(desktop_item.source.provider, DESKTOP_PROVIDER);
    }

    /// A scan of a folder tree finds the shortcuts and ignores everything else.
    /// The walk is pure filesystem work, so it can be tested for real.
    #[test]
    fn walking_finds_shortcuts_and_descends_into_folders() {
        let dir = temp_dir("walk");
        std::fs::create_dir_all(dir.join("Sub Folder")).unwrap();
        std::fs::write(dir.join("A.lnk"), b"x").unwrap();
        std::fs::write(dir.join("Sub Folder").join("B.lnk"), b"x").unwrap();
        std::fs::write(dir.join("Sub Folder").join("notes.txt"), b"x").unwrap();

        let mut found: Vec<String> = Vec::new();
        walk(&dir, &mut |p| found.push(p.file_name().unwrap().to_string_lossy().into_owned()));
        found.sort();
        assert_eq!(found, vec!["A.lnk", "B.lnk", "notes.txt"]);

        // A missing root is not an error (fresh profile).
        walk(&dir.join("nope"), &mut |_| panic!("nothing to visit"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scan cache is what keeps repeat starts cheap: same file, same stamp,
    /// no COM call.
    #[test]
    fn repeat_scans_skip_unchanged_files() {
        let dir = temp_dir("stamp");
        let file = dir.join("App.lnk");
        std::fs::write(&file, b"first").unwrap();

        let mut input = ScanInput::default();
        assert!(!unchanged(&input, &file), "never looked at before");

        let mut out = ScanOutput::default();
        remember(&mut out, &file);
        assert_eq!(out.cache_updates.len(), 1);
        for (k, v) in out.cache_updates {
            input.cache.insert(k, v);
        }
        assert!(unchanged(&input, &file), "same size and time");

        // Touching the file (new content, new size) invalidates it.
        std::fs::write(&file, b"second, longer").unwrap();
        assert!(!unchanged(&input, &file), "content changed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The retitle pass must be **pure bookkeeping**: every name it needs comes
    /// from the scan (2026-10-17 — asking the shell in here froze the app for 12
    /// seconds, because this runs on the UI thread and the window stopped
    /// rendering *and* swallowing input while it waited).
    #[test]
    fn retitles_come_from_the_scan_map_not_from_the_shell() {
        let dir = temp_dir("retitle");
        let mut store = Store::open_at(dir.join("data")).unwrap();
        let lnk = r"r:\menu\task manager.lnk".to_string();
        let item = Item {
            id: format!("{PROVIDER}:{lnk}"),
            title: "Task Manager".into(),
            keywords: vec!["Task Manager".into()],
            actions: vec![Action::open(r"r:\apps\taskmgr.exe")],
            source: Source { provider: PROVIDER.into(), external_id: lnk.clone() },
            ..Default::default()
        };
        store.upsert_item(&item).unwrap();

        // No map (the scan saw nothing) -> nothing happens. No shell call is
        // made on the pass's behalf either, which is the whole point.
        assert_eq!(refresh_localised_titles(&mut store, &Default::default()), 0);

        let mut names = std::collections::HashMap::new();
        names.insert(lnk.clone(), "任务管理器".to_string());
        assert_eq!(refresh_localised_titles(&mut store, &names), 1);
        let after = store.load_items().unwrap();
        let got = after.iter().find(|i| i.id == item.id).unwrap();
        assert_eq!(got.title, "任务管理器");
        assert_eq!(got.keywords, vec!["任务管理器".to_string()]);

        // Idempotent: the next scan has nothing to do.
        assert_eq!(refresh_localised_titles(&mut store, &names), 0);

        // A title the user edited keeps winning over the shell's name.
        let mut renamed = got.clone();
        renamed.title = "我的任务管理器".into();
        store.upsert_item(&renamed).unwrap();
        let mut moved = std::collections::HashMap::new();
        moved.insert(lnk, "Task Manager (new)".to_string());
        assert_eq!(refresh_localised_titles(&mut store, &moved), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The dedupe set is built from real items, by resolved path — the rule the
    /// design doc insists on.
    #[test]
    fn known_targets_come_from_the_items_paths() {
        let dir = temp_dir("known");
        let mut store = Store::open_at(dir.join("data")).unwrap();
        let exe = dir.join("Some App.exe");
        std::fs::write(&exe, b"x").unwrap();

        let item = Item {
            id: "manual:x".into(),
            title: "my thing".into(),
            keywords: vec!["mt".into()],
            actions: vec![Action::open(exe.to_string_lossy().into_owned())],
            source: Source { provider: "manual".into(), external_id: "x".into() },
            ..Default::default()
        };
        store.upsert_item(&item).unwrap();

        let known = known_targets(&store.load_items().unwrap());
        assert!(known.contains(&normalize(&exe)), "the path is claimed: {known:?}");
        // A URL item claims nothing (there is no file to collide with).
        let url = Item {
            id: "manual:u".into(),
            title: "bing".into(),
            actions: vec![Action::open("https://www.bing.com")],
            source: Source { provider: "manual".into(), external_id: "u".into() },
            ..Default::default()
        };
        store.upsert_item(&url).unwrap();
        assert!(!known_targets(&store.load_items().unwrap()).iter().any(|k| k.contains("bing")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
