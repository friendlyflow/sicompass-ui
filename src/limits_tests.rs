//! The most there can be of something: steps in a tab's undo history, and an edit that is
//! open while the oldest of them go.

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;
use sicompass_sdk::timeline::TimelineEntry;

use crate::app_state::{AppRenderer, Coordinate, TIMELINE_CAPACITY};
use crate::{handlers, list, shortcuts, state};

/// A folder with one field. What is saved in it is a step of the program's own.
#[derive(Default)]
struct Field {
    steps: Vec<TimelineEntry>,
}

impl Provider for Field {
    fn name(&self) -> &str {
        "field"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        vec![FfonElement::new_str("<input>text</input>")]
    }
    fn path_is_filesystem(&self) -> bool {
        true
    }
    fn supports_structural_edit(&self) -> bool {
        true
    }
    fn commit_edit(&mut self, _old: &str, _new: &str) -> bool {
        self.steps.push(step("saved"));
        true
    }
    fn take_timeline_entries(&mut self) -> Vec<TimelineEntry> {
        std::mem::take(&mut self.steps)
    }
}

fn step(label: &str) -> TimelineEntry {
    TimelineEntry::ProviderOp {
        provider_idx: 0,
        command: label.to_owned(),
        payload: FfonElement::new_str(""),
        label: label.to_owned(),
    }
}

/// On the field, after `steps` steps called `0`, `1` and so on.
fn after(steps: usize) -> AppRenderer {
    shortcuts::register_translations();
    let mut r = AppRenderer::new();
    crate::registry::register_provider(&mut r, Box::new(Field::default()));
    r.current_id = IdArray::new();
    r.current_id.push(0);
    r.current_id.push(0);
    r.coordinate = Coordinate::General;
    crate::provider::refresh_current_directory(&mut r);
    list::create_list_current_layer(&mut r);
    for i in 0..steps {
        state::record_entry(&mut r, step(&i.to_string()));
    }
    r
}

fn plain(r: &mut AppRenderer, k: Keycode) {
    crate::events::dispatch_key(r, Some(k), Mod::NOMOD);
}

/// The history, oldest first: the label of a step, or `typed`.
fn history(r: &AppRenderer) -> Vec<String> {
    r.active_timeline()
        .entries
        .iter()
        .map(|e| match e {
            TimelineEntry::ProviderOp { label, .. } => label.clone(),
            TimelineEntry::TextChunk { .. } => "typed".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn numbers(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|i| i.to_string()).collect()
}

#[test]
fn the_oldest_undo_step_goes_when_there_is_one_too_many() {
    let mut r = after(TIMELINE_CAPACITY);
    assert_eq!(history(&r), numbers(0..TIMELINE_CAPACITY));
    state::record_entry(&mut r, step("new"));
    let mut want = numbers(1..TIMELINE_CAPACITY);
    want.push("new".to_owned());
    assert_eq!(history(&r), want);
}

#[test]
fn escape_leaves_no_typing_behind_in_a_full_history() {
    let mut r = after(TIMELINE_CAPACITY);
    plain(&mut r, Keycode::I);
    assert_eq!(r.coordinate, Coordinate::Insert);
    handlers::handle_input(&mut r, "x");
    assert_eq!(history(&r).last().unwrap(), "typed");
    plain(&mut r, Keycode::Escape);
    assert_eq!(history(&r), numbers(1..TIMELINE_CAPACITY));
}

#[test]
fn escape_leaves_no_typing_behind_after_an_undo() {
    let mut r = after(5);
    r.active_timeline_mut().position = 2;
    plain(&mut r, Keycode::I);
    handlers::handle_input(&mut r, "x");
    plain(&mut r, Keycode::Escape);
    assert_eq!(history(&r), numbers(0..3));
    assert_eq!(r.active_timeline().position, 0);
}

#[test]
fn escape_from_an_edit_with_nothing_typed_keeps_what_can_be_redone() {
    let mut r = after(5);
    r.active_timeline_mut().position = 2;
    plain(&mut r, Keycode::I);
    plain(&mut r, Keycode::Escape);
    assert_eq!(history(&r), numbers(0..5));
    assert_eq!(r.active_timeline().position, 2);
}

/// A program that notes the save itself is not given a step of the app's on top of it,
/// whose undo would take the file away.
#[test]
fn a_new_row_its_program_noted_is_one_step_in_a_full_history_too() {
    for steps in [0, TIMELINE_CAPACITY] {
        let mut r = after(steps);
        crate::events::dispatch_key(&mut r, Some(Keycode::I), Mod::LCTRLMOD);
        assert_eq!(r.coordinate, Coordinate::Insert, "{steps}");
        handlers::handle_input(&mut r, "a");
        plain(&mut r, Keycode::Return);
        let history = history(&r);
        assert_eq!(history.last().unwrap(), "saved", "{steps}");
        assert!(
            !history.iter().any(|s| s.contains("FsOp")),
            "{steps}: {history:?}"
        );
    }
}
