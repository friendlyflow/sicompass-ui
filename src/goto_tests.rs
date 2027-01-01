//! Goto mode (`Coordinate::Goto`), by key as the user presses them.

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::FfonElement;
use sicompass_sdk::provider::Provider;

use crate::app_state::{AppRenderer, Coordinate, MAX_TABS};
use crate::registry::HostHooks;
use crate::{handlers, list, shortcuts};

/// A provider with folders that load when they are entered, two levels of them, a row, a
/// link and, as `terminal`, a shell that is up.
struct Prov {
    name: String,
    path: String,
    shell: bool,
    busy: bool,
}

impl Prov {
    fn boxed(name: &str) -> Box<dyn Provider> {
        Box::new(Prov {
            name: name.to_owned(),
            path: "/".to_owned(),
            shell: false,
            busy: false,
        })
    }
}

impl Provider for Prov {
    fn name(&self) -> &str {
        &self.name
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        if self.shell {
            return vec![
                FfonElement::new_str("$ ls"),
                FfonElement::new_str("$ <input></input>"),
            ];
        }
        match self.path.matches('/').count() {
            1 if self.path == "/" => vec![
                FfonElement::new_obj("docs"),
                FfonElement::new_str("a row"),
                FfonElement::new_obj("<link>https://example.invalid/page</link>"),
                FfonElement::new_obj("games"),
            ],
            1 => vec![
                FfonElement::new_str(format!("in {}", self.path)),
                FfonElement::new_obj("deeper"),
            ],
            _ => vec![FfonElement::new_str("the end")],
        }
    }
    fn push_path(&mut self, segment: &str) {
        if !self.path.ends_with('/') {
            self.path.push('/');
        }
        self.path.push_str(segment);
    }
    fn pop_path(&mut self) {
        let end = self.path.rfind('/').unwrap_or(0).max(1);
        self.path.truncate(end);
    }
    fn current_path(&self) -> &str {
        &self.path
    }
    fn set_current_path(&mut self, path: &str) {
        self.path = path.to_owned();
    }
    fn is_busy(&self) -> bool {
        self.busy
    }
    fn commands(&self) -> Vec<String> {
        match self.name.as_str() {
            "terminal" if self.shell => vec!["browse".to_owned()],
            "terminal" => vec!["shell".to_owned()],
            _ => Vec::new(),
        }
    }
    fn handle_command(
        &mut self,
        command: &str,
        _key: &str,
        _kind: i32,
        _error: &mut String,
    ) -> Option<FfonElement> {
        self.busy = command == "busy";
        self.shell = command == "shell";
        None
    }
}

struct Hooks;
impl HostHooks for Hooks {
    fn build_content_set(
        &self,
        _r: &mut AppRenderer,
        names: &[String],
    ) -> (Vec<Box<dyn Provider>>, Vec<FfonElement>) {
        let mut error = String::new();
        names
            .iter()
            .map(|n| crate::registry::init_provider_root(Prov::boxed(n), &mut error))
            .unzip()
    }
}

/// `files`, `games`, `terminal` and the shared `settings`, on the first row of `files`.
fn renderer() -> AppRenderer {
    let mut r = AppRenderer::new();
    r.hooks = Box::new(Hooks);
    for name in ["files", "games", "terminal", "settings"] {
        crate::registry::register_provider(&mut r, Prov::boxed(name));
    }
    r.coordinate = Coordinate::General;
    list::create_list_current_layer(&mut r);
    plain(&mut r, Keycode::Right);
    assert_eq!(place(&r), [0, 0]);
    r
}

fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
    crate::events::dispatch_key(r, Some(k), m);
}
fn plain(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::NOMOD);
}
fn ctrl(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::LCTRLMOD);
}
fn type_text(r: &mut AppRenderer, text: &str) {
    for c in text.chars() {
        handlers::handle_input(r, &c.to_string());
    }
}
fn place(r: &AppRenderer) -> Vec<usize> {
    r.current_id.as_slice().to_vec()
}
/// The rows on screen, without the mark in front.
fn shown(r: &AppRenderer) -> Vec<String> {
    let all = 0..r.total_list.len();
    let rows: Vec<usize> = if r.search_found_nothing() {
        Vec::new()
    } else if r.filtered_list_indices.is_empty() {
        all.collect()
    } else {
        r.filtered_list_indices.clone()
    };
    rows.into_iter()
        .map(|i| {
            let label = &r.total_list[i].label;
            label
                .split_once(' ')
                .map_or(label.as_str(), |(_, t)| t)
                .to_owned()
        })
        .collect()
}
fn said(r: &AppRenderer) -> String {
    r.pending_announcement
        .clone()
        .unwrap_or_default()
        .replace('\u{200B}', "")
}
fn path(r: &AppRenderer) -> &str {
    crate::provider::current_path(r)
}

