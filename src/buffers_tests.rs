//! The cut and copy buffers (`crate::buffers`), by key as the user presses them. The
//! system clipboard needs a window, so what is checked is the row, file and field side.

use std::path::{Path, PathBuf};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;

use crate::app_state::{AppRenderer, Coordinate};
use crate::registry::HostHooks;
use crate::{buffers, handlers, list, shortcuts};

/// A provider with rows, that edits its tree (notes) or is the file browser, on disk.
struct Prov {
    name: &'static str,
    structural: bool,
    dashboard: bool,
    path: String,
    rows: Vec<FfonElement>,
}

impl Provider for Prov {
    fn name(&self) -> &str {
        self.name
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        if self.name != "filebrowser" {
            return self.rows.clone();
        }
        let mut names: Vec<String> = std::fs::read_dir(&self.path)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|n| FfonElement::new_str(format!("<input>{n}</input>")))
            .collect()
    }
    fn current_path(&self) -> &str {
        &self.path
    }
    fn supports_structural_edit(&self) -> bool {
        self.structural
    }
    fn sync_ffon_body_children(&mut self, children: &[FfonElement]) {
        self.rows = children.to_vec();
    }
    fn dashboard_kind(&self) -> sicompass_sdk::DashboardKind {
        if self.dashboard {
            sicompass_sdk::DashboardKind::Interactive
        } else {
            sicompass_sdk::DashboardKind::None
        }
    }
    fn copy_item(&mut self, sd: &str, sn: &str, dd: &str, dn: &str) -> bool {
        std::fs::copy(Path::new(sd).join(sn), Path::new(dd).join(dn)).is_ok()
    }
    fn delete_item(&mut self, name: &str) -> bool {
        std::fs::remove_file(Path::new(&self.path).join(name)).is_ok()
    }
}

struct Kept(PathBuf);
impl HostHooks for Kept {
    fn buffers_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

fn renderer(prov: Prov) -> AppRenderer {
    let mut r = AppRenderer::new();
    crate::registry::register_provider(&mut r, Box::new(prov));
    let mut id = IdArray::new();
    id.push(0);
    id.push(0);
    r.current_id = id;
    r.coordinate = Coordinate::General;
    list::create_list_current_layer(&mut r);
    r.list_index = 0;
    r
}

fn rows(rows: &[&str], structural: bool) -> AppRenderer {
    renderer(Prov {
        name: "notes",
        structural,
        dashboard: false,
        path: "/".to_owned(),
        rows: rows.iter().map(|s| FfonElement::new_str(*s)).collect(),
    })
}

fn files(dir: &Path) -> AppRenderer {
    renderer(Prov {
        name: "filebrowser",
        structural: false,
        dashboard: false,
        path: dir.to_str().unwrap().to_owned(),
        rows: Vec::new(),
    })
}

fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
    shortcuts::dispatch_key(r, Some(k), m);
}
fn plain(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::NOMOD);
}
fn ctrl(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::LCTRLMOD);
}
fn open(r: &mut AppRenderer) {
    key(r, Keycode::V, Mod::LCTRLMOD | Mod::LSHIFTMOD);
}

fn go_to(r: &mut AppRenderer, row: usize) {
    r.current_id.set_last(row);
    r.list_index = row;
}
fn copy_row(r: &mut AppRenderer, row: usize) {
    go_to(r, row);
    ctrl(r, Keycode::C);
}

fn labels(r: &AppRenderer) -> Vec<String> {
    r.total_list.iter().map(|it| it.label.clone()).collect()
}
fn texts(r: &AppRenderer) -> Vec<&str> {
    r.buffers.list.iter().map(|b| b.text.as_str()).collect()
}
fn tree(r: &AppRenderer) -> Vec<String> {
    r.ffon[0]
        .as_obj()
        .unwrap()
        .children
        .iter()
        .map(|e| e.as_str().unwrap().to_owned())
        .collect()
}
fn said(r: &AppRenderer) -> String {
    r.pending_announcement
        .clone()
        .unwrap_or_default()
        .replace('\u{200B}', "")
}

