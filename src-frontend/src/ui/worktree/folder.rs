//! Untracked folder browser: what a grouped folder entry (`Delta::is_untracked_dir`, an untracked folder with too
//! many files to list one by one) holds, shown where the diff would be when the entry is clicked. A filter box, a
//! collapsible tree (a flat list of matches while filtering) with file counts, Cmd/Ctrl+click and Shift+click
//! multi-select, and Stage / Discard for the selected files and folders.
//!
//! The listing is loaded once per folder (and again when the working tree changes) and built into a tree off the UI
//! thread; the visible rows are rebuilt only when the filter, an expanded folder or the listing changes, and drawn
//! virtualised, so a folder of 100 000+ files stays responsive.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::{Align2, FontId, RichText, Sense, Ui};
use egui_phosphor::regular as icon;
use gityas_core::models::{Delta, DeltaChange};

use super::TASK_FILES;
use super::model::{ClickMods, FileSelection, Section};
use crate::app::{DiffRequest, GitYasApp};
use crate::{theme, ui};

/// Loading a folder's listing.
const TASK_LIST: crate::bridge::TaskKey = "folder_list";
const ROW_HEIGHT: f32 = 24.0;
/// The selection lives in one `FileSelection` section; the browser has only one list.
const SECTION: Section = Section::Unstaged;

/// The untracked files of one folder as a tree. Node 0 is the folder itself.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    /// Repository-relative paths, sorted.
    files: Vec<PathBuf>,
    dirs: Vec<DirNode>,
}

#[derive(Debug, Default)]
struct DirNode {
    /// Repository-relative path (no trailing `/`).
    path: PathBuf,
    name: String,
    /// Child folders and files, sorted by name.
    dirs: Vec<usize>,
    files: Vec<usize>,
    /// Files anywhere under this folder.
    count: usize,
}

impl Listing {
    /// Groups `files` (all under `root`) by folder.
    pub(crate) fn build(root: &Path, mut files: Vec<PathBuf>) -> Self {
        files.sort();
        let mut dirs = vec![DirNode {
            path: root.to_path_buf(),
            name: root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            ..DirNode::default()
        }];
        let mut by_path: HashMap<PathBuf, usize> = HashMap::new();
        for (index, file) in files.iter().enumerate() {
            let rel = file.strip_prefix(root).unwrap_or(file);
            let parts: Vec<_> = rel.components().collect();
            let Some((_, folders)) = parts.split_last() else { continue };
            let mut node = 0;
            let mut path = root.to_path_buf();
            dirs[0].count += 1;
            for part in folders {
                path.push(part);
                node = match by_path.get(&path) {
                    Some(&child) => child,
                    None => {
                        let child = dirs.len();
                        dirs.push(DirNode {
                            path: path.clone(),
                            name: part.as_os_str().to_string_lossy().into_owned(),
                            ..DirNode::default()
                        });
                        dirs[node].dirs.push(child);
                        by_path.insert(path.clone(), child);
                        child
                    }
                };
                dirs[node].count += 1;
            }
            dirs[node].files.push(index);
        }
        let names: Vec<String> = dirs.iter().map(|d| d.name.clone()).collect();
        for dir in &mut dirs {
            dir.dirs.sort_by(|a, b| names[*a].cmp(&names[*b]));
            dir.files.sort_by(|a, b| files[*a].file_name().cmp(&files[*b].file_name()));
        }
        Self { files, dirs }
    }

    pub(crate) fn file_count(&self) -> usize {
        self.files.len()
    }

    fn row_path(&self, row: &Row) -> &Path {
        match row.kind {
            RowKind::Dir(node) => &self.dirs[node].path,
            RowKind::File(index) => &self.files[index],
        }
    }

    /// Visible rows: the tree with `expanded` folders open, or every file whose path (inside the folder) contains
    /// `filter` (case-insensitive) as a flat list.
    pub(crate) fn rows(&self, expanded: &HashSet<PathBuf>, filter: &str) -> Vec<Row> {
        let mut rows = Vec::new();
        let filter = filter.trim().to_lowercase();
        if filter.is_empty() {
            self.push_rows(0, 0, expanded, &mut rows);
        } else {
            let root = &self.dirs[0].path;
            for (index, file) in self.files.iter().enumerate() {
                let rel = file.strip_prefix(root).unwrap_or(file);
                if rel.to_string_lossy().to_lowercase().contains(&filter) {
                    rows.push(Row {
                        depth: 0,
                        kind: RowKind::File(index),
                    });
                }
            }
        }
        rows
    }

