//! Trash mode: the rows are what is in the system trash, of a program that says so
//! ([`Provider::trash_here`]), which is the file browser.
//!
//! A command of the program opens it over the list of a folder, and the folder stays the
//! program's path all along. So its rows are never files of that folder: nothing here
//! joins the two, and [`crate::visual::shows_files`] is `false`. A row is known by its
//! `<id>`, and what is deeper has the id of the row it is in, `/`, and its own part.
//!
//! What is done to a row goes to the program, between its `visual_begin` and
//! `visual_end`: [`REVERT_COMMAND`], and `delete_item`, which is for good here. Before
//! that the user is asked ([`Confirm`]).
//!
//! [`Provider::trash_here`]: sicompass_sdk::Provider::trash_here

use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::plugin_abi::{EMPTY_TRASH_COMMAND, LEAVE_TRASH_COMMAND, REVERT_COMMAND};
use sicompass_sdk::timeline::TimelineEntry;

use crate::app_state::{AppRenderer, CommandPhase, Coordinate};
use crate::handlers;
use crate::list;
use crate::provider::{RowMark, row_id};
use crate::visual::{self, Failure, raw, say};

/// Where trash mode was opened: the level it took over, and the row the cursor was on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashReturn {
    id: IdArray,
    row: Option<RowMark>,
}

impl TrashReturn {
    pub(crate) fn of(r: &AppRenderer) -> Self {
        TrashReturn {
            id: r.current_id.clone(),
            row: mark_here(r),
        }
    }
}

/// The row the cursor is on, in the tree: command mode has a list of its own on screen.
fn mark_here(r: &AppRenderer) -> Option<RowMark> {
    let at = r.current_id.last()?;
    let row = get_ffon_at_id(&r.ffon, &r.current_id)?.get(at)?;
    Some(RowMark::of(raw(row), at))
}

/// A question with `no` and `yes` ([`Coordinate::Confirm`]).
#[derive(Debug, Clone)]
pub struct Confirm {
    pub question: String,
    action: Action,
    /// The mode it was asked from.
    back: Coordinate,
}

#[derive(Debug, Clone)]
enum Action {
    /// These rows, as they read when it was asked: the list can change behind the
    /// question.
    Delete(Vec<FfonElement>),
    Empty,
}

/// The row of the question where the cursor starts.
pub(crate) const CONFIRM_NO: usize = 0;
const CONFIRM_YES: usize = 1;

// ---------------------------------------------------------------------------
// Where the user is
// ---------------------------------------------------------------------------

/// The active program shows the trash.
pub(crate) fn here(r: &AppRenderer) -> bool {
    r.current_id.depth() > 1
        && crate::provider::get_active_provider_ref(r).is_some_and(|p| p.trash_here())
}

/// How deep the list of the trash itself is, in trash mode.
pub(crate) fn top_depth(r: &AppRenderer) -> Option<usize> {
    here(r).then(|| {
        r.trash_return
            .as_ref()
            .map_or(r.current_id.depth(), |t| t.id.depth())
    })
}

/// In the list of the trash itself, not in a folder that is in it.
pub(crate) fn at_top(r: &AppRenderer) -> bool {
    top_depth(r).is_some_and(|top| r.current_id.depth() <= top)
}

pub(crate) fn can_revert(r: &AppRenderer) -> bool {
    here(r)
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == REVERT_COMMAND)
}