// ---- What goes in ----------------------------------------------------------

#[test]
fn newest_first_and_the_same_thing_again_moves_up() {
    let mut r = rows(&["one", "two", "three"], true);
    for i in [0, 1, 2, 0] {
        copy_row(&mut r, i);
    }
    assert_eq!(texts(&r), ["one", "three", "two"]);
    open(&mut r);
    assert_eq!(r.coordinate, Coordinate::Buffers);
    assert_eq!(labels(&r), ["-b one", "-b three", "-b two"]);
    assert_eq!(r.list_index, 0);
    assert!(said(&r).ends_with("b one"), "{:?}", said(&r));
}

#[test]
fn the_thirty_third_pushes_the_oldest_out() {
    let mut r = rows(&["a"], true);
    for i in 0..33 {
        buffers::record_text(&mut r, &format!("text {i}"), false);
    }
    assert_eq!(r.buffers.list.len(), 32);
    assert_eq!(texts(&r)[0], "text 32");
    assert_eq!(texts(&r)[31], "text 1");
}

#[test]
fn an_empty_text_is_not_a_buffer() {
    let mut r = rows(&["<input></input>"], true);
    copy_row(&mut r, 0);
    assert!(r.buffers.list.is_empty());
}

#[test]
fn a_cut_row_says_so() {
    let mut r = rows(&["one", "two"], true);
    go_to(&mut r, 0);
    ctrl(&mut r, Keycode::X);
    assert_eq!(tree(&r), ["two"]);
    open(&mut r);
    let cut = handlers::localized("buffers-cut", "(cut)");
    assert_eq!(labels(&r), [format!("-b one {cut}")]);
}

