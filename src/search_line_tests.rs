//! The line under the header in the lists that are not the tree's: what it says, and that
//! what is typed on it stays while the program underneath has news.

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;
use sicompass_sdk::timeline::{NavKind, TimelineEntry};

use crate::app_state::{AppRenderer, CommandPhase, Coordinate};
use crate::{buffers, handlers, list, registry, shortcuts, view};

struct Page;

impl Provider for Page {
    fn name(&self) -> &str {
        "page"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        ["one", "two", "three"].map(FfonElement::new_str).into()
    }
}

/// In the program, on its first row.
fn inside() -> AppRenderer {
    let mut r = AppRenderer::new();
    registry::register_provider(&mut r, Box::new(Page));
    r.current_id = IdArray::new();
    r.current_id.push(0);
    r.current_id.push(0);
    list::create_list_current_layer(&mut r);
    r
}

fn press(r: &mut AppRenderer, k: Keycode) {
    shortcuts::dispatch_key(r, Some(k), Mod::NOMOD);
}

fn visited(r: &mut AppRenderer, times: usize) {
    for _ in 0..times {
        r.tab_timelines[0].entries.push(TimelineEntry::Navigate {
            provider_idx: 0,
            from_id: IdArray::new(),
            to_id: IdArray::new(),
            from_path: Some("/a".to_owned()),
            to_path: Some("/b".to_owned()),
            kind: NavKind::ArrowDown,
        });
    }
}

#[test]
fn every_search_says_search_and_a_line_being_written_says_insert() {
    let mut r = inside();
    for mode in [
        Coordinate::SimpleSearch,
        Coordinate::ExtendedSearch,
        Coordinate::Command,
        Coordinate::SecondCommand,
        Coordinate::TabSwitcher,
        Coordinate::Paste,
        Coordinate::Goto,
        Coordinate::Meta,
        Coordinate::VisualList,
        Coordinate::InputSearch,
    ] {
        r.coordinate = mode;
        assert_eq!(view::search_line_label(&r), "search: ", "{mode:?}");
    }
    r.coordinate = Coordinate::SecondCommand;
    r.current_command = CommandPhase::Compose;
    assert_eq!(view::search_line_label(&r), "insert: ");
}

#[test]
fn the_timeline_names_no_parent_with_or_without_history() {
    for times in [0, 2] {
        let mut r = inside();
        visited(&mut r, times);
        assert!(view::has_parent_line(&r));
        press(&mut r, Keycode::Z);
        assert_eq!(r.coordinate, Coordinate::TimelineView);
        assert!(!view::has_parent_line(&r), "{times} entries");
        press(&mut r, Keycode::Escape);
        assert!(view::has_parent_line(&r));
    }
}

#[test]
fn a_word_no_tab_has_shows_no_tab_and_enter_opens_none() {
    let mut r = inside();
    press(&mut r, Keycode::T);
    assert_eq!(r.coordinate, Coordinate::TabSwitcher);
    handlers::handle_input(&mut r, "zqxzqx");
    assert_eq!(r.active_list_len(), 0);
    press(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(r.tabs.len(), 1, "no new tab");
}

/// Ctrl+Tab walks the tabs that are shown, also when that is none of them.
#[test]
fn ctrl_tab_with_no_tab_shown_stays() {
    let mut r = inside();
    shortcuts::dispatch_key(&mut r, Some(Keycode::T), Mod::LCTRLMOD);
    assert_eq!(r.tabs.len(), 2);
    for shift in [Mod::NOMOD, Mod::LSHIFTMOD] {
        press(&mut r, Keycode::T);
        handlers::handle_input(&mut r, "zqxzqx");
        shortcuts::dispatch_key(&mut r, Some(Keycode::Tab), Mod::LCTRLMOD | shift);
        assert_eq!(r.active_list_len(), 0);
        press(&mut r, Keycode::Escape);
        assert_eq!(r.coordinate, Coordinate::General);
    }
}

#[test]
fn news_from_the_program_leaves_the_tabs_as_they_were_narrowed() {
    let mut r = inside();
    press(&mut r, Keycode::T);
    handlers::handle_input(&mut r, "new");
    let shown = r.active_list_len();
    assert_eq!(shown, 1);
    view::refresh_after_tick(&mut r);
    assert_eq!((r.active_list_len(), r.list_index), (shown, 0));
    assert_eq!(r.input_buffer, "new");
}

#[test]
fn news_from_the_program_leaves_the_cuts_and_copies_as_they_were_narrowed() {
    let mut r = inside();
    for text in ["apple pie", "apple juice", "bread"] {
        buffers::record_text(&mut r, text, false);
    }
    handlers::handle_ctrl_shift_v(&mut r);
    handlers::handle_input(&mut r, "apple");
    press(&mut r, Keycode::Down);
    assert_eq!((r.active_list_len(), r.list_index), (2, 1));
    view::refresh_after_tick(&mut r);
    assert_eq!((r.active_list_len(), r.list_index), (2, 1));
}

#[test]
fn news_from_the_program_leaves_the_cursor_in_the_timeline() {
    let mut r = inside();
    visited(&mut r, 3);
    press(&mut r, Keycode::Z);
    press(&mut r, Keycode::Down);
    press(&mut r, Keycode::Down);
    view::refresh_after_tick(&mut r);
    assert_eq!((r.total_list.len(), r.list_index), (3, 2));
    press(&mut r, Keycode::Escape);
    assert_eq!(r.list_index, 0, "back on the row it was opened from");
    assert_eq!(r.total_list.len(), 3);
}
