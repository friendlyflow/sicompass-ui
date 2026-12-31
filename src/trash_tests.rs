//! Trash mode (`crate::trash`), by key as the user presses them. The folder is real, in a
//! temporary place, and the trash is a list in memory. The folder has files called the
//! same as some in the trash, which nothing here may touch.

use std::path::Path;
use std::sync::{Arc, Mutex};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::placeholders::I_PLACEHOLDER;
use sicompass_sdk::plugin_abi::{EMPTY_TRASH_COMMAND, LEAVE_TRASH_COMMAND, REVERT_COMMAND};
use sicompass_sdk::provider::{ListItem, Provider};
use sicompass_sdk::tags;
use sicompass_sdk::timeline::TimelineEntry;

use crate::app_state::{AppRenderer, Coordinate};
use crate::{handlers, list, shortcuts};

type Log = Arc<Mutex<Vec<String>>>;

/// The file browser, as far as trash mode sees it.
struct Browser {
    path: String,
    /// Id, name, and the names in it when it is a folder.
    items: Vec<(String, String, Option<Vec<String>>)>,
    trash: bool,
    /// The id of the trashed folder that is looked into.
    inside: Option<String>,
    ops: Vec<TimelineEntry>,
    error: Option<String>,
    /// What its own search finds: breadcrumb, name, id.
    found: Vec<[&'static str; 3]>,
    log: Log,
}

impl Browser {
    fn note(&self, what: String) {
        self.log.lock().unwrap().push(what);
    }

    fn id_of(row: &str) -> String {
        tags::extract_id(row).unwrap_or_default()
    }

