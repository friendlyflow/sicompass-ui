//! Visual mode (`v`): the current list with a checkbox on every row, and one action for
//! all the checked ones, as in vim's visual mode.
//!
//! [`VisualState`] is there exactly while the mode is, with its search, its meta mode and
//! its edit. The boxes are in the labels only ([`with_box`]): the tree is not touched, so
//! a provider knows nothing of them.
//!
//! An action ends the mode. Files go to a job in the background ([`crate::file_jobs`]).
//! Lines and names go to the provider one by one, between its `visual_begin` and
//! `visual_end`, and are one step on the timeline ([`run_visual`]).
//!
//! Delete, Ctrl+X, Ctrl+C and Ctrl+V on one row in general mode go the same way, where the
//! program has visual mode.

use std::collections::BTreeSet;

use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::placeholders::{is_ci_placeholder, is_i_placeholder};
use sicompass_sdk::tags;
use sicompass_sdk::timeline::{FsOpKind, FsSideEffect, TimelineEntry};

use crate::app_state::{AppRenderer, Coordinate};
use crate::handlers;
use crate::list;

/// How many names a text about several rows gives.
const NAMES_SHOWN: usize = 3;

pub struct VisualState {
    /// The list the checks belong to: the id of its first row.
    level: IdArray,
    /// The checked rows, by their place in the level.
    checked: BTreeSet<usize>,
    /// Shift+Up and Shift+Down: where the range began, in the list on screen, and what
    /// was checked before it.
    range: Option<(usize, BTreeSet<usize>)>,
    /// The rows as they were last seen, to find the checked ones again in a new list.
    rows: Vec<String>,
    edit: Option<VisualEdit>,
}

/// The checked rows being edited together. The real field is one of them.
struct VisualEdit {
    /// The row the field is on.
    field: usize,
    rows: Vec<EditRow>,
    /// The field's text at the last change, to see what the next one did.
    text: Vec<char>,
    /// The cursor counts from the end of every row, not from the start.
    from_end: bool,
    /// All of the text was selected by a key that means all of it, in rows of any length.
    whole: bool,
    /// The search the list was narrowed by, for Escape.
    search: String,
    scroll: (bool, i32),
}

struct EditRow {
    at: usize,
    original: FfonElement,
    /// What stands around the text in the row.
    prefix: String,
    suffix: String,
    old: String,
    /// The text. A cursor past the end of a shorter row stands on `None`s.
    text: Vec<Option<char>>,
}

impl EditRow {
    fn new_text(&self) -> String {
        self.text.iter().flatten().collect()
    }