#[test]
fn copy_value_goes_in_too() {
    let mut r = rows(&["<link>https://example.com</link>site"], false);
    key(&mut r, Keycode::C, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    assert_eq!(texts(&r), ["https://example.com"]);
}

#[test]
fn a_password_never_goes_in() {
    let mut r = rows(&["key: <password>hunter2</password>", "plain"], true);
    copy_row(&mut r, 0);
    key(&mut r, Keycode::C, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    assert!(r.buffers.list.is_empty(), "the row itself");

    // A row with one somewhere inside.
    let mut account = FfonElement::new_obj("account");
    account
        .as_obj_mut()
        .unwrap()
        .push(FfonElement::new_str("<password>hunter2</password>"));
    r.ffon[0].as_obj_mut().unwrap().push(account);
    list::create_list_current_layer(&mut r);
    copy_row(&mut r, 2);
    assert!(r.buffers.list.is_empty(), "a row that holds one");

    // Selected while it is being typed, copied and cut.
    go_to(&mut r, 0);
    plain(&mut r, Keycode::A);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert!(r.input_is_password);
    ctrl(&mut r, Keycode::A);
    ctrl(&mut r, Keycode::C);
    ctrl(&mut r, Keycode::X);
    assert!(r.input_buffer.is_empty(), "the cut itself works");
    assert!(r.buffers.list.is_empty(), "text from the field");

    // And found in a search.
    plain(&mut r, Keycode::Escape);
    go_to(&mut r, 0);
    plain(&mut r, Keycode::F);
    ctrl(&mut r, Keycode::C);
    assert!(r.buffers.list.is_empty(), "the row in a search");
}

/// The row of a program holds everything it has loaded.
#[test]
fn a_program_in_the_program_list_is_only_its_name() {
    let mut r = rows(&["one"], true);
    r.current_id.pop();
    list::create_list_current_layer(&mut r);
    r.list_index = 0;
    ctrl(&mut r, Keycode::C);
    assert_eq!(r.buffers.list.len(), 1);
    assert!(r.buffers.list[0].element.is_none());
}

// ---- The list --------------------------------------------------------------

#[test]
fn nothing_copied_yet() {
    let mut r = rows(&["one"], true);
    open(&mut r);
    let none = handlers::localized("buffers-none", "(no buffers)");
    assert_eq!(labels(&r), [format!("- {none}")]);
    plain(&mut r, Keycode::Delete);
    assert_eq!(r.coordinate, Coordinate::Buffers);
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(tree(&r), ["one"]);
}

#[test]
fn enter_pastes_an_older_row_after_the_cursor_and_undo_takes_it_back() {
    let mut r = rows(&["one", "two", "three"], true);
    copy_row(&mut r, 0);
    copy_row(&mut r, 1);
    go_to(&mut r, 2);
    open(&mut r);
    handlers::handle_input(&mut r, "one");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(tree(&r), ["one", "two", "three", "one"]);
    assert_eq!(r.current_id.last(), Some(3));
    assert!(r.error_message.is_empty(), "{}", r.error_message);
    assert!(said(&r).ends_with("one"), "{:?}", said(&r));
    // It is what Ctrl+V pastes now, and the newest.
    assert_eq!(texts(&r), ["one", "two"]);
    ctrl(&mut r, Keycode::Z);
    assert_eq!(tree(&r), ["one", "two", "three"]);
}

#[test]
fn escape_changes_nothing() {
    let mut r = rows(&["one", "two"], true);
    copy_row(&mut r, 0);
    copy_row(&mut r, 1);
    go_to(&mut r, 1);
    open(&mut r);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!((r.list_index, r.current_id.last()), (1, Some(1)));
    assert_eq!(texts(&r), ["two", "one"]);
    assert_eq!(tree(&r), ["one", "two"]);
    assert_eq!(r.clipboard, Some(FfonElement::new_str("two")));
}

#[test]
fn delete_and_ctrl_d_take_one_out() {
    let mut r = rows(&["one", "two", "three"], true);
    for i in 0..3 {
        copy_row(&mut r, i);
    }
    open(&mut r);
    plain(&mut r, Keycode::Delete);
    assert_eq!(labels(&r), ["-b two", "-b one"]);
    assert_eq!(r.clipboard, None, "Ctrl+V does not paste it either");
    plain(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::D);
    assert_eq!(labels(&r), ["-b two"]);
    assert_eq!(r.list_index, 0);
    assert_eq!(r.coordinate, Coordinate::Buffers);
}

#[test]
fn a_search_that_finds_nothing_pastes_nothing() {
    let mut r = rows(&["one"], true);
    copy_row(&mut r, 0);
    open(&mut r);
    handlers::handle_input(&mut r, "zzz");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(tree(&r), ["one"]);
}

#[test]
fn a_long_text_is_there_in_full_and_found_by_its_last_word() {
    let mut r = rows(&["x"], true);
    let mut long: String = (0..400).map(|i| format!("line {i} of it\n")).collect();
    long.push_str("and at the end a pelican");
    buffers::record_text(&mut r, &long, false);
    buffers::record_text(&mut r, "people like icy canals", false);
    open(&mut r);
    assert_eq!(labels(&r)[1], format!("-b {long}"));
    handlers::handle_input(&mut r, "pelican");
    let first = r.current_list_item().unwrap();
    assert!(first.label.ends_with("a pelican"), "{:?}", first.label);
}

/// What was copied is text, whatever it looks like.
#[test]
fn tags_and_marks_in_a_copied_text_are_text() {
    let mut r = rows(&["x"], true);
    buffers::record_text(&mut r, "> <button>quit</button>quote", false);
    open(&mut r);
    assert_eq!(labels(&r), ["-b > <button>quit</button>quote"]);
    assert!(
        said(&r).ends_with("b > <button>quit</button>quote"),
        "{:?}",
        said(&r)
    );
}

#[test]
fn page_keys_home_and_end_stay_off_the_tree() {
    let mut r = rows(&["one", "two", "three"], true);
    for i in 0..3 {
        copy_row(&mut r, i);
    }
    go_to(&mut r, 1);
    open(&mut r);
    assert!(
        r.header_text().ends_with("list: 1/3"),
        "{}",
        r.header_text()
    );
    plain(&mut r, Keycode::End);
    assert_eq!(r.list_index, 2);
    assert!(
        r.header_text().ends_with("list: 3/3"),
        "{}",
        r.header_text()
    );
    plain(&mut r, Keycode::Home);
    assert_eq!(r.list_index, 0);
    plain(&mut r, Keycode::PageDown);
    assert_eq!(r.current_id.last(), Some(1));
}

// ---- Where Ctrl+V has nothing to do ----------------------------------------

#[test]
fn where_ctrl_v_pastes_nothing_the_buffer_is_ready() {
    let ready = handlers::localized("buffers-ready", "Ready to paste with Ctrl+V");
    let mut r = rows(&["one", "<input>two</input>"], false);
    copy_row(&mut r, 0);
    go_to(&mut r, 1);
    open(&mut r);
    plain(&mut r, Keycode::Return);
    assert_eq!(tree(&r), ["one", "<input>two</input>"]);
    assert_eq!(r.error_message, ready);

    // The message must not read as a refusal when a field is opened and saved.
    plain(&mut r, Keycode::A);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert!(r.error_message.is_empty());
    handlers::handle_input(&mut r, "!");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
}

#[test]
fn a_text_picked_in_a_list_never_pastes_the_row_copied_before() {
    let mut r = rows(&["one", "two"], true);
    copy_row(&mut r, 0);
    buffers::record_text(&mut r, "some words", false);
    open(&mut r);
    plain(&mut r, Keycode::Return);
    assert_eq!(tree(&r), ["one", "two"]);
    assert!(!r.error_message.is_empty());
    ctrl(&mut r, Keycode::V);
    assert_eq!(tree(&r), ["one", "two"], "nor does Ctrl+V after it");
}

// ---- From a field ----------------------------------------------------------

fn editing() -> AppRenderer {
    let mut r = rows(&["<input>hello world</input>", "other"], true);
    buffers::record_text(&mut r, "older", false);
    buffers::record_text(&mut r, "brave ", false);
    go_to(&mut r, 0);
    plain(&mut r, Keycode::A);
    assert_eq!(r.coordinate, Coordinate::Insert);
    r
}

#[test]
fn from_a_field_the_text_goes_in_at_the_caret() {
    let mut r = editing();
    r.cursor_position = 6;
    open(&mut r);
    assert_eq!(r.coordinate, Coordinate::Buffers);
    assert!(r.input_buffer.is_empty(), "the search starts empty");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "hello brave world");
    assert_eq!(r.cursor_position, 12);
    assert!(r.field_stash.is_none());
    handlers::handle_input(&mut r, "new ");
    assert_eq!(r.input_buffer, "hello brave new world");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert!(
        tree(&r)[0].contains("hello brave new world"),
        "{:?}",
        tree(&r)
    );
}

/// Ctrl+Z in the field throws the edit away, as Escape does. It used to crash when the
/// edit was the first thing done in the tab.
#[test]
fn undo_in_a_field_with_nothing_older_takes_the_edit_back() {
    let mut r = editing();
    open(&mut r);
    plain(&mut r, Keycode::Return);
    ctrl(&mut r, Keycode::Z);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(tree(&r)[0], "<input>hello world</input>");
}

#[test]
fn from_a_field_a_selection_is_replaced_and_undo_takes_it_back() {
    let mut r = editing();
    r.selection_anchor = Some(0);
    r.cursor_position = 5;
    open(&mut r);
    handlers::handle_input(&mut r, "old");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.input_buffer, "older world");
    plain(&mut r, Keycode::Return);
    assert!(tree(&r)[0].contains("older world"), "{:?}", tree(&r));
    ctrl(&mut r, Keycode::Z);
    assert!(tree(&r)[0].contains("hello world"), "{:?}", tree(&r));
}

