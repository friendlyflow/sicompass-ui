//! Where the cursor goes when the row under it is replaced while the list is refreshed:
//! by a button press, by the provider's `tick`, and by its `needs_refresh`.

use std::sync::{Arc, Mutex};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;

use crate::app_state::AppRenderer;
use crate::{list, registry, shortcuts, view};

#[derive(Default)]
struct State {
    rows: Vec<&'static str>,
    /// What the rows become when a button is pressed.
    pressed: Vec<&'static str>,
    refresh: bool,
    error: Option<String>,
}

struct Page(Arc<Mutex<State>>);

impl Provider for Page {
    fn name(&self) -> &str {
        "page"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        let state = self.0.lock().unwrap();
        state
            .rows
            .iter()
            .map(|r| FfonElement::new_str(*r))
            .collect()
    }
    fn on_button_press(&mut self, _function_name: &str) {
        let mut state = self.0.lock().unwrap();
        state.rows = state.pressed.clone();
    }
    fn take_error(&mut self) -> Option<String> {
        self.0.lock().unwrap().error.take()
    }
    fn needs_refresh(&self) -> bool {
        self.0.lock().unwrap().refresh
    }
    fn clear_needs_refresh(&mut self) {
        self.0.lock().unwrap().refresh = false;
    }
}

const INSTALL: &str = "<button>install</button>install";
const UNINSTALL: &str = "<button>uninstall</button>uninstall";

fn on(rows: &[&'static str], row: usize) -> (AppRenderer, Arc<Mutex<State>>) {
    let state = Arc::new(Mutex::new(State {
        rows: rows.to_vec(),
        ..State::default()
    }));
    let mut r = AppRenderer::new();
    registry::register_provider(&mut r, Box::new(Page(Arc::clone(&state))));
    r.current_id = IdArray::new();
    r.current_id.push(0);
    r.current_id.push(row);
    list::create_list_current_layer(&mut r);
    r.sync_list_index_from_current_id();
    (r, state)
}

/// The row the cursor is on, which the tree and the list on screen agree about.
fn cursor(r: &AppRenderer) -> usize {
    assert_eq!(r.current_id.last(), Some(r.list_index));
    r.list_index
}

/// The row the cursor is on after `from` became `to`, by a tick and by a refresh signal.
fn after(from: &[&'static str], row: usize, to: &[&'static str]) -> usize {
    let (mut r, state) = on(from, row);
    state.lock().unwrap().rows = to.to_vec();
    view::refresh_after_tick(&mut r);
    let ticked = cursor(&r);

    let (mut r, state) = on(from, row);
    state.lock().unwrap().rows = to.to_vec();
    state.lock().unwrap().refresh = true;
    view::drain_needs_refresh(&mut r);
    assert_eq!(cursor(&r), ticked, "both refreshes agree");
    ticked
}

#[test]
fn the_cursor_stays_on_the_button_through_an_install() {
    let (mut r, state) = on(&["category", "version", INSTALL], 2);
    state.lock().unwrap().pressed = vec!["category", "version", "working"];
    shortcuts::dispatch_key(&mut r, Some(Keycode::Return), Mod::NOMOD);
    assert_eq!(cursor(&r), 2);

    // It is done: a line on top says so.
    state.lock().unwrap().rows = vec!["installed", "category", "version", UNINSTALL];
    view::refresh_after_tick(&mut r);
    assert_eq!(cursor(&r), 3, "on the uninstall button");

    // Uninstalled at once, by the press, which says more on top.
    state.lock().unwrap().pressed = vec!["uninstalled", "data", "category", "version", INSTALL];
    shortcuts::dispatch_key(&mut r, Some(Keycode::Return), Mod::NOMOD);
    assert_eq!(cursor(&r), 4, "on the install button");
}

#[test]
fn a_replaced_row_keeps_its_number_when_nothing_above_it_moved() {
    // Reworded, as the last line of a program's output is.
    assert_eq!(after(&["a", "b", "c"], 1, &["a", "x", "c"]), 1);
    // Gone: the next one takes its place, and past the end the last one.
    assert_eq!(after(&["a", "b", "c"], 1, &["a", "c"]), 1);
    assert_eq!(after(&["a", "b", "c"], 2, &["a", "b"]), 1);
    // The same text more than once: the one that was above it.
    assert_eq!(after(&["", "a", "", "b"], 3, &["", "a", "", "x"]), 3);
    // Nothing above it, or nothing left of it.
    assert_eq!(after(&["a", "b"], 0, &["x", "b"]), 0);
    assert_eq!(after(&["a", "b"], 1, &["x", "y"]), 1);
}

#[test]
fn a_replaced_row_moves_with_the_rows_above_it() {
    assert_eq!(after(&["a", "b", "c"], 2, &["new", "a", "b", "x"]), 3);
    assert_eq!(after(&["a", "b", "c", "d"], 2, &["b", "x", "d"]), 1);
    // The row right above went too: counted from the next one up.
    assert_eq!(after(&["a", "b", "c"], 2, &["new", "a", "x", "y"]), 3);
}

#[test]
fn a_pressed_button_that_stays_keeps_the_row_number() {
    let (mut r, state) = on(&["a", INSTALL], 1);
    state.lock().unwrap().pressed = vec!["a", "added", INSTALL];
    shortcuts::dispatch_key(&mut r, Some(Keycode::Return), Mod::NOMOD);
    assert_eq!(cursor(&r), 1, "on the row the press added");
}

/// What a provider says about work it did in the background comes with the refresh that
/// shows the result. It must outlive the rebuild of the list.
#[test]
fn what_a_provider_says_with_a_refresh_is_in_the_header() {
    for by_tick in [true, false] {
        let (mut r, state) = on(&["a", "b"], 1);
        state.lock().unwrap().error = Some("a is back as b".to_owned());
        state.lock().unwrap().refresh = true;
        let refresh = |r: &mut AppRenderer| {
            if by_tick {
                view::refresh_after_tick(r);
            } else {
                view::drain_needs_refresh(r);
            }
        };
        refresh(&mut r);
        assert_eq!(r.error_message, "a is back as b", "by tick: {by_tick}");
        // The next one has nothing to say.
        state.lock().unwrap().refresh = true;
        refresh(&mut r);
        assert_eq!(r.error_message, "", "by tick: {by_tick}");
    }
}