    fn element(&self, r: &AppRenderer) -> FfonElement {
        let typed = handlers::typed_for_row(r, &self.new_text());
        with_raw(
            &self.original,
            format!("{}{typed}{}", self.prefix, self.suffix),
        )
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

pub(crate) fn raw(elem: &FfonElement) -> &str {
    match elem {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => &o.key,
    }
}

fn with_raw(elem: &FfonElement, raw: String) -> FfonElement {
    match elem {
        FfonElement::Str(_) => FfonElement::new_str(raw),
        FfonElement::Obj(o) => {
            let mut o = o.clone();
            o.key = raw;
            FfonElement::Obj(o)
        }
    }
}

fn level_of(r: &AppRenderer) -> IdArray {
    let mut id = r.current_id.clone();
    id.set_last(0);
    id
}

fn rows_here(r: &AppRenderer) -> &[FfonElement] {
    get_ffon_at_id(&r.ffon, &r.current_id).unwrap_or_default()
}

/// Whether a row can have a box: one with something in it to edit. That leaves out the
/// header of an `.ff` level, the row an empty list shows and a line that is not made yet.
pub(crate) fn checkable(elem: &FfonElement) -> bool {
    let raw = raw(elem);
    tags::has_input(raw)
        && !tags::has_password(raw)
        && !is_i_placeholder(raw)
        && !is_ci_placeholder(raw)
        && tags::extract_input(raw)
            .is_some_and(|text| !text.is_empty() && !text.starts_with("<srcins="))
}

/// The active provider has visual mode for the list the cursor is in.
pub(crate) fn offered(r: &AppRenderer) -> bool {
    r.current_id.depth() > 1
        && !r.launcher_mode
        && !r.single_page
        && !r.pending_file_browser_open
        && !r.pending_file_browser_save_as
        && crate::provider::get_active_provider_ref(r).is_some_and(|p| p.visual_here())
}

/// The list shows the files of a folder, and its provider moves them in the background.
/// Never in trash mode: the path is a folder there too, and it can have files called the
/// same as those in the trash.
pub(crate) fn shows_files(r: &AppRenderer) -> bool {
    offered(r)
        && !crate::trash::here(r)
        && crate::provider::get_active_provider_ref(r).is_some_and(|p| {
            p.path_is_filesystem() && std::path::Path::new(p.current_path()).is_dir()
        })
}

/// The list shows lines, or nodes, of a program that has visual mode for them.
fn shows_lines(r: &AppRenderer) -> bool {
    offered(r) && !shows_files(r)
}

/// "a, b, c" of the rows named, and how many there are when that is more than one.
pub(crate) fn rows_text(names: &[String]) -> String {
    if let [one] = names {
        return one.clone();
    }
    let mut shown = names[..names.len().min(NAMES_SHOWN)].join(", ");
    if names.len() > NAMES_SHOWN {
        shown.push_str(", ...");
    }
    say(
        "visual-rows",
        &[("count", &names.len().to_string()), ("names", &shown)],
    )
}

/// A message of this crate with its values filled in.
pub(crate) fn say(key: &str, values: &[(&str, &str)]) -> String {
    crate::shortcuts::register_translations();
    let mut args = sicompass_sdk::localize::Args::new();
    for (name, value) in values {
        args.set(name.to_string(), value.to_string());
    }
    sicompass_sdk::localize::t_args(key, &args)
}

// ---------------------------------------------------------------------------
// The boxes
// ---------------------------------------------------------------------------

fn holds_level(r: &AppRenderer, v: &VisualState) -> bool {
    level_of(r) == v.level
}

/// `label` of row `at` with its checkbox, when the list on screen has them.
pub(crate) fn with_box(r: &AppRenderer, at: usize, elem: &FfonElement, label: String) -> String {
    let Some(v) = r.visual.as_ref().filter(|v| holds_level(r, v)) else {
        return label;
    };
    let checked = v.checked.contains(&at);
    if checked || checkable(elem) {
        list::boxed(&label, checked)
    } else {
        label
    }
}

/// A list is about to be built: visual mode ends with the list back at rest, and a list
/// that was read again keeps the checks on the same rows.
pub(crate) fn before_list(r: &mut AppRenderer) {
    if r.visual.is_none() {
        return;
    }
    if r.coordinate.is_general() {
        r.visual = None;
        return;
    }
    let Some(mut v) = r.visual.take() else {
        return;
    };
    if v.edit.is_none() && holds_level(r, &v) {
        let rows: Vec<String> = rows_here(r).iter().map(|e| raw(e).to_owned()).collect();
        if rows != v.rows {
            v.checked = v
                .checked
                .iter()
                .filter_map(|&at| same_row(&v.rows, at, &rows))
                .collect();
            v.range = None;
            v.rows = rows;
        }
    }
    r.visual = Some(v);
}

/// Where row `at` of `old` is in `new`: the same one of those that read the same.
fn same_row(old: &[String], at: usize, new: &[String]) -> Option<usize> {
    let row = old.get(at)?;
    let nth = old[..at].iter().filter(|o| *o == row).count();
    new.iter()
        .enumerate()
        .filter(|(_, n)| *n == row)
        .nth(nth)
        .map(|(i, _)| i)
}

/// Show the boxes as they are now, with the view and the cursor where they were.
fn redraw_boxes(r: &mut AppRenderer) {
    let Some(v) = r.visual.as_ref() else {
        return;
    };
    let changed: Vec<(usize, String)> = r
        .total_list
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let at = item.id.last()?;
            let elem = rows_here(r).get(at)?;
            let checked = v.checked.contains(&at);
            (checked || checkable(elem))
                .then(|| (i, list::boxed(&item.label, checked)))
                .filter(|(_, label)| *label != item.label)
        })
        .collect();
    for (i, label) in changed {
        r.total_list[i].label = label;
    }
    after_labels(r);
}