    fn row(id: &str, name: &str, folder: bool) -> FfonElement {
        let key = format!("<id>{id}</id><input>{name}</input>, from /old");
        if folder {
            FfonElement::new_obj(key)
        } else {
            FfonElement::new_str(key)
        }
    }
}

#[async_trait::async_trait]
impl Provider for Browser {
    fn name(&self) -> &str {
        "filebrowser"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        if !self.trash {
            let mut names: Vec<_> = std::fs::read_dir(&self.path)
                .unwrap()
                .map(|e| e.unwrap())
                .map(|e| (e.file_name().into_string().unwrap(), e.path().is_dir()))
                .collect();
            names.sort();
            return names
                .iter()
                .map(|(n, dir)| {
                    let key = format!("<input>{n}</input>");
                    if *dir {
                        FfonElement::new_obj(key)
                    } else {
                        FfonElement::new_str(key)
                    }
                })
                .collect();
        }
        if let Some(id) = &self.inside {
            let names = self.items.iter().find(|i| i.0 == *id).unwrap().2.clone();
            return names
                .unwrap()
                .iter()
                .map(|n| Self::row(&format!("{id}/{n}"), n, false))
                .collect();
        }
        let total = FfonElement::new_str(format!("{} files", self.items.len()));
        let rows = self.items.iter();
        let rows = rows.map(|(id, name, inner)| Self::row(id, name, inner.is_some()));
        std::iter::once(total).chain(rows).collect()
    }
    fn current_path(&self) -> &str {
        &self.path
    }
    fn set_current_path(&mut self, path: &str) {
        self.path = path.to_owned();
        self.trash = false;
        self.inside = None;
    }
    fn push_path(&mut self, segment: &str) {
        if !self.trash {
            self.path = format!("{}/{segment}", self.path);
        } else if tags::has_id(segment) {
            self.inside = Some(Self::id_of(segment));
        } else {
            let item = self.items.iter().find(|i| i.1 == segment).unwrap();
            self.inside = Some(item.0.clone());
        }
    }
    fn pop_path(&mut self) {
        if self.trash {
            self.inside = None;
        } else if let Some((up, _)) = self.path.rsplit_once('/') {
            self.path = up.to_owned();
        }
    }
    fn fetch_subtree_parent_key(&mut self) -> Option<String> {
        let id = self.inside.as_ref()?;
        Some(format!("<id>{id}</id>"))
    }
    fn path_is_filesystem(&self) -> bool {
        true
    }
    fn supports_structural_edit(&self) -> bool {
        true
    }
    fn commands(&self) -> Vec<String> {
        let all: &[&str] = if self.trash {
            &[REVERT_COMMAND, EMPTY_TRASH_COMMAND, "sort by name"]
        } else {
            &["trash mode", "locked trash"]
        };
        all.iter().map(|c| (*c).to_owned()).collect()
    }
    fn command_list_items(&self, command: &str) -> Vec<ListItem> {
        if command != EMPTY_TRASH_COMMAND || self.items.is_empty() {
            return Vec::new();
        }
        let label = format!("{} files", self.items.len());
        vec![ListItem {
            data: label.clone(),
            label,
        }]
    }
    fn handle_command(
        &mut self,
        cmd: &str,
        key: &str,
        _: i32,
        error: &mut String,
    ) -> Option<FfonElement> {
        match cmd {
            "trash mode" => self.trash = true,
            "locked trash" => *error = "no access".to_owned(),
            LEAVE_TRASH_COMMAND => {
                self.trash = false;
                self.inside = None;
            }
            REVERT_COMMAND => {
                let id = Self::id_of(key);
                self.note(format!("revert {id}"));
                if id.contains("stuck") {
                    *error = "the disk is full".to_owned();
                } else {
                    self.items.retain(|i| i.0 != id);
                    self.ops.push(TimelineEntry::ProviderOp {
                        provider_idx: 0,
                        command: REVERT_COMMAND.to_owned(),
                        payload: FfonElement::new_str("4"),
                        label: "revert".to_owned(),
                    });
                }
            }
            EMPTY_TRASH_COMMAND => {
                self.note("empty".to_owned());
                self.items.clear();
            }
            "sort by name" => self.items.sort_by(|a, b| a.1.cmp(&b.1)),
            other => panic!("{other}"),
        }
        None
    }
    fn delete_item(&mut self, name: &str) -> bool {
        assert!(self.trash, "a file of the folder was to be deleted: {name}");
        let id = Self::id_of(name);
        self.note(format!("purge {id}"));
        let before = self.items.len();
        self.items.retain(|i| i.0 != id);
        self.items.len() < before
    }
    async fn undo(&mut self, entry: &TimelineEntry, _: &mut String) {
        let TimelineEntry::ProviderOp { command, .. } = entry else {
            panic!("{entry:?}");
        };
        self.note(format!("undo {command}"));
    }
    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
    fn take_timeline_entries(&mut self) -> Vec<TimelineEntry> {
        std::mem::take(&mut self.ops)
    }
    fn visual_here(&self) -> bool {
        true
    }
    fn visual_begin(&mut self) -> Result<(), String> {
        self.note("begin".to_owned());
        Ok(())
    }
    fn visual_end(&mut self) -> Result<(), String> {
        self.note("end".to_owned());
        Ok(())
    }
    fn start_extended_search(&mut self) -> bool {
        if self.trash {
            self.found = vec![
                ["", "+ photos", "2"],
                ["photos > ", "- one", "2/one"],
                ["photos > ", "- two", "2/two"],
                ["photos > ", "- three", "3/three"],
            ];
        }
        self.trash
    }
    fn take_extended_search_items(&mut self) -> sicompass_sdk::ExtendedSearchProgress {
        let items =
            self.found
                .drain(..)
                .map(|[breadcrumb, label, id]| sicompass_sdk::SearchResultItem {
                    label: label.to_owned(),
                    breadcrumb: breadcrumb.to_owned(),
                    nav_path: id.to_owned(),
                });
        sicompass_sdk::ExtendedSearchProgress {
            items: items.collect(),
            done: true,
            cut_short: false,
        }
    }
    fn trash_here(&self) -> bool {
        self.trash
    }
    fn file_of(&self, row: &str) -> Option<String> {
        Some(format!("/trash/files/{}.2", Self::id_of(row)))
    }
}

struct Folder {
    r: AppRenderer,
    dir: tempfile::TempDir,
    log: Log,
}

/// A folder with `a.txt`, `b.txt` and `sub`, and a trash that has another `a.txt`, two
/// folders of one name, and `b.txt`.
fn folder() -> Folder {
    crate::shortcuts::register_translations();
    sicompass_sdk::localize::set_locale("en-US");
    let dir = tempfile::TempDir::new().unwrap();
    for name in ["a.txt", "b.txt"] {
        std::fs::write(dir.path().join(name), "real").unwrap();
    }
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let log = Log::default();
    let item = |id: &str, name: &str, inner: Option<&[&str]>| {
        let inner = inner.map(|all| all.iter().map(|n| (*n).to_owned()).collect());
        (id.to_owned(), name.to_owned(), inner)
    };
    let mut browser = Browser {
        path: dir.path().to_string_lossy().into_owned(),
        items: vec![
            item("1", "b.txt", None),
            item("2", "photos", Some(&["one", "two"])),
            item("3", "photos", Some(&["three"])),
            item("4", "a.txt", None),
        ],
        trash: false,
        inside: None,
        ops: Vec::new(),
        error: None,
        found: Vec::new(),
        log: log.clone(),
    };
    let mut root = FfonElement::new_obj("files");
    root.as_obj_mut().unwrap().children = browser.fetch();
    let mut r = AppRenderer::new();
    r.ffon = vec![root];
    r.providers = vec![Box::new(browser)];
    r.current_id = IdArray::new();
    r.current_id.push(0);
    r.current_id.push(1);
    list::create_list_current_layer(&mut r);
    r.sync_list_index_from_current_id();
    Folder { r, dir, log }
}

impl Folder {
    fn key(&mut self, k: Keycode) {
        shortcuts::dispatch_key(&mut self.r, Some(k), Mod::NOMOD);
    }
    fn ctrl(&mut self, k: Keycode) {
        shortcuts::dispatch_key(&mut self.r, Some(k), Mod::LCTRLMOD);
    }
    /// Choose `cmd` in command mode.
    fn command(&mut self, cmd: &str) {
        handlers::handle_colon(&mut self.r);
        let at = self
            .r
            .total_list
            .iter()
            .position(|i| i.nav_path.as_deref() == Some(cmd));
        self.r.list_index = at.unwrap_or_else(|| panic!("no {cmd}"));
        self.key(Keycode::Return);
    }
    fn open(&mut self) {
        self.command("trash mode");
        assert_eq!(self.r.coordinate, Coordinate::Trash);
    }
    fn rows(&self) -> Vec<String> {
        self.r.total_list.iter().map(|i| i.label.clone()).collect()
    }
    fn row(&self) -> String {
        let id = &self.r.current_id;
        let rows = get_ffon_at_id(&self.r.ffon, id).unwrap();
        crate::visual::raw(&rows[id.last().unwrap()]).to_owned()
    }
    fn go(&mut self, row: usize) {
        while self.r.list_index < row {
            self.key(Keycode::Down);
        }
        while self.r.list_index > row {
            self.key(Keycode::Up);
        }
    }
    fn log(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
    /// Whatever happened, the folder's own files are as they were.
    fn untouched(&self) {
        for name in ["a.txt", "b.txt"] {
            let text = std::fs::read_to_string(self.dir.path().join(name)).unwrap();
            assert_eq!(text, "real");
        }
        assert!(
            self.r
                .active_timeline()
                .entries
                .iter()
                .all(|e| !matches!(e, TimelineEntry::FsOp { .. } | TimelineEntry::Visual { .. }))
        );
    }
}

fn is_path_of(r: &AppRenderer, dir: &Path) -> bool {
    Path::new(crate::provider::current_path(r)) == dir
}

#[test]
fn the_trash_opens_over_the_folder_and_escape_goes_back_to_its_row() {
    let mut f = folder();
    f.open();
    assert_eq!(f.r.coordinate.display_label(), "trash mode");
    assert_eq!(f.r.list_index, 0, "on the total");
    assert_eq!(f.rows().len(), 5);
    assert!(is_path_of(&f.r, f.dir.path()));
    f.go(3);
    f.key(Keycode::Escape);
    assert_eq!(f.r.coordinate, Coordinate::General);
    assert!(f.row().contains("b.txt"), "{}", f.row());
    assert_eq!(f.rows().len(), 3);
    f.untouched();
}

#[test]
fn escape_leaves_from_inside_a_trashed_folder_too() {
    let mut f = folder();
    f.open();
    f.go(3);
    f.key(Keycode::Right);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.rows().len(), 1, "the second of the two called photos");
    assert!(f.row().contains("three"));
    f.key(Keycode::Escape);
    assert_eq!(f.r.coordinate, Coordinate::General);
    assert_eq!(f.r.current_id.depth(), 2);
    assert!(f.row().contains("b.txt"));
}

#[test]
fn left_goes_out_of_a_trashed_folder_and_no_further() {
    let mut f = folder();
    f.open();
    f.go(2);
    f.key(Keycode::Right);
    assert_eq!(f.rows().len(), 2);
    f.key(Keycode::Left);
    assert_eq!(f.rows().len(), 5);
    f.key(Keycode::Left);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.r.current_id.depth(), 2);
    assert!(f.r.error_message.contains("trash mode"));
}

