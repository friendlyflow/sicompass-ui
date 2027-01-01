//! The meta of a list (`crate::meta`) and the modes manual, by key as the user presses them.

use std::sync::{Arc, Mutex};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::placeholders::I_PLACEHOLDER;
use sicompass_sdk::provider::Provider;
use sicompass_sdk::tags;

use crate::app_state::{AppRenderer, Coordinate, MODES_MANUAL};
use crate::registry::HostHooks;
use crate::{handlers, list, shortcuts, state};

/// A program with a tree of its own, whose levels are fetched by path, the way notes is.
struct Tree {
    path: String,
    rows: Vec<FfonElement>,
}

impl Tree {
    fn level(&mut self) -> Option<&mut Vec<FfonElement>> {
        let mut rows = &mut self.rows;
        for name in self.path.split('/').filter(|s| !s.is_empty()) {
            rows = &mut rows
                .iter_mut()
                .filter_map(|e| e.as_obj_mut())
                .find(|o| tags::strip_display(&o.key) == name)?
                .children;
        }
        Some(rows)
    }
}

impl Provider for Tree {
    fn name(&self) -> &str {
        "notes"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        // A level is fetched on its own, so what is below it comes when it is entered.
        let mut rows = self.level().cloned().unwrap_or_default();
        for obj in rows.iter_mut().filter_map(|e| e.as_obj_mut()) {
            obj.children.clear();
        }
        rows
    }
    fn push_path(&mut self, segment: &str) {
        self.path = format!("{}/{segment}", self.path.trim_end_matches('/'));
    }
    fn pop_path(&mut self) {
        let cut = self.path.rfind('/').unwrap_or(0);
        self.path.truncate(cut.max(1));
    }
    fn current_path(&self) -> &str {
        &self.path
    }
    fn set_current_path(&mut self, path: &str) {
        self.path = path.to_owned();
    }
    fn supports_structural_edit(&self) -> bool {
        true
    }
    fn delete_item(&mut self, name: &str) -> bool {
        !tags::has_meta(name)
    }
    fn sync_ffon_body_children(&mut self, children: &[FfonElement]) {
        let rows = children
            .iter()
            .filter(|e| e.as_str() != Some(I_PLACEHOLDER))
            .cloned()
            .collect();
        if let Some(level) = self.level() {
            *level = rows;
        }
    }
}

#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<bool>>>);
impl HostHooks for Kept {
    fn write_meta_shown(&self, shown: bool) {
        self.0.lock().unwrap().push(shown);
    }
}

fn row(text: &str) -> FfonElement {
    FfonElement::new_str(tags::format_input(text))
}
fn obj(key: String, rows: Vec<FfonElement>) -> FfonElement {
    let mut o = FfonElement::new_obj(key);
    o.as_obj_mut().unwrap().children = rows;
    o
}
/// A list with its meta, which holds a hash and a page with one size.
fn with_meta(mut rows: Vec<FfonElement>) -> Vec<FfonElement> {
    let page = obj("page".to_owned(), vec![row("a4")]);
    let meta = vec![FfonElement::new_str("hash 1f"), page];
    rows.insert(0, obj(tags::format_meta("meta"), meta));
    rows
}

fn renderer(rows: Vec<FfonElement>) -> AppRenderer {
    let mut r = AppRenderer::new();
    let tree = Tree {
        path: "/".to_owned(),
        rows,
    };
    crate::registry::register_provider(&mut r, Box::new(tree));
    let mut id = IdArray::new();
    id.push(0);
    r.current_id = id;
    list::create_list_current_layer(&mut r);
    plain(&mut r, Keycode::Right);
    assert_eq!(r.current_id.depth(), 2);
    r
}
/// one, two (with a list of its own: its meta and deep), three.
fn notes() -> AppRenderer {
    let two = obj(tags::format_input("two"), with_meta(vec![row("deep")]));
    renderer(with_meta(vec![row("one"), two, row("three")]))
}

fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
    // So that Home twice is not the double Home.
    r.last_keypress_time = 0;
    shortcuts::dispatch_key(r, Some(k), m);
}
fn plain(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::NOMOD);
}
fn ctrl(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::LCTRLMOD);
}
fn modes(r: &mut AppRenderer) {
    key(r, Keycode::M, Mod::LCTRLMOD | Mod::LSHIFTMOD);
}
fn m(r: &mut AppRenderer) {
    plain(r, Keycode::M);
}

/// The rows on screen, without the marks before them.
fn shown(r: &AppRenderer) -> Vec<String> {
    r.total_list.iter().map(|it| text(&it.label)).collect()
}
fn text(label: &str) -> String {
    label
        .split_once(' ')
        .map_or(label, |(_, rest)| rest)
        .to_owned()
}
/// The row the cursor is on, which the list and the tree have to agree about.
fn at(r: &AppRenderer) -> String {
    let item = r.current_list_item().expect("a row under the cursor");
    assert_eq!(item.id, r.current_id, "the list and the tree disagree");
    text(&item.label)
}
fn level(r: &AppRenderer) -> Vec<String> {
    get_ffon_at_id(&r.ffon, &r.current_id)
        .unwrap()
        .iter()
        .map(|e| tags::strip_display(list::element_text(e)))
        .collect()
}
fn said(r: &AppRenderer) -> String {
    r.pending_announcement
        .clone()
        .unwrap_or_default()
        .replace('\u{200B}', "")
}
fn word(key: &str) -> String {
    shortcuts::register_translations();
    sicompass_sdk::localize::t(key)
}
fn has_hint(r: &AppRenderer, hint: &str) -> bool {
    shortcuts::hints_for(r).contains(&word(hint))
}

// ---- m ---------------------------------------------------------------------

#[test]
fn the_meta_is_hidden_until_m_shows_it_and_m_hides_it_again() {
    let mut r = notes();
    assert_eq!(shown(&r), ["one", "two", "three"]);
    assert_eq!(at(&r), "one", "the list is entered on its first row");
    plain(&mut r, Keycode::Down);
    assert_eq!(at(&r), "two");

    m(&mut r);
    assert_eq!(shown(&r), ["meta", "one", "two", "three"]);
    assert_eq!(at(&r), "two", "the cursor stays on its row");
    assert_eq!(said(&r), word("meta-shown"));

    m(&mut r);
    assert_eq!(shown(&r), ["one", "two", "three"]);
    assert_eq!(at(&r), "two");
    assert_eq!(said(&r), word("meta-hidden"));
}

/// "list: 1/2" is the place on screen, which the hidden row does not count for. Nor does the
/// list behind the keys or the manuals.
#[test]
fn the_header_counts_the_rows_on_screen() {
    let mut r = notes();
    let count = |r: &AppRenderer| r.header_text().rsplit(' ').next().unwrap().to_owned();
    let rows = shown(&r).len();
    plain(&mut r, Keycode::End);
    assert_eq!(count(&r), format!("{rows}/{rows}"));
    m(&mut r);
    assert_eq!(count(&r), format!("{0}/{0}", rows + 1));
    for open in [ctrl as fn(&mut AppRenderer, Keycode), |r, _| modes(r)] {
        open(&mut r, Keycode::M);
        assert!(count(&r).starts_with("1/"), "{}", r.header_text());
        plain(&mut r, Keycode::Down);
        assert!(count(&r).starts_with("2/"), "{}", r.header_text());
        plain(&mut r, Keycode::Escape);
    }
}

#[test]
fn hidden_from_the_meta_itself_the_cursor_goes_to_the_top_row() {
    let mut r = notes();
    m(&mut r);
    plain(&mut r, Keycode::Home);
    assert_eq!(at(&r), "meta");
    m(&mut r);
    assert_eq!(at(&r), "one");
}