    fn push_rows(&self, node: usize, depth: usize, expanded: &HashSet<PathBuf>, rows: &mut Vec<Row>) {
        for &child in &self.dirs[node].dirs {
            rows.push(Row {
                depth,
                kind: RowKind::Dir(child),
            });
            if expanded.contains(&self.dirs[child].path) {
                self.push_rows(child, depth + 1, expanded, rows);
            }
        }
        for &file in &self.dirs[node].files {
            rows.push(Row {
                depth,
                kind: RowKind::File(file),
            });
        }
    }

    /// The entries an action on `selected` applies to: a folder as one `dir/` entry (staging / discarding it acts on
    /// every untracked file in it), anything inside a selected folder left out.
    pub(crate) fn selected_deltas(&self, selected: &HashSet<PathBuf>) -> Vec<Delta> {
        let dirs: HashSet<&Path> = self.dirs.iter().map(|d| d.path.as_path()).collect();
        let mut out: Vec<Delta> = selected
            .iter()
            .filter(|p| !p.ancestors().skip(1).any(|a| selected.contains(a)))
            .map(|p| {
                if dirs.contains(p.as_path()) {
                    Delta::new(
                        format!("{}/", p.to_string_lossy().replace('\\', "/").trim_end_matches('/')),
                        DeltaChange::Untracked,
                    )
                } else {
                    Delta::new(p.clone(), DeltaChange::Untracked)
                }
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Files covered by `selected` (folders count every file in them).
    pub(crate) fn selected_file_count(&self, selected: &HashSet<PathBuf>) -> usize {
        let counts: HashMap<&Path, usize> = self.dirs.iter().map(|d| (d.path.as_path(), d.count)).collect();
        selected
            .iter()
            .filter(|p| !p.ancestors().skip(1).any(|a| selected.contains(a)))
            .map(|p| counts.get(p.as_path()).copied().unwrap_or(1))
            .sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    depth: usize,
    kind: RowKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Dir(usize),
    File(usize),
}

/// Per-tab browser state.
#[derive(Default)]
pub struct FolderTab {
    /// The folder shown (repository-relative, no trailing `/`).
    dir: Option<PathBuf>,
    generation: u64,
    loading: bool,
    listing: Option<Result<Arc<Listing>, String>>,
    filter: String,
    expanded: HashSet<PathBuf>,
    selection: FileSelection,
    /// Cached visible rows (`None`: rebuild).
    rows: Option<Arc<Vec<Row>>>,
}

/// `delta`'s folder without the trailing `/`.
fn folder_of(delta: &Delta) -> PathBuf {
    PathBuf::from(delta.path.to_string_lossy().trim_end_matches('/'))
}

/// Loads the listing of the folder `request` shows (again: the working tree changed). The selection keeps the
/// paths that are still there.
pub(crate) fn reload(app: &mut GitYasApp, request: &DiffRequest) {
    let Some(repo) = app.store.active.clone() else { return };
    let dir = folder_of(&request.file);
    let tab = &mut app.tabs.entry(repo.clone()).or_default().folder;
    if tab.dir.as_ref() != Some(&dir) {
        *tab = FolderTab {
            dir: Some(dir.clone()),
            ..FolderTab::default()
        };
    }
    tab.generation += 1;
    tab.loading = true;
    let generation = tab.generation;
    let list_dir = dir.clone();
    app.bridge.run(
        TASK_LIST,
        move |e| async move {
            let files = e.untracked_files_in(list_dir.clone()).await?;
            Ok(Arc::new(Listing::build(&list_dir, files)))
        },
        move |app, result| {
            let Some(tab) = app.tabs.get_mut(&repo).map(|t| &mut t.folder) else {
                return;
            };
            if tab.generation != generation || tab.dir.as_ref() != Some(&dir) {
                return;
            }
            tab.loading = false;
            tab.rows = None;
            match result {
                Ok(listing) => {
                    let known: HashSet<&Path> = listing
                        .files
                        .iter()
                        .map(PathBuf::as_path)
                        .chain(listing.dirs.iter().map(|d| d.path.as_path()))
                        .collect();
                    tab.selection.paths.retain(|p| known.contains(p.as_path()));
                    if tab.selection.anchor.as_deref().is_some_and(|a| !known.contains(a)) {
                        tab.selection.anchor = None;
                    }
                    tab.listing = Some(Ok(listing));
                }
                Err(err) => tab.listing = Some(Err(err.to_string())),
            }
        },
    );
}

/// What the user asked for this frame.
enum Act {
    Stage(Vec<Delta>),
    Discard(Vec<Delta>),
    Close,
}

/// The browser, in the diff viewer's place.
pub(crate) fn view(ui: &mut Ui, app: &mut GitYasApp, request: &DiffRequest) {
    let Some(repo) = app.store.active.clone() else { return };
    let dir = folder_of(&request.file);
    if app.tabs.get(&repo).is_none_or(|t| t.folder.dir.as_ref() != Some(&dir)) {
        reload(app, request);
    }
    let busy = app.bridge.is_running(TASK_FILES);
    let keys_free = app.confirm.is_none() && ui.ctx().memory(|m| m.top_modal_layer().is_none());
    let p = theme::pal(ui);
    let mut acts = Vec::new();

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg_graph))
        .show(ui, |ui| {
            let Some(tab) = app.tabs.get_mut(&repo).map(|t| &mut t.folder) else {
                return;
            };
            header(ui, p, &dir, tab, busy, &mut acts);
            ui.separator();
            body(ui, p, tab);
        });

    if keys_free {
        let typing = ui.ctx().egui_wants_keyboard_input();
        ui.ctx().input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                acts.push(Act::Close);
            }
            if !typing
                && i.consume_key(egui::Modifiers::COMMAND, egui::Key::A)
                && let Some(tab) = app.tabs.get_mut(&repo).map(|t| &mut t.folder)
            {
                select_all(tab);
            }
        });
    }

    for act in acts {
        match act {
            Act::Close => ui::diff::close(app),
            Act::Discard(files) => super::files::confirm_discard(app, files),
            Act::Stage(files) => {
                let n = files.len();
                app.bridge.run(
                    TASK_FILES,
                    move |e| async move { e.stage_files(files).await },
                    move |app, result| match result {
                        Ok(()) => app
                            .notify
                            .success(format!("Staged {n} {}", if n == 1 { "entry" } else { "entries" })),
                        Err(err) => app.report_error("Could not stage files", &err),
                    },
                );
            }
        }
    }
}