#[test]
fn from_a_field_escape_leaves_the_edit_as_it_was() {
    let mut r = editing();
    r.selection_anchor = Some(1);
    r.cursor_position = 3;
    open(&mut r);
    handlers::handle_input(&mut r, "old");
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "hello world");
    assert_eq!((r.cursor_position, r.selection_anchor), (3, Some(1)));
    assert_eq!(texts(&r), ["brave ", "older"]);
}

#[test]
fn from_a_field_with_nothing_copied_enter_goes_back_to_it() {
    let mut r = editing();
    r.buffers.list.clear();
    open(&mut r);
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "hello world");
}

#[test]
fn a_password_field_opens_no_list() {
    let mut r = editing();
    r.input_is_password = true;
    open(&mut r);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "hello world");
}

/// A tab key commits the field under the list, except where that would send it.
#[test]
fn a_tab_key_over_a_chat_field_sends_nothing() {
    let mut r = renderer(Prov {
        name: "chatclient",
        structural: false,
        dashboard: false,
        path: "/".to_owned(),
        rows: vec![FfonElement::new_str("<input>draft</input>")],
    });
    plain(&mut r, Keycode::A);
    open(&mut r);
    assert_eq!(r.coordinate, Coordinate::Buffers);
    assert!(!handlers::settle_mode_for_tab_action(&mut r));
    assert_eq!(r.coordinate, Coordinate::Buffers);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.input_buffer, "draft");
}