/// A key that changes a file, which is not for the trash.
pub(crate) fn refuse(r: &mut AppRenderer) {
    r.error_message = say("trash-refused", &[]);
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// In and out
// ---------------------------------------------------------------------------

/// A command has just opened trash mode, over the list `back` is of.
pub(crate) fn entered(r: &mut AppRenderer, back: TrashReturn) {
    r.trash_return = Some(back);
    r.current_command = CommandPhase::None;
    r.previous_coordinate = Coordinate::General;
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.coordinate = handlers::rest_coordinate(r);
    read_again(r, 0);
    r.scroll_offset = 0;
    speak_mode(r);
}

/// Escape, from any depth: the folder again, with the cursor on the row it was on.
pub(crate) fn leave(r: &mut AppRenderer) {
    crate::provider::handle_command(r, LEAVE_TRASH_COMMAND, "", 0);
    if let Some(back) = r.trash_return.take()
        && get_ffon_at_id(&r.ffon, &back.id).is_some()
    {
        let row = back.id.last().unwrap_or(0);
        r.current_id = back.id;
        crate::provider::refresh_current_directory(r);
        let rows = get_ffon_at_id(&r.ffon, &r.current_id).unwrap_or_default();
        let at = back
            .row
            .and_then(|mark| mark.find(rows))
            .unwrap_or(row)
            .min(rows.len().saturating_sub(1));
        r.current_id.set_last(at);
        // A revert can have made something in the folders above it too.
        crate::provider::refresh_visible_path(r);
    } else {
        crate::provider::refresh_current_directory(r);
        r.current_id.set_last(0);
    }
    r.coordinate = handlers::rest_coordinate(r);
    r.previous_coordinate = Coordinate::General;
    let error = std::mem::take(&mut r.error_message);
    list::create_list_current_layer(r);
    r.error_message = error;
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    speak_mode(r);
}

/// What undo and redo step over is a revert, which stays in trash mode. Everything else
/// happened in a folder, and is shown there.
pub(crate) fn stays_for(r: &AppRenderer, entry: Option<&TimelineEntry>) -> bool {
    here(r)
        && matches!(
            entry,
            Some(TimelineEntry::ProviderOp { provider_idx, command, .. })
                if command == REVERT_COMMAND && r.current_id.get(0) == Some(*provider_idx)
        )
}

fn speak_mode(r: &mut AppRenderer) {
    let row = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(row);
    r.needs_redraw = true;
}

/// Read the list again and put the cursor on row `at`, or on the last one.
fn read_again(r: &mut AppRenderer, at: usize) {
    r.error_message.clear();
    crate::provider::refresh_current_directory(r);
    let error = std::mem::take(&mut r.error_message);
    let len = get_ffon_at_id(&r.ffon, &r.current_id).map_or(0, |rows| rows.len());
    r.current_id.set_last(at.min(len.saturating_sub(1)));
    list::create_list_current_layer(r);
    r.error_message = error;
    r.sync_list_index_from_current_id();
    r.needs_redraw = true;
}

/// Read the list again and keep the cursor on its row. For what re-reads every folder on
/// the way to a list: those are not what is on screen here.
pub(crate) fn refresh(r: &mut AppRenderer) {
    let at = r.current_id.last().unwrap_or(0);
    let mark = mark_here(r);
    crate::provider::refresh_current_directory(r);
    let rows = get_ffon_at_id(&r.ffon, &r.current_id).unwrap_or_default();
    let at = mark
        .and_then(|mark| mark.find(rows))
        .unwrap_or(at)
        .min(rows.len().saturating_sub(1));
    r.current_id.set_last(at);
}

/// Out of the trashed folder the cursor is in, to the list of the trash.
fn to_top(r: &mut AppRenderer) {
    while !at_top(r) && handlers::navigate_left_raw(r) {}
}

/// Go to the row with the id `target`, which a search found, through the folders it is in.
pub(crate) fn go_to(r: &mut AppRenderer, target: &str) -> bool {
    to_top(r);
    loop {
        let rows = get_ffon_at_id(&r.ffon, &r.current_id).unwrap_or_default();
        let is = |id: &str| {
            target
                .strip_prefix(id)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let Some((at, there)) = rows.iter().enumerate().find_map(|(at, e)| {
            let id = row_id(raw(e)).filter(|id| is(id))?;
            Some((at, id == target))
        }) else {
            return false;
        };
        r.current_id.set_last(at);
        if there {
            return true;
        }
        if !handlers::navigate_right_raw(r) {
            return false;
        }
    }
}

/// The cursor jumps to row `target` of what is loaded, from the list `origin` is in: tell
/// the program where that is.
pub(crate) fn tell_place(r: &mut AppRenderer, origin: &IdArray, target: &IdArray) {
    let Some(top) = top_depth(r) else {
        return;
    };
    for _ in top..origin.depth() {
        crate::provider::pop_path(r);
    }
    if target.depth() > top {
        let mut parent = target.clone();
        parent.pop();
        let row = get_ffon_at_id(&r.ffon, &parent)
            .and_then(|rows| rows.get(parent.last()?))
            .map(|e| raw(e).to_owned());
        if let Some(row) = row {
            // Its id says all of where it is.
            crate::provider::push_path(r, &row);
        }
    }
}

// ---------------------------------------------------------------------------
// Revert, delete, copy
// ---------------------------------------------------------------------------

/// `r`: put the checked rows, or the one under the cursor, back where they were.
pub fn revert(r: &mut AppRenderer) {
    if !can_revert(r) {
        return;
    }
    let Some(rows) = visual::take_rows(r) else {
        return;
    };
    let land = rows.first().copied().unwrap_or(0);
    let rows = visual::elements(r, &rows);
    act(r, land, rows, |r, row| {
        let is_dir = i32::from(row.as_obj().is_some());
        crate::provider::handle_command(r, REVERT_COMMAND, raw(row), is_dir);
        let why = std::mem::take(&mut r.error_message);
        if why.is_empty() { Ok(()) } else { Err(why) }
    });
}

/// Delete: ask, for the checked rows or the one under the cursor.
pub(crate) fn ask_delete(r: &mut AppRenderer) {
    let Some(rows) = visual::rows_for_action(r) else {
        return;
    };
    if !at_top(r) {
        r.error_message = say("trash-delete-inside", &[]);
        r.needs_redraw = true;
        return;
    }
    let rows = visual::elements(r, &rows);
    let question = match rows.as_slice() {
        [one] => say("trash-ask-delete-one", &[("name", &name(one))]),
        _ => say(
            "trash-ask-delete-many",
            &[("count", &rows.len().to_string())],
        ),
    };
    ask(r, question, Action::Delete(rows));
}

/// `empty trash`, chosen in command mode: ask, with what the program says is in it.
pub(crate) fn ask_empty(r: &mut AppRenderer) {
    r.current_command = CommandPhase::None;
    r.coordinate = handlers::rest_coordinate(r);
    r.previous_coordinate = Coordinate::General;
    r.input_buffer.clear();
    r.cursor_position = 0;
    let what = crate::provider::get_active_provider_ref(r)
        .and_then(|p| p.command_list_items(EMPTY_TRASH_COMMAND).into_iter().next())
        .map(|item| item.label);
    if let Some(what) = what {
        let question = say("trash-ask-empty", &[("what", &what)]);
        ask(r, question, Action::Empty);
        return;
    }
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.speak_mode_change(None);
    r.error_message = say("trash-is-empty", &[]);
    r.needs_redraw = true;
}

/// Do `call` for each of `rows` as one action, and read the list again with the cursor on
/// row `land`. What fails is told, and the others go through.
fn act(
    r: &mut AppRenderer,
    land: usize,
    rows: Vec<FfonElement>,
    mut call: impl FnMut(&mut AppRenderer, &FfonElement) -> Result<(), String>,
) {
    let Some(provider_idx) = r.current_id.get(0) else {
        return;
    };
    r.error_message.clear();
    crate::provider::push_provider_entries_if_present(r, provider_idx);
    let mut why = crate::provider::get_active_provider(r).and_then(|p| p.visual_begin().err());
    let mut failed: Vec<Failure> = Vec::new();
    if why.is_none() {
        for row in &rows {
            if let Err(why) = call(r, row) {
                failed.push((name(row), why));
            }
        }
        why = crate::provider::get_active_provider(r).and_then(|p| p.visual_end().err());
    }
    crate::provider::push_provider_entries_if_present(r, provider_idx);
    read_again(r, land);
    r.scroll_offset = -1;
    if let Some(why) = why.or_else(|| visual::failure_message(&failed, rows.len())) {
        r.error_message = why;
    }
}

/// Ctrl+C: the files of these rows, to paste in a folder under the names they had.
pub(crate) fn copy(r: &mut AppRenderer, rows: &[FfonElement]) {
    let names: Vec<String> = rows.iter().map(name).collect();
    let files: Option<Vec<String>> = crate::provider::get_active_provider_ref(r)
        .and_then(|p| rows.iter().map(|row| p.file_of(raw(row))).collect());
    let Some(files) = files else {
        r.error_message = say("trash-no-file", &[("name", &visual::rows_text(&names))]);
        r.needs_redraw = true;
        return;
    };
    handlers::sdl_set_clipboard(&names.join("\n"));
    crate::buffers::copy_files_called(r, &names, &files);
    r.needs_redraw = true;
}

/// What the file of a row is called.
fn name(row: &FfonElement) -> String {
    crate::provider::element_nav_name(raw(row))
}

// ---------------------------------------------------------------------------
// The question
// ---------------------------------------------------------------------------

fn ask(r: &mut AppRenderer, question: String, action: Action) {
    r.confirm = Some(Confirm {
        question: question.clone(),
        action,
        back: r.coordinate,
    });
    r.coordinate = Coordinate::Confirm;
    list::create_list_current_layer(r);
    r.list_index = CONFIRM_NO;
    r.scroll_offset = 0;
    r.speak_mode_change(Some(question));
    r.needs_redraw = true;
}

/// Back to the list as it was, checks and all.
pub(crate) fn cancel(r: &mut AppRenderer) {
    let back = r.confirm.take().map(|c| c.back);
    r.coordinate = back.unwrap_or_else(|| handlers::rest_coordinate(r));
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    r.caret.reset(handlers::sdl_ticks());
    speak_mode(r);
}

/// Enter on the question. Only `yes` does anything.
pub(crate) fn answer(r: &mut AppRenderer) {
    let yes = r.list_index == CONFIRM_YES;
    let action = r.confirm.as_ref().map(|c| c.action.clone());
    cancel(r);
    if !yes || !here(r) {
        return;
    }
    if r.visual.is_some() {
        visual::leave(r);
    }
    match action {
        Some(Action::Delete(rows)) => {
            let land = first_of(r, &rows);
            act(r, land, rows, |r, row| {
                let provider = crate::provider::get_active_provider(r).ok_or_else(String::new)?;
                if provider.delete_item(raw(row)) {
                    Ok(())
                } else {
                    Err(provider.take_error().unwrap_or_default())
                }
            });
        }
        Some(Action::Empty) => {
            to_top(r);
            crate::provider::handle_command(r, EMPTY_TRASH_COMMAND, "", 0);
            let why = std::mem::take(&mut r.error_message);
            read_again(r, 0);
            r.scroll_offset = 0;
            if !why.is_empty() {
                r.error_message = why;
            }
        }
        None => {}
    }
}

/// The highest of `rows` in the list as it is now.
fn first_of(r: &AppRenderer, rows: &[FfonElement]) -> usize {
    get_ffon_at_id(&r.ffon, &r.current_id)
        .unwrap_or_default()
        .iter()
        .position(|e| rows.iter().any(|row| raw(row) == raw(e)))
        .unwrap_or(0)
}