fn select_all(tab: &mut FolderTab) {
    let (Some(Ok(listing)), Some(rows)) = (&tab.listing, &tab.rows) else {
        return;
    };
    tab.selection.clear();
    tab.selection.section = Some(SECTION);
    tab.selection.paths = rows.iter().map(|r| listing.row_path(r).to_path_buf()).collect();
}

fn header(ui: &mut Ui, p: &theme::Palette, dir: &Path, tab: &mut FolderTab, busy: bool, acts: &mut Vec<Act>) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(icon::FOLDER_OPEN).size(16.0).color(p.green));
        ui.label(RichText::new(format!("{}/", dir.display())).strong());
        let summary = match &tab.listing {
            Some(Ok(listing)) => format!("{} untracked files", thousands(listing.file_count())),
            Some(Err(_)) => String::new(),
            None => "Loading…".into(),
        };
        ui.label(RichText::new(summary).color(p.text_muted));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(6.0);
            if ui::icon_button(ui, icon::X, "Close (Esc)").clicked() {
                acts.push(Act::Close);
            }
            let Some(Ok(listing)) = &tab.listing else { return };
            let selected = &tab.selection.paths;
            let n = listing.selected_file_count(selected);
            let enabled = n > 0 && !busy;
            let label = |verb: &str| {
                if n == 0 {
                    verb.to_owned()
                } else {
                    format!("{verb} {} {}", thousands(n), if n == 1 { "file" } else { "files" })
                }
            };
            let hint = "Select files or folders first (Cmd/Ctrl+click to add, Shift+click for a range)";
            let discard = ui
                .add_enabled(enabled, egui::Button::new(RichText::new(label("Discard")).color(p.red)))
                .on_disabled_hover_text(hint)
                .on_hover_text("Delete the selected untracked files (ignored files are kept)");
            if discard.clicked() {
                acts.push(Act::Discard(listing.selected_deltas(selected)));
            }
            let stage = ui
                .add_enabled(enabled, egui::Button::new(label("Stage")))
                .on_disabled_hover_text(hint)
                .on_hover_text("Stage the selected files to keep them");
            if stage.clicked() {
                acts.push(Act::Stage(listing.selected_deltas(selected)));
            }
        });
    });
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        let edit = egui::TextEdit::singleline(&mut tab.filter)
            .hint_text(format!("{} Filter files and folders…", icon::MAGNIFYING_GLASS))
            .desired_width((ui.available_width() - 8.0).max(80.0));
        if ui.add(edit).changed() {
            tab.rows = None;
        }
    });
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        let selected = tab.selection.paths.len();
        let text = if selected == 0 {
            "Click to select · Cmd/Ctrl+click to add or remove · Shift+click for a range · Cmd/Ctrl+A for all".to_owned()
        } else {
            format!("{selected} selected · Cmd/Ctrl+A selects everything shown")
        };
        ui.label(RichText::new(text).small().color(p.text_faint));
    });
    ui.add_space(4.0);
}