#[test]
fn m_inside_the_meta_goes_to_the_top_of_the_list_it_is_about() {
    for deeper in [false, true] {
        let mut r = notes();
        m(&mut r);
        plain(&mut r, Keycode::End);
        plain(&mut r, Keycode::Home);
        plain(&mut r, Keycode::Right);
        assert_eq!(shown(&r), ["hash 1f", "page"]);
        if deeper {
            plain(&mut r, Keycode::Down);
            plain(&mut r, Keycode::Right);
            assert_eq!(at(&r), "a4");
        }
        let inside = r.current_id.clone();
        m(&mut r);
        assert_eq!(shown(&r), ["one", "two", "three"]);
        assert_eq!(at(&r), "one");
        assert_eq!(r.providers[0].current_path(), "/", "the program follows");
        assert_eq!(said(&r), word("meta-hidden"));

        // One step to undo, as Left is.
        state::walk_back(&mut r);
        assert_eq!(r.current_id, inside);
        assert_ne!(r.providers[0].current_path(), "/");
    }
}

#[test]
fn one_level_down_it_is_that_lists_own_meta() {
    let mut r = notes();
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Right);
    assert_eq!(shown(&r), ["deep"]);
    m(&mut r);
    assert_eq!(shown(&r), ["meta", "deep"]);
    plain(&mut r, Keycode::Up);
    plain(&mut r, Keycode::Right);
    assert_eq!(r.providers[0].current_path(), "/two/meta");
    m(&mut r);
    assert_eq!(shown(&r), ["deep"]);
    assert_eq!(r.providers[0].current_path(), "/two");
    // One state for every list.
    plain(&mut r, Keycode::Left);
    assert_eq!(shown(&r), ["one", "two", "three"]);
    assert_eq!(at(&r), "two");
}

#[test]
fn a_row_of_the_program_above_the_meta_stays_where_it_is() {
    let mut rows = with_meta(vec![row("one")]);
    rows.insert(0, FfonElement::new_str("cloud"));
    let mut r = renderer(rows);
    assert_eq!(shown(&r), ["cloud", "one"]);
    plain(&mut r, Keycode::Down);
    assert_eq!(at(&r), "one", "over the hidden row");
    plain(&mut r, Keycode::Up);
    assert_eq!(at(&r), "cloud");
    m(&mut r);
    assert_eq!(shown(&r), ["cloud", "meta", "one"]);
    assert_eq!(at(&r), "cloud");
    plain(&mut r, Keycode::Down);
    m(&mut r);
    assert_eq!(at(&r), "cloud", "the top row");
}

#[test]
fn without_a_meta_m_changes_nothing_and_says_so() {
    let mut r = renderer(vec![row("one"), row("<meta>two")]);
    let hooks = Kept::default();
    r.hooks = Box::new(hooks.clone());
    assert_eq!(
        shown(&r),
        ["one", "<meta>two"],
        "what a user wrote is no meta"
    );
    m(&mut r);
    assert_eq!(r.error_message, word("meta-none"));
    assert!(!r.meta_shown);
    assert!(hooks.0.lock().unwrap().is_empty());
}

#[test]
fn what_m_does_is_remembered() {
    let mut r = notes();
    let hooks = Kept::default();
    r.hooks = Box::new(hooks.clone());
    m(&mut r);
    m(&mut r);
    assert_eq!(*hooks.0.lock().unwrap(), [true, false]);
}

// ---- Moving with the meta hidden ------------------------------------------

#[test]
fn every_key_that_moves_steps_over_the_hidden_meta() {
    let mut r = notes();
    plain(&mut r, Keycode::Up);
    assert_eq!(at(&r), "one", "nothing above the first row");
    plain(&mut r, Keycode::End);
    assert_eq!(at(&r), "three");
    plain(&mut r, Keycode::Down);
    assert_eq!(at(&r), "three");
    plain(&mut r, Keycode::Home);
    assert_eq!(at(&r), "one");
    ctrl(&mut r, Keycode::End);
    assert_eq!(at(&r), "three");
    ctrl(&mut r, Keycode::Home);
    assert_eq!(at(&r), "one");
    plain(&mut r, Keycode::PageDown);
    assert_eq!(at(&r), "three");
    plain(&mut r, Keycode::PageUp);
    assert_eq!(at(&r), "one");
}

