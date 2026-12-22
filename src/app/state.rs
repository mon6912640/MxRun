//! Per-view state. Only the active list is used for keyboard and mouse dispatch.
use crate::{Indexed, ListSnapshot, Scored, SourceFilter, filesearch, store};

#[derive(Default)]
pub(crate) struct ListState {
    pub(crate) input: String,
    pub(crate) results: Vec<Scored>,
    pub(crate) selected: usize,
    /// Id armed by the first `Delete` — the confirmation, without a modal.
    pub(crate) pending_delete: Option<String>,
    /// `Ctrl+L`: show only recently used items (AltRun's 最近列表).
    pub(crate) recent_only: bool,
    /// The list one keystroke ago (`ListSnapshot`) — what a trailing digit
    /// points at.
    pub(crate) prev_list: ListSnapshot,
    /// Which row the pointer was over last frame — only for the faint hover
    /// tint. It deliberately does **not** move the selection.
    pub(crate) hover_row: Option<usize>,
    /// Set when the selection moved by keyboard, so the list can scroll it back
    /// into view (the launcher list scrolls now that eight rows no longer fit).
    pub(crate) scroll_selected: bool,
}

#[derive(Default)]
pub(crate) struct ManagerState {
    /// Manager view (`快捷项管理`): every item, filterable, with edit/delete.
    pub(crate) active: bool,
    /// Manager filter: `None` = everything, otherwise one side of the list.
    pub(crate) source: Option<SourceFilter>,
    /// The "已删除" panel is open (manager view).
    pub(crate) show_deleted: bool,
    /// Cached `deleted_sources()` for that panel — reading it per frame would
    /// scan the meta table during painting.
    pub(crate) deleted_rows: Vec<store::DeletedSource>,
    pub(crate) broken_only: bool,
    pub(crate) from_settings: bool,
    pub(crate) sort: Option<(crate::ui::manager::Column, bool)>,
    pub(crate) discovered: usize,
    pub(crate) scroll_y: f32,
    pub(crate) health_job: Option<std::sync::mpsc::Receiver<Vec<(crate::Item, crate::Health)>>>,
    pub(crate) dialog: Option<crate::ui::manager::Dialog>,
    pub(crate) launcher_selection: Option<String>,
    inactive: ListState,
}

#[derive(Default)]
pub(crate) struct SettingsState {
    pub(crate) capturing_hotkey: bool,
    pub(crate) pending_hotkey: Option<String>,
    pub(crate) portable: bool,
    pub(crate) page: crate::ui::settings::Page,
    pub(crate) exclusions: Option<String>,
    // settings view
    pub(crate) visible: bool,
    /// The settings page's 测试 verdicts, one per tool found.
    pub(crate) tool_checks: Vec<(filesearch::Engine, Result<String, String>)>,
    /// Probe running in the background for the settings page.
    pub(crate) tool_check_job:
        Option<std::sync::mpsc::Receiver<Vec<(filesearch::Engine, Result<String, String>)>>>,
    /// The settings page's manual-path boxes, kept across frames.
    pub(crate) es_path_edit: String,
    pub(crate) ae_path_edit: String,
}

#[derive(Default)]
pub(crate) struct FilesState {
    // ----- `@` file search (transient rows, never in the database) -----
    /// True while the box holds a `@` query: rows come from `file_rows`.
    pub(crate) active: bool,
    /// Transient rows for the current `@` query.
    pub(crate) rows: Vec<Indexed>,
    /// The hits themselves, kept so the row actions know the path and whether it
    /// is a folder.
    pub(crate) hits: Vec<filesearch::FileHit>,
    /// Why the last file query failed (missing `es.exe`, timeout, …). Shown
    /// instead of an empty list: "nothing found" and "search is broken" must not
    /// look alike.
    pub(crate) error: Option<String>,
    /// The query `file_rows` answers — stale answers are dropped by comparing.
    pub(crate) answered: String,
    /// Query waiting out the debounce.
    pub(crate) pending: Option<(String, std::time::Instant)>,
    /// In-flight search: a background thread that cannot be cancelled, only
    /// ignored (the query it was asked for travels with the answer).
    pub(crate) job: Option<
        std::sync::mpsc::Receiver<(
            String,
            Result<(Vec<filesearch::FileHit>, filesearch::Engine), String>,
        )>,
    >,
    /// Which tool answered the last file query (the status bar names `ae.exe`
    /// so a silent fallback is not a mystery).
    pub(crate) engine: Option<filesearch::Engine>,
    /// How often MxRun opened each file (`frec:file:`), for the ranking.
    pub(crate) opened: std::collections::HashMap<String, u32>,
}

impl ManagerState {
    pub(crate) fn filter(&self) -> Option<SourceFilter> {
        if self.active { self.source } else { None }
    }

    pub(crate) fn can_edit_rows(&self) -> bool {
        self.active && !self.show_deleted
    }

    /// Hiding the window also ends a launcher session parked behind the manager.
    pub(crate) fn clear_hidden_query(&mut self) {
        if self.active {
            self.inactive.input.clear();
            self.inactive.selected = 0;
            self.launcher_selection = None;
        }
    }

    /// Swap buffers without copying results. Row indices and digit snapshots
    /// expire on transition because the manager can rebuild the entire index.
    pub(crate) fn set_active(&mut self, active: bool, list: &mut ListState) {
        if active == self.active {
            return;
        }
        // Keep the launcher's query and cursor while browsing the manager.
        // A new manager session always starts with an empty filter.
        if !active {
            list.input.clear();
            list.selected = 0;
        }
        list.results.clear();
        list.pending_delete = None;
        list.hover_row = None;
        list.scroll_selected = false;
        list.prev_list = ListSnapshot::default();
        std::mem::swap(list, &mut self.inactive);
        self.active = active;
        self.show_deleted = false;
        self.dialog = None;
        self.from_settings = false;
        self.deleted_rows.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_filter_and_recent_launcher_never_overlap() {
        let mut list = ListState {
            recent_only: true,
            input: "qq".into(),
            ..Default::default()
        };
        let mut manager = ManagerState::default();
        manager.set_active(true, &mut list);
        manager.source = Some(SourceFilter::Discovered);
        assert!(!list.recent_only);
        assert!(list.input.is_empty());
        assert_eq!(manager.filter(), Some(SourceFilter::Discovered));
        list.pending_delete = Some("old".into());
        list.prev_list.ids.push("old".into());
        manager.set_active(false, &mut list);
        assert!(list.recent_only);
        assert_eq!(list.input, "qq");
        assert_eq!(manager.filter(), None);
        manager.set_active(true, &mut list);
        assert!(list.pending_delete.is_none());
        assert!(list.prev_list.ids.is_empty());
    }

    #[test]
    fn deleted_panel_cannot_dispatch_to_hidden_rows() {
        let mut manager = ManagerState::default();
        let mut list = ListState::default();
        manager.set_active(true, &mut list);
        assert!(manager.can_edit_rows());
        manager.show_deleted = true;
        assert!(!manager.can_edit_rows());
        manager.set_active(false, &mut list);
        assert!(!manager.can_edit_rows());
        assert!(!manager.show_deleted);
    }
}