fn body(ui: &mut Ui, p: &theme::Palette, tab: &mut FolderTab) {
    let listing = match &tab.listing {
        Some(Ok(listing)) => Arc::clone(listing),
        Some(Err(err)) => {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.label(RichText::new("Could not list the folder").strong());
                ui.label(RichText::new(err).color(p.text_muted));
            });
            return;
        }
        None => {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.add(egui::Spinner::new());
                ui.label(RichText::new("Listing files…").color(p.text_muted));
            });
            return;
        }
    };
    let rows = match &tab.rows {
        Some(rows) => Arc::clone(rows),
        None => {
            let rows = Arc::new(listing.rows(&tab.expanded, &tab.filter));
            tab.rows = Some(Arc::clone(&rows));
            rows
        }
    };
    if rows.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(30.0);
            let text = if tab.filter.trim().is_empty() {
                "No untracked files"
            } else {
                "No files match the filter"
            };
            ui.label(RichText::new(text).color(p.text_muted));
        });
        return;
    }
    let order: Vec<&Path> = rows.iter().map(|r| listing.row_path(r)).collect();
    let filtering = !tab.filter.trim().is_empty();
    let mut toggle: Option<PathBuf> = None;
    egui::ScrollArea::vertical()
        .id_salt("folder_browser")
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
            for row in &rows[range] {
                if let Some(path) = row_ui(ui, p, &listing, row, filtering, &order, &mut tab.selection, &tab.expanded) {
                    toggle = Some(path);
                }
            }
        });
    if let Some(path) = toggle {
        if !tab.expanded.remove(&path) {
            tab.expanded.insert(path);
        }
        tab.rows = None;
    }
}