#[test]
fn g_opens_a_tab_on_the_list_of_programs() {
    let mut r = renderer();
    // Into games > docs, to see the cursor start on the program.
    plain(&mut r, Keycode::Left);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Right);
    plain(&mut r, Keycode::Right);
    assert_eq!(place(&r), [1, 0, 0]);

    plain(&mut r, Keycode::G);
    assert_eq!(r.coordinate, Coordinate::Goto);
    assert_eq!((r.tabs.len(), r.active_tab), (2, 1));
    assert_eq!(place(&r), [1]);
    assert_eq!(r.list_index, 1);
    assert_eq!(shown(&r), ["files", "games", "terminal", "settings"]);
    assert!(said(&r).starts_with("goto mode - "), "{:?}", said(&r));
    assert!(said(&r).ends_with("games"), "{:?}", said(&r));
    // The tab it was opened from is where it was.
    assert_eq!(r.tabs[0].current_id.as_slice(), [1, 0, 0]);
    assert_eq!(r.tabs[0].providers[1].current_path(), "/docs");
}

#[test]
fn typing_narrows_also_from_a_g() {
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    type_text(&mut r, "g");
    assert_eq!(r.search_string, "g");
    assert_eq!(shown(&r)[0], "games");
    type_text(&mut r, "am");
    assert_eq!(shown(&r), ["games"]);
    assert_eq!(place(&r), [1]);
    plain(&mut r, Keycode::Backspace);
    assert_eq!(r.search_string, "ga");
}

#[test]
fn right_and_left_walk_with_an_empty_search() {
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    type_text(&mut r, "gam");
    plain(&mut r, Keycode::Right);
    assert_eq!(r.coordinate, Coordinate::Goto);
    assert_eq!((place(&r), r.search_string.as_str()), (vec![1, 0], ""));
    assert_eq!(
        shown(&r),
        ["docs", "a row", "https://example.invalid/page", "games"]
    );
    assert_eq!(said(&r), "la, games");

    type_text(&mut r, "docs");
    plain(&mut r, Keycode::Right);
    assert_eq!(place(&r), [1, 0, 0]);
    assert_eq!(path(&r), "/docs");

    plain(&mut r, Keycode::Left);
    assert_eq!((place(&r), r.list_index), (vec![1, 0], 0));
    assert_eq!(path(&r), "/");
    plain(&mut r, Keycode::Left);
    assert_eq!((place(&r), r.list_index), (vec![1], 1));
    plain(&mut r, Keycode::Left);
    assert_eq!(place(&r), [1], "nothing above the list of programs");
    assert!(
        r.active_timeline().entries.is_empty(),
        "choosing a place is nothing to undo"
    );
}

#[test]
fn enter_goes_inside_a_row_with_children() {
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    type_text(&mut r, "gam");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(place(&r), [1, 0]);
    assert_eq!(r.list_index, 0);
    assert_eq!(
        shown(&r),
        ["docs", "a row", "https://example.invalid/page", "games"]
    );
    assert!(r.search_string.is_empty());
    assert_eq!(said(&r), "general mode - la, games");
    assert_eq!((r.tabs.len(), r.active_tab), (2, 1));
    assert_eq!(r.tabs[1].current_id.as_slice(), [1, 0]);
    assert_eq!(r.tab_mru, [1, 0]);

    // The other tab is where it was, and this one works as any other.
    plain(&mut r, Keycode::Right);
    assert_eq!((place(&r), path(&r)), (vec![1, 0, 0], "/docs"));
    ctrl(&mut r, Keycode::_1);
    assert_eq!((place(&r), path(&r)), (vec![0, 0], "/"));
}

#[test]
fn enter_goes_to_a_row_without_children_and_to_a_link() {
    for (typed, row) in [("a row", 1), ("page", 2)] {
        let mut r = renderer();
        plain(&mut r, Keycode::G);
        plain(&mut r, Keycode::Right);
        type_text(&mut r, typed);
        plain(&mut r, Keycode::Right);
        assert_eq!(r.coordinate, Coordinate::Goto);
        assert_eq!(place(&r), [0, row], "Right has nothing to go into");
        assert_eq!(r.search_string, typed, "and keeps the search");
        plain(&mut r, Keycode::Return);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!((place(&r), r.list_index), (vec![0, row], row));
    }
}