#[test]
fn the_searches_and_scroll_mode_leave_it_out() {
    for (k, mode) in [
        (Keycode::F, Mod::NOMOD),
        (Keycode::F, Mod::LCTRLMOD),
        (Keycode::S, Mod::NOMOD),
    ] {
        let mut r = notes();
        // So that what is below is there to find.
        plain(&mut r, Keycode::Down);
        plain(&mut r, Keycode::Right);
        plain(&mut r, Keycode::Left);
        key(&mut r, k, mode);
        let rows = shown(&r);
        assert!(rows.iter().any(|t| t == "three"), "{rows:?}");
        for hidden in ["meta", "hash 1f", "page", "a4"] {
            assert!(!rows.iter().any(|t| t == hidden), "{rows:?}");
        }
        if k == Keycode::F {
            handlers::handle_input(&mut r, "three");
            plain(&mut r, Keycode::Return);
            assert_eq!(at(&r), "three", "Enter lands on the row that matched");
        } else {
            plain(&mut r, Keycode::Escape);
            assert_eq!(at(&r), "two");
        }
    }
}

#[test]
fn a_search_over_it_can_be_left_with_the_cursor_where_it_was() {
    let mut r = notes();
    plain(&mut r, Keycode::End);
    plain(&mut r, Keycode::F);
    handlers::handle_input(&mut r, "one");
    plain(&mut r, Keycode::Escape);
    assert_eq!(shown(&r), ["one", "two", "three"]);
    assert_eq!(at(&r), "three");
}

// ---- The `i` row -------------------------------------------------------------

#[test]
fn a_list_with_only_a_meta_offers_the_i_row() {
    let mut r = renderer(with_meta(vec![row("one"), obj("empty".to_owned(), vec![])]));
    // An empty list of its own, which the program gives a meta and nothing else.
    r.providers[0].set_current_path("/empty");
    r.providers[0].sync_ffon_body_children(&with_meta(vec![]));
    r.providers[0].set_current_path("/");
    plain(&mut r, Keycode::End);
    plain(&mut r, Keycode::Right);
    assert_eq!(r.total_list.len(), 1);
    assert_eq!(r.total_list[0].label, "i");
    m(&mut r);
    assert_eq!(r.total_list.len(), 2, "the meta above it");
    assert_eq!(r.total_list[1].label, "i");
    m(&mut r);

    // The first line is typed in it.
    plain(&mut r, Keycode::I);
    assert_eq!(r.coordinate, Coordinate::Insert);
    handlers::handle_input(&mut r, "first");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(level(&r), ["meta", "first"]);
    assert_eq!(at(&r), "first");
}

#[test]
fn a_loaded_list_with_only_a_meta_offers_it_too() {
    let mut r = notes();
    // As an `.ff` file's lists come: all at once, with their metas.
    let rows = r.ffon[0].as_obj_mut().unwrap();
    rows.children[2].as_obj_mut().unwrap().children = with_meta(vec![]);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Right);
    assert_eq!(r.total_list[0].label, "i");
}

#[test]
fn after_the_last_row_is_deleted_the_i_row_is_back_and_undo_takes_it_away() {
    for show in [false, true] {
        let mut r = renderer(with_meta(vec![row("one")]));
        if show {
            m(&mut r);
        }
        assert_eq!(at(&r), "one");
        plain(&mut r, Keycode::Delete);
        assert_eq!(r.total_list.last().unwrap().label, "i");
        assert_eq!(r.total_list.len(), if show { 2 } else { 1 });
        assert_eq!(r.current_list_item().unwrap().label, "i");

        ctrl(&mut r, Keycode::Z);
        assert_eq!(level(&r), ["meta", "one"]);
        assert_eq!(at(&r), "one");
    }
}

