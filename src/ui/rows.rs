use crate::{Item, egui, unix_now_secs};

/// Right-hand launch counter: `None` when the item has never run, so unused
/// rows stay clean instead of showing a wall of zeroes.
pub(crate) fn launch_label(count: u32) -> Option<String> {
    match count {
        0 => None,
        1 => Some("启动 1 次".to_string()),
        n => Some(format!("启动 {n} 次")),
    }
}

/// Second line of a row. Falls back to what the item will actually run, so
/// imported rows (which carry no description) are not half empty.
pub(crate) fn row_detail(item: &Item) -> String {
    if !item.subtitle.trim().is_empty() {
        return item.subtitle.clone();
    }
    let target = item.icon_target().unwrap_or_default();
    // A UWP app's target is its AUMID (`shell:AppsFolder\Microsoft.Windows…!App`),
    // which is machine noise in a row. Say what it is instead.
    if target.starts_with("shell:AppsFolder\\") {
        return "Windows 应用".to_string();
    }
    truncate_chars(target, 64)
}

/// "3 分钟前" / "2 天前" for the deleted list; anything unparseable shows nothing.
pub(crate) fn deleted_when(at: u64) -> String {
    if at == 0 {
        return String::new();
    }
    let now = unix_now_secs();
    let secs = now.saturating_sub(at);
    match secs {
        0..=59 => format!("{secs} 秒前"),
        60..=3599 => format!("{} 分钟前", secs / 60),
        3600..=86_399 => format!("{} 小时前", secs / 3600),
        86_400..=2_592_000 => format!("{} 天前", secs / 86_400),
        _ => format!("{} 天前", secs / 86_400),
    }
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// What a row's context menu asked for (a manager row or a result row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Edit,
    Delete,
    Reveal,
    /// Copy the command line (`Ctrl+C` outside `@` mode).
    CopyCommand,
    /// Show the shell's property sheet (`ShellExecuteEx` + `properties`).
    Properties,
}

/// Which list a row belongs to. The two menus share one definition
/// ([`row_menu`]) and differ only in what makes sense for that list —
/// previously each was written out by hand, so adding an entry meant editing
/// five places and remembering both lists (2026-10-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowKind {
    /// A launcher result row (an item, or a transient `@` file row).
    Result,
    /// A row of 快捷项管理.
    Manager,
}

impl MenuAction {
    /// Menu text, keyboard shortcut included. The hint is the whole point of
    /// putting a shortcut in a menu.
    pub(crate) fn label(&self) -> &'static str {
        match self {
            MenuAction::Edit => "编辑 (F2)",
            MenuAction::Delete => "删除 (Delete)",
            MenuAction::Reveal => "打开所在目录 (Ctrl+D)",
            MenuAction::CopyCommand => "复制命令行 (Ctrl+C)",
            MenuAction::Properties => "文件属性",
        }
    }
}

/// The entries of a row's context menu, in order.
///
/// Entries that cannot work for *this* row are left out rather than shown
/// disabled — AltRun did the same (it hid 打开所在目录 unless the target was a
/// real directory). `has_command` decides whether the command/text entries are
/// meaningful at all: a separator-only row or a 内建动作 has no command line, and
/// 属性 needs a path.
pub(crate) fn row_menu(kind: RowKind, has_command: bool, has_path: bool) -> Vec<MenuAction> {
    let mut out = vec![MenuAction::Edit, MenuAction::Delete, MenuAction::Reveal];
    if has_path {
        out.push(MenuAction::Properties);
    }
    if has_command {
        out.push(MenuAction::CopyCommand);
    }
    let _ = kind; // both lists currently offer the same set; kept for future divergence
    out
}

/// Render a row's context menu and report the chosen entry.
///
/// One function for the launcher and the manager: they may not drift apart.
pub(crate) fn row_menu_ui(
    ui: &mut egui::Ui,
    kind: RowKind,
    has_command: bool,
    has_path: bool,
) -> Option<MenuAction> {
    let mut chosen = None;
    let items = row_menu(kind, has_command, has_path);
    // `into_iter`: `MenuAction` is `Copy`, and `label(self)` takes it by value.
    for (i, action) in items.into_iter().enumerate() {
        // A rule before the "what it does with a file" group.
        if i > 0 && matches!(&action, MenuAction::Properties) {
            ui.separator();
        }
        if ui.button(action.label()).clicked() {
            chosen = Some(action);
            ui.close();
        }
    }
    chosen
}