#[test]
fn enter_with_nothing_found_stays() {
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    type_text(&mut r, "zzz");
    assert!(shown(&r).is_empty());
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::Goto);
    assert_eq!(r.search_string, "zzz");
}

#[test]
fn escape_closes_the_tab_again() {
    let mut r = renderer();
    ctrl(&mut r, Keycode::T);
    ctrl(&mut r, Keycode::T);
    ctrl(&mut r, Keycode::_2);
    plain(&mut r, Keycode::Down);
    let (mru, at) = (r.tab_mru.clone(), place(&r));
    plain(&mut r, Keycode::G);
    assert_eq!((r.tabs.len(), r.active_tab), (4, 2));
    type_text(&mut r, "gam");
    plain(&mut r, Keycode::Right);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!((r.tabs.len(), r.active_tab), (3, 1));
    assert_eq!(r.tab_timelines.len(), 3);
    assert_eq!((r.tab_mru.clone(), place(&r)), (mru, at));
    assert_eq!(r.list_index, 1);
    assert!(r.search_string.is_empty());
    assert_eq!(
        shown(&r),
        ["docs", "a row", "https://example.invalid/page", "games"]
    );
}

#[test]
fn escape_goes_back_into_a_shell() {
    let mut r = renderer();
    plain(&mut r, Keycode::Left);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Right);
    handlers::handle_colon(&mut r);
    assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);
    let (at, back) = (place(&r), r.session_view_return_id.clone());
    assert!(back.is_some());

    plain(&mut r, Keycode::G);
    assert_eq!(r.coordinate, Coordinate::Goto);
    assert!(
        r.session_view_return_id.is_none(),
        "the new tab has no shell"
    );
    plain(&mut r, Keycode::Right);
    assert_eq!(shown(&r)[0], "docs", "the new tab's terminal is its own");
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);
    assert_eq!((place(&r), r.session_view_return_id.clone()), (at, back));
    assert_eq!(shown(&r)[0], "$ ls");
}

/// The settings provider is the same one in every tab.
#[test]
fn a_tab_in_settings_keeps_its_place_there() {
    for leave_with in [Keycode::Escape, Keycode::Return] {
        let mut r = renderer();
        plain(&mut r, Keycode::Left);
        plain(&mut r, Keycode::End);
        plain(&mut r, Keycode::Right);
        plain(&mut r, Keycode::Right);
        assert_eq!((place(&r), path(&r)), (vec![3, 0, 0], "/docs"));
        plain(&mut r, Keycode::G);
        assert_eq!((place(&r), path(&r)), (vec![3], "/"));
        plain(&mut r, Keycode::Right);
        ctrl(&mut r, Keycode::End);
        plain(&mut r, Keycode::Right);
        assert_eq!(path(&r), "/games");
        plain(&mut r, leave_with);
        if leave_with == Keycode::Return {
            ctrl(&mut r, Keycode::_1);
        }
        assert_eq!((place(&r), path(&r)), (vec![3, 0, 0], "/docs"));
    }
}

#[test]
fn a_tab_key_cancels_first() {
    // With one tab before it there is nowhere to go.
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    ctrl(&mut r, Keycode::Tab);
    assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::General, 1));
    plain(&mut r, Keycode::G);
    key(&mut r, Keycode::T, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::General, 1));
    plain(&mut r, Keycode::G);
    ctrl(&mut r, Keycode::T);
    assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::General, 2));
    assert_eq!(place(&r), [0, 0], "Ctrl+T's tab is like the one before");

    // The numbers are those of the tabs that stay.
    ctrl(&mut r, Keycode::_1);
    plain(&mut r, Keycode::G);
    ctrl(&mut r, Keycode::_2);
    assert_eq!((r.tabs.len(), r.active_tab), (2, 1));
    plain(&mut r, Keycode::G);
    ctrl(&mut r, Keycode::Tab);
    assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::TabSwitcher, 2));
}

#[test]
fn undo_and_extended_search_do_nothing() {
    let mut r = renderer();
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::G);
    ctrl(&mut r, Keycode::Z);
    ctrl(&mut r, Keycode::F);
    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::Goto, 2));
    let hints = shortcuts::hints_for(&r).join("\n");
    assert!(hints.contains("Go there"), "{hints}");
    assert!(!hints.contains("Undo"), "{hints}");
}

#[test]
fn a_click_on_a_row_goes_there() {
    let mut r = renderer();
    plain(&mut r, Keycode::G);
    assert!(crate::pointer::select_row(&mut r, 1));
    plain(&mut r, Keycode::Return);
    assert_eq!(place(&r), [1, 0]);
}