/// One row; returns a folder to open or close.
#[allow(clippy::too_many_arguments)]
fn row_ui(
    ui: &mut Ui,
    p: &theme::Palette,
    listing: &Listing,
    row: &Row,
    filtering: bool,
    order: &[&Path],
    selection: &mut FileSelection,
    expanded: &HashSet<PathBuf>,
) -> Option<PathBuf> {
    let path = listing.row_path(row);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let selected = selection.contains(SECTION, path);
    let highlight = rect.shrink2(egui::vec2(4.0, 1.0));
    if selected {
        ui.painter().rect_filled(highlight, 6, p.bg_selected);
    } else if resp.hovered() {
        ui.painter().rect_filled(highlight, 6, p.bg_hover);
    }
    let x = rect.left() + 12.0 + row.depth as f32 * 16.0;
    let y = rect.center().y;
    let font = FontId::proportional(13.0);
    let mut toggle = None;
    let (name, detail) = match row.kind {
        RowKind::Dir(node) => {
            let dir = &listing.dirs[node];
            let open = expanded.contains(&dir.path);
            let caret_rect = egui::Rect::from_center_size(egui::pos2(x + 6.0, y), egui::vec2(18.0, ROW_HEIGHT));
            let caret = if open { icon::CARET_DOWN } else { icon::CARET_RIGHT };
            ui.painter()
                .text(egui::pos2(x, y), Align2::LEFT_CENTER, caret, font.clone(), p.text_muted);
            ui.painter()
                .text(egui::pos2(x + 16.0, y), Align2::LEFT_CENTER, icon::FOLDER, font.clone(), p.green);
            let caret_hit = resp.clicked() && resp.interact_pointer_pos().is_some_and(|pos| caret_rect.contains(pos));
            if caret_hit || resp.double_clicked() {
                toggle = Some(dir.path.clone());
            }
            (
                format!("{}/", dir.name),
                format!("{} {}", thousands(dir.count), if dir.count == 1 { "file" } else { "files" }),
            )
        }
        RowKind::File(index) => {
            let file = &listing.files[index];
            ui.painter()
                .text(egui::pos2(x + 16.0, y), Align2::LEFT_CENTER, icon::PLUS, font.clone(), p.green);
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let detail = if filtering {
                let root = &listing.dirs[0].path;
                file.parent()
                    .and_then(|d| d.strip_prefix(root).ok())
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(|d| format!("{}/", d.to_string_lossy().replace('\\', "/")))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            (name, detail)
        }
    };
    let text_left = x + 36.0;
    let max_w = (rect.right() - text_left - 10.0).max(0.0);
    let name_rect = ui::paint_truncated(ui.painter(), egui::pos2(text_left, y), &name, font, p.text, max_w);
    if !detail.is_empty() {
        ui::paint_truncated(
            ui.painter(),
            egui::pos2(name_rect.right() + 8.0, y),
            &detail,
            FontId::proportional(11.5),
            p.text_faint,
            (max_w - name_rect.width() - 8.0).max(0.0),
        );
    }
    if resp.clicked() && toggle.is_none() {
        let mods = ClickMods::from_egui(ui.input(|i| i.modifiers));
        selection.click(SECTION, order, path, mods);
    }
    resp.on_hover_text(path.to_string_lossy());
    toggle
}

/// `141682` → `141,682`.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing() -> Listing {
        let files = [
            "old/a.txt",
            "old/target/x.o",
            "old/target/debug/y.o",
            "old/target/debug/z.o",
            "old/b.txt",
        ];
        Listing::build(Path::new("old"), files.iter().map(PathBuf::from).collect())
    }

    fn names(l: &Listing, rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| l.row_path(r).to_string_lossy().replace('\\', "/")).collect()
    }

    #[test]
    fn tree_rows_open_folders_on_demand() {
        let l = listing();
        assert_eq!(l.file_count(), 5);
        let mut open = HashSet::new();
        assert_eq!(names(&l, &l.rows(&open, "")), ["old/target", "old/a.txt", "old/b.txt"]);
        open.insert(PathBuf::from("old/target"));
        assert_eq!(
            names(&l, &l.rows(&open, "")),
            ["old/target", "old/target/debug", "old/target/x.o", "old/a.txt", "old/b.txt"]
        );
        let target = l
            .dirs
            .iter()
            .find(|d| d.path == Path::new("old/target"))
            .unwrap_or_else(|| panic!("node"));
        assert_eq!(target.count, 3);
    }

    #[test]
    fn filter_lists_matching_files_flat() {
        let l = listing();
        assert_eq!(
            names(&l, &l.rows(&HashSet::new(), "DEBUG")),
            ["old/target/debug/y.o", "old/target/debug/z.o"]
        );
        assert!(l.rows(&HashSet::new(), "nothing").is_empty());
    }

    #[test]
    fn selection_becomes_entries_and_counts() {
        let l = listing();
        let selected: HashSet<PathBuf> = ["old/target", "old/target/x.o", "old/a.txt"].iter().map(PathBuf::from).collect();
        let deltas = l.selected_deltas(&selected);
        let paths: Vec<String> = deltas.iter().map(|d| d.path.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(
            paths,
            ["old/a.txt", "old/target/"],
            "files inside a selected folder are covered by it"
        );
        assert!(deltas[1].is_untracked_dir());
        assert_eq!(l.selected_file_count(&selected), 4);
    }

    #[test]
    fn thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(141_682), "141,682");
    }
}