/// The labels were changed in place: what is worked out from them is worked out again.
fn after_labels(r: &mut AppRenderer) {
    let is_level = r.list_is_level;
    let at = r.list_index;
    list::rows_changed(r);
    r.list_is_level = is_level;
    if !r.search_string.is_empty() {
        // Where the match is moves with the length of the prefix.
        let search = r.search_string.clone();
        list::populate_list_current_layer(r, &search);
        r.list_index = at;
    }
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// In and out
// ---------------------------------------------------------------------------

/// `v`: open the mode, with the row the cursor is on already checked.
pub fn open(r: &mut AppRenderer) {
    if !r.coordinate.is_general() || !offered(r) {
        return;
    }
    let at = r.current_id.last().unwrap_or(0);
    let checked = rows_here(r)
        .get(at)
        .filter(|e| checkable(e))
        .map(|_| at)
        .into_iter()
        .collect();
    r.visual = Some(VisualState {
        level: level_of(r),
        checked,
        range: None,
        rows: rows_here(r).iter().map(|e| raw(e).to_owned()).collect(),
        edit: None,
    });
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::VisualList;
    r.search_string.clear();
    rebuild_in_place(r);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
}

fn rebuild_in_place(r: &mut AppRenderer) {
    let view = (r.scroll_offset_exact, r.scroll_offset);
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    (r.scroll_offset_exact, r.scroll_offset) = view;
    r.needs_redraw = true;
}

/// Back to general mode, with the whole list and the cursor on the row it was on.
pub fn leave(r: &mut AppRenderer) {
    r.visual = None;
    r.coordinate = handlers::rest_coordinate(r);
    r.previous_coordinate = r.coordinate;
    let narrowed = !r.search_string.is_empty();
    r.search_string.clear();
    r.selection_anchor = None;
    if narrowed {
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.scroll_offset = 0;
    } else {
        rebuild_in_place(r);
    }
    r.speak_mode_change(None);
    r.caret.reset(handlers::sdl_ticks());
    r.needs_redraw = true;
}

/// Enter in the search: back to the mode with the list as narrow as it is. A search that
/// found nothing is dropped.
pub(crate) fn enter_search(r: &mut AppRenderer) {
    let nothing = r.search_found_nothing();
    r.coordinate = Coordinate::VisualList;
    r.previous_coordinate = Coordinate::VisualList;
    r.cursor_position = 0;
    r.selection_anchor = None;
    if nothing {
        r.search_string.clear();
        r.current_id = r.search_origin_id.clone();
    }
    list::show_current_layer(r);
    r.sync_list_index_from_current_id();
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(handlers::sdl_ticks());
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Moving and checking
// ---------------------------------------------------------------------------

/// Put the cursor on row `to` of the list on screen.
pub(crate) fn go(r: &mut AppRenderer, to: usize) {
    if let Some(v) = r.visual.as_mut() {
        v.range = None;
    }
    move_to(r, to, true);
}

fn move_to(r: &mut AppRenderer, to: usize, speak: bool) {
    r.error_message.clear();
    let before = handlers::focused_label(r);
    let len = r.active_list_len();
    if len > 0 {
        r.list_index = to.min(len - 1);
        r.sync_current_id_from_list();
    }
    if speak {
        handlers::speak_if_unchanged(r, before);
    }
    r.needs_redraw = true;
}

/// The place in the level of row `row` of the list on screen, if it can have a box.
fn checkable_row(r: &AppRenderer, row: usize) -> Option<usize> {
    let i = if r.filtered_list_indices.is_empty() {
        row
    } else {
        *r.filtered_list_indices.get(row)?
    };
    let at = r.total_list.get(i)?.id.last()?;
    rows_here(r).get(at).filter(|e| checkable(e)).map(|_| at)
}

/// Enter, or a click: check or uncheck the row.
pub fn toggle(r: &mut AppRenderer) {
    r.error_message.clear();
    if r.search_found_nothing() {
        return;
    }
    let Some(at) = checkable_row(r, r.list_index) else {
        r.speak_current_element();
        return;
    };
    let Some(v) = r.visual.as_mut() else {
        return;
    };
    v.range = None;
    if !v.checked.remove(&at) {
        v.checked.insert(at);
    }
    let now = v.checked.contains(&at);
    redraw_boxes(r);
    announce_checks(r, Some(now));
}

/// Shift+Up and Shift+Down: check the rows from where the range began to where it is now.
/// Moving back unchecks what the range added.
pub fn extend_range(r: &mut AppRenderer, down: bool) {
    if r.search_found_nothing() {
        return;
    }
    let from = r.list_index;
    let Some(v) = r.visual.as_mut() else {
        return;
    };
    let (anchor, base) = v
        .range
        .get_or_insert_with(|| (from, v.checked.clone()))
        .clone();
    let to = if down {
        from + 1
    } else {
        from.saturating_sub(1)
    };
    move_to(r, to, false);
    let now = r.list_index;
    let mut checked = base;
    checked.extend((anchor.min(now)..=anchor.max(now)).filter_map(|row| checkable_row(r, row)));
    if let Some(v) = r.visual.as_mut() {
        v.checked = checked;
    }
    redraw_boxes(r);
    let on = checkable_row(r, now)
        .zip(r.visual.as_ref())
        .map(|(at, v)| v.checked.contains(&at));
    announce_checks(r, on);
}

/// Ctrl+A: check every row shown, or uncheck them when they all are.
pub fn toggle_all(r: &mut AppRenderer) {
    r.error_message.clear();
    if r.search_found_nothing() {
        return;
    }
    let shown: Vec<usize> = (0..r.active_list_len())
        .filter_map(|row| checkable_row(r, row))
        .collect();
    let Some(v) = r.visual.as_mut() else {
        return;
    };
    v.range = None;
    if shown.iter().all(|at| v.checked.contains(at)) {
        v.checked.retain(|at| !shown.contains(at));
    } else {
        v.checked.extend(shown);
    }
    redraw_boxes(r);
    announce_checks(r, None);
}

/// "3 checked", for the header line and what it says out loud.
pub(crate) fn spoken_count(r: &AppRenderer) -> Option<String> {
    let v = r.visual.as_ref()?;
    Some(say(
        "visual-count",
        &[("count", &v.checked.len().to_string())],
    ))
}

/// Say what a key did to the box of the row, and how many are checked now.
fn announce_checks(r: &mut AppRenderer, on: Option<bool>) {
    let Some(count) = spoken_count(r) else {
        return;
    };
    let text = match on {
        Some(true) => format!("{}, {count}", say("visual-checked", &[])),
        Some(false) => format!("{}, {count}", say("visual-unchecked", &[])),
        None => count,
    };
    handlers::announce_text(r, &text);
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// The rows an action is for: the checked ones, or in general mode the one under the
/// cursor. `None`, having said why, when nothing is checked.
pub(crate) fn rows_for_action(r: &mut AppRenderer) -> Option<Vec<usize>> {
    let mut rows: Vec<usize> = match &r.visual {
        Some(v) => v.checked.iter().copied().collect(),
        None => r.current_id.last().into_iter().collect(),
    };
    rows.retain(|at| rows_here(r).get(*at).is_some_and(checkable));
    if rows.is_empty() {
        if r.visual.is_some() {
            r.error_message = say("visual-nothing-checked", &[]);
            r.needs_redraw = true;
        }
        return None;
    }
    Some(rows)
}

/// The rows of an action, taken before the mode ends.
pub(crate) fn take_rows(r: &mut AppRenderer) -> Option<Vec<usize>> {
    let rows = rows_for_action(r)?;
    if r.visual.is_some() {
        leave(r);
    }
    Some(rows)
}

pub(crate) fn elements(r: &AppRenderer, rows: &[usize]) -> Vec<FfonElement> {
    rows.iter()
        .filter_map(|at| rows_here(r).get(*at).cloned())
        .collect()
}

/// The path of each row's file.
fn paths(r: &AppRenderer, rows: &[usize]) -> Vec<String> {
    let dir = std::path::PathBuf::from(crate::provider::current_path(r));
    elements(r, rows)
        .iter()
        .map(|e| {
            dir.join(crate::provider::element_nav_name(raw(e)))
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// Delete, for the checked rows or the one under the cursor. `false` when this list is
/// not one of a program with visual mode, and nothing was done.
pub(crate) fn delete(r: &mut AppRenderer) -> bool {
    if !offered(r) {
        return false;
    }
    if crate::trash::here(r) {
        crate::trash::ask_delete(r);
        return true;
    }
    let Some(rows) = take_rows(r) else {
        // A row without a box, in general mode: the program says what it makes of that.
        return !r.coordinate.is_general();
    };
    if shows_files(r) {
        let files = paths(r, &rows);
        crate::file_jobs::delete(r, files);
    } else {
        delete_lines(r, &rows, "visual-delete");
    }
    true
}

fn delete_lines(r: &mut AppRenderer, rows: &[usize], label: &str) {
    // From the bottom up: a line is known by its number, which changes for those below.
    let elems: Vec<FfonElement> = elements(r, rows).into_iter().rev().collect();
    let names: Vec<String> = elems.iter().rev().map(shown_name).collect();
    let label = say(label, &[("what", &rows_text(&names))]);
    let first = rows.first().copied().unwrap_or(0);
    run_visual(r, label, first, elems, |r, elem| {
        let ok = active(r).is_some_and(|p| p.delete_item(raw(elem)));
        outcome(r, elem, ok).map(|()| None)
    });
}

/// Ctrl+C, for the checked rows or the one under the cursor. See [`delete`] for `false`.
pub(crate) fn copy(r: &mut AppRenderer) -> bool {
    copy_or_cut(r, false)
}

/// Ctrl+X. See [`copy`].
pub(crate) fn cut(r: &mut AppRenderer) -> bool {
    copy_or_cut(r, true)
}

fn copy_or_cut(r: &mut AppRenderer, cut: bool) -> bool {
    if !offered(r) {
        return false;
    }
    let trash = crate::trash::here(r);
    if trash && cut {
        crate::trash::refuse(r);
        return true;
    }
    let Some(rows) = take_rows(r) else {
        return trash || !r.coordinate.is_general();
    };
    let elems = elements(r, &rows);
    if trash {
        crate::trash::copy(r, &elems);
        return true;
    }
    if let [one] = elems.as_slice() {
        handlers::put_row_on_clipboard(r, raw(one));
    } else {
        let lines: Vec<String> = elems
            .iter()
            .map(|e| handlers::copy_display_text(raw(e)))
            .collect();
        handlers::sdl_set_clipboard(&lines.join("\n"));
    }
    if shows_files(r) {
        let files = paths(r, &rows);
        if cut {
            crate::file_jobs::cut(r, files);
        } else {
            crate::buffers::copy_files(r, &files);
        }
    } else {
        crate::buffers::take_rows(r, elems, cut);
        if cut {
            delete_lines(r, &rows, "visual-cut");
        }
    }
    r.needs_redraw = true;
    true
}

/// Ctrl+V: after the row under the cursor, or into the folder. It needs no checks. See
/// [`delete`] for `false`.
pub(crate) fn paste(r: &mut AppRenderer) -> bool {
    if !offered(r) {
        return false;
    }
    if crate::trash::here(r) {
        crate::trash::refuse(r);
        return true;
    }
    if r.visual.is_some() {
        leave(r);
    }
    if shows_files(r) {
        let files = crate::buffers::copied_files(r);
        if !files.is_empty() {
            crate::file_jobs::paste(r, files);
        }
        return true;
    }
    let rows = crate::buffers::copied_rows(r);
    if rows.is_empty() {
        return true;
    }
    let at = r.current_id.last().unwrap_or(0);
    let after = rows_here(r)
        .get(at)
        .map(|e| raw(e).to_owned())
        .unwrap_or_default();
    let empty = rows_here(r).get(at).is_none_or(|e| {
        is_i_placeholder(raw(e)) || tags::extract_input(raw(e)).is_some_and(|text| text.is_empty())
    });
    let names: Vec<String> = rows.iter().map(shown_name).collect();
    let label = say("visual-paste", &[("what", &rows_text(&names))]);
    let land = if empty { at } else { at + 1 };
    run_visual(r, label, land, vec![rows], |r, rows| {
        let name = rows.first().map(shown_name).unwrap_or_default();
        match active(r).map(|p| p.paste_rows(&after, rows)) {
            Some(Ok(())) => Ok(None),
            Some(Err(why)) => Err((name, why)),
            None => Err((name, String::new())),
        }
    });
    true
}

/// Whether Ctrl+V has anything for this list, or `None` where that is not for visual
/// mode's programs to say.
pub(crate) fn can_paste(r: &AppRenderer) -> Option<bool> {
    if crate::trash::here(r) {
        Some(false)
    } else if shows_files(r) {
        Some(!r.file_clipboard_path.is_empty())
    } else if shows_lines(r) {
        Some(r.clipboard.is_some())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Many calls as one step
// ---------------------------------------------------------------------------

/// What went wrong with one row: its name and why.
pub(crate) type Failure = (String, String);

fn active(r: &mut AppRenderer) -> Option<&mut Box<dyn sicompass_sdk::Provider>> {
    crate::provider::get_active_provider(r)
}

pub(crate) fn shown_name(elem: &FfonElement) -> String {
    handlers::copy_display_text(raw(elem)).trim().to_owned()
}

fn outcome(r: &mut AppRenderer, elem: &FfonElement, ok: bool) -> Result<(), Failure> {
    let why = active(r).and_then(|p| p.take_error());
    if ok {
        Ok(())
    } else {
        Err((shown_name(elem), why.unwrap_or_default()))
    }
}

/// Call the provider for each of `items` as one action: it writes once, the list is read
/// once, and the timeline gets one step. What fails is told and the others go through.
/// The cursor goes to row `land`. `call` gives the timeline entry for what it did, used
/// where the provider has none of its own.
fn run_visual<T>(
    r: &mut AppRenderer,
    label: String,
    land: usize,
    items: Vec<T>,
    mut call: impl FnMut(&mut AppRenderer, &T) -> Result<Option<TimelineEntry>, Failure>,
) {
    let Some(provider_idx) = r.current_id.get(0) else {
        return;
    };
    // What an earlier action left behind is not part of this one.
    crate::provider::push_provider_entries_if_present(r, provider_idx);
    let mut why = match active(r).map(|p| p.visual_begin()) {
        Some(Ok(())) => None,
        Some(Err(why)) => Some(why),
        None => return,
    };
    let mut entries = Vec::new();
    let mut failed: Vec<Failure> = Vec::new();
    if why.is_none() {
        for item in &items {
            let done = call(r, item);
            let own = active(r)
                .map(|p| p.take_timeline_entries())
                .unwrap_or_default();
            match done {
                Ok(mine) if own.is_empty() => entries.extend(mine),
                Ok(_) => entries.extend(own),
                Err(f) => failed.push(f),
            }
        }
        why = active(r).and_then(|p| p.visual_end().err());
    }
    if why.is_some() {
        entries.clear();
    }
    let id = r.current_id.clone();
    let mut entries: Vec<TimelineEntry> = entries
        .into_iter()
        .map(|e| crate::provider::patch_provider_entry(e, provider_idx, &id, None))
        .collect();
    crate::provider::refresh_current_directory(r);
    let last = rows_here(r).len().saturating_sub(1);
    r.current_id.set_last(land.min(last));
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    match entries.len() {
        0 => {}
        1 => crate::state::record_entry(r, entries.remove(0)),
        _ => crate::state::record_entry(
            r,
            TimelineEntry::Visual {
                id: 0,
                label,
                entries,
            },
        ),
    }
    if let Some(why) = why {
        r.error_message = why;
    } else if let Some(message) = failure_message(&failed, items.len()) {
        r.error_message = message;
    }
    r.needs_redraw = true;
}

/// How many of `total` failed, with the first one's name and reason.
pub(crate) fn failure_message(failed: &[Failure], total: usize) -> Option<String> {
    let (name, why) = failed.first()?;
    let one = match (name.is_empty(), why.is_empty()) {
        (_, true) => say("visual-failed-why-unknown", &[("name", name)]),
        (true, false) => why.clone(),
        // A program's reason mostly names the row already.
        (false, false) if why.contains(name.as_str()) => why.clone(),
        (false, false) => format!("{name}: {why}"),
    };
    Some(if total > 1 {
        say(
            "visual-failed",
            &[
                ("failed", &failed.len().to_string()),
                ("total", &total.to_string()),
                ("first", &one),
            ],
        )
    } else {
        one
    })
}

// ---------------------------------------------------------------------------
// Editing the checked rows together
// ---------------------------------------------------------------------------

pub(crate) fn editing(r: &AppRenderer) -> bool {
    r.visual.as_ref().is_some_and(|v| v.edit.is_some())
}

/// `i` and `a`: edit all checked rows, with the cursor at their start or end. The field
/// is the row under the cursor, or the first checked one.
pub fn edit(r: &mut AppRenderer, at_end: bool) {
    if crate::trash::here(r) {
        crate::trash::refuse(r);
        return;
    }
    let Some(checked) = rows_for_action(r) else {
        return;
    };
    let here = r.current_id.last().unwrap_or(0);
    let field = if checked.contains(&here) {
        here
    } else {
        checked[0]
    };
    let rows: Vec<EditRow> = checked
        .iter()
        .filter_map(|&at| edit_row(r, at, rows_here(r).get(at)?))
        .collect();
    let Some(text) = rows
        .iter()
        .find(|row| row.at == field)
        .map(|row| row.text.iter().flatten().copied().collect::<Vec<char>>())
    else {
        return;
    };
    let search = std::mem::take(&mut r.search_string);
    r.current_id.set_last(field);
    if let Some(v) = r.visual.as_mut() {
        v.range = None;
        v.edit = Some(VisualEdit {
            field,
            rows,
            text,
            from_end: at_end,
            whole: false,
            search,
            scroll: (r.scroll_offset_exact, r.scroll_offset),
        });
    }
    r.coordinate = Coordinate::Insert;
    rebuild_in_place(r);
    if r.list_index != here {
        r.scroll_offset = -1;
    }
    handlers::populate_input_buffer(r);
    r.cursor_position = if at_end { r.input_buffer.len() } else { 0 };
    r.selection_anchor = None;
    let ctx = (!r.input_buffer.is_empty()).then(|| r.input_buffer.clone());
    r.speak_mode_change(ctx);
    r.caret.reset(handlers::sdl_ticks());
}

fn edit_row(r: &AppRenderer, at: usize, elem: &FfonElement) -> Option<EditRow> {
    let raw = raw(elem);
    let open = raw.find("<input>")? + "<input>".len();
    let close = open + raw[open..].find("</input>")?;
    let content = &raw[open..close];
    // `<src=N>` is not text: it stays in front of it.
    let mark = tags::extract_src(content).map_or(0, |(_, text)| content.len() - text.len());
    let old = handlers::field_value(r, content);
    Some(EditRow {
        at,
        original: elem.clone(),
        prefix: raw[..open + mark].to_owned(),
        suffix: raw[close..].to_owned(),
        text: old.chars().map(Some).collect(),
        old,
    })
}

/// The field changed: do the same in every other row.
pub(crate) fn edited(r: &mut AppRenderer) {
    // One line each: a line break pasted into several names is a space.
    if r.input_buffer.contains(['\n', '\r']) {
        let caret = r.cursor_position.min(r.input_buffer.len());
        let before = one_line(&r.input_buffer[..caret]);
        let after = one_line(&r.input_buffer[caret..]);
        r.cursor_position = before.len();
        r.input_buffer = before + &after;
    }
    let caret = r.cursor_position.min(r.input_buffer.len());
    let caret = r.input_buffer[..caret].chars().count();
    let new: Vec<char> = r.input_buffer.chars().collect();
    let Some(e) = r.visual.as_mut().and_then(|v| v.edit.as_mut()) else {
        return;
    };
    if new == e.text {
        return;
    }
    let (from, to, put) = replaced(&e.text, &new, caret);
    let len = e.text.len();
    let everything = std::mem::take(&mut e.whole) && from == 0 && to == len;
    let from_end = e.from_end;
    for row in &mut e.rows {
        if everything {
            row.text = put.iter().copied().map(Some).collect();
            continue;
        }
        let (a, b) = if from_end {
            let missing = (len - from).saturating_sub(row.text.len());
            row.text.splice(0..0, std::iter::repeat_n(None, missing));
            (row.text.len() - (len - from), row.text.len() - (len - to))
        } else {
            if row.text.len() < to {
                row.text.resize(to, None);
            }
            (from, to)
        };
        row.text.splice(a..b, put.iter().copied().map(Some));
    }
    e.text = new;
    show_edit(r);
}

fn one_line(text: &str) -> String {
    text.replace("\r\n", "\n").replace(['\n', '\r'], " ")
}

/// Which characters of `old` were replaced to make `new`, and by what. The cursor stands
/// behind the change, which settles it where the text alone could be read two ways.
fn replaced(old: &[char], new: &[char], caret: usize) -> (usize, usize, Vec<char>) {
    let mut suffix = new.len() - caret.min(new.len());
    if suffix > old.len() || old[old.len() - suffix..] != new[new.len() - suffix..] {
        suffix = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
    }
    let prefix = old[..old.len() - suffix]
        .iter()
        .zip(&new[..new.len() - suffix])
        .take_while(|(a, b)| a == b)
        .count();
    (
        prefix,
        old.len() - suffix,
        new[prefix..new.len() - suffix].to_vec(),
    )
}

/// Put the text of the edited rows in the tree and on screen.
fn show_edit(r: &mut AppRenderer) {
    let Some(e) = r.visual.as_ref().and_then(|v| v.edit.as_ref()) else {
        return;
    };
    let field = e.field;
    let now: Vec<(usize, FfonElement)> =
        e.rows.iter().map(|row| (row.at, row.element(r))).collect();
    put_rows(r, &now);
    let others: Vec<usize> = now
        .iter()
        .map(|(at, _)| *at)
        .filter(|at| *at != field)
        .collect();
    list::relabel(r, &others);
    after_labels(r);
}

fn put_rows(r: &mut AppRenderer, rows: &[(usize, FfonElement)]) {
    let level = r.current_id.clone();
    if let Some(here) = crate::state::navigate_to_slice_pub(&mut r.ffon, &level) {
        for (at, elem) in rows {
            if let Some(slot) = here.get_mut(*at) {
                *slot = elem.clone();
            }
        }
    }
}

/// Home and End, and the like: the cursor counts from that side of every row from now on.
pub(crate) fn count_from(r: &mut AppRenderer, end: bool) {
    if r.coordinate != Coordinate::Insert {
        return;
    }
    if let Some(e) = r.visual.as_mut().and_then(|v| v.edit.as_mut()) {
        e.from_end = end;
        for row in &mut e.rows {
            row.text.retain(Option::is_some);
        }
    }
}

/// A key selected to a side of the text. When that is all of it, it is all of every row.
pub(crate) fn selected_to_a_side(r: &mut AppRenderer) {
    if r.coordinate != Coordinate::Insert {
        return;
    }
    let all = handlers::selection_range(r) == Some((0, r.input_buffer.len()));
    if let Some(e) = r.visual.as_mut().and_then(|v| v.edit.as_mut()) {
        e.whole = all;
    }
}

/// Put every row back and return to the mode with its checks and its search.
pub(crate) fn cancel_edit(r: &mut AppRenderer) {
    let Some(e) = r.visual.as_mut().and_then(|v| v.edit.take()) else {
        return;
    };
    let was: Vec<(usize, FfonElement)> = e
        .rows
        .iter()
        .map(|row| (row.at, row.original.clone()))
        .collect();
    put_rows(r, &was);
    end_edit(r);
    r.coordinate = Coordinate::VisualList;
    r.previous_coordinate = Coordinate::VisualList;
    r.search_string = e.search;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    (r.scroll_offset_exact, r.scroll_offset) = e.scroll;
    r.speak_mode_change(None);
}

fn end_edit(r: &mut AppRenderer) {
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.caret.reset(handlers::sdl_ticks());
    r.needs_redraw = true;
}

/// One row to write: its element before and after, the file name it has, and the text to
/// give the provider.
struct Change {
    at: usize,
    before: FfonElement,
    after: FfonElement,
    old: String,
    new: String,
}

/// Enter: write the rows that changed. Refused as a whole, with the edit left open, when
/// two files would get the same name or one no name at all.
pub(crate) fn commit_edit(r: &mut AppRenderer) {
    r.error_message.clear();
    let Some(e) = r.visual.as_ref().and_then(|v| v.edit.as_ref()) else {
        return;
    };
    let field = e.field;
    let was: Vec<(usize, FfonElement)> = e
        .rows
        .iter()
        .map(|row| (row.at, row.original.clone()))
        .collect();
    let changes: Vec<Change> = e
        .rows
        .iter()
        .filter(|row| row.new_text() != row.old)
        .map(|row| Change {
            at: row.at,
            before: row.original.clone(),
            after: row.element(r),
            old: crate::provider::element_nav_name(raw(&row.original)),
            new: row.new_text(),
        })
        .collect();
    let files = shows_files(r);
    if files && let Some(why) = refused_names(r, &changes) {
        r.error_message = why;
        r.needs_redraw = true;
        return;
    }
    // The provider is asked for the real rows, whatever happens next.
    put_rows(r, &was);
    end_edit(r);
    if let Some(v) = r.visual.as_mut() {
        v.edit = None;
    }
    leave(r);
    if changes.is_empty() {
        return;
    }
    let changes = if files {
        free_names_first(changes)
    } else {
        changes
    };
    let provider_idx = r.current_id.get(0).unwrap_or(0);
    let landing = changes
        .iter()
        .find(|c| c.at == field)
        .map(|c| c.new.clone());
    let names: Vec<String> = changes.iter().map(|c| shown_name(&c.before)).collect();
    let label = say("visual-edit", &[("what", &rows_text(&names))]);
    run_visual(r, label, field, changes, |r, c| {
        let old = tags::extract_input(raw(&c.before)).unwrap_or_default();
        let ok = active(r).is_some_and(|p| p.commit_edit(&old, &c.new));
        outcome(r, &c.before, ok)?;
        let mut id = r.current_id.clone();
        id.set_last(c.at);
        Ok(Some(TimelineEntry::FsOp {
            provider_idx,
            id,
            op: FsOpKind::Rename,
            before: Some(c.before.clone()),
            after: Some(c.after.clone()),
            side_effect: FsSideEffect::None,
        }))
    });
    // A renamed file is somewhere else in a sorted list.
    if let Some(name) = landing.filter(|_| files)
        && let Some(at) = rows_here(r)
            .iter()
            .position(|e| crate::provider::element_nav_name(raw(e)) == name)
    {
        let message = std::mem::take(&mut r.error_message);
        r.current_id.set_last(at);
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.error_message = message;
    }
}

/// Why the names cannot all be given: an empty one, or one two files would have.
fn refused_names(r: &AppRenderer, changes: &[Change]) -> Option<String> {
    if changes.iter().any(|c| c.new.trim().is_empty()) {
        return Some(say("visual-empty-name", &[]));
    }
    let mut taken: std::collections::HashSet<String> = r
        .visual
        .as_ref()
        .map(|v| v.rows.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|row| tags::has_input(row))
        .map(|row| crate::provider::element_nav_name(row))
        .collect();
    for c in changes {
        taken.remove(&c.old);
    }
    changes
        .iter()
        .find(|c| !taken.insert(c.new.clone()))
        .map(|c| say("visual-same-name", &[("name", &c.new)]))
}

/// A file cannot get a name another one still has: `1` becomes `11` only after `11` has
/// become `111`.
fn free_names_first(mut left: Vec<Change>) -> Vec<Change> {
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let held: std::collections::HashSet<String> = left.iter().map(|c| c.old.clone()).collect();
        let (free, waits): (Vec<_>, Vec<_>) =
            left.into_iter().partition(|c| !held.contains(&c.new));
        if free.is_empty() {
            // They wait for each other. The provider refuses those, and says so.
            out.extend(waits);
            break;
        }
        out.extend(free);
        left = waits;
    }
    out
}