#[test]
fn not_in_a_window_with_one_page_or_a_launcher() {
    let only: [fn(&mut AppRenderer); 3] = [
        |r| r.single_page = true,
        |r| r.launcher_window = true,
        |r| r.pending_file_browser_open = true,
    ];
    for set in only {
        let mut r = renderer();
        set(&mut r);
        plain(&mut r, Keycode::G);
        assert_eq!((r.coordinate, r.tabs.len()), (Coordinate::General, 1));
    }
}

// ---------------------------------------------------------------------------
// The most tabs there can be
// ---------------------------------------------------------------------------

/// [`renderer`] with as many tabs as there can be. The first is the oldest, in `games`.
fn with_all_tabs() -> AppRenderer {
    let mut r = renderer();
    plain(&mut r, Keycode::Left);
    plain(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::T);
    plain(&mut r, Keycode::Up);
    plain(&mut r, Keycode::Right);
    while r.tabs.len() < MAX_TABS {
        ctrl(&mut r, Keycode::T);
    }
    assert_eq!(r.error_message, "");
    assert_eq!(first(&r), [1]);
    r
}

fn first(r: &AppRenderer) -> &[usize] {
    r.tabs[0].current_id.as_slice()
}

const CLOSED: &str = "There can be 128 tabs, so the oldest was closed: games";

/// As many tabs as there can be, the last one active, and the oldest gone.
fn oldest_closed(r: &mut AppRenderer) {
    assert_eq!((r.tabs.len(), r.active_tab), (MAX_TABS, MAX_TABS - 1));
    assert_eq!(r.tab_timelines.len(), MAX_TABS);
    let mut order = r.tab_mru.clone();
    assert_eq!(order[0], MAX_TABS - 1);
    order.sort();
    assert!(order.into_iter().eq(0..MAX_TABS));
    assert_ne!(first(r), [1]);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(r.error_message, CLOSED);
    assert!(said(r).ends_with(CLOSED), "{:?}", said(r));
    // The next frame does not say it again, over the tab it also names.
    let before = said(r);
    r.announce_error_if_new();
    assert_eq!(said(r), before);
}

#[test]
fn one_tab_too_many_closes_the_oldest() {
    let _locale = crate::app_state::locale_test_lock();
    let mut r = with_all_tabs();
    ctrl(&mut r, Keycode::T);
    assert!(said(&r).starts_with("tab 128/128: files"), "{}", said(&r));
    oldest_closed(&mut r);

    let mut r = with_all_tabs();
    plain(&mut r, Keycode::T);
    assert_eq!(r.coordinate, Coordinate::TabSwitcher);
    plain(&mut r, Keycode::Up);
    plain(&mut r, Keycode::Return);
    oldest_closed(&mut r);
}

#[test]
fn goto_mode_closes_the_oldest_at_enter_and_none_at_escape() {
    let _locale = crate::app_state::locale_test_lock();
    let mut r = with_all_tabs();
    plain(&mut r, Keycode::G);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.tabs.len(), MAX_TABS);
    assert_eq!(first(&r), [1]);
    assert_eq!(r.error_message, "");

    plain(&mut r, Keycode::G);
    plain(&mut r, Keycode::Return);
    oldest_closed(&mut r);
}

#[test]
fn the_oldest_is_the_one_used_longest_ago() {
    let mut r = with_all_tabs();
    // Used again, so the second is the oldest now.
    ctrl(&mut r, Keycode::_1);
    ctrl(&mut r, Keycode::T);
    assert_eq!(r.tabs.len(), MAX_TABS);
    assert_eq!(first(&r), [1]);
    assert_eq!(r.active_tab, 1);
}

#[test]
fn a_tab_in_which_something_runs_is_passed_over() {
    let mut r = with_all_tabs();
    let Some(shell) = r.tabs[0].providers.get_mut(2) else {
        panic!("no terminal");
    };
    shell.handle_command("busy", "", 0, &mut String::new());
    ctrl(&mut r, Keycode::T);
    assert_eq!(r.tabs.len(), MAX_TABS);
    assert_eq!(first(&r), [1], "the second went");

    // Something runs in all of them, and the oldest goes after all.
    let parked = r.tabs.iter_mut().flat_map(|t| &mut t.providers);
    for p in parked.chain(&mut r.providers) {
        p.handle_command("busy", "", 0, &mut String::new());
    }
    ctrl(&mut r, Keycode::T);
    assert_eq!(r.tabs.len(), MAX_TABS);
    assert_ne!(first(&r), [1]);
}