// ---- Editing across a toggle ------------------------------------------------

#[test]
fn what_was_done_before_m_is_undone_after_it() {
    let mut r = notes();
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Delete);
    assert_eq!(shown(&r), ["one", "two"]);
    m(&mut r);
    ctrl(&mut r, Keycode::Z);
    assert_eq!(shown(&r), ["meta", "one", "two", "three"]);
    assert_eq!(at(&r), "three");
    m(&mut r);
    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    assert_eq!(shown(&r), ["one", "two"]);
}

#[test]
fn a_row_added_above_the_first_goes_under_the_hidden_meta() {
    let mut r = notes();
    key(&mut r, Keycode::I, Mod::LCTRLMOD);
    assert_eq!(r.coordinate, Coordinate::Insert);
    handlers::handle_input(&mut r, "zero");
    plain(&mut r, Keycode::Return);
    assert_eq!(level(&r), ["meta", "zero", "one", "two", "three"]);
    assert_eq!(at(&r), "zero");
}

// ---- The list of keys -------------------------------------------------------

#[test]
fn the_list_of_keys_says_what_m_does_here() {
    let show = "hint-m-show-meta";
    let hide = "hint-m-hide-meta";
    let mut r = notes();
    ctrl(&mut r, Keycode::M);
    assert_eq!(r.coordinate, Coordinate::Meta);
    assert!(has_hint(&r, show) && !has_hint(&r, hide));
    assert!(has_hint(&r, "hint-ctrl-m-meta-mode"));
    assert!(has_hint(&r, "hint-ctrl-shift-m-modes-manual"));
    plain(&mut r, Keycode::Escape);
    assert_eq!(at(&r), "one");

    m(&mut r);
    ctrl(&mut r, Keycode::M);
    assert!(has_hint(&r, hide) && !has_hint(&r, show));
    plain(&mut r, Keycode::Escape);

    plain(&mut r, Keycode::Home);
    plain(&mut r, Keycode::Right);
    ctrl(&mut r, Keycode::M);
    assert!(has_hint(&r, hide), "inside it too");

    let mut r = renderer(vec![row("one")]);
    ctrl(&mut r, Keycode::M);
    assert!(!has_hint(&r, hide) && !has_hint(&r, show), "no meta here");
}

// ---- The modes manual ------------------------------------------------------

/// The id of the mode whose line the cursor is on.
fn mode_line(r: &AppRenderer) -> &'static str {
    assert_eq!(r.total_list.len(), MODES_MANUAL.len());
    MODES_MANUAL[r.list_index]
}

#[test]
fn it_opens_on_the_mode_it_was_opened_from_and_goes_back_to_it() {
    let mut r = notes();
    plain(&mut r, Keycode::Down);
    modes(&mut r);
    assert_eq!(r.coordinate, Coordinate::ModesManual);
    assert_eq!(mode_line(&r), "general");
    assert!(said(&r).contains(&word("mode-modes-manual")));
    plain(&mut r, Keycode::Down);
    assert_eq!(mode_line(&r), "insert");
    modes(&mut r);
    assert_eq!(mode_line(&r), "insert", "it is open already");
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(at(&r), "two");
}

#[test]
fn a_field_waits_under_it() {
    let mut r = notes();
    plain(&mut r, Keycode::A);
    handlers::handle_input(&mut r, " more");
    plain(&mut r, Keycode::Left);
    let caret = r.cursor_position;
    modes(&mut r);
    assert_eq!(mode_line(&r), "insert");
    // And under a search of it.
    plain(&mut r, Keycode::F);
    handlers::handle_input(&mut r, "sicompass");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::ModesManual);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "one more");
    assert_eq!(r.cursor_position, caret);
    plain(&mut r, Keycode::Return);
    assert_eq!(at(&r), "one more");
}