// ---- The key ---------------------------------------------------------------

#[test]
fn plain_v_still_does_nothing_in_a_list_and_types_in_a_field() {
    let mut r = rows(&["<input>a</input>"], true);
    plain(&mut r, Keycode::V);
    assert_eq!(r.coordinate, Coordinate::General);
    plain(&mut r, Keycode::A);
    plain(&mut r, Keycode::V);
    handlers::handle_input(&mut r, "v");
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "av");
}

#[test]
fn a_full_screen_program_keeps_the_key() {
    let mut r = renderer(Prov {
        name: "terminal",
        structural: false,
        dashboard: true,
        path: "/".to_owned(),
        rows: vec![FfonElement::new_str("$")],
    });
    r.coordinate = Coordinate::Dashboard;
    assert!(handlers::active_dashboard_is_interactive(&r));
    open(&mut r);
    assert_eq!(r.coordinate, Coordinate::Dashboard);
}

#[test]
fn a_launcher_and_a_login_screen_have_no_buffers() {
    let set: [fn(&mut AppRenderer); 2] = [|r| r.launcher_window = true, |r| r.single_page = true];
    for on in set {
        let mut r = rows(&["one"], true);
        on(&mut r);
        copy_row(&mut r, 0);
        assert!(r.buffers.list.is_empty());
        open(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }
}

// ---- Files -----------------------------------------------------------------

#[test]
fn a_copied_file_is_one_buffer_and_pastes_as_a_file() {
    let from = tempfile::tempdir().unwrap();
    std::fs::write(from.path().join("a.txt"), "A").unwrap();
    std::fs::write(from.path().join("b.txt"), "B").unwrap();
    let mut r = files(from.path());
    copy_row(&mut r, 0);
    copy_row(&mut r, 1);
    assert_eq!(texts(&r), ["b.txt", "a.txt"], "one for each key press");
    open(&mut r);
    let shown = format!("-b {}/a.txt", from.path().display());
    assert_eq!(labels(&r)[1], shown);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    let copy = from.path().join("a.txt (copy 1)");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "A");
}

#[test]
fn a_text_picked_in_the_file_browser_pastes_no_file() {
    let from = tempfile::tempdir().unwrap();
    std::fs::write(from.path().join("a.txt"), "A").unwrap();
    let mut r = files(from.path());
    copy_row(&mut r, 0);
    buffers::record_text(&mut r, "words", false);
    open(&mut r);
    plain(&mut r, Keycode::Return);
    assert!(!r.error_message.is_empty());
    ctrl(&mut r, Keycode::V);
    assert_eq!(std::fs::read_dir(from.path()).unwrap().count(), 1);
}

