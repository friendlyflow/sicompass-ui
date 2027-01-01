//! The meta row: the first row of a list in some programs (notes, project management, an
//! `.ff` file, a spreadsheet, a document), which is about the list and not in it: its hash,
//! its sync state, its settings. `m` shows and hides it.
//!
//! A program marks the row ([`tags::format_meta`]). Hidden, it stays in the tree and is only
//! left out of the rows on screen, so a place in the tree means the same whether it shows or
//! not: what undo recorded, and what the program is told.

use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};
use sicompass_sdk::tags;

use crate::app_state::AppRenderer;
use crate::{handlers, list};

/// A meta is at the top of its list, with at most a few rows of the program itself above it
/// (a switch for the whole program). Only so many rows are looked at, because this is asked
/// on every move of the cursor and a list can be very long.
const LOOKED_AT: usize = 8;

/// Whether the row at place `at` of its list is the list's meta.
pub(crate) fn is_meta(at: usize, elem: &FfonElement) -> bool {
    at < LOOKED_AT && tags::has_meta(list::element_text(elem))
}

/// Where the meta of these rows is.
pub(crate) fn place(rows: &[FfonElement]) -> Option<usize> {
    rows.iter()
        .take(LOOKED_AT)
        .position(|elem| tags::has_meta(list::element_text(elem)))
}

/// Whether the list holds nothing but what is about it.
pub(crate) fn holds_nothing(rows: &[FfonElement]) -> bool {
    rows.len() <= LOOKED_AT && rows.iter().enumerate().all(|(at, elem)| is_meta(at, elem))
}

/// Where the only row of the list is, when it has one besides its meta.
pub(crate) fn only_row(rows: &[FfonElement]) -> Option<usize> {
    if rows.len() > LOOKED_AT {
        return None;
    }
    let mut others = (0..rows.len()).filter(|&at| !is_meta(at, &rows[at]));
    others.next().filter(|_| others.next().is_none())
}

/// Where the row is that the list the cursor is in does not show.
pub(crate) fn hidden_at(r: &AppRenderer) -> Option<usize> {
    if r.meta_shown {
        return None;
    }
    place(get_ffon_at_id(&r.ffon, &r.current_id)?)
}

/// Which row on screen shows place `at` of the list the cursor is in, when nothing else is
/// left out of it. `None` for the hidden meta.
pub(crate) fn row_of(r: &AppRenderer, at: usize) -> Option<usize> {
    match hidden_at(r) {
        Some(hidden) if hidden == at => None,
        Some(hidden) if hidden < at => Some(at - 1),
        _ => Some(at),
    }
}

/// The place nearest to `at` that is on screen, going on from it (`down`) or back. `None`
/// when there is none that way in a list of `len` rows.
pub(crate) fn shown_place(r: &AppRenderer, at: usize, len: usize, down: bool) -> Option<usize> {
    if hidden_at(r) != Some(at) {
        return (at < len).then_some(at);
    }
    if down {
        (at + 1 < len).then_some(at + 1)
    } else {
        at.checked_sub(1)
    }
}

/// Where the cursor is, for `m`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Here {
    /// In a list with a meta.
    Beside,
    /// In the meta, or deeper. The depth of the list the meta is in.
    Inside(usize),
    /// Neither.
    Nowhere,
}

fn here(r: &AppRenderer) -> Here {
    let mut above = r.current_id.clone();
    while above.depth() > 2 {
        above.pop();
        if is_meta_at(r, &above) {
            return Here::Inside(above.depth());
        }
    }
    match get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(rows) if r.current_id.depth() > 1 && place(rows).is_some() => Here::Beside,
        _ => Here::Nowhere,
    }
}

fn is_meta_at(r: &AppRenderer, id: &IdArray) -> bool {
    id.last()
        .and_then(|at| get_ffon_at_id(&r.ffon, id)?.get(at).map(|e| (at, e)))
        .is_some_and(|(at, elem)| is_meta(at, elem))
}

/// Whether `m` shows a meta here.
pub(crate) fn can_show(r: &AppRenderer) -> bool {
    !r.meta_shown && here(r) == Here::Beside
}

/// Whether `m` hides a meta here.
pub(crate) fn can_hide(r: &AppRenderer) -> bool {
    match here(r) {
        Here::Inside(_) => true,
        Here::Beside => r.meta_shown,
        Here::Nowhere => false,
    }
}

/// `m`: show the meta of every list, or hide it. Hidden from inside it, the cursor goes to
/// the top of the list it is about.
pub fn toggle(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    match here(r) {
        Here::Nowhere => {
            // An error is said by itself.
            r.error_message = handlers::localized("meta-none", "no meta here");
        }
        Here::Beside => {
            let on_it = is_meta_at(r, &r.current_id);
            set_shown(r, !r.meta_shown);
            let view = (r.scroll_offset_exact, r.scroll_offset);
            crate::provider::seed_insert_placeholder_here(r);
            list::create_list_current_layer(r);
            if on_it {
                to_top(r);
            } else {
                (r.scroll_offset_exact, r.scroll_offset) = view;
            }
            say_shown(r);
        }
        Here::Inside(depth) => {
            if handlers::leave_to_depth(r, depth) {
                set_shown(r, false);
                crate::provider::seed_insert_placeholder_here(r);
                list::create_list_current_layer(r);
                to_top(r);
                say_shown(r);
            }
        }
    }
    r.needs_redraw = true;
}

fn to_top(r: &mut AppRenderer) {
    r.list_index = 0;
    r.sync_current_id_from_list();
    r.scroll_offset = 0;
}

fn set_shown(r: &mut AppRenderer, shown: bool) {
    if r.meta_shown != shown {
        r.meta_shown = shown;
        r.hooks.write_meta_shown(shown);
    }
}

fn say_shown(r: &mut AppRenderer) {
    let said = if r.meta_shown {
        handlers::localized("meta-shown", "meta shown")
    } else {
        handlers::localized("meta-hidden", "meta hidden")
    };
    handlers::announce_text(r, &said);
}