#[test]
fn a_password_field_does_not_open_it() {
    let mut r = notes();
    plain(&mut r, Keycode::I);
    r.input_is_password = true;
    modes(&mut r);
    assert_eq!(r.coordinate, Coordinate::Insert);
}

#[test]
fn over_the_beginners_manual_it_goes_back_to_the_line_read_there() {
    let mut r = notes();
    plain(&mut r, Keycode::Tab);
    for _ in 0..3 {
        plain(&mut r, Keycode::Down);
    }
    modes(&mut r);
    assert_eq!(mode_line(&r), "manual");
    // Scrolling, searching and the list of keys are the manual's own, and stay in it.
    plain(&mut r, Keycode::S);
    assert_eq!(r.total_list.len(), MODES_MANUAL.len());
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::ModesManual);
    assert_eq!(mode_line(&r), "manual");
    ctrl(&mut r, Keycode::M);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::ModesManual);
    assert_eq!(mode_line(&r), "manual");

    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::Manual);
    assert_eq!(r.list_index, 3);
    assert_eq!(r.total_list.len(), list::MANUAL_LINES);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(at(&r), "one");
}

#[test]
fn an_embedder_names_the_modes_it_has() {
    let mut r = notes();
    r.modes_manual = &["general", "insert"];
    modes(&mut r);
    assert_eq!(r.total_list.len(), 2);
    assert!(r.total_list[1].label.contains(&word("modes-manual-insert")));
}

/// What a frame leaves of the list: every row one line, but the cursor's `tall` lines, in
/// an area of five.
fn drawn(r: &mut AppRenderer, tall: usize) {
    r.cached_line_height = 10;
    r.cached_list_viewport_h = 50.0;
    r.cached_row_heights = vec![10.0; r.active_list_len()];
    r.cached_row_heights[r.list_index] = tall as f32 * 10.0;
}

fn input_row() -> AppRenderer {
    renderer(vec![row("plain"), row("say <input>hello</input>")])
}

/// A field taller than the window is in insert scroll mode, a name of its own with the
/// keys of insert mode: in the header, out loud and in the modes manual.
#[test]
fn a_field_taller_than_the_window_is_in_insert_scroll_mode() {
    for (lines, id) in [(5, "insert"), (6, "insert-scroll")] {
        let name = word(&format!("mode-{id}"));
        let mut r = input_row();
        plain(&mut r, Keycode::Down);
        drawn(&mut r, lines);
        plain(&mut r, Keycode::A);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert!(r.header_text().starts_with(&format!("{name},")), "{id}");
        assert!(said(&r).starts_with(&format!("{name} - ")), "{}", said(&r));
        plain(&mut r, Keycode::Left);
        let (caret, text) = (r.cursor_position, r.input_buffer.clone());
        assert!(text.ends_with("hello"));

        modes(&mut r);
        assert_eq!(r.coordinate, Coordinate::ModesManual);
        let at = r.list_index;
        assert!(
            r.total_list[at]
                .label
                .contains(&word(&format!("modes-manual-{id}")))
        );
        plain(&mut r, Keycode::Escape);
        assert_eq!(
            (r.coordinate, r.cursor_position),
            (Coordinate::Insert, caret)
        );
        assert_eq!(r.input_buffer, text);
        assert!(r.header_text().starts_with(&format!("{name},")), "{id}");
        plain(&mut r, Keycode::Escape);
        assert!(r.header_text().starts_with(&word("mode-general")));
    }
}

/// An embedder whose list leaves it out opens on insert mode.
#[test]
fn without_a_line_for_insert_scroll_the_modes_manual_opens_on_insert() {
    let mut r = input_row();
    r.modes_manual = &["general", "insert"];
    plain(&mut r, Keycode::Down);
    drawn(&mut r, 9);
    plain(&mut r, Keycode::I);
    assert!(r.insert_scrolls());
    modes(&mut r);
    assert_eq!(r.list_index, 1);
}