#[test]
fn two_cut_files_of_one_name_are_both_kept_and_go_with_their_buffer() {
    let kept = tempfile::tempdir().unwrap();
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut list = Vec::new();
    for (i, dir) in dirs.iter().enumerate() {
        std::fs::write(dir.path().join("same.txt"), format!("{i}")).unwrap();
        let mut r = files(dir.path());
        r.hooks = Box::new(Kept(kept.path().to_owned()));
        ctrl(&mut r, Keycode::X);
        assert!(r.error_message.is_empty(), "{}", r.error_message);
        assert!(!dir.path().join("same.txt").exists());
        list = r.buffers.list;
    }
    assert_eq!(list.len(), 2, "the second run read the first one's");
    let read = |b: &buffers::Buffer| std::fs::read_to_string(b.file.as_ref().unwrap());
    assert_eq!(read(&list[0]).unwrap(), "1");
    assert_eq!(read(&list[1]).unwrap(), "0");

    // The first one, through the list.
    let to = tempfile::tempdir().unwrap();
    std::fs::write(to.path().join("z"), "").unwrap();
    let mut r = files(to.path());
    r.hooks = Box::new(Kept(kept.path().to_owned()));
    open(&mut r);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    let pasted = to.path().join("same.txt");
    assert_eq!(std::fs::read_to_string(pasted).unwrap(), "0");

    open(&mut r);
    plain(&mut r, Keycode::Delete);
    assert!(read(&list[1]).is_err(), "its copy went with it");
    assert!(read(&list[0]).is_ok(), "the other one is still there");
}

/// The saved list is a file anyone could have written: it never names what is deleted.
#[test]
fn removing_a_buffer_deletes_only_what_a_cut_kept() {
    let kept = tempfile::tempdir().unwrap();
    let mine = tempfile::tempdir().unwrap();
    let file = mine.path().join("mine.txt");
    std::fs::write(&file, "mine").unwrap();
    let mut r = rows(&["x"], true);
    r.hooks = Box::new(Kept(kept.path().to_owned()));
    let inside = kept.path().join("files/../../x/mine.txt");
    for path in [file.to_str().unwrap(), inside.to_str().unwrap()] {
        buffers::record_file(&mut r, "mine.txt", "/somewhere", path, true);
        buffers::remove(&mut r, 0);
    }
    assert!(file.exists());
    assert!(kept.path().exists());
}

// ---- On disk ---------------------------------------------------------------

#[test]
fn the_buffers_are_there_at_the_next_start() {
    let kept = tempfile::tempdir().unwrap();
    let start = || {
        let mut r = rows(&["<input>one</input>", "two"], true);
        r.hooks = Box::new(Kept(kept.path().join("buffers")));
        r
    };
    let mut r = start();
    copy_row(&mut r, 0);
    buffers::record_text(&mut r, "line 1\nline \"2\"", true);
    buffers::record_text(&mut r, &"big ".repeat(300_000), false);
    let before = r.buffers.list.clone();

    let mut r = start();
    open(&mut r);
    assert_eq!(
        r.buffers.list,
        before[1..],
        "all but the one over a megabyte"
    );
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    assert_eq!(tree(&r).len(), 3);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(kept.path().join("buffers"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "closed to other users");
    }
}

#[test]
fn a_broken_file_is_an_empty_list() {
    let kept = tempfile::tempdir().unwrap();
    std::fs::write(kept.path().join("buffers.json"), "[{\"text\": 3").unwrap();
    let mut r = rows(&["one"], true);
    r.hooks = Box::new(Kept(kept.path().to_owned()));
    open(&mut r);
    assert_eq!(labels(&r).len(), 1);
    plain(&mut r, Keycode::Escape);
    copy_row(&mut r, 0);
    assert_eq!(texts(&r), ["one"]);
}