#[test]
fn a_trash_that_cannot_be_read_says_so_and_stays_out() {
    let mut f = folder();
    f.command("locked trash");
    assert_eq!(f.r.coordinate, Coordinate::General);
    assert_eq!(f.r.error_message, "no access");
}

/// The folder has an `a.txt` and a `b.txt` of its own.
#[test]
fn delete_asks_first_and_never_touches_a_file_of_the_folder() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.key(Keycode::Delete);
    assert_eq!(f.r.coordinate, Coordinate::Confirm);
    let question = f.r.confirm.as_ref().unwrap().question.clone();
    assert!(question.contains("a.txt"), "{question}");
    assert_eq!(f.rows(), ["-b no", "-b yes"]);
    // `no` is where the cursor is.
    f.key(Keycode::Return);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.r.list_index, 4);
    assert!(f.log().is_empty());
    // And Escape is `no`.
    f.ctrl(Keycode::D);
    f.key(Keycode::Down);
    f.key(Keycode::Escape);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert!(f.log().is_empty());

    f.key(Keycode::Delete);
    f.key(Keycode::Down);
    f.key(Keycode::Return);
    assert_eq!(f.log(), ["begin", "purge 4", "end"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.rows().len(), 4);
    f.untouched();
}

#[test]
fn delete_in_visual_mode_keeps_the_checks_when_the_answer_is_no() {
    let mut f = folder();
    f.open();
    f.go(1);
    f.key(Keycode::V);
    f.go(4);
    f.key(Keycode::Return);
    f.key(Keycode::Delete);
    let question = f.r.confirm.as_ref().unwrap().question.clone();
    assert!(question.contains('2'), "{question}");
    f.key(Keycode::Escape);
    assert_eq!(f.r.coordinate, Coordinate::VisualList);
    assert_eq!(f.rows().iter().filter(|l| l.contains("icc ")).count(), 2);
    f.key(Keycode::Delete);
    f.key(Keycode::Down);
    f.key(Keycode::Return);
    assert_eq!(f.log(), ["begin", "purge 1", "purge 4", "end"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    f.untouched();
}

/// The list is read again behind the question, and the row is another one by then.
#[test]
fn the_question_is_about_the_rows_it_was_asked_for() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.key(Keycode::Delete);
    f.r.providers[0].handle_command("sort by name", "", 0, &mut String::new());
    crate::provider::refresh_current_directory(&mut f.r);
    f.key(Keycode::Down);
    f.key(Keycode::Return);
    assert_eq!(f.log(), ["begin", "purge 4", "end"]);
}

#[test]
fn nothing_inside_a_trashed_folder_is_deleted() {
    let mut f = folder();
    f.open();
    f.go(2);
    f.key(Keycode::Right);
    f.key(Keycode::Delete);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert!(f.r.error_message.contains("whole folder"));
    assert!(f.log().is_empty());
}

#[test]
fn r_reverts_a_row_the_checked_rows_and_part_of_a_folder() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.key(Keycode::R);
    assert_eq!(f.log(), ["begin", "revert 4", "end"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    f.go(2);
    f.key(Keycode::Right);
    f.key(Keycode::Down);
    f.key(Keycode::R);
    assert_eq!(f.log(), ["begin", "revert 2/two", "end"]);
    f.key(Keycode::Left);
    f.go(1);
    f.key(Keycode::V);
    f.go(3);
    f.key(Keycode::Return);
    f.command_in_visual_r();
    assert_eq!(f.log(), ["begin", "revert 1", "revert 3", "end"]);
    f.untouched();
}

impl Folder {
    fn command_in_visual_r(&mut self) {
        assert_eq!(self.r.coordinate, Coordinate::VisualList);
        self.key(Keycode::R);
        assert_eq!(self.r.coordinate, Coordinate::Trash);
    }
}

#[test]
fn revert_is_a_command_too_and_says_what_failed() {
    let mut f = folder();
    f.open();
    f.go(1);
    f.command(REVERT_COMMAND);
    assert_eq!(f.log(), ["begin", "revert 1", "end"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
}

#[test]
fn r_is_only_for_the_trash() {
    let mut f = folder();
    f.key(Keycode::R);
    assert!(f.log().is_empty());
    assert_eq!(f.r.coordinate, Coordinate::General);
    f.untouched();
}

#[test]
fn undo_of_a_revert_stays_in_trash_mode() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.key(Keycode::R);
    f.log();
    f.ctrl(Keycode::Z);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !crate::state::drain_pending_provider_ops(&mut f.r) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    list::create_list_current_layer(&mut f.r);
    assert_eq!(f.log(), ["undo revert"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
}

/// What came before trash mode happened in the folder, so undo goes there first.
#[test]
fn undo_of_what_came_before_leaves_trash_mode() {
    let mut f = folder();
    f.go(2);
    f.key(Keycode::Right);
    f.key(Keycode::Left);
    f.open();
    f.go(2);
    f.key(Keycode::Right);
    f.ctrl(Keycode::Z);
    assert_eq!(f.r.coordinate, Coordinate::General);
    let inside = f.dir.path().join("sub");
    assert!(is_path_of(&f.r, &inside), "Left was undone");
    assert!(!f.r.providers[0].trash_here());
}

#[test]
fn empty_trash_asks_with_what_is_in_it() {
    let mut f = folder();
    f.open();
    f.go(2);
    f.key(Keycode::Right);
    f.command(EMPTY_TRASH_COMMAND);
    assert_eq!(f.r.coordinate, Coordinate::Confirm);
    let question = f.r.confirm.as_ref().unwrap().question.clone();
    assert!(question.contains("4 files"), "{question}");
    f.key(Keycode::Return);
    assert!(f.log().is_empty());
    f.command(EMPTY_TRASH_COMMAND);
    f.key(Keycode::Down);
    f.key(Keycode::Return);
    assert_eq!(f.log(), ["empty"]);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.rows().len(), 1, "back at the list itself");
    f.command(EMPTY_TRASH_COMMAND);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    assert_eq!(f.r.error_message, "the trash is empty");
    f.untouched();
}

#[test]
fn keys_that_change_a_file_say_why_they_do_not() {
    let mut f = folder();
    f.open();
    f.go(4);
    let refused = |f: &mut Folder| {
        assert!(
            f.r.error_message.contains("not changed"),
            "nothing was said"
        );
        f.r.error_message.clear();
    };
    for key in [Keycode::I, Keycode::A] {
        f.key(key);
        refused(&mut f);
        f.ctrl(key);
        refused(&mut f);
    }
    for key in [Keycode::X, Keycode::V] {
        f.ctrl(key);
        refused(&mut f);
    }
    f.key(Keycode::Return);
    refused(&mut f);
    assert_eq!(f.r.coordinate, Coordinate::Trash);
    f.key(Keycode::V);
    for key in [Keycode::I, Keycode::A] {
        f.key(key);
        refused(&mut f);
    }
    f.ctrl(Keycode::X);
    refused(&mut f);
    assert_eq!(f.r.coordinate, Coordinate::VisualList);
    f.untouched();
}

#[test]
fn the_hints_are_those_of_the_trash() {
    let mut f = folder();
    let before = shortcuts::hints_for(&f.r).join("\n");
    assert!(!before.contains("Revert") && before.contains("Cut"));
    f.open();
    f.go(4);
    let hints = shortcuts::hints_for(&f.r).join("\n");
    for there in ["Revert", "Delete", "Copy", "Visual mode", "Esc    Folders"] {
        assert!(hints.contains(there), "{there} in {hints}");
    }
    for not in [
        "Cut",
        "Ctrl+V Paste",
        "Edit",
        "Append",
        "Insert",
        "Left   Back",
    ] {
        assert!(!hints.contains(not), "{not} in {hints}");
    }
}

#[test]
fn a_copy_out_of_the_trash_has_its_real_name() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.ctrl(Keycode::C);
    assert_eq!(f.r.file_clipboard_path, "/trash/files/4.2");
    assert_eq!(
        crate::buffers::copied_name(&f.r, "/trash/files/4.2"),
        "a.txt"
    );
    // Files that were copied where they are keep their own.
    assert_eq!(crate::buffers::copied_name(&f.r, "/x/c.txt"), "c.txt");
    f.untouched();
}

/// Right and Left there are not on the timeline, which knows folders by their path.
#[test]
fn walking_in_the_trash_leaves_nothing_to_undo() {
    let mut f = folder();
    f.open();
    let before = f.r.active_timeline().entries.len();
    f.go(3);
    f.key(Keycode::Right);
    f.key(Keycode::Left);
    assert_eq!(f.r.active_timeline().entries.len(), before);
}

#[test]
fn a_search_result_inside_a_trashed_folder_is_gone_to_by_its_id() {
    let mut f = folder();
    f.open();
    f.go(1);
    assert!(crate::trash::go_to(&mut f.r, "3/three"));
    assert_eq!(f.r.current_id.depth(), 3);
    assert!(f.row().contains("<id>3/three</id>"));
    assert!(crate::trash::go_to(&mut f.r, "2/two"));
    assert!(f.row().contains("<id>2/two</id>"));
    list::create_list_current_layer(&mut f.r);
    f.r.sync_list_index_from_current_id();
    f.key(Keycode::R);
    assert_eq!(f.log(), ["begin", "revert 2/two", "end"]);
    assert!(!crate::trash::go_to(&mut f.r, "9/none"));
    // A command that reads every folder on the way reads this list only.
    let id = f.r.current_id.clone();
    crate::provider::refresh_visible_path(&mut f.r);
    assert_eq!(f.r.current_id, id);
    assert!(f.r.providers[0].trash_here());
}

#[test]
fn a_restart_comes_back_to_the_folder() {
    let mut f = folder();
    f.open();
    f.go(4);
    let path = crate::provider::current_path(&f.r).to_owned();
    let nav = handlers::restorable_nav(&f.r.providers, &f.r.current_id, &path);
    assert!(nav.on_path);
}

/// An empty folder shows the row to make a file in. The trash has its total.
#[test]
fn nothing_to_insert_is_offered_in_an_empty_trash() {
    let mut f = folder();
    f.open();
    f.command(EMPTY_TRASH_COMMAND);
    f.key(Keycode::Down);
    f.key(Keycode::Return);
    let rows = get_ffon_at_id(&f.r.ffon, &f.r.current_id).unwrap();
    assert!(rows.iter().all(|e| e.as_str() != Some(I_PLACEHOLDER)));
}

/// A trashed folder that was looked into is in the tree, and the search finds what is in
/// it too. Two folders of one name are two folders.
#[test]
fn a_search_shows_each_file_once_and_folders_by_their_name() {
    let mut f = folder();
    f.open();
    f.go(2);
    f.key(Keycode::Right);
    f.key(Keycode::Left);
    f.ctrl(Keycode::F);
    crate::live_search::take_next_frame(&mut f.r);
    crate::live_search::drain(&mut f.r);
    let mut inner: Vec<String> = Vec::new();
    for item in &f.r.total_list {
        let Some(breadcrumb) = &item.data else {
            continue;
        };
        let name = ["one", "two", "three"];
        let name = name.iter().find(|n| item.label.contains(*n)).unwrap();
        inner.push(format!("{breadcrumb}{name}"));
    }
    assert_eq!(inner, ["photos > one", "photos > two", "photos > three"]);
}

#[test]
fn the_header_of_the_question_counts_its_own_rows() {
    let mut f = folder();
    f.open();
    f.go(4);
    f.key(Keycode::Delete);
    assert!(f.r.header_text().ends_with("list: 1/2"));
    f.key(Keycode::Down);
    assert!(f.r.header_text().ends_with("list: 2/2"));
}
