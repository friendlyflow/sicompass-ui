//! Right-panel list building — equivalent to `list.c`.
//!
//! Builds `AppRenderer::total_list` from the FFON tree at the current
//! navigation path, then optionally filters it by a search string.

use crate::app_state::{AppRenderer, CommandPhase, Coordinate, RenderListItem};
use nucleo_matcher::chars::to_lower_case;
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use sicompass_sdk::ffon::{FfonElement, FfonObject, IdArray, get_ffon_at_id};
use sicompass_sdk::tags;
use sicompass_sdk::timeline::{ChatOpKind, FsSideEffect, ImapOpKind, TimelineEntry};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Say that `total_list` or its filter was built, so what is worked out from the whole
/// list and kept is worked out again. Every place that builds one calls it.
pub(crate) fn rows_changed(renderer: &mut AppRenderer) {
    renderer.last_list_revision += 1;
    renderer.list_revision = renderer.last_list_revision;
    renderer.list_is_level = false;
    renderer.filter_query.clear();
    renderer.level_aside = None;
}

/// The place in the list of the row for the element at `current_id`. In a list that
/// shows the levels below too, its own index does not say where it is.
pub(crate) fn row_of_cursor(renderer: &AppRenderer) -> Option<usize> {
    renderer
        .total_list
        .iter()
        .position(|row| row.id == renderer.current_id)
}

/// Follow a move of `current_id` from `from` within the list on screen (Up, Down, a page
/// key). The list is only built again when it is not the one the cursor is in as it is
/// now: a move changes nothing in it, and it can be very long.
pub(crate) fn cursor_moved(renderer: &mut AppRenderer, from: &IdArray) {
    if !follow_cursor(renderer, from) {
        create_list_current_layer(renderer);
    }
}

/// [`cursor_moved`] in the list on screen. `false`, having done nothing, when that may
/// not be the list the cursor is in.
fn follow_cursor(renderer: &mut AppRenderer, from: &IdArray) -> bool {
    if renderer.coordinate.base() != Coordinate::General
        || !renderer.search_string.is_empty()
        || !renderer.filtered_list_indices.is_empty()
        || !holds_current_layer(renderer, from)
    {
        return false;
    }
    renderer.sync_list_index_from_current_id();
    renderer.error_message.clear();
    renderer.coordinate = crate::handlers::rest_coordinate(renderer);
    true
}

/// Whether `total_list` holds the level the cursor is on as the tree has it now, so it
/// need not be built again. It is as long as the level (less the meta, when that is
/// hidden), and its ends, the cursor's row and `also` are still what the level says.
fn holds_current_layer(renderer: &mut AppRenderer, also: &IdArray) -> bool {
    if !renderer.list_is_level
        || renderer.pending_file_browser_open
        || !matches!(
            renderer.coordinate.base(),
            Coordinate::General | Coordinate::SimpleSearch | Coordinate::VisualList
        )
    {
        return false;
    }
    let scope = markup_scope(renderer);
    let parent_has_radio = check_parent_has_radio(renderer);
    let Some(rows) = get_ffon_at_id(&renderer.ffon, &renderer.current_id) else {
        return false;
    };
    let hidden = crate::meta::hidden_at(renderer);
    let shows = |id: &IdArray| {
        let Some(at) = id.last() else {
            return false;
        };
        crate::meta::row_of(renderer, at)
            .and_then(|row| renderer.total_list.get(row))
            .zip(rows.get(at))
            .is_some_and(|(row, elem)| {
                row.id == *id
                    && row.label
                        == crate::visual::with_box(
                            renderer,
                            at,
                            elem,
                            scope.label(id, elem, parent_has_radio),
                        )
            })
    };
    let end = |at: usize| {
        let mut id = renderer.current_id.clone();
        id.set_last(at);
        id
    };
    let first = crate::meta::shown_place(renderer, 0, rows.len(), true);
    let last = (rows.len().checked_sub(1))
        .and_then(|last| crate::meta::shown_place(renderer, last, rows.len(), false));
    renderer.total_list.len() + usize::from(hidden.is_some()) == rows.len()
        && shows(&renderer.current_id)
        && shows(also)
        && first.is_some_and(|at| shows(&end(at)))
        && last.is_some_and(|at| shows(&end(at)))
}

/// The rows of the level the cursor is on, put aside while scroll mode shows the levels
/// below it too, and which `list_revision` they are.
pub(crate) type LevelAside = (Vec<RenderListItem>, u64);

/// Scroll mode opens: put the level on screen aside, if that is what the list holds.
pub(crate) fn set_level_aside(renderer: &mut AppRenderer) -> Option<LevelAside> {
    let at = renderer.current_id.clone();
    (renderer.search_string.is_empty()
        && renderer.filtered_list_indices.is_empty()
        && holds_current_layer(renderer, &at))
    .then(|| {
        (
            std::mem::take(&mut renderer.total_list),
            renderer.list_revision,
        )
    })
}

/// Scroll mode closes: show the level again, the rows put aside if they still are it.
pub(crate) fn take_level_back(renderer: &mut AppRenderer) {
    if let Some((rows, revision)) = renderer.level_aside.take() {
        // A folder that was loaded meanwhile can have another mark in front of it.
        let scope = markup_scope(renderer);
        let parent_has_radio = check_parent_has_radio(renderer);
        let same = get_ffon_at_id(&renderer.ffon, &renderer.current_id).is_some_and(|level| {
            level.len() == rows.len()
                && level.iter().zip(&rows).all(|(elem, row)| match elem {
                    FfonElement::Obj(o) if !o.children.is_empty() => {
                        row.label == scope.label(&row.id, elem, parent_has_radio)
                    }
                    _ => true,
                })
        });
        if same {
            renderer.total_list = rows;
            renderer.list_revision = revision;
            renderer.list_is_level = true;
        }
    }
    show_current_layer(renderer);
}

/// Show the level the cursor is on, whole: [`create_list_current_layer`], except that a
/// list that already holds it is kept. Into a search and out of it the rows stay the
/// same, and there can be very many.
pub(crate) fn show_current_layer(renderer: &mut AppRenderer) {
    let at = renderer.current_id.clone();
    if !renderer.search_string.is_empty()
        || renderer.search_in_manual
        || !holds_current_layer(renderer, &at)
    {
        create_list_current_layer(renderer);
        return;
    }
    populate_list_current_layer(renderer, "");
    renderer.error_message.clear();
    if renderer.coordinate.is_general() {
        renderer.coordinate = crate::handlers::rest_coordinate(renderer);
    }
    renderer.sync_list_index_from_current_id();
}

/// Read the labels of these rows of the level from the tree again, in place.
pub(crate) fn relabel(renderer: &mut AppRenderer, rows: &[usize]) {
    let scope = markup_scope(renderer);
    let parent_has_radio = check_parent_has_radio(renderer);
    for &at in rows {
        let Some(i) = crate::meta::row_of(renderer, at).filter(|&i| {
            renderer
                .total_list
                .get(i)
                .is_some_and(|row| row.id.last() == Some(at))
        }) else {
            continue;
        };
        let id = renderer.total_list[i].id.clone();
        let Some(elem) = get_ffon_at_id(&renderer.ffon, &id).and_then(|rows| rows.get(at)) else {
            continue;
        };
        let label = scope.label(&id, elem, parent_has_radio);
        let label = crate::visual::with_box(renderer, at, elem, label);
        renderer.total_list[i].label = label;
    }
}

/// Filter the level the cursor is on by `search_string`, which a key just changed.
pub(crate) fn search_current_layer(renderer: &mut AppRenderer) {
    let search = renderer.search_string.clone();
    let at = renderer.current_id.clone();
    if !renderer.search_in_manual && holds_current_layer(renderer, &at) {
        renderer.error_message.clear();
        // By the whole list: the rows left of the last search are about to go.
        renderer.list_index = at
            .last()
            .and_then(|at| crate::meta::row_of(renderer, at))
            .unwrap_or(0);
        populate_list_current_layer(renderer, &search);
        return;
    }
    create_list_current_layer(renderer);
    // Building the list filters it too, but not that of the manual.
    if search.is_empty() || renderer.filter_query != search {
        populate_list_current_layer(renderer, &search);
    }
}

/// Rebuild `total_list` for `Coordinate::ExtendedSearch`.
///
/// Recursively walks the in-memory FFON tree at `current_id`, collecting all
/// elements with breadcrumb paths, then puts what the provider's own walk has
/// found so far under the folders it is in ([`crate::live_search`]).
pub fn create_list_extended_search(renderer: &mut AppRenderer) {
    rows_changed(renderer);
    renderer.total_list.clear();
    renderer.filtered_list_indices.clear();
    renderer.error_message.clear();
    // Opened from the beginner's manual: its lines are all there is to search.
    if renderer.search_in_manual {
        build_manual_list(renderer);
        return;
    }

    // Recursively walk the in-memory FFON tree.
    let base_id = renderer.current_id.clone();
    let mut scope = markup_scope(renderer);
    scope.trash = crate::trash::here(renderer);
    let ffon = &renderer.ffon;
    let arr = match get_ffon_at_id(ffon, &base_id) {
        Some(a) => a,
        None => return,
    };

    let mut items: Vec<crate::app_state::RenderListItem> = Vec::new();
    collect_items_recursive(arr, &base_id, "", false, &scope, &mut items);
    renderer.total_list = items;
    crate::live_search::add_rows(renderer);
    renderer.list_index = renderer
        .list_index
        .min(renderer.total_list.len().saturating_sub(1));
}

/// Recursively collect all FFON elements with breadcrumb paths.
fn collect_items_recursive(
    arr: &[FfonElement],
    base_id: &sicompass_sdk::ffon::IdArray,
    breadcrumb: &str,
    parent_has_radio: bool,
    scope: &MarkupScope,
    out: &mut Vec<crate::app_state::RenderListItem>,
) {
    for (i, elem) in arr.iter().enumerate() {
        let mut item_id = base_id.clone();
        item_id.set_last(i);
        if scope.hides(&item_id, elem) {
            continue;
        }

        let label = scope.label(&item_id, elem, parent_has_radio);
        // Image elements carry their path in `ext_prefix` — the `data` slot is
        // taken by the breadcrumb — so general-mode search can render the image.
        let ext_prefix = match elem {
            FfonElement::Str(s) if tags::has_image(s) => tags::extract_image(s),
            _ => None,
        };
        out.push(crate::app_state::RenderListItem {
            id: item_id.clone(),
            label,
            data: if breadcrumb.is_empty() {
                None
            } else {
                Some(breadcrumb.to_owned())
            },
            nav_path: None,
            ext_prefix,
        });

        // Recurse into object children
        if let FfonElement::Obj(obj) = elem
            && !obj.children.is_empty()
        {
            let display = if scope.trash {
                crate::provider::element_nav_name(&obj.key)
            } else {
                sicompass_sdk::tags::strip_display(&obj.key)
            };
            let new_bc = if breadcrumb.is_empty() {
                format!("{} > ", display)
            } else {
                format!("{}{} > ", breadcrumb, display)
            };
            let mut child_id = item_id.clone();
            child_id.push(0);
            let child_parent_has_radio = sicompass_sdk::tags::has_radio(&obj.key);
            collect_items_recursive(
                &obj.children,
                &child_id,
                &new_bc,
                child_parent_has_radio,
                scope,
                out,
            );
        }
    }
}

/// Rebuild `total_list` for `Coordinate::Scroll` (and its search sub-modes).
///
/// Recursively flattens the FFON tree at `current_id` into a single list of the
/// current list plus every sublist, in reading order. Each item carries an
/// image path in `data` for image elements (so scroll mode can render images).
/// How deep an item sits is read from its id, see [`scroll_indent_levels`].
pub fn create_list_scroll(renderer: &mut AppRenderer) {
    rows_changed(renderer);
    renderer.total_list.clear();
    renderer.filtered_list_indices.clear();
    renderer.error_message.clear();
    // Opened from the beginner's manual: it is the manual that is read as one page.
    if renderer.manual_scroll {
        build_manual_list(renderer);
        renderer.list_index = renderer
            .manual_index
            .min(renderer.total_list.len().saturating_sub(1));
        return;
    }

    let base_id = renderer.current_id.clone();
    let scope = markup_scope(renderer);
    let arr = match get_ffon_at_id(&renderer.ffon, &base_id) {
        Some(a) => a,
        None => {
            renderer.list_index = 0;
            return;
        }
    };

    let parent_has_radio = check_parent_has_radio(renderer);
    let mut items: Vec<RenderListItem> = Vec::new();
    collect_scroll_items_recursive(arr, &base_id, parent_has_radio, &scope, &mut items);

    // Highlight the element the cursor was on when scroll mode was entered.
    let new_index = items
        .iter()
        .position(|it| it.id == renderer.current_id)
        .unwrap_or(0);

    renderer.total_list = items;
    renderer.list_index = new_index;
}

/// How many levels below the list scroll mode was entered on each item of a
/// scroll list sits: 0 for that list's own items, 1 for their children, and so
/// on. Scroll mode indents each level so a child's dash or arrow starts where
/// its parent's text starts. The first item is always
/// one of the entered list's own, so its depth is the base.
pub fn scroll_indent_levels(items: &[RenderListItem]) -> Vec<usize> {
    let base = items.first().map(|it| it.id.depth()).unwrap_or(0);
    items
        .iter()
        .map(|it| it.id.depth().saturating_sub(base))
        .collect()
}

/// Recursively collect every FFON element from `arr` downward, with the image
/// data for each.
fn collect_scroll_items_recursive(
    arr: &[FfonElement],
    base_id: &IdArray,
    parent_has_radio: bool,
    scope: &MarkupScope,
    out: &mut Vec<RenderListItem>,
) {
    for (i, elem) in arr.iter().enumerate() {
        let mut item_id = base_id.clone();
        item_id.set_last(i);
        if scope.hides(&item_id, elem) {
            continue;
        }

        let label = scope.label(&item_id, elem, parent_has_radio);
        let data = match elem {
            FfonElement::Str(s) if tags::has_image(s) => tags::extract_image(s),
            _ => None,
        };

        out.push(RenderListItem {
            id: item_id.clone(),
            label,
            data,
            nav_path: None,
            ext_prefix: None,
        });

        if let FfonElement::Obj(obj) = elem
            && !obj.children.is_empty()
        {
            let mut child_id = item_id.clone();
            child_id.push(0);
            let child_parent_has_radio = tags::has_radio(&obj.key);
            collect_scroll_items_recursive(
                &obj.children,
                &child_id,
                child_parent_has_radio,
                scope,
                out,
            );
        }
    }
}

/// Whether a file name is hidden by the Ctrl+O open dialog, which lists only
/// `.json` files.
///
/// Single source of truth: `create_list_current_layer` filters the list with
/// it and `handlers::handle_enter_general` validates the selection with it, so
/// the two cannot drift apart.
pub fn open_flow_hides_name(name: &str) -> bool {
    !name.ends_with(".json")
}

/// Element-level form of [`open_flow_hides_name`]. Directories (`Obj`) are
/// always shown, so only `Str` entries — files — are ever hidden.
pub fn open_flow_hides(elem: &FfonElement) -> bool {
    match elem {
        FfonElement::Str(s) => {
            let name = tags::extract_input(s).unwrap_or_else(|| s.clone());
            open_flow_hides_name(&name)
        }
        FfonElement::Obj(_) => false,
    }
}

/// Which rows of the tree are markup: the rows of a provider that said so, and those
/// of an FFON document a `<link>` brought in. Anything else keeps every `<` it has.
pub(crate) struct MarkupScope {
    providers: Vec<bool>,
    documents: Vec<IdArray>,
    /// The rows are what is in the trash, which say more than a name.
    trash: bool,
    /// The meta of a list is left out of it.
    hides_meta: bool,
}

impl MarkupScope {
    /// Whether the row at `id` is markup. Depth 1 is the list of programs, which is
    /// the app's own.
    pub(crate) fn covers(&self, id: &IdArray) -> bool {
        id.depth() > 1
            && (id
                .get(0)
                .and_then(|i| self.providers.get(i))
                .copied()
                .unwrap_or(false)
                || self
                    .documents
                    .iter()
                    .any(|root| crate::style::id_covers(root, id)))
    }

    /// A `<style>` row is no row at all. The list the cursor is on has already lost
    /// its own, but a walk over the levels below meets them. A hidden meta is a row, with
    /// all there is in it, but not one on screen.
    fn hides(&self, id: &IdArray, elem: &FfonElement) -> bool {
        if self.hides_meta && id.last().is_some_and(|at| crate::meta::is_meta(at, elem)) {
            return true;
        }
        matches!(elem, FfonElement::Str(s) if sicompass_sdk::markup::style_sheet(s).is_some())
            && self.covers(id)
    }

    /// The row's text as the rest of the app reads it.
    pub(crate) fn text<'a>(&self, id: &IdArray, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.covers(id) && text.contains('<') {
            sicompass_sdk::markup::plain(text).into()
        } else {
            text.into()
        }
    }

    fn label(&self, id: &IdArray, elem: &FfonElement, parent_has_radio: bool) -> String {
        let raw = element_text(elem);
        if let Some(label) = simple_label(elem, parent_has_radio) {
            return label;
        }
        let targets = if self.covers(id) {
            sicompass_sdk::markup::target_counts(raw)
        } else {
            tags::target_counts(raw)
        };
        with_several_targets_arrow(
            self.label_by_kind(id, elem, parent_has_radio),
            targets.total(),
        )
    }

    fn label_by_kind(&self, id: &IdArray, elem: &FfonElement, parent_has_radio: bool) -> String {
        match elem {
            FfonElement::Str(s) => {
                let label = build_str_label(&self.text(id, s), parent_has_radio);
                if self.covers(id) {
                    with_video_letter(label, s)
                } else {
                    label
                }
            }
            FfonElement::Obj(obj) => {
                let key = self.text(id, &obj.key);
                if is_followed_radio_choice(&key, parent_has_radio) {
                    return build_str_label(&key, true);
                }
                if key == obj.key {
                    return build_obj_label(obj);
                }
                with_video_letter(obj_label(&key, &obj.children), &obj.key)
            }
        }
    }
}

/// Whether a row holds no tag but one `<input>`, with nothing escaped: what a row of a
/// folder looks like. A plain text is one too. A list can hold very many of them, and
/// reading each as markup is most of what building the list costs.
pub(crate) fn is_simple_row(text: &str) -> bool {
    if text.contains('\\') {
        return false;
    }
    let Some(open) = text.find('<') else {
        return true;
    };
    text[open..]
        .strip_prefix("<input>")
        .and_then(|rest| rest.split_once('<'))
        .is_some_and(|(value, close)| {
            !value.is_empty()
                && close
                    .strip_prefix("/input>")
                    .is_some_and(|after| !after.contains('<'))
        })
}

/// The label of a simple row ([`is_simple_row`]), the same as [`build_str_label`] and
/// [`build_obj_label`] make of it.
fn simple_label(elem: &FfonElement, parent_has_radio: bool) -> Option<String> {
    let text = element_text(elem);
    if !is_simple_row(text) {
        return None;
    }
    let sign = if elem.is_obj() { '+' } else { '-' };
    let Some((before, rest)) = text.split_once("<input>") else {
        // A choice of a radio group has a letter of its own.
        return (!parent_has_radio).then(|| format!("{sign} {text}"));
    };
    let (value, after) = rest.split_once("</input>")?;
    // The slot a new row is typed in is only its letter.
    if sign == '-' && after.is_empty() && before.is_empty() && value.trim() == "i" {
        return None;
    }
    Some(format!("{sign}i {before}{value}{after}"))
}

/// The element at `id` in the tree: its text.
pub(crate) fn text_at(ffon: &[FfonElement], id: &IdArray) -> Option<String> {
    text_ref_at(ffon, id).map(str::to_owned)
}

/// [`text_at`] without the copy, for what runs on every row of a list.
pub(crate) fn text_ref_at<'a>(ffon: &'a [FfonElement], id: &IdArray) -> Option<&'a str> {
    let index = id.last()?;
    get_ffon_at_id(ffon, id)?.get(index).map(|e| match e {
        FfonElement::Str(s) => s.as_str(),
        FfonElement::Obj(o) => o.key.as_str(),
    })
}

pub(crate) fn markup_scope(r: &mut AppRenderer) -> MarkupScope {
    let ffon = &r.ffon;
    let documents = r.sheets.live_documents(|id| text_at(ffon, id));
    MarkupScope {
        providers: r.providers.iter().map(|p| p.markup()).collect(),
        documents,
        trash: false,
        hides_meta: !r.meta_shown,
    }
}

/// Work out the current list's styling, and take its `<style>` rows out of the tree:
/// from here on the row number is the element number again, which so much relies on.
fn prepare_list_style(r: &mut AppRenderer) {
    if r.current_id.depth() < 2 {
        let ffon = &r.ffon;
        let root = IdArray::new();
        r.sheets
            .enter_list(&root, false, Vec::new(), |id| text_at(ffon, id));
        r.motion.enter_list(crate::motion::row_hash(&root, ""));
        return;
    }
    let scope = markup_scope(r);
    let here = scope.covers(&r.current_id);
    let mut parent = r.current_id.clone();
    parent.pop();
    let parent_text = text_at(&r.ffon, &parent).unwrap_or_default();
    if here && r.coordinate.base() != Coordinate::Insert {
        let cursor = r.current_id.last().unwrap_or(0);
        let mut css = String::new();
        let mut removed_before = 0;
        if let Some(rows) = crate::provider::get_ffon_at_id_mut(&mut r.ffon, &r.current_id) {
            let mut index = 0;
            rows.retain(|row| {
                let sheet = row.as_str().and_then(sicompass_sdk::markup::style_sheet);
                if let Some(sheet) = sheet {
                    css.push_str(sheet);
                    css.push('\n');
                    if index < cursor {
                        removed_before += 1;
                    }
                }
                index += 1;
                sheet.is_none()
            });
            let last = rows.len().saturating_sub(1);
            r.current_id
                .set_last(cursor.saturating_sub(removed_before).min(last));
        }
        if !css.is_empty() {
            r.sheets.set_scoped(&parent, &parent_text, css);
        }
    }
    // A list takes the classes of the row it belongs to, when that row is markup too.
    let ul_classes = if scope.covers(&parent) {
        let nodes = sicompass_sdk::markup::parse(&without_toggle_tags(&parent_text));
        sicompass_sdk::markup::whole_row_element(&nodes)
            .map(|e| e.classes.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let ffon = &r.ffon;
    r.sheets
        .enter_list(&parent, here, ul_classes, |id| text_at(ffon, id));
    r.motion
        .enter_list(crate::motion::row_hash(&parent, &parent_text));
}

/// Rebuild `total_list` from the FFON tree at `current_id`, and restore
/// `list_index` to the item matching `current_id.last()`.
pub fn create_list_current_layer(renderer: &mut AppRenderer) {
    rows_changed(renderer);
    renderer.total_list.clear();
    renderer.filtered_list_indices.clear();
    renderer.error_message.clear();

    // Keep the at-rest mode name honest. Which of General /
    // SessionFirstCommand applies is a function of the view the active provider
    // is showing, and the cursor can leave or enter a session's level without
    // any handler noticing (Ctrl+Home, a Home double-tap, Ctrl+F into another
    // provider, a tab switch). Every one of those paths ends here, so this is
    // the one place that can repair all of them.
    //
    // Only the at-rest family is touched, so a mode the user deliberately
    // entered — Insert, a search, a palette — is never clobbered.
    if matches!(
        renderer.coordinate,
        Coordinate::General | Coordinate::SessionFirstCommand | Coordinate::Trash
    ) {
        renderer.coordinate = crate::handlers::rest_coordinate(renderer);
    }

    crate::visual::before_list(renderer);

    // `base()`: the colon-command family are relabelled views of General and
    // Command, and the `_` arm below zeroes `list_index` without building
    // anything — so without this a second-layer palette would come up empty.
    match renderer.coordinate.base() {
        // A search opened from the beginner's manual searches the manual's lines.
        Coordinate::SimpleSearch if renderer.search_in_manual => {
            build_manual_list(renderer);
            return;
        }
        Coordinate::General
        | Coordinate::Insert
        | Coordinate::InElement
        | Coordinate::VisualList
        | Coordinate::SimpleSearch => prepare_list_style(renderer),
        Coordinate::ExtendedSearch => {
            create_list_extended_search(renderer);
            return;
        }
        Coordinate::Command => {
            build_command_list(renderer);
            return;
        }
        Coordinate::Meta => {
            build_meta_list(renderer);
            return;
        }
        Coordinate::TimelineView => {
            build_timeline_list(renderer);
            return;
        }
        Coordinate::Manual => {
            build_manual_list(renderer);
            return;
        }
        Coordinate::ConfirmCloseTab => {
            if renderer.coordinate == Coordinate::Confirm {
                build_confirm_list(renderer);
            } else {
                build_confirm_close_tab_list(renderer);
            }
            return;
        }
        Coordinate::TabSwitcher => {
            build_tab_switcher_list(renderer);
            return;
        }
        Coordinate::Paste => {
            build_buffers_list(renderer);
            return;
        }
        Coordinate::Scroll | Coordinate::ScrollSearch => {
            create_list_scroll(renderer);
            return;
        }
        _ => {
            renderer.list_index = 0;
            return;
        }
    }

    let scope = markup_scope(renderer);
    let ffon_slice = match get_ffon_at_id(&renderer.ffon, &renderer.current_id) {
        Some(s) => s,
        None => {
            renderer.list_index = 0;
            return;
        }
    };

    // Check if parent has <radio> tag (for -r prefix on string children)
    let parent_has_radio = check_parent_has_radio(renderer);

    let base_id = renderer.current_id.clone();

    let mut items: Vec<RenderListItem> = Vec::with_capacity(ffon_slice.len());

    let filter_json = renderer.pending_file_browser_open;
    let mut hides_meta = false;

    for (i, elem) in ffon_slice.iter().enumerate() {
        // In the Ctrl+O open flow, hide non-.json files (directories still shown).
        if filter_json && open_flow_hides(elem) {
            continue;
        }
        if scope.hides_meta && crate::meta::is_meta(i, elem) {
            hides_meta = true;
            continue;
        }

        let mut item_id = base_id.clone();
        item_id.set_last(i);

        let label = crate::visual::with_box(
            renderer,
            i,
            elem,
            scope.label(&item_id, elem, parent_has_radio),
        );

        let data = match elem {
            FfonElement::Str(s) if tags::has_image(s) => tags::extract_image(s),
            _ => None,
        };

        items.push(RenderListItem {
            id: item_id,
            label,
            data,
            nav_path: None,
            ext_prefix: None,
        });
    }

    // Restore list_index to the item matching current_id.last().
    let selected_raw = renderer.current_id.last().unwrap_or(0);
    match items
        .iter()
        .position(|item| item.id.last() == Some(selected_raw))
    {
        Some(pos) => renderer.list_index = pos,
        None if filter_json || hides_meta => {
            // The cursor is parked on an entry this rebuild hid (the meta when its list is
            // entered, a file the dialog does not open). Prefer the
            // next visible entry below, else the nearest above. Deliberately
            // direction-agnostic: the arrow handlers own direction (they move
            // `list_index` and derive `current_id` from it, or step over the meta),
            // so this only catches the direction-less entry points: opening the
            // dialog, Right into a list, a provider refresh. If nothing is
            // visible at all, `current_id` stays put and `handle_enter_general`
            // reports the empty folder.
            let pos = items
                .iter()
                .position(|item| item.id.last() > Some(selected_raw))
                .or_else(|| {
                    items
                        .iter()
                        .rposition(|item| item.id.last() < Some(selected_raw))
                })
                .unwrap_or(0);
            renderer.list_index = pos;
            if let Some(raw) = items.get(pos).and_then(|item| item.id.last()) {
                renderer.current_id.set_last(raw);
            }
        }
        // Otherwise `items` is 1:1 with the raw indices, so this
        // only fires when `current_id` is out of range. Leave `current_id`
        // alone — normal navigation owns it.
        None => renderer.list_index = 0,
    }

    renderer.total_list = items;
    renderer.list_is_level = !filter_json;

    // Re-apply any existing search filter
    let search = renderer.search_string.clone();
    if !search.is_empty() {
        populate_list_current_layer(renderer, &search);
    }
    crate::in_element::after_list_rebuild(renderer);
}

/// Filter `total_list` by `search_string` using fuzzy matching and store
/// matching indices (sorted by score) in `filtered_list_indices`.
/// Matched character positions are stored in `fuzzy_match_positions`, those of the
/// first rows: [`match_positions`] has them for every row.
/// Passing an empty string clears the filter.
///
/// Pattern syntax (fzf-compatible, via `nucleo`'s `Pattern::parse`):
///
/// | Token   | Meaning                                                |
/// |---------|--------------------------------------------------------|
/// | `^foo`  | anchored prefix — match must start with `foo`          |
/// | `foo$`  | anchored suffix — match must end with `foo`            |
/// | `'foo`  | exact substring (skip fuzzy scoring)                   |
/// | `!foo`  | negation — exclude items containing `foo`              |
/// | `a\|b`  | OR — match items containing `a` or `b`                 |
/// | `a b`   | AND — both `a` and `b` must match (terms separated)    |
/// | `\$`    | literal `$` (escape any operator with `\`)             |
///
/// As a result, characters `^ $ ' ! | \` and space are interpreted as
/// operators rather than literal text. To search for them literally, escape
/// with `\` (e.g. `\$` for a literal dollar sign).
///
/// Highlight positions cover *every* occurrence of each plain or `'exact` term
/// in a row, not just the one alignment `nucleo` scores. The anchored forms
/// (`^foo`, `foo$`, `^foo$`) keep a single highlight, since "here and nowhere
/// else" is what they assert, and a term that only matched fuzzily keeps
/// `nucleo`'s scattered alignment.
pub fn populate_list_current_layer(renderer: &mut AppRenderer, search: &str) {
    renderer.filter_revision += 1;
    let before = std::mem::take(&mut renderer.filter_query);
    let mut kept = std::mem::take(&mut renderer.filtered_list_indices);
    renderer.fuzzy_match_positions.clear();

    if search.is_empty() {
        return;
    }

    // A launcher is a list of buttons: with the `-b ` prefix in the haystack,
    // typing "b" matched every row. There, only the text after the prefix is
    // searched, and the highlights are moved back to where they sit in the
    // full label.
    // In visual mode every row has a box, so "c" would match them all too.
    let strip_prefix = renderer.launcher_mode || renderer.visual.is_some();
    // A row without the letters so far has no use for one more: only the rows that are
    // left are looked at again.
    let among = narrows(&before, search).then(|| {
        kept.sort_unstable();
        kept
    });
    let mut scored = fuzzy_scores(&renderer.total_list, among.as_deref(), search, strip_prefix);

    // Sort by score descending; preserve original order for equal scores
    scored.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

    renderer.filtered_list_indices = scored.into_iter().map(|(i, _)| i).collect();
    renderer.fuzzy_match_positions = fuzzy_rank(
        renderer
            .filtered_list_indices
            .iter()
            .take(HIGHLIGHTED_AT_ONCE)
            .map(|&i| (i, renderer.total_list[i].label.as_str())),
        search,
        strip_prefix,
    )
    .into_iter()
    .map(|(_, _, positions)| positions)
    .collect();
    search.clone_into(&mut renderer.filter_query);

    // Clamp list_index into the filtered range
    let active_len = renderer.filtered_list_indices.len();
    if renderer.list_index >= active_len {
        renderer.list_index = active_len.saturating_sub(1);
    }
}

/// How many of the rows a search found have what to highlight worked out with it. The
/// rows after them wait until they are drawn ([`match_positions`]).
const HIGHLIGHTED_AT_ONCE: usize = 200;

/// The characters to highlight in row `i` of the filtered list, none when it is not
/// filtered: the last filter's positions can still be there.
pub(crate) fn match_positions(r: &AppRenderer, i: usize) -> Vec<u32> {
    if r.filtered_list_indices.is_empty() {
        return Vec::new();
    }
    if let Some(positions) = r.fuzzy_match_positions.get(i) {
        return positions.clone();
    }
    r.filtered_list_indices
        .get(i)
        .and_then(|&raw| r.total_list.get(raw))
        .filter(|_| !r.filter_query.is_empty())
        .and_then(|item| {
            fuzzy_rank(
                std::iter::once((0, item.label.as_str())),
                &r.filter_query,
                r.launcher_mode || r.visual.is_some(),
            )
            .pop()
        })
        .map(|(_, _, positions)| positions)
        .unwrap_or_default()
}

/// Whether every row `search` matches is one `before` matched too: `search` is `before`
/// with more letters after it, and neither has an operator (`!a` matches more with more
/// letters) nor a letter that Unicode folds in some way of its own.
fn narrows(before: &str, search: &str) -> bool {
    !before.is_empty()
        && search.starts_with(before)
        && search.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The rows of `rows` that `search` matches, with their scores, in the order of the
/// list: all of them, or only those `among`. A long list is shared out over the cores.
fn fuzzy_scores(
    rows: &[RenderListItem],
    among: Option<&[usize]>,
    search: &str,
    strip_prefix: bool,
) -> Vec<(usize, u32)> {
    /// The fewest rows worth a thread of their own.
    const SHARE: usize = 2000;
    let pattern = Pattern::parse(search, CaseMatching::Ignore, Normalization::Smart);
    let count = among.map_or(rows.len(), <[usize]>::len);
    let score = |range: std::ops::Range<usize>| -> Vec<(usize, u32)> {
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut chars: Vec<char> = Vec::new();
        range
            .map(|n| among.map_or(n, |among| among[n]))
            .filter_map(|i| {
                let label = rows.get(i)?.label.as_str();
                let text = if strip_prefix {
                    split_row_prefix(label).0
                } else {
                    label
                };
                let haystack = Utf32Str::new(text, &mut chars);
                Some((i, pattern.score(haystack, &mut matcher)?))
            })
            .collect()
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(count / SHARE);
    if threads < 2 {
        return score(0..count);
    }
    let share = count.div_ceil(threads);
    let score = &score;
    std::thread::scope(|scope| {
        let parts: Vec<_> = (0..threads)
            .map(|t| scope.spawn(move || score(t * share..((t + 1) * share).min(count))))
            .collect();
        parts
            .into_iter()
            .flat_map(|part| {
                part.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// The rows of `rows` (index, label) that `search` matches, each with its score
/// and the positions to highlight, in the order given. The highlights of
/// [`populate_list_current_layer`], and the scoring of [`filter_compose`], which ranks
/// two kinds of row against two different texts.
fn fuzzy_rank<'a>(
    rows: impl Iterator<Item = (usize, &'a str)>,
    search: &str,
    strip_prefix: bool,
) -> Vec<(usize, u32, Vec<u32>)> {
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::parse(search, CaseMatching::Ignore, Normalization::Smart);

    // `Pattern::indices` reports one alignment per atom, so on its own only the
    // first hit in a row is ever marked. Collect the needles we may legitimately
    // re-scan for, so the loop below can mark the rest.
    //
    // Both filters are load-bearing. Negative atoms contribute no indices at all
    // (they only veto rows), and the anchored kinds mean "here and nowhere
    // else", so for those `nucleo`'s single run already is the whole answer.
    // Neither guard alone closes the hole: `!err` is rewritten to a negated
    // `Substring`, so no surviving row can contain it, but `!^err` stays a
    // negated `Prefix` and a row reading "the error" does survive it — and must
    // not light up its "err".
    //
    // `Atom::parse` has already stripped the operator characters and case-folded
    // these needles, so they are comparable against a folded haystack as-is.
    let literal_needles: Vec<Vec<char>> = pattern
        .atoms
        .iter()
        .filter(|a| !a.negative && matches!(a.kind, AtomKind::Fuzzy | AtomKind::Substring))
        .map(|a| a.needle_text().chars().collect())
        .collect();

    let mut scored: Vec<(usize, u32, Vec<u32>)> = Vec::new();
    let mut char_buf: Vec<char> = Vec::new();
    let mut indices_buf: Vec<u32> = Vec::new();

    for (i, label) in rows {
        char_buf.clear();
        let (text, offset) = if strip_prefix {
            split_row_prefix(label)
        } else {
            (label, 0)
        };
        // NOTE: with `nucleo`'s `unicode-segmentation` feature these positions
        // index graphemes, not codepoints, for a non-ASCII label, while `view`
        // consumes them as codepoint indices. That mismatch predates this code;
        // scanning in the same space below at least keeps every position in one
        // convention rather than mixing two in a single `Vec`.
        let haystack = Utf32Str::new(text, &mut char_buf);
        indices_buf.clear();
        if let Some(score) = pattern.indices(haystack, &mut matcher, &mut indices_buf) {
            // Union rather than replacement: an atom that only matched
            // non-contiguously ("dcmt" against "document") has no literal
            // occurrence to find, and `nucleo`'s alignment is the only sensible
            // answer there. Adding to it can never lose a highlight.
            for needle in &literal_needles {
                push_literal_occurrences(haystack, needle, &mut indices_buf);
            }
            indices_buf.sort_unstable();
            // Overlapping hits and two atoms covering the same character both
            // produce duplicates, and `render_with_highlights` binary-searches
            // these positions, so sorted-and-unique is a precondition.
            indices_buf.dedup();
            if offset > 0 {
                for p in indices_buf.iter_mut() {
                    *p += offset;
                }
            }
            scored.push((i, score, indices_buf.clone()));
        }
    }
    scored
}

/// The span of the word the caret is in or at the end of, in `buf`: the run of
/// non-whitespace around `caret` (a byte offset). Empty, at the caret, when the
/// caret stands between two spaces or after a space.
pub(crate) fn word_span_at(buf: &str, caret: usize) -> std::ops::Range<usize> {
    let caret = caret.min(buf.len());
    let caret = (0..=caret)
        .rev()
        .find(|&i| buf.is_char_boundary(i))
        .unwrap_or(0);
    let start = buf[..caret]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let end = buf[caret..]
        .char_indices()
        .find(|(_, c)| c.is_whitespace())
        .map(|(i, _)| caret + i)
        .unwrap_or(buf.len());
    start..end
}

/// Filter second command mode's rows (see [`CommandPhase::Compose`]): the words
/// that start with the word at the caret, then the lines that match the whole
/// line, words first.
///
/// A word is completed, so it has to start with what was typed (`ls` finds `ls`
/// and `lsof`, `/rev` and `rev` find `/review`), the way a shell completes. A
/// loose match would offer `hostid` for the `hi` of `echo hi`, and Enter takes
/// the highlighted row. A line is matched loosely, like a search.
///
/// With nothing written every row shows. Once something is, a word row shows
/// only while there is a word at the caret to complete, so after a space only
/// the lines that match are left. Nothing matching leaves `filtered_list_indices`
/// empty over a line that is not, which `search_found_nothing` reads as no
/// matches. The highlighted row goes back to the top, since the rows changed.
pub fn filter_compose(renderer: &mut AppRenderer) {
    rows_changed(renderer);
    renderer.filtered_list_indices.clear();
    renderer.fuzzy_match_positions.clear();
    renderer.list_index = 0;
    let line = renderer.input_buffer.clone();
    if line.is_empty() {
        return;
    }
    let word = &line[word_span_at(&line, renderer.cursor_position)];
    let n_words = renderer.compose.words.len();
    let labels: Vec<&str> = renderer
        .total_list
        .iter()
        .map(|it| it.label.as_str())
        .collect();
    let n_words = n_words.min(labels.len());
    let mut scored: Vec<(usize, u32, Vec<u32>)> = if word.is_empty() {
        Vec::new()
    } else {
        let word = word.to_lowercase();
        renderer.total_list[..n_words]
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let data = item
                    .nav_path
                    .as_deref()
                    .unwrap_or(&item.label)
                    .to_lowercase();
                // `rev` finds `/review` too: what leads a word up to its first
                // letter or digit is its kind, not part of its name.
                let bare = data.trim_start_matches(|c: char| !c.is_alphanumeric());
                let hit = data.starts_with(&word) || bare.starts_with(&word);
                if !hit {
                    return None;
                }
                // Highlight the typed letters where they sit in the label.
                let label = item.label.to_lowercase();
                let at = label.find(&word).unwrap_or(0);
                let start = label[..at].chars().count() as u32;
                let len = word.chars().count() as u32;
                Some((i, 0, (start..start + len).collect()))
            })
            .collect()
    };
    let mut lines = fuzzy_rank(
        (n_words..labels.len()).zip(labels[n_words..].iter().copied()),
        &line,
        false,
    );
    lines.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.extend(lines);
    renderer.filtered_list_indices = scored.iter().map(|(i, _, _)| *i).collect();
    renderer.fuzzy_match_positions = scored.into_iter().map(|(_, _, pos)| pos).collect();
}

/// Filter Command mode's list by what is written: [`filter_compose`] for a line
/// being written, the whole buffer as a fuzzy filter for every other palette.
pub fn refilter_command(renderer: &mut AppRenderer) {
    if renderer.current_command == CommandPhase::Compose {
        filter_compose(renderer);
    } else {
        let filter = renderer.input_buffer.clone();
        populate_list_current_layer(renderer, &filter);
    }
}

/// Split a row label into its text and the length of the kind prefix in front
/// of it (`-b `, `+ `, `-rc `...), counted in characters.
///
/// Every prefix `build_str_label` and `build_obj_label` emit is ASCII, so the
/// character count is also its length in `nucleo`'s index space. A label with
/// no such prefix (the bare `i` placeholder) comes back whole.
fn split_row_prefix(label: &str) -> (&str, u32) {
    match label.split_once(' ') {
        Some((prefix, rest)) if prefix.starts_with(['-', '+']) && prefix.is_ascii() => {
            (rest, prefix.len() as u32 + 1)
        }
        _ => (label, 0),
    }
}

/// Append the position of every occurrence of `needle` in `haystack` to `out`.
///
/// `nucleo` answers a different question than a highlight needs: `Atom::indices`
/// reports the single best-scoring alignment per atom, so a row reading "the
/// errno error handler" searched for "err" lights up "errno" and nothing else.
/// This walks the haystack and marks them all.
///
/// The scan runs in `nucleo`'s own index space — `Utf32Str` positions, which is
/// what `fuzzy_match_positions` already holds — so the result merges into
/// `indices_buf` with no conversion, and no conversion bug is possible.
/// `needle` must already be case-folded, which `Atom::parse` does for us under
/// `CaseMatching::Ignore`; haystack characters are folded with the same simple
/// fold on the way past, so neither side needs a lower-cased copy.
///
/// Overlapping occurrences are all reported ("aa" in "aaa" marks all three
/// characters): a highlight cares about the union, not about a count.
fn push_literal_occurrences(haystack: Utf32Str<'_>, needle: &[char], out: &mut Vec<u32>) {
    // `Utf32Str::get` re-matches the variant per character and lives in another
    // crate without `#[inline]`, and the release profile sets no LTO — so pull
    // the codepoints out once and let this monomorphise into two tight loops.
    match haystack {
        Utf32Str::Ascii(bytes) => scan_occurrences(bytes, |&b| b as char, needle, out),
        Utf32Str::Unicode(chars) => scan_occurrences(chars, |&c| c, needle, out),
    }
}

/// Naive all-occurrences scan over a presegmented haystack. Split out from
/// `push_literal_occurrences` only so the ASCII and Unicode halves of a
/// `Utf32Str` share one body.
fn scan_occurrences<T>(
    hay: &[T],
    as_char: impl Fn(&T) -> char,
    needle: &[char],
    out: &mut Vec<u32>,
) {
    if needle.is_empty() || needle.len() > hay.len() {
        return;
    }
    for start in 0..=hay.len() - needle.len() {
        let hit = hay[start..start + needle.len()]
            .iter()
            .zip(needle)
            .all(|(h, &n)| fold_char(as_char(h)) == n);
        if hit {
            out.extend(start as u32..(start + needle.len()) as u32);
        }
    }
}

/// `nucleo`'s simple case fold, with the ASCII shortcut it takes internally.
///
/// `chars::to_lower_case` binary-searches a fold table for every character,
/// including the ASCII ones that make up virtually every list label. That table
/// maps `A-Z` to `a-z`, so the shortcut is not merely cheaper, it is the same
/// answer. Folding with `nucleo`'s own function (rather than
/// `char::to_lowercase`, which is a full fold and can expand one character into
/// several) keeps this scan agreeing with the matcher by construction.
#[inline]
fn fold_char(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        to_lower_case(c)
    }
}

// ---------------------------------------------------------------------------
// Label building
// ---------------------------------------------------------------------------

/// Display text for a string carrying a `<password>` tag: the surrounding
/// label (prefix/suffix) is kept, only the secret value is masked to one
/// asterisk per character. e.g. `"API key: <password>s3cr3t</password>"` →
/// `"API key: ******"`.
fn masked_password_display(s: &str) -> String {
    let value = tags::extract_password(s).unwrap_or_default();
    let masked_tag = tags::format_password(&tags::mask_password(&value));
    let orig_tag = tags::format_password(&value);
    let masked_full = s.replacen(&orig_tag, &masked_tag, 1);
    tags::strip_display(&masked_full)
}

fn build_label_for_element(elem: &FfonElement, parent_has_radio: bool) -> String {
    match elem {
        FfonElement::Str(s) => build_str_label(s, parent_has_radio),
        FfonElement::Obj(obj) if is_followed_radio_choice(&obj.key, parent_has_radio) => {
            build_str_label(&obj.key, true)
        }
        FfonElement::Obj(obj) => build_obj_label(obj),
    }
}

/// A radio choice holds no rows, except the page of a link in it that was followed,
/// which made it an `Obj`. It is still a choice, and a dash like any link.
fn is_followed_radio_choice(key: &str, parent_has_radio: bool) -> bool {
    parent_has_radio && tags::has_link(key)
}

/// `text` with `tag` swapped for `with`, once. A tag with a backslash before it is
/// text, and is skipped.
pub(crate) fn replace_tag(text: &str, tag: &str, with: &str) -> String {
    let mut from = 0;
    while let Some(found) = text[from..].find(tag) {
        let at = from + found;
        if !text[..at].ends_with('\\') {
            return format!("{}{with}{}", &text[..at], &text[at + tag.len()..]);
        }
        from = at + tag.len();
    }
    text.to_owned()
}

/// A row without the tags that make it a checkbox or a radio choice. They are not
/// markup, so reading the row as markup would keep them as text: on screen in a row of
/// boxes, in a link's name, and counted in where every style run starts.
pub(crate) fn without_toggle_tags(row: &str) -> std::borrow::Cow<'_, str> {
    // Nor is the mark of a meta row.
    if tags::has_meta(row) {
        return tags::strip_display(row).into();
    }
    if !row.contains("<checkbox") && !row.contains("<checked>") {
        return row.into();
    }
    let mut row = row.to_owned();
    if tags::has_checkbox_checked(&row) || tags::has_checkbox(&row) {
        row = replace_tag(&row, "<checkbox checked>", "");
        row = replace_tag(&row, "<checkbox>", "");
        row = replace_tag(&row, "</checkbox>", "");
    }
    if tags::has_checked(&row) {
        row = replace_tag(&row, "<checked>", "");
        row = replace_tag(&row, "</checked>", "");
    }
    row.into()
}

/// What a checkbox or a radio choice holds, in the letters the other rows use.
fn held_letters(row: &str) -> String {
    let counts = tags::target_counts(row);
    [
        (counts.images, 'p'),
        (counts.links, 'l'),
        (counts.buttons, 'b'),
        (counts.videos, 'v'),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(_, letter)| letter)
    .collect()
}

/// The letters behind a checkbox's or a radio choice's own: what the row holds.
const HELD_LETTERS: &str = "plbv";

/// A checkbox's or a radio choice's prefix, with or without letters for what it holds:
/// `-c`, `+cc`, `-rcl`. In visual mode a row is an input with a checkbox: `-ic`, `+icc`,
/// and `+dic` or `+fic` for the editor's folders and files. Those are only what the label
/// holds, because `-ci` is the editor's line and has no box: the user sees and hears them
/// with the `i` last ([`letters_shown`]).
pub(crate) fn is_toggle_prefix(prefix: &str) -> bool {
    let holds = |rest: &str| rest.chars().all(|c| HELD_LETTERS.contains(c));
    ["-cc", "-c", "+cc", "+c", "-rc", "-r"]
        .iter()
        .any(|toggle| prefix.strip_prefix(toggle).is_some_and(holds))
        || checked_input(prefix).is_some()
}

/// Whether the box of an input in visual mode is checked, or `None` when `prefix` is
/// not that of one.
pub(crate) fn checked_input(prefix: &str) -> Option<bool> {
    let letters = prefix.strip_prefix(['-', '+'])?;
    let letters = letters.strip_prefix(['d', 'f']).unwrap_or(letters);
    let boxed = letters.strip_prefix("ic")?;
    let (checked, held) = match boxed.strip_prefix('c') {
        Some(held) => (true, held),
        None => (false, boxed),
    };
    held.chars()
        .all(|c| HELD_LETTERS.contains(c))
        .then_some(checked)
}

/// The letters of a prefix, without its sign, as they are drawn and spoken: as they are,
/// but for an input in visual mode with the `i` after the last `c`. `-ic` shows `ci`,
/// `+dicc` shows `dcci`.
pub(crate) fn letters_shown(prefix: &str) -> std::borrow::Cow<'_, str> {
    let letters = prefix.strip_prefix(['-', '+']).unwrap_or(prefix);
    match checked_input(prefix.trim_end_matches(' ')) {
        Some(true) => letters.replacen("icc", "cci", 1).into(),
        Some(false) => letters.replacen("ic", "ci", 1).into(),
        None => letters.into(),
    }
}

/// `label` with a checkbox behind the `i` that says the row can be edited, which every
/// row with a box can: `-i a` is `-ic a` or `-icc a`. The editor's folders and files
/// keep the letter that tells them apart (`+di a` is `+dic a`), and its lines, which
/// are `-ci`, are inputs like any other.
pub(crate) fn boxed(label: &str, checked: bool) -> String {
    let (prefix, text) = label.split_once(' ').unwrap_or((label, ""));
    let sign = if prefix.starts_with('+') { '+' } else { '-' };
    let letters = |of: &str| -> String { prefix.chars().filter(|c| of.contains(*c)).collect() };
    let (kind, held) = (letters("df"), letters(HELD_LETTERS));
    let checked = if checked { "cc" } else { "c" };
    format!("{sign}{kind}i{checked}{held} {text}")
}

/// The number the list prefix of `item` shows, if it is a line of a file and the user
/// asked for numbers. `at` is the row's place in the list on screen.
///
/// Worked out when it is drawn or spoken, not stored in the label: a relative number
/// changes with every move of the cursor, a search should not find it, and it is drawn in
/// a column of its own so the numbers line up whatever the letters before them say.
pub(crate) fn shown_line_number(
    r: &AppRenderer,
    item: &RenderListItem,
    at: usize,
) -> Option<usize> {
    let line = line_of_row(r, item)?;
    Some(if is_relative(r) && at != r.list_index {
        at.abs_diff(r.list_index)
    } else {
        line
    })
}

/// Whether the rows show how far they are from the cursor. In a search the rows are not
/// next to each other, so a distance would mean nothing.
pub(crate) fn is_relative(r: &AppRenderer) -> bool {
    r.line_numbers == crate::app_state::LineNumbers::Relative && r.filtered_list_indices.is_empty()
}

/// The line of the file `item` is, counted from 1, if the user asked for numbers.
pub(crate) fn line_of_row(r: &AppRenderer, item: &RenderListItem) -> Option<usize> {
    use crate::app_state::LineNumbers;
    if r.line_numbers == LineNumbers::None
        || !(item.label.starts_with("-ci ") || item.label.starts_with("+ci ") || r.visual.is_some())
        || r.coordinate.base() == Coordinate::ExtendedSearch
    {
        return None;
    }
    // The setting is the text editor's: another editor's lines go unnumbered.
    let provider = r
        .current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.name());
    if provider.is_some_and(|name| name != crate::app_state::LINE_NUMBERS_PROVIDER) {
        return None;
    }
    let row = text_ref_at(&r.ffon, &item.id)?;
    let inner = tags::extract_input(row)?;
    let line = tags::extract_src(&inner)
        .map(|(line, _)| line)
        .or_else(|| tags::extract_src_insert(&inner))?;
    Some(line + 1)
}

/// The text of a row, whether or not it has rows under it.
pub(crate) fn element_text(elem: &FfonElement) -> &str {
    match elem {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => &o.key,
    }
}

/// The name of the choice a radio group has picked, for showing beside the group.
pub(crate) fn checked_choice(children: &[FfonElement]) -> Option<String> {
    children
        .iter()
        .map(element_text)
        .find(|text| tags::has_checked(text))
        .map(tags::strip_display)
}

/// A row of markup holding a video says so in its prefix, the way `p` says a picture:
/// `-v`, or `-pv` when it holds both, and `+v` for a row with a page under it. Only markup can hold a video, so this reads the
/// row as written. Other letters win (`-b`, `-i`): they say what Enter or `i` does.
fn with_video_letter(label: String, row: &str) -> String {
    if !row.contains("<video")
        || !sicompass_sdk::markup::targets(row)
            .iter()
            .any(|t| t.kind == tags::TargetKind::Video)
    {
        return label;
    }
    match label.split_once(' ') {
        Some((prefix, rest)) if is_toggle_prefix(prefix) => format!("{prefix}v {rest}"),
        Some(("-", rest)) => format!("-v {rest}"),
        Some(("-p", rest)) => format!("-pv {rest}"),
        Some(("-l", rest)) => format!("-lv {rest}"),
        Some(("+", rest)) => format!("+v {rest}"),
        None if label == "-" => "-v".to_owned(),
        None if label == "-p" => "-pv".to_owned(),
        None if label == "-l" => "-lv".to_owned(),
        _ => label,
    }
}

/// A row with several targets is entered with Right, into element mode, so its
/// prefix is an arrow right: `+l`, `+pv`, `+b`. A checkbox or a radio choice keeps
/// its dash, because it is never entered.
fn with_several_targets_arrow(label: String, targets: usize) -> String {
    if targets < 2 {
        return label;
    }
    let prefix = label.split(' ').next().unwrap_or_default();
    if !prefix.starts_with('-') || is_toggle_prefix(prefix) || prefix == "-ci" {
        return label;
    }
    format!("+{}", &label[1..])
}

pub(crate) fn build_str_label(s: &str, parent_has_radio: bool) -> String {
    // Strip <one-opt> / <many-opt> first
    let stripped_opt;
    let s: &str = if tags::has_one_opt(s) {
        stripped_opt = tags::strip_one_opt(s).to_owned();
        &stripped_opt
    } else if tags::has_many_opt(s) {
        stripped_opt = tags::strip_many_opt(s).to_owned();
        &stripped_opt
    } else {
        stripped_opt = String::new();
        s
    };
    let _ = stripped_opt; // suppress unused warning

    // Editor file-content placeholder (`"ci <input></input>"`) renders as the
    // bare label `"ci"` — parallel to how I_PLACEHOLDER renders as `"i"`.
    if sicompass_sdk::placeholders::is_ci_placeholder(s) {
        return "ci".to_owned();
    }

    // Editor file-content Str — Str inside <input> with a <src=N> annotation
    // (only the editor emits these). Render as `-ci <text>`.
    if let Some(inner) = tags::extract_input(s)
        && tags::has_src(&inner)
    {
        return format!("-ci {}", tags::strip_display(s));
    }

    // A checkbox or a radio choice says so whatever else it holds, because that is
    // what Enter does on it, and then says what it holds, for `i` and `a`.
    let toggle = if tags::has_checkbox_checked(s) {
        Some("-cc")
    } else if tags::has_checkbox(s) {
        Some("-c")
    } else if tags::has_checked(s) {
        Some("-rc")
    } else if parent_has_radio && !tags::has_input(s) && !tags::has_password(s) {
        Some("-r")
    } else {
        None
    };
    if let Some(toggle) = toggle {
        return format!("{toggle}{} {}", held_letters(s), tags::strip_display(s));
    }

    let (prefix, content): (&str, String) = if tags::has_image(s) {
        ("-p", tags::strip_display(s))
    } else if tags::has_button(s) {
        ("-b", tags::strip_display(s))
    } else if tags::has_password(s) {
        // Password field: same `-i` editable prefix as <input> (so the i-edit
        // flow and spoken prefix word match), but the value is masked here so
        // neither the rendered list nor the screen-reader label leaks it.
        ("-i", masked_password_display(s))
    } else if tags::has_input(s) {
        let content = tags::strip_display(s);
        if content.trim() == "i" {
            return "i".to_owned();
        }
        ("-i", content)
    } else if tags::has_link(s) {
        // A row holding a link, like `+l` for a link that has a page under it. Other
        // letters win: they say what Enter or `i` does on the row.
        ("-l", tags::strip_display(s))
    } else {
        ("-", tags::strip_display(s))
    };

    format!("{prefix} {content}")
}

fn build_obj_label(obj: &FfonObject) -> String {
    obj_label(&obj.key, &obj.children)
}

/// [`build_obj_label`] for a key read as markup. The children only say which choice of a
/// radio group is made.
fn obj_label(raw_key: &str, children: &[FfonElement]) -> String {
    // Strip <one-opt> / <many-opt> first
    let stripped_opt;
    let key: &str = if tags::has_one_opt(raw_key) {
        stripped_opt = tags::strip_one_opt(raw_key).to_owned();
        &stripped_opt
    } else if tags::has_many_opt(raw_key) {
        stripped_opt = tags::strip_many_opt(raw_key).to_owned();
        &stripped_opt
    } else {
        stripped_opt = String::new();
        raw_key
    };
    let _ = stripped_opt;

    // Editor file-content Obj — Obj key wrapped in <input> with a <src=N>
    // annotation (only the editor emits these). Render as `+ci <text>`.
    if let Some(inner) = tags::extract_input(key)
        && tags::has_src(&inner)
    {
        return format!("+ci {}", tags::strip_display(key));
    }
    // Editor directory-view dir entry: `<dir><input>name</input>` → `+di name`.
    if tags::has_dir(key) {
        return format!("+di {}", tags::strip_display(key));
    }
    // Editor directory-view file entry: `<file><input>name</input>` → `+fi name`.
    if tags::has_file(key) {
        return format!("+fi {}", tags::strip_display(key));
    }

    if tags::has_checkbox_checked(key) || tags::has_checkbox(key) {
        // A link is never opened with Right, so a checkbox with one has a dash too.
        let sign = if tags::has_link(key) { '-' } else { '+' };
        let box_letters = if tags::has_checkbox_checked(key) {
            "cc"
        } else {
            "c"
        };
        return format!(
            "{sign}{box_letters}{} {}",
            held_letters(key),
            tags::strip_display(key)
        );
    } else if tags::has_link(key) {
        // A link is followed with Enter, never opened with Right, so it is a dash like a
        // row of links: `-l`, whether or not it has a page under it.
        return format!("-l {}", tags::strip_display(key));
    } else if tags::has_radio(key) {
        let group = tags::extract_radio(key).unwrap_or_else(|| tags::strip_display(key));
        let state = checked_choice(children).unwrap_or_default();
        return format!("+R {group} [{state}]");
    } else if tags::has_password(key) {
        return format!("+i {}", masked_password_display(key));
    } else if tags::has_input(key) {
        return format!("+i {}", tags::strip_display(key));
    }

    format!("+ {}", tags::strip_display(key))
}

// ---------------------------------------------------------------------------
// Helper: check if the parent element has a <radio> tag
// ---------------------------------------------------------------------------

fn check_parent_has_radio(renderer: &AppRenderer) -> bool {
    if renderer.current_id.depth() < 2 {
        return false;
    }
    // The parent is the element we navigated into to reach the current level.
    // Its id is current_id with the last component removed.
    let mut parent_id = renderer.current_id.clone();
    let _last = parent_id.pop(); // now parent_id points to the parent's siblings

    if let Some(arr) = get_ffon_at_id(&renderer.ffon, &parent_id) {
        let idx = parent_id.last().unwrap_or(0);
        if let Some(FfonElement::Obj(obj)) = arr.get(idx) {
            return tags::has_radio(&obj.key);
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Command mode list building
// ---------------------------------------------------------------------------

/// The text of the parent line above the list: the name of the element the list
/// belongs to, empty at the top level. Drawn after the back arrow, and spoken
/// when a list is entered.
///
/// At depth 2 (just inside a provider) the parent is always the provider's root
/// Obj, whose key is unconditionally `display_name()`. For providers that pin
/// their root key (`stable_root_key=true`, e.g. editor) that key never changes as
/// the user navigates within the provider, so deriving the label from the active
/// provider's `current_path()` basename gives a label that follows the list.
/// Every provider that can be at depth 2 with a non-root path is a filesystem one;
/// a non-filesystem provider at depth 2 is by invariant at `"/"` (see
/// `rebuild_and_clamp` and `sync_inmemory_provider_path_to_cursor`), so `at_root()`
/// short-circuits the override and the label stays the provider's name.
///
/// A session view replaces the folder listing's level *in place*, so the element
/// one level up is the folder the session runs in, not the session. That is right
/// for the folder listing and for the session list, and wrong for a transcript:
/// the line should name the session you are inside. The FFON cannot say it, so the
/// app remembers it at the two moments it knows: the row Right was pressed on, and
/// the prompt a new session was started with. Cleared on every way back out, so a
/// stale name cannot outlive the session it described.
pub fn parent_line_text(r: &AppRenderer) -> String {
    if r.current_id.depth() <= r.top_depth() {
        return String::new();
    }
    if let Some(label) = r
        .session_view_parent_label
        .as_deref()
        .filter(|l| !l.is_empty())
        && crate::handlers::in_session_view(r)
    {
        return label.to_owned();
    }
    if r.current_id.depth() == 2
        && let Some(p) = r.current_id.get(0).and_then(|i| r.providers.get(i))
        && !p.at_root()
        && let Some(name) = std::path::Path::new(p.current_path())
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
    {
        return name.to_owned();
    }
    let mut parent_id = r.current_id.clone();
    parent_id.pop();
    let raw = text_at(&r.ffon, &parent_id).unwrap_or_default();
    // Whether a row holds markup was settled when its list was built.
    if r.sheets.markup_here() {
        tags::strip_display(&sicompass_sdk::markup::plain(&raw))
    } else {
        tags::strip_display(&raw)
    }
}

/// The row the cursor is on and the nearest ones above it, kept across a refresh of the
/// list, so the cursor can follow a row that was replaced by another.
///
/// A program the Store installs is the case: its button becomes "Working on it", and that
/// becomes the uninstall button, under a new first line that says what happened. By its
/// number the cursor would then be one row above the button it was on.
pub(crate) struct CursorRow {
    id: IdArray,
    label: String,
    /// Nearest first.
    above: Vec<String>,
    index: usize,
}

impl CursorRow {
    /// How far up a row that stayed is looked for. A long, busy list (a terminal) is
    /// refreshed often, and the row right above is nearly always still there.
    const LOOK_ABOVE: usize = 32;

    /// `None` while the list is filtered: its rows are not all on screen.
    pub(crate) fn of(r: &AppRenderer) -> Option<Self> {
        if !r.filtered_list_indices.is_empty() {
            return None;
        }
        let index = r.list_index;
        Some(CursorRow {
            id: r.current_id.clone(),
            label: r.total_list.get(index)?.label.clone(),
            above: r.total_list[..index]
                .iter()
                .rev()
                .take(Self::LOOK_ABOVE)
                .map(|it| it.label.clone())
                .collect(),
            index,
        })
    }

    /// When the row is gone, put the cursor on the one that stands in its place: as far
    /// below the nearest row above it that is still there as it was. That is the row with
    /// the same number, unless rows came or went above it. Nothing happens when the row is
    /// still there, or when whoever refreshed the list moved the cursor.
    pub(crate) fn follow(self, r: &mut AppRenderer) {
        if r.current_id != self.id
            || !r.filtered_list_indices.is_empty()
            || r.total_list.iter().any(|it| it.label == self.label)
        {
            return;
        }
        for (i, label) in self.above.iter().enumerate() {
            let below = i + 1;
            let was = self.index - below;
            let Some(now) = (0..r.total_list.len())
                .filter(|&at| r.total_list[at].label == *label)
                .min_by_key(|at| at.abs_diff(was))
            else {
                continue;
            };
            let at = (now + below).min(r.total_list.len() - 1);
            r.current_id = r.total_list[at].id.clone();
            r.list_index = at;
            return;
        }
    }
}

/// Build the list for `Coordinate::Meta` — shortcut hints from the active provider.
/// Build the list for `Coordinate::TimelineView` — per-tab undo timeline.
///
/// Entries are shown in reverse order (most recent on top). The entry
/// every entry carries the standard `"- "` list prefix (which is not said),
/// consistent with every other list. On top of that, the entry currently at
/// HEAD (next Ctrl+Z target) adds a `">"` positioner (`"- > "`, announced as
/// "current") and entries in the redo branch (already undone) add a `"·"`
/// positioner (`"- \u{00B7} "`, "undone"); older history below the cursor
/// stays at the bare `"- "`. ASCII `>` is used (vs the more decorative
/// U+25B6 ▶) because it reads unambiguously in every screen reader and needs
/// no fallback face. The embedded DejaVu faces do cover ▶, so this is now a
/// legibility choice rather than a glyph-coverage constraint.
fn build_timeline_list(renderer: &mut AppRenderer) {
    renderer.list_index = 0;

    let (entries, position) = {
        let tl = renderer.active_timeline();
        (tl.entries.clone(), tl.position)
    };

    let providers: Vec<TimelineProviderInfo> = renderer
        .providers
        .iter()
        .map(|p| TimelineProviderInfo {
            display_name: p.display_name().to_owned(),
            path_is_filesystem: p.path_is_filesystem(),
        })
        .collect();

    if entries.is_empty() {
        let mut id = IdArray::new();
        id.push(0);
        renderer.total_list = vec![RenderListItem {
            id,
            label: "- (no history)".to_string(),
            data: None,
            nav_path: None,
            ext_prefix: None,
        }];
        return;
    }

    let len = entries.len();
    // Index of the entry currently at HEAD (= next undo target). When the
    // user has undone everything, position == len and head_idx is None.
    let head_idx: Option<usize> = if position < len {
        Some(len - position - 1)
    } else {
        None
    };
    // First index belonging to the redo branch (entries already undone).
    let redo_branch_start = len - position;

    let mut items: Vec<RenderListItem> = Vec::with_capacity(len);
    for (i, entry) in entries.iter().enumerate().rev() {
        let prefix = if Some(i) == head_idx {
            "- > "
        } else if i >= redo_branch_start {
            "- \u{00B7} " // - ·
        } else {
            "- "
        };
        let label = format!("{}{}", prefix, timeline_entry_label(entry, &providers));
        let mut id = IdArray::new();
        id.push(i);
        items.push(RenderListItem {
            id,
            label,
            data: None,
            nav_path: None,
            ext_prefix: None,
        });
    }
    renderer.total_list = items;
}

/// Button payloads for the close-tab confirmation list (also the function name
/// inside each `<button>` tag). Compared against `extract_button_function_name`
/// in the Enter handler.
pub const CONFIRM_CLOSE_CANCEL: &str = "cancel";
pub const CONFIRM_CLOSE_KILL: &str = "close";
/// Row of the close button in the close-tab confirmation list, where the
/// cursor starts.
pub const CONFIRM_CLOSE_KILL_INDEX: usize = 0;
/// Row of the Cancel button.
pub const CONFIRM_CLOSE_CANCEL_INDEX: usize = 1;

/// Button payload of the tab switcher's leading "new tab" row.
pub const TAB_SWITCHER_NEW_TAB: &str = "newtab";

/// Build the modal yes/no list for `Coordinate::ConfirmCloseTab`.
///
/// Both options are `<button>` Strs, so each renders with the `-b` ("button")
/// list prefix via [`build_str_label`] and is announced as an actionable button
/// by the screen reader. The close button comes first, where the cursor starts,
/// and Cancel second. The prompt opening at all is the confirmation.
fn build_confirm_close_tab_list(renderer: &mut AppRenderer) {
    renderer.list_index = CONFIRM_CLOSE_KILL_INDEX;
    let close = if renderer.pending_close_busy {
        tr("confirm-close-tab-kill")
    } else {
        tr("confirm-close-tab-close")
    };
    let options = [
        format!("<button>{CONFIRM_CLOSE_KILL}</button>{close}"),
        format!(
            "<button>{CONFIRM_CLOSE_CANCEL}</button>{}",
            tr("confirm-close-tab-cancel")
        ),
    ];
    renderer.total_list = button_rows(&options);
}

/// `no` and `yes`, for `Coordinate::Confirm`. The cursor starts on `no`.
fn build_confirm_list(renderer: &mut AppRenderer) {
    renderer.list_index = crate::trash::CONFIRM_NO;
    renderer.total_list = button_rows(&[
        format!("<button>no</button>{}", tr("confirm-no")),
        format!("<button>yes</button>{}", tr("confirm-yes")),
    ]);
}

fn button_rows(options: &[String]) -> Vec<RenderListItem> {
    options
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut id = IdArray::new();
            id.push(i);
            RenderListItem {
                id,
                label: build_str_label(s, false),
                data: None,
                nav_path: None,
                ext_prefix: None,
            }
        })
        .collect()
}

/// A translated UI string from this crate's locale bundles.
fn tr(key: &str) -> String {
    crate::shortcuts::register_translations();
    sicompass_sdk::localize::t(key)
}

/// The question above the close-tab buttons, also spoken when the prompt opens.
/// It names the tab (its breadcrumb) and says that closing cannot be undone. A
/// busy tab leads with a capitalised running-program marker (RUNNING PROGRAM in
/// English) so that case cannot be mistaken for the ordinary one.
pub fn confirm_close_tab_prompt(r: &AppRenderer) -> String {
    let name = r
        .pending_close_tab
        .map(|ti| tab_pid_and_path(r, ti).1)
        .filter(|crumb| !crumb.is_empty());
    let key = match (r.pending_close_busy, name.is_some()) {
        (true, true) => "confirm-close-tab-prompt-busy",
        (true, false) => "confirm-close-tab-prompt-busy-unnamed",
        (false, true) => "confirm-close-tab-prompt",
        (false, false) => "confirm-close-tab-prompt-unnamed",
    };
    crate::shortcuts::register_translations();
    let mut args = sicompass_sdk::localize::Args::new();
    args.set("name", name.unwrap_or_default());
    sicompass_sdk::localize::t_args(key, &args)
}

/// Navigation breadcrumb for a tab, built by walking the in-memory FFON tree
/// `ffon` along `id` and joining each level's display text with " > " — the same
/// path Ctrl+F extended search shows (breadcrumb + item).
///
/// The walk starts at the provider root (whose key is the provider's
/// `display_name()`) and descends every component up to and including the cursor
/// element, so the crumb is the full absolute path, e.g.
/// `Files > home > projects > main.rs` or `Terminal > …`.
pub(crate) fn tab_breadcrumb(ffon: &[FfonElement], id: &IdArray) -> String {
    let mut segs: Vec<String> = Vec::new();
    let mut level: &[FfonElement] = ffon;
    let depth = id.depth();
    for d in 0..depth {
        let Some(idx) = id.get(d) else { break };
        let Some(elem) = level.get(idx) else { break };
        let text = match elem {
            FfonElement::Obj(obj) => sicompass_sdk::tags::strip_display(&obj.key),
            FfonElement::Str(s) => sicompass_sdk::tags::strip_display(s),
        };
        let text = text.trim();
        if !text.is_empty() {
            segs.push(text.to_owned());
        }
        match elem {
            FfonElement::Obj(obj) => level = &obj.children,
            FfonElement::Str(_) => break, // leaf — nothing deeper to walk
        }
    }
    segs.join(" > ")
}

/// Shell PID and navigation breadcrumb for tab `ti`, used to label tab-switcher
/// rows as "{pid} - {breadcrumb}".
///
/// The PID is the tab's child process ([`Provider::process_id`]) — the
/// terminal's shell or claude's CLI; `None` when the tab has no such provider or
/// its child has not started yet.
/// The breadcrumb is the Ctrl+F-style navigation path (see [`tab_breadcrumb`]).
///
/// The active tab reads from the live FFON tree / cursor; inactive tabs read
/// from their parked snapshot (`tab.ffon` is content-only, parallel to
/// `tab.providers`).
pub(crate) fn tab_pid_and_path(r: &AppRenderer, ti: usize) -> (Option<u32>, String) {
    if ti == r.active_tab {
        // `process_id` defaults to `None` on the trait, and only a provider that
        // owns a child process overrides it — so the first one that reports a
        // pid is the tab's child, whether that is the terminal's shell or
        // claude's CLI. The shared settings provider never reports one.
        let pid = r.providers.iter().find_map(|p| p.process_id());
        (pid, tab_breadcrumb(&r.ffon, &r.current_id))
    } else {
        let Some(tab) = r.tabs.get(ti) else {
            return (None, String::new());
        };
        let pid = tab.providers.iter().find_map(|p| p.process_id());
        // The shared settings provider is never parked into `tab.ffon`; a tab
        // sitting on it has a `current_id[0]` past the parked content, so resolve
        // those against the live FFON tree where the shared provider lives.
        let in_parked = tab.current_id.get(0).is_some_and(|i| i < tab.ffon.len());
        let ffon = if in_parked { &tab.ffon } else { &r.ffon };
        (pid, tab_breadcrumb(ffon, &tab.current_id))
    }
}

/// Build the MRU-ordered tab list for `Coordinate::TabSwitcher`.
///
/// Items follow `tab_mru` order (most-recently-used first, so the active tab
/// leads). Each entry is a `<button>` Str so it renders with the `-b` prefix via
/// [`build_str_label`] (same setup as the colon command palette) and is announced
/// as an actionable button. Its displayed text is `{shell PID} - {breadcrumb}`
/// (the breadcrumb matches Ctrl+F extended search); the leading `-` with no
/// number means the tab has no terminal or its shell has not started yet. The
/// real tab index is stored in each item's `id` (read back on confirm).
/// `list_index` is set by the caller (`open_tab_switcher`), not here.
///
/// The first row is a `-b new tab` button (does what Ctrl+T does). It carries an
/// empty `id`, so it can never be mistaken for tab index 0.
fn build_tab_switcher_list(renderer: &mut AppRenderer) {
    let order = renderer.tab_mru.clone();
    let new_tab = RenderListItem {
        id: IdArray::new(),
        label: build_str_label(
            &format!(
                "<button>{TAB_SWITCHER_NEW_TAB}</button>{}",
                tr("tab-switcher-new-tab")
            ),
            false,
        ),
        data: None,
        nav_path: None,
        ext_prefix: None,
    };
    renderer.total_list = std::iter::once(new_tab)
        .chain(order.iter().map(|&ti| {
            let (pid, crumb) = tab_pid_and_path(renderer, ti);
            let label_text = match pid {
                Some(p) => format!("{p} - {crumb}"),
                None => format!("- {crumb}"),
            };
            let mut id = IdArray::new();
            id.push(ti);
            RenderListItem {
                id,
                label: build_str_label(&format!("<button>tab</button>{label_text}"), false),
                data: None,
                nav_path: None,
                ext_prefix: None,
            }
        }))
        .collect();
}

/// Build the list of cut and copy buffers for `Coordinate::Paste`, newest first.
///
/// A row's `id` is its place in [`crate::buffers::Buffers::list`]. Its label is made as
/// text and not from a tagged row, so a tag in something copied is only text. With
/// nothing copied yet there is one row, with an empty `id`.
fn build_buffers_list(renderer: &mut AppRenderer) {
    let row = |id: IdArray, label: String| RenderListItem {
        id,
        label,
        data: None,
        nav_path: None,
        ext_prefix: None,
    };
    renderer.total_list = if renderer.buffers.list.is_empty() {
        vec![row(IdArray::new(), format!("- {}", tr("buffers-none")))]
    } else {
        renderer
            .buffers
            .list
            .iter()
            .enumerate()
            .map(|(i, buffer)| {
                let mut id = IdArray::new();
                id.push(i);
                row(id, buffer.label())
            })
            .collect()
    };
}

/// Per-provider context passed to `timeline_entry_label` so it can pick the
/// right path rendering. `display_name` is the fallback label when a Navigate
/// entry has no path (depth-1 origin/destination outside any provider).
/// `path_is_filesystem` toggles slash-separated paths (filebrowser, editor)
/// vs breadcrumb (`section › item`) for synthetic provider paths.
#[derive(Clone, Debug)]
pub struct TimelineProviderInfo {
    pub display_name: String,
    pub path_is_filesystem: bool,
}

/// Render a non-filesystem provider path as a breadcrumb. Strips the leading
/// `/` and replaces remaining slashes with ` > ` so the user reads
/// "email client > Server" instead of "/email client/Server".
/// Filesystem paths are passed through verbatim. ASCII `>` matches the
/// ExtendedSearch (Ctrl+F) breadcrumb.
fn render_nav_path(path: &str, is_fs: bool, fallback: &str) -> String {
    if is_fs {
        return path.to_owned();
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        // Path is "/" or empty — at provider root, so fall back to the
        // display_name so the entry still identifies the provider.
        fallback.to_owned()
    } else {
        segments.join(" > ")
    }
}

/// One-line, human-readable summary of a `TimelineEntry` for the Z-key
/// timeline view. Keep it short — the row is rendered as a flat list item.
/// `providers` is indexed by `provider_idx`; its `display_name` is the
/// fallback when a Navigate entry has no path (cursor at depth 1, outside
/// any provider's path zone), and `path_is_filesystem` drives slash vs
/// breadcrumb rendering.
pub fn timeline_entry_label(entry: &TimelineEntry, providers: &[TimelineProviderInfo]) -> String {
    match entry {
        TimelineEntry::Navigate {
            kind,
            from_id,
            to_id,
            from_path,
            to_path,
            ..
        } => {
            let info_for = |id: &sicompass_sdk::ffon::IdArray| -> Option<&TimelineProviderInfo> {
                id.get(0).and_then(|i| providers.get(i))
            };
            let render = |id: &sicompass_sdk::ffon::IdArray, path: &Option<String>| -> String {
                let info = info_for(id);
                let fallback = info
                    .map(|p| p.display_name.as_str())
                    .unwrap_or("?")
                    .to_owned();
                match path {
                    Some(p) => render_nav_path(
                        p,
                        info.map(|i| i.path_is_filesystem).unwrap_or(false),
                        &fallback,
                    ),
                    None => fallback,
                }
            };
            let from = render(from_id, from_path);
            let to = render(to_id, to_path);
            // Up/Down doesn't change the provider path, so from_path == to_path
            // for sibling motion inside a provider. Collapse to a single path so
            // the timeline view doesn't repeat the same string with an arrow.
            if from == to {
                format!("nav {:?} {}", kind, to)
            } else {
                format!("nav {:?} {} > {}", kind, from, to)
            }
        }
        TimelineEntry::TextChunk {
            id,
            chunk_seq,
            after,
            ..
        } => {
            let snippet = ffon_str_snippet(after, 30);
            format!(
                "type #{} id={} \"{}\"",
                chunk_seq,
                id.to_display_string(),
                snippet
            )
        }
        TimelineEntry::Structural { id, op, .. } => {
            format!("struct {:?} id={}", op, id.to_display_string())
        }
        TimelineEntry::FsOp {
            op,
            before,
            after,
            side_effect,
            ..
        } => {
            let summary = fs_summary(before.as_ref(), after.as_ref(), side_effect);
            format!("fs {:?} {}", op, summary)
        }
        TimelineEntry::ImapOp { op, .. } => format!("imap {}", imap_op_summary(op)),
        TimelineEntry::ChatOp { op, .. } => format!("chat {}", chat_op_summary(op)),
        TimelineEntry::ProviderOp { label, command, .. } => {
            format!("{} ({})", label, command)
        }
        TimelineEntry::Visual { label, .. } => label.clone(),
    }
}

/// Extract a short snippet from an FFON element for display. Trims the
/// type-prefix tags (e.g. `<input>`) so the user sees the text payload.
fn ffon_str_snippet(elem: &FfonElement, max_len: usize) -> String {
    let raw = match elem {
        FfonElement::Str(s) => s.clone(),
        FfonElement::Obj(o) => o.key.clone(),
    };
    let s = tags::extract_input(&raw)
        .map(|value| crate::handlers::unescaped(&value))
        .unwrap_or(raw);
    if s.chars().count() <= max_len {
        s
    } else {
        let truncated: String = s.chars().take(max_len).collect();
        format!("{}\u{2026}", truncated)
    }
}

fn fs_summary(
    before: Option<&FfonElement>,
    after: Option<&FfonElement>,
    side_effect: &FsSideEffect,
) -> String {
    match side_effect {
        FsSideEffect::RenameOnly { from, to } => {
            format!("{} > {}", from.display(), to.display())
        }
        FsSideEffect::TrashedFile { original_path, .. }
        | FsSideEffect::TrashedDir { original_path, .. } => {
            format!("{}", original_path.display())
        }
        FsSideEffect::None => match (before, after) {
            (Some(b), Some(a)) => {
                format!("{} > {}", ffon_str_snippet(b, 30), ffon_str_snippet(a, 30))
            }
            (None, Some(a)) => ffon_str_snippet(a, 60),
            (Some(b), None) => ffon_str_snippet(b, 60),
            (None, None) => String::new(),
        },
    }
}

fn imap_op_summary(op: &ImapOpKind) -> String {
    match op {
        ImapOpKind::Trash {
            msg_id, src_folder, ..
        } => {
            format!("Trash {} from {}", msg_id, src_folder)
        }
        ImapOpKind::Archive {
            msg_id, src_folder, ..
        } => {
            format!("Archive {} from {}", msg_id, src_folder)
        }
        ImapOpKind::Move {
            msg_id,
            src_folder,
            dst_folder,
        } => format!("Move {} {} > {}", msg_id, src_folder, dst_folder),
        ImapOpKind::SetSeen {
            msg_uid,
            folder,
            new,
            ..
        } => {
            format!("SetSeen uid={} {} > {}", msg_uid, folder, new)
        }
        ImapOpKind::SetFlagged {
            msg_uid,
            folder,
            new,
            ..
        } => {
            format!("SetFlagged uid={} {} > {}", msg_uid, folder, new)
        }
    }
}

fn chat_op_summary(op: &ChatOpKind) -> String {
    match op {
        ChatOpKind::LeaveRoom { room_id } => format!("LeaveRoom {}", room_id),
        ChatOpKind::AcceptInvite { room_id } => format!("AcceptInvite {}", room_id),
        ChatOpKind::RejectInvite { room_id } => format!("RejectInvite {}", room_id),
        ChatOpKind::KickMember {
            room_id, user_id, ..
        } => {
            format!("KickMember {} from {}", user_id, room_id)
        }
        ChatOpKind::BanMember {
            room_id, user_id, ..
        } => {
            format!("BanMember {} from {}", user_id, room_id)
        }
        ChatOpKind::PostMessage { room_id, body, .. } => {
            let snippet = if body.chars().count() <= 30 {
                body.clone()
            } else {
                let s: String = body.chars().take(30).collect();
                format!("{}\u{2026}", s)
            };
            format!("PostMessage {} \"{}\"", room_id, snippet)
        }
    }
}

/// Format raw meta hint strings into aligned, list-prefixed labels.
///
/// Each raw hint is `"KEY<padding>DESCRIPTION"`; the key is the first
/// whitespace-delimited token (modifier chords are joined with `+`, never
/// spaces), so we split on the first whitespace run and trim the remainder.
/// Keys are padded to the widest key in the set so the description column lines
/// up. The `- ` prefix matches [`build_str_label`]'s default and is not said
/// by the screen reader (see `accesskit_sdl::list_prefix_to_word`).
fn format_meta_hints(hints: &[String]) -> Vec<String> {
    let split: Vec<(&str, &str)> = hints
        .iter()
        .map(|h| match h.split_once(char::is_whitespace) {
            Some((key, rest)) => (key, rest.trim_start()),
            None => (h.as_str(), ""),
        })
        .collect();
    let width = split
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(0);
    split
        .iter()
        .map(|(key, desc)| {
            if desc.is_empty() {
                format!("- {key}")
            } else {
                format!("- {key:<width$}  {desc}")
            }
        })
        .collect()
}

fn build_meta_list(renderer: &mut AppRenderer) {
    renderer.list_index = 0;
    let hints = format_meta_hints(&crate::provider::get_meta(renderer));
    let items: Vec<RenderListItem> = hints
        .into_iter()
        .enumerate()
        .map(|(i, label)| {
            let mut id = IdArray::new();
            id.push(i);
            RenderListItem {
                id,
                label,
                data: None,
                nav_path: None,
                ext_prefix: None,
            }
        })
        .collect();
    renderer.total_list = items;
}

/// How many lines the beginner's manual has: `manual-01` to `manual-NN` in the locale
/// files, in the order they are read.
pub const MANUAL_LINES: usize = 34;

/// The Fluent key prefix of the application's beginner's manual: `manual-01` and on.
pub const MANUAL_PREFIX: &str = "manual";

/// Build the list for `Coordinate::Manual`: the manual that is open, a dash row to a line.
/// The lines are the embedder's (`AppRenderer::manual`, `AppRenderer::modes_manual`).
fn build_manual_list(renderer: &mut AppRenderer) {
    renderer.list_index = 0;
    let lines: Vec<String> = if renderer.manual_open == Coordinate::ModesManual {
        renderer
            .modes_manual
            .iter()
            .map(|mode| crate::app_state::modes_manual_line(mode))
            .collect()
    } else {
        let manual = renderer.manual;
        (1..=manual.lines).map(|n| manual.line(n)).collect()
    };
    renderer.total_list = lines
        .into_iter()
        .enumerate()
        .map(|(at, line)| {
            let mut id = IdArray::new();
            id.push(at);
            RenderListItem {
                id,
                label: format!("- {line}"),
                data: None,
                nav_path: None,
                ext_prefix: None,
            }
        })
        .collect();
}

/// Build the list for `Coordinate::Command`.
///
/// - `CommandPhase::None`: show the available command names for the active element.
/// - `CommandPhase::Provider`: show the secondary selection items (e.g. "open with" apps).
fn build_command_list(renderer: &mut AppRenderer) {
    renderer.list_index = 0;

    match renderer.current_command {
        CommandPhase::None => {
            // Show provider commands as list items. Each command executes a
            // provider function on Enter, so it is an actionable button: wrap it
            // as a `<button>` Str (like the tab switcher) so `build_str_label`
            // gives it the `-b` prefix and it is announced as a button. The bare
            // command name is the dispatch key, so stash it in `nav_path` (the
            // field the Provider phase already uses) rather than parsing it back
            // out of the prefixed label.
            let cmds = crate::provider::get_commands(renderer);
            let items: Vec<RenderListItem> = cmds
                .into_iter()
                .enumerate()
                .map(|(i, cmd)| {
                    let mut id = IdArray::new();
                    id.push(i);
                    RenderListItem {
                        id,
                        label: build_str_label(&format!("<button>{cmd}</button>{cmd}"), false),
                        data: None,
                        nav_path: Some(cmd),
                        ext_prefix: None,
                    }
                })
                .collect();
            renderer.total_list = items;
        }
        CommandPhase::Controls => {
            // Window-management actions for the borderless titlebar. Each is a
            // button (so `build_str_label` gives the `-b ` prefix and it is
            // announced as a button); the stable action key lives in `nav_path`
            // (see `WindowAction::key` / `from_key`). The maximize label tracks
            // the live window state so it reads "restore" when maximized.
            let max_label = if renderer.window_is_maximized {
                "restore"
            } else {
                "maximize"
            };
            let entries = [
                (crate::app_state::WindowAction::Minimize.key(), "minimize"),
                (
                    crate::app_state::WindowAction::MaximizeToggle.key(),
                    max_label,
                ),
                (crate::app_state::WindowAction::Close.key(), "close"),
            ];
            let items: Vec<RenderListItem> = entries
                .iter()
                .enumerate()
                .map(|(i, (key, label))| {
                    let mut id = IdArray::new();
                    id.push(i);
                    RenderListItem {
                        id,
                        label: build_str_label(&format!("<button>{label}</button>{label}"), false),
                        data: None,
                        nav_path: Some((*key).to_string()),
                        ext_prefix: None,
                    }
                })
                .collect();
            renderer.total_list = items;
        }
        CommandPhase::Compose => {
            // What a line is written from: the words, then the lines, each with
            // what Tab puts in the line in `nav_path` (not `data`, which the
            // renderer takes for an image path). `filter_compose` tells the two
            // apart by position, words first.
            let compose = &renderer.compose;
            let items: Vec<RenderListItem> = compose
                .words
                .iter()
                .chain(compose.lines.iter())
                .enumerate()
                .map(|(i, li)| {
                    let mut id = IdArray::new();
                    id.push(i);
                    RenderListItem {
                        id,
                        label: li.label.clone(),
                        data: None,
                        nav_path: Some(li.data.clone()),
                        ext_prefix: None,
                    }
                })
                .collect();
            renderer.total_list = items;
        }
        CommandPhase::Field => {
            // Built once as Ctrl+: opens (`handle_ctrl_colon_insert`), from the
            // field's level, which is gone from `total_list` by now.
            renderer.total_list = renderer
                .field_stash
                .as_ref()
                .map(|s| s.rows.clone())
                .unwrap_or_default();
        }
        CommandPhase::Provider => {
            // Show secondary selection list (e.g. list of apps for "open with")
            let cmd_name = renderer.provider_command_name.clone();
            let items_raw = crate::provider::command_list_items(renderer, &cmd_name);
            let items: Vec<RenderListItem> = items_raw
                .into_iter()
                .enumerate()
                .map(|(i, li)| {
                    let mut id = IdArray::new();
                    id.push(i);
                    RenderListItem {
                        id,
                        label: li.label,
                        // Store the exec/data payload in nav_path — not in `data`,
                        // because the renderer treats a non-None `data` field as an
                        // image path and attempts to load it as a texture.
                        data: None,
                        nav_path: if li.data.is_empty() {
                            None
                        } else {
                            Some(li.data)
                        },
                        ext_prefix: None,
                    }
                })
                .collect();
            renderer.total_list = items;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::AppRenderer;
    use sicompass_sdk::ffon::{FfonElement, IdArray};

    fn make_renderer_with_ffon(ffon: Vec<FfonElement>) -> AppRenderer {
        let mut r = AppRenderer::new();
        r.ffon = ffon;
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r
    }

    /// The short way to a label for a row of a folder says what the long way does, and
    /// leaves every row it is not sure of to the long way.
    #[test]
    fn a_simple_row_has_the_label_it_would_have_anyway() {
        let long_way = |scope: &MarkupScope, id: &IdArray, elem: &FfonElement, radio| {
            let raw = element_text(elem);
            let targets = if scope.covers(id) {
                sicompass_sdk::markup::target_counts(raw)
            } else {
                tags::target_counts(raw)
            };
            with_several_targets_arrow(scope.label_by_kind(id, elem, radio), targets.total())
        };
        let mut id = IdArray::new();
        id.push(0);
        id.push(3);
        let mut simple = 0;
        for text in [
            "plain",
            "",
            " spaced  out ",
            "a > b & c &lt; d",
            "<input>notes.txt</input>",
            "<input> notes  2.txt </input>",
            "drwxr-xr-x nico <input>Documents</input>",
            "<input>photo.jpg</input> 3 MB",
            "<input>i</input>",
            "name: <input>i</input>",
            "i <input></input>",
            "ci <input></input>",
            "<input></input>",
            "<input>open",
            "<input>a</input><input>b</input>",
            r"<input>a\<b\>.txt</input>",
            r"<input>a\</input>",
            r"back\slash",
            "1 < 2",
            "<input>1 < 2</input>",
            "<input><src=4>line</input>",
            "<input><b>bold</b></input>",
            "<b>bold</b>",
            "<checkbox>on",
            "<checkbox checked>on",
            "<checked>one</checked>",
            "<radio>group</radio>",
            "<link>a.json</link>go",
            "<button>run</button>Run",
            "<password>secret</password>",
            "<image>a.png</image>",
            "<id>4</id><input>row</input>",
            "<dir><input>src</input>",
        ] {
            for markup in [false, true] {
                let scope = MarkupScope {
                    providers: vec![markup],
                    documents: Vec::new(),
                    trash: false,
                    hides_meta: false,
                };
                for elem in [FfonElement::new_str(text), FfonElement::new_obj(text)] {
                    for radio in [false, true] {
                        let want = long_way(&scope, &id, &elem, radio);
                        assert_eq!(scope.label(&id, &elem, radio), want, "{text:?} {markup}");
                        simple += usize::from(simple_label(&elem, radio).is_some());
                    }
                }
            }
            assert!(
                !is_simple_row(text) || !sicompass_sdk::markup::has_markup(text),
                "{text:?}"
            );
        }
        assert!(simple > 20, "the rows of a folder take the short way");
    }

    #[test]
    fn format_meta_hints_prefixes_and_aligns() {
        let hints = vec![
            "Esc    Back".to_string(),
            "Shift+Up Select up".to_string(),
            "Ctrl+S Save".to_string(),
        ];
        let out = format_meta_hints(&hints);

        // Every item gets the "- " list prefix.
        assert!(out.iter().all(|s| s.starts_with("- ")), "got: {out:?}");

        // Description columns align: the byte offset of the description text is
        // identical across entries with differing key lengths.
        let desc_offset = |line: &str, desc: &str| line.find(desc).unwrap();
        let o0 = desc_offset(&out[0], "Back");
        let o1 = desc_offset(&out[1], "Select up");
        let o2 = desc_offset(&out[2], "Save");
        assert_eq!(o0, o1, "Back vs Select up misaligned: {out:?}");
        assert_eq!(o0, o2, "Back vs Save misaligned: {out:?}");

        // Widest key here is "Shift+Up" (8 chars). "- " + 8 + "  " = 12.
        assert_eq!(o0, 12, "unexpected description column: {out:?}");
    }

    #[test]
    fn format_meta_hints_key_only_has_no_trailing_padding() {
        let out = format_meta_hints(&["M".to_string()]);
        assert_eq!(out, vec!["- M".to_string()]);
    }

    #[test]
    fn format_meta_hints_empty_input() {
        assert!(format_meta_hints(&[]).is_empty());
    }

    #[test]
    fn list_root_shows_provider() {
        let mut root = FfonElement::new_obj("tutorial");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item 0"));

        let mut r = make_renderer_with_ffon(vec![root]);
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 1);
        assert!(r.total_list[0].label.contains("tutorial"));
    }

    #[test]
    fn list_depth2_shows_children() {
        let mut root = FfonElement::new_obj("tutorial");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("Hello"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("World"));

        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 2);
        assert!(r.total_list[0].label.contains("Hello"));
        assert!(r.total_list[1].label.contains("World"));
    }

    #[test]
    fn obj_element_gets_plus_prefix() {
        let mut root = FfonElement::new_obj("provider");
        let mut section = FfonElement::new_obj("Section");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("child"));
        root.as_obj_mut().unwrap().push(section);

        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 1);
        assert!(r.total_list[0].label.starts_with('+'));
    }

    #[test]
    fn str_element_gets_minus_prefix() {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("leaf item"));

        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 1);
        assert!(r.total_list[0].label.starts_with('-'));
    }

    #[test]
    fn filter_by_search_string() {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("apple"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("banana"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("apricot"));

        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);
        populate_list_current_layer(&mut r, "ap");

        assert_eq!(r.filtered_list_indices.len(), 2); // apple, apricot
    }

    /// Build the tree used by the scroll-flatten tests:
    /// provider > [alpha, Section > [beta, gamma], delta], cursor inside provider.
    fn make_scroll_renderer() -> AppRenderer {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("alpha"));
        let mut section = FfonElement::new_obj("Section");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("beta"));
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("gamma"));
        root.as_obj_mut().unwrap().push(section);
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("delta"));

        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.coordinate = Coordinate::Scroll;
        r
    }

    #[test]
    fn create_list_scroll_flattens_tree() {
        let mut r = make_scroll_renderer();
        create_list_scroll(&mut r);

        let labels: Vec<&str> = r.total_list.iter().map(|it| it.label.as_str()).collect();
        assert_eq!(r.total_list.len(), 5);
        assert!(labels[0].contains("alpha"));
        assert!(labels[1].contains("Section"));
        assert!(labels[2].contains("beta"));
        assert!(labels[3].contains("gamma"));
        assert!(labels[4].contains("delta"));
        // alpha lives in the provider layer; beta is one layer deeper (in Section).
        assert_eq!(r.total_list[0].id.depth(), 2);
        assert_eq!(r.total_list[2].id.depth(), 3);
    }

    #[test]
    fn create_list_scroll_indents_each_level_below_the_entered_list() {
        let mut r = make_scroll_renderer();
        create_list_scroll(&mut r);

        // alpha, Section and delta are the entered list's own; beta and gamma
        // are Section's children, one level in.
        assert_eq!(scroll_indent_levels(&r.total_list), vec![0, 0, 1, 1, 0]);
        // No `layer: X list: Y/Z` line any more: scroll mode shows only content.
        assert!(r.total_list.iter().all(|it| it.ext_prefix.is_none()));
    }

    #[test]
    fn create_list_scroll_carries_image_data() {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<image>/pic.png</image>"));
        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.coordinate = Coordinate::Scroll;
        create_list_scroll(&mut r);

        assert_eq!(r.total_list.len(), 1);
        assert_eq!(r.total_list[0].data.as_deref(), Some("/pic.png"));
    }

    #[test]
    fn create_list_extended_search_carries_image_path() {
        // Image elements expose their path via `ext_prefix` (the `data` slot
        // holds the breadcrumb) so general-mode search can render the image.
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("plain"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<image>/pic.png</image>"));
        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_extended_search(&mut r);

        assert_eq!(r.total_list.len(), 2);
        assert_eq!(r.total_list[0].ext_prefix, None);
        assert_eq!(r.total_list[1].ext_prefix.as_deref(), Some("/pic.png"));
    }

    #[test]
    fn checkbox_str_label() {
        assert!(build_str_label("<checkbox>item", false).starts_with("-c"));
        assert!(build_str_label("<checkbox checked>item", false).starts_with("-cc"));
    }

    #[test]
    fn input_str_label() {
        assert!(build_str_label("edit: <input>value</input>", false).starts_with("-i"));
    }

    #[test]
    fn password_str_label_masks_value_keeps_label() {
        // <password> renders with the `-i` editable prefix (like <input>) but
        // the secret value is masked to one asterisk per character; the label
        // prefix is preserved.
        let label = build_str_label("API key: <password>s3cr3t</password>", false);
        assert_eq!(label, "-i API key: ******");
        assert!(!label.contains("s3cr3t"));
    }

    #[test]
    fn password_obj_label_masks_value() {
        let label = build_obj_label(&FfonObject {
            key: "API key: <password>abcd</password>".to_owned(),
            children: vec![],
        });
        assert_eq!(label, "+i API key: ****");
        assert!(!label.contains("abcd"));
    }

    #[test]
    fn i_placeholder_str_label_is_i() {
        // I_PLACEHOLDER must render as plain `"i"`, not `"-i "` —
        // the "i " prefix before the empty <input> tag is the sentinel.
        assert_eq!(
            build_str_label(sicompass_sdk::placeholders::I_PLACEHOLDER, false),
            "i"
        );
    }

    #[test]
    fn ci_placeholder_str_label_is_ci() {
        // CI_PLACEHOLDER (editor file-content insert sentinel) renders as plain `"ci"`.
        assert_eq!(
            build_str_label(sicompass_sdk::placeholders::CI_PLACEHOLDER, false),
            "ci"
        );
    }

    #[test]
    fn file_content_str_label_emits_minus_ci() {
        // <input><src=N>...</input> (file-content line) → `-ci <text>`.
        let label = build_str_label("<input><src=5>line text</input>", false);
        assert!(
            label.starts_with("-ci "),
            "expected `-ci ` prefix, got {label:?}"
        );
        assert!(label.contains("line text"));
    }

    #[test]
    fn dir_obj_label_emits_plus_di() {
        let label = build_obj_label(&FfonObject {
            key: "<dir><input>folder</input>".to_owned(),
            children: vec![],
        });
        assert!(
            label.starts_with("+di "),
            "expected `+di ` prefix, got {label:?}"
        );
        assert!(label.contains("folder"));
    }

    #[test]
    fn file_obj_label_emits_plus_fi() {
        let label = build_obj_label(&FfonObject {
            key: "<file><input>thing.txt</input>".to_owned(),
            children: vec![],
        });
        assert!(
            label.starts_with("+fi "),
            "expected `+fi ` prefix, got {label:?}"
        );
        assert!(label.contains("thing.txt"));
    }

    #[test]
    fn file_content_obj_label_emits_plus_ci() {
        let label = build_obj_label(&FfonObject {
            key: "<input><src=3>section</input>".to_owned(),
            children: vec![],
        });
        assert!(
            label.starts_with("+ci "),
            "expected `+ci ` prefix, got {label:?}"
        );
        assert!(label.contains("section"));
    }

    #[test]
    fn live_input_slot_obj_label_emits_plus_i() {
        // The terminal/claude live input slot is a plain `+i` Obj (an <input>
        // with no <radio> wrapper); its prompt prefix stays in the display.
        let label = build_obj_label(&FfonObject {
            key: "nico@host:~$ <input></input>".to_owned(),
            children: vec![],
        });
        assert_eq!(label, "+i nico@host:~$ ");

        let label = build_obj_label(&FfonObject {
            key: "p <input>ls -la</input>".to_owned(),
            children: vec![],
        });
        assert_eq!(label, "+i p ls -la");
    }

    #[test]
    fn tab_breadcrumb_joins_levels_with_arrow() {
        // Files > home > main.rs (descends Obj keys, stops at the Str leaf).
        let ffon = vec![FfonElement::Obj(FfonObject {
            key: "Files".to_owned(),
            children: vec![FfonElement::Obj(FfonObject {
                key: "home".to_owned(),
                children: vec![FfonElement::Str("main.rs".to_owned())],
            })],
        })];
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        id.push(0);
        assert_eq!(tab_breadcrumb(&ffon, &id), "Files > home > main.rs");

        // A shallower cursor yields just the ancestors walked so far.
        let mut shallow = IdArray::new();
        shallow.push(0);
        shallow.push(0);
        assert_eq!(tab_breadcrumb(&ffon, &shallow), "Files > home");
    }

    #[test]
    fn tab_breadcrumb_empty_at_root_or_out_of_range() {
        let ffon = vec![FfonElement::Obj(FfonObject {
            key: "Files".to_owned(),
            children: vec![],
        })];
        // Depth 0: nothing walked.
        assert_eq!(tab_breadcrumb(&ffon, &IdArray::new()), "");
        // Index past the end: the walk breaks before pushing any segment.
        let mut bad = IdArray::new();
        bad.push(5);
        assert_eq!(tab_breadcrumb(&ffon, &bad), "");
    }

    #[test]
    fn tab_breadcrumb_strips_display_tags() {
        // The displayed crumb is the stripped key, not the raw tagged text.
        let ffon = vec![FfonElement::Obj(FfonObject {
            key: "<dir><input>projects</input>".to_owned(),
            children: vec![],
        })];
        let mut id = IdArray::new();
        id.push(0);
        let expected = sicompass_sdk::tags::strip_display("<dir><input>projects</input>")
            .trim()
            .to_owned();
        assert_eq!(tab_breadcrumb(&ffon, &id), expected);
        assert!(
            tab_breadcrumb(&ffon, &id).contains("projects"),
            "stripped crumb should contain the display text"
        );
    }

    #[test]
    fn live_input_history_children_render_with_minus_b() {
        // History children are `<button>` Strs → `-b` list prefix.
        assert!(build_str_label("<button>git status</button>git status", false).starts_with("-b "));
    }

    fn make_renderer_with_items(items: &[&str]) -> AppRenderer {
        let mut root = FfonElement::new_obj("provider");
        for &item in items {
            root.as_obj_mut().unwrap().push(FfonElement::new_str(item));
        }
        let mut r = make_renderer_with_ffon(vec![root]);
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn create_list_clears_previous_items() {
        let mut r = make_renderer_with_items(&["a", "b"]);
        assert_eq!(r.total_list.len(), 2);
        // Replace ffon and rebuild
        r.ffon = vec![{
            let mut root = FfonElement::new_obj("p");
            root.as_obj_mut()
                .unwrap()
                .push(FfonElement::new_str("only"));
            root
        }];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        create_list_current_layer(&mut r);
        assert_eq!(r.total_list.len(), 1);
    }

    #[test]
    fn create_list_resets_filtered() {
        let mut r = make_renderer_with_items(&["hello", "world"]);
        populate_list_current_layer(&mut r, "hello");
        assert_eq!(r.filtered_list_indices.len(), 1);
        create_list_current_layer(&mut r);
        assert!(r.filtered_list_indices.is_empty());
    }

    #[test]
    fn populate_empty_search_clears_filter() {
        let mut r = make_renderer_with_items(&["hello", "world"]);
        populate_list_current_layer(&mut r, "hello");
        assert_eq!(r.filtered_list_indices.len(), 1);
        populate_list_current_layer(&mut r, ""); // empty search → clear filter
        assert!(r.filtered_list_indices.is_empty());
    }

    #[test]
    fn populate_no_matches() {
        let mut r = make_renderer_with_items(&["hello", "world"]);
        populate_list_current_layer(&mut r, "xyz");
        assert_eq!(r.filtered_list_indices.len(), 0);
    }

    #[test]
    fn populate_case_insensitive() {
        let mut r = make_renderer_with_items(&["Hello", "WORLD"]);
        populate_list_current_layer(&mut r, "hello");
        assert_eq!(r.filtered_list_indices.len(), 1);
    }

    #[test]
    fn populate_clamps_list_index() {
        let mut r = make_renderer_with_items(&["hello", "world"]);
        r.list_index = 5; // out of range
        populate_list_current_layer(&mut r, "hello"); // 1 match
        assert_eq!(r.list_index, 0);
    }

    // ---- Ctrl+O open flow: filtered list vs raw ffon indices ---------------

    /// Build a filebrowser-shaped layer with the Ctrl+O json filter active and
    /// the cursor parked on raw index `cursor_raw`, then rebuild the list.
    fn make_open_flow_renderer(entries: &[FfonElement], cursor_raw: usize) -> AppRenderer {
        let mut root = FfonElement::new_obj("filebrowser");
        for entry in entries {
            root.as_obj_mut().unwrap().push(entry.clone());
        }
        let mut r = make_renderer_with_ffon(vec![root]);
        r.pending_file_browser_open = true;
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(cursor_raw);
            id
        };
        create_list_current_layer(&mut r);
        r
    }

    fn file(name: &str) -> FfonElement {
        FfonElement::new_str(format!("<input>{name}</input>"))
    }

    fn dir(name: &str) -> FfonElement {
        FfonElement::new_obj(format!("<input>{name}</input>"))
    }

    #[test]
    fn open_flow_hides_name_predicate() {
        assert!(open_flow_hides_name("notes.txt"));
        assert!(open_flow_hides_name(".DS_Store"));
        assert!(!open_flow_hides_name("config.json"));
        // The `<input>` wrapper the filebrowser adds must be unwrapped first.
        assert!(!open_flow_hides(&file("config.json")));
        assert!(open_flow_hides(&file("notes.txt")));
    }

    #[test]
    fn open_flow_hides_ignores_directories() {
        // Directories are navigable regardless of their name.
        assert!(!open_flow_hides(&dir("some-folder")));
        assert!(!open_flow_hides(&dir(".git")));
    }

    #[test]
    fn open_flow_snaps_selection_off_hidden_entry() {
        // Cursor parked on the hidden `a.txt` at raw 0 must move to `b.json`,
        // otherwise Enter loads (and the highlight lies about) the wrong file.
        let r = make_open_flow_renderer(&[file("a.txt"), file("b.json")], 0);
        assert_eq!(r.total_list.len(), 1);
        assert_eq!(r.list_index, 0);
        assert_eq!(r.current_id.last(), Some(1));
    }

    #[test]
    fn open_flow_snap_falls_back_to_previous_visible() {
        // Nothing visible below → snap back to the nearest visible entry above.
        let r = make_open_flow_renderer(&[file("a.json"), file("b.txt")], 1);
        assert_eq!(r.total_list.len(), 1);
        assert_eq!(r.list_index, 0);
        assert_eq!(r.current_id.last(), Some(0));
    }

    #[test]
    fn open_flow_snap_leaves_cursor_when_nothing_visible() {
        let r = make_open_flow_renderer(&[file("a.txt"), file("b.txt")], 1);
        assert!(r.total_list.is_empty());
        assert_eq!(r.current_id.last(), Some(1), "nothing to snap to");
    }

    #[test]
    fn open_flow_keeps_directories_visible() {
        let r = make_open_flow_renderer(&[file("a.txt"), dir("sub"), file("b.json")], 0);
        assert_eq!(r.total_list.len(), 2);
        // Snapped forward onto the directory at raw 1.
        assert_eq!(r.list_index, 0);
        assert_eq!(r.current_id.last(), Some(1));
    }

    #[test]
    fn normal_flow_out_of_range_index_does_not_move_cursor() {
        // Regression guard: the snap must stay scoped to the open flow. Normal
        // navigation owns `current_id` and works in raw indices.
        let mut r = make_renderer_with_items(&["hello", "world"]);
        r.current_id.set_last(5);
        create_list_current_layer(&mut r);
        assert_eq!(r.list_index, 0);
        assert_eq!(r.current_id.last(), Some(5), "cursor must not be rewritten");
    }

    #[test]
    fn populate_replaces_previous_filter() {
        let mut r = make_renderer_with_items(&["hello", "world", "help"]);
        populate_list_current_layer(&mut r, "hel"); // 2 matches: hello, help
        assert_eq!(r.filtered_list_indices.len(), 2);
        populate_list_current_layer(&mut r, "hello"); // 1 match
        assert_eq!(r.filtered_list_indices.len(), 1);
    }

    #[test]
    fn fuzzy_non_contiguous_match() {
        // "dcmt" should match "Documents" via fuzzy (non-contiguous subsequence)
        let mut r = make_renderer_with_items(&["Documents", "Downloads", "Desktop"]);
        populate_list_current_layer(&mut r, "dcmt");
        assert!(!r.filtered_list_indices.is_empty());
        let labels: Vec<&str> = r
            .filtered_list_indices
            .iter()
            .map(|&i| r.total_list[i].label.as_str())
            .collect();
        assert!(
            labels.iter().any(|l| l.contains("Documents")),
            "expected Documents in {labels:?}"
        );
    }

    #[test]
    fn fuzzy_results_sorted_by_score() {
        // Exact match should score higher than a distant fuzzy match
        let mut r = make_renderer_with_items(&["xdocx", "doc"]);
        populate_list_current_layer(&mut r, "doc");
        assert_eq!(r.filtered_list_indices.len(), 2);
        // "doc" is an exact match — should rank first
        let first_label = &r.total_list[r.filtered_list_indices[0]].label;
        assert!(
            first_label.contains("doc") && !first_label.contains("xdocx"),
            "expected exact match first, got {first_label}"
        );
    }

    /// A long list is shared out over threads, one more letter only looks at the rows
    /// that are left, and only the first rows have their highlights at once. All of it
    /// has to come out as scoring every row in one go does.
    #[test]
    fn a_long_list_filters_as_a_short_one_does() {
        let labels: Vec<String> = (0..9000)
            .map(|i| match i % 5 {
                0 => format!("+i Folder number {i:05}"),
                1 => format!("-i números {i}"),
                2 => format!("- run {i} an error, no erro"),
                3 => format!("-i {i}.TXT"),
                _ => format!("-b {i} n1u1m"),
            })
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        for launcher in [false, true] {
            let mut r = make_renderer_with_items(&labels);
            r.launcher_mode = launcher;
            for search in [
                "n", "nu", "num", "num1", "nu", "!n", "!nu", "^+i", "er err", "ú", "zzz", "",
            ] {
                populate_list_current_layer(&mut r, search);
                let mut all = if search.is_empty() {
                    Vec::new()
                } else {
                    let rows = r.total_list.iter().map(|row| row.label.as_str());
                    fuzzy_rank(rows.enumerate(), search, launcher)
                };
                all.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                let rows: Vec<usize> = all.iter().map(|(i, _, _)| *i).collect();
                assert_eq!(r.filtered_list_indices, rows, "{search:?}");
                for (at, (_, _, positions)) in all.iter().enumerate().step_by(37) {
                    assert_eq!(match_positions(&r, at), *positions, "{search:?} {at}");
                }
            }
            assert!(match_positions(&r, 0).is_empty(), "no filter, no highlight");
        }
    }

    #[test]
    fn fuzzy_match_positions_parallel_to_indices() {
        let mut r = make_renderer_with_items(&["hello", "world"]);
        populate_list_current_layer(&mut r, "hel");
        assert_eq!(r.filtered_list_indices.len(), r.fuzzy_match_positions.len());
        // `render_with_highlights` binary-searches these, so they have to come
        // out sorted, unique and inside the label.
        for (row, pos) in r.filtered_list_indices.iter().zip(&r.fuzzy_match_positions) {
            let len = r.total_list[*row].label.chars().count() as u32;
            assert!(
                pos.windows(2).all(|w| w[0] < w[1]),
                "sorted and unique: {pos:?}"
            );
            assert!(pos.iter().all(|&p| p < len), "in range: {pos:?}");
        }
    }

    // -----------------------------------------------------------------------
    // Search highlights — every occurrence, not just `nucleo`'s one alignment
    // -----------------------------------------------------------------------

    /// Group sorted match positions into the `(start, len)` runs that
    /// `render_with_highlights` turns into one highlight rectangle each.
    /// Asserting on runs rather than raw positions keeps these tests readable
    /// and matches what is actually drawn.
    fn runs(pos: &[u32]) -> Vec<(u32, u32)> {
        let mut out: Vec<(u32, u32)> = Vec::new();
        for &p in pos {
            match out.last_mut() {
                Some((start, len)) if *start + *len == p => *len += 1,
                _ => out.push((p, 1)),
            }
        }
        out
    }

    /// Positions for the single matching row of a one-item list.
    /// `make_renderer_with_items` prefixes labels with `"- "`, so every
    /// position below is offset by 2.
    fn only_row_runs(item: &str, query: &str) -> Vec<(u32, u32)> {
        let mut r = make_renderer_with_items(&[item]);
        populate_list_current_layer(&mut r, query);
        assert_eq!(
            r.filtered_list_indices.len(),
            1,
            "expected {item:?} to match"
        );
        runs(&r.fuzzy_match_positions[0])
    }

    #[test]
    fn every_occurrence_of_a_term_is_highlighted() {
        // "- the errno error handler": "err" at 6 and again at 12. `nucleo`
        // alone would mark only the first.
        assert_eq!(
            only_row_runs("the errno error handler", "err"),
            vec![(6, 3), (12, 3)]
        );
    }

    #[test]
    fn overlapping_occurrences_merge_into_one_run() {
        // "- aaa": "aa" occurs at 2 and 3, so all three characters are marked
        // and collapse into a single rectangle.
        assert_eq!(only_row_runs("aaa", "aa"), vec![(2, 3)]);
    }

    #[test]
    fn all_occurrences_are_case_insensitive() {
        assert_eq!(only_row_runs("Err and err", "ERR"), vec![(2, 3), (10, 3)]);
    }

    #[test]
    fn exact_substring_atom_expands() {
        // `'foo` is a substring atom — it should mark every hit, like a plain term.
        assert_eq!(
            only_row_runs("the errno error handler", "'err"),
            vec![(6, 3), (12, 3)]
        );
    }

    #[test]
    fn anchored_prefix_keeps_a_single_highlight() {
        // "- a - b" contains two "-", but `^-` asserts a match at the front
        // only, so the interior one must stay unmarked.
        assert_eq!(only_row_runs("a - b", "^-"), vec![(0, 1)]);
    }

    #[test]
    fn anchored_postfix_keeps_a_single_highlight() {
        // "- ab ab": `ab$` anchors to the trailing occurrence.
        assert_eq!(only_row_runs("ab ab", "ab$"), vec![(5, 2)]);
    }

    #[test]
    fn negated_prefix_atom_never_highlights() {
        // `!^err` leaves "the error" in the list (it does not *start* with
        // "err"), so the row survives while containing the needle. A negative
        // atom contributes no indices, and must not gain any by expansion.
        let mut r = make_renderer_with_items(&["the error"]);
        populate_list_current_layer(&mut r, "!^err");
        assert_eq!(r.filtered_list_indices.len(), 1);
        assert!(
            r.fuzzy_match_positions[0].is_empty(),
            "negated atom highlighted: {:?}",
            r.fuzzy_match_positions[0]
        );
    }

    #[test]
    fn each_atom_expands_independently() {
        // "- err handler err": both terms of an AND pattern expand.
        assert_eq!(
            only_row_runs("err handler err", "err handler"),
            vec![(2, 3), (6, 7), (14, 3)]
        );
    }

    #[test]
    fn non_contiguous_match_keeps_nucleos_alignment() {
        // No literal "dcmt" to find, so the fallback stands. Assert the
        // invariant (one position per needle character, spelling the needle
        // back out) rather than `nucleo`'s exact choice, so a version bump
        // cannot break this test.
        let mut r = make_renderer_with_items(&["document"]);
        populate_list_current_layer(&mut r, "dcmt");
        let label: Vec<char> = r.total_list[0].label.chars().collect();
        let spelled: String = r.fuzzy_match_positions[0]
            .iter()
            .map(|&p| label[p as usize])
            .collect();
        assert_eq!(spelled, "dcmt");
    }

    #[test]
    fn escaped_dollar_is_matched_literally_everywhere() {
        // `\$` parses to a plain needle of "$" (via `append_dollar`), not to
        // the suffix anchor, so both dollars are marked.
        assert_eq!(
            only_row_runs("cost $5 and $6", r"\$"),
            vec![(7, 1), (14, 1)]
        );
    }

    #[test]
    fn multibyte_label_positions_are_character_indices() {
        // "- é err — err" — byte offsets would put these runs at 5 and 14.
        // Fails loudly if anyone reintroduces a byte/char conversion here.
        assert_eq!(only_row_runs("é err — err", "err"), vec![(4, 3), (10, 3)]);
    }

    // -----------------------------------------------------------------------
    // Timeline-view list builder
    // -----------------------------------------------------------------------

    fn nav_entry(from: &str, to: &str) -> TimelineEntry {
        TimelineEntry::Navigate {
            provider_idx: 0,
            from_id: IdArray::new(),
            to_id: IdArray::new(),
            from_path: Some(from.to_string()),
            to_path: Some(to.to_string()),
            kind: sicompass_sdk::timeline::NavKind::ArrowDown,
        }
    }

    #[test]
    fn timeline_view_empty_shows_placeholder() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::TimelineView;
        create_list_current_layer(&mut r);
        assert_eq!(r.total_list.len(), 1);
        assert!(r.total_list[0].label.contains("(no history)"));
    }

    #[test]
    fn timeline_view_reverses_and_marks_head() {
        let mut r = AppRenderer::new();
        r.tab_timelines[0].entries.push(nav_entry("/a", "/b"));
        r.tab_timelines[0].entries.push(nav_entry("/b", "/c"));
        // position = 0 → HEAD is the most recent entry (entries[1])
        r.coordinate = Coordinate::TimelineView;
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 2);
        // First row = most recent (entries[1]) = HEAD → prefixed "- > "
        assert!(
            r.total_list[0].label.starts_with("- > "),
            "expected `- > ` prefix on HEAD row, got: {:?}",
            r.total_list[0].label
        );
        // Provider info is empty here, so the renderer falls back to the
        // breadcrumb path; "/b" and "/c" surface as bare "b" and "c".
        assert!(r.total_list[0].label.contains('b') && r.total_list[0].label.contains('c'));
        // Second row = older (entries[0]) → standard "- " list prefix
        assert!(
            r.total_list[1].label.starts_with("- "),
            "expected `- ` prefix on older row, got: {:?}",
            r.total_list[1].label
        );
    }

    #[test]
    fn timeline_view_marks_redo_branch_after_undo() {
        let mut r = AppRenderer::new();
        r.tab_timelines[0].entries.push(nav_entry("/a", "/b"));
        r.tab_timelines[0].entries.push(nav_entry("/b", "/c"));
        r.tab_timelines[0].entries.push(nav_entry("/c", "/d"));
        // Simulate two Ctrl+Z presses: HEAD becomes entries[0]; entries[1..3]
        // are in the redo branch.
        r.tab_timelines[0].position = 2;
        r.coordinate = Coordinate::TimelineView;
        create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 3);
        // Most recent (entries[2]) → redo branch
        assert!(r.total_list[0].label.starts_with("- \u{00B7} "));
        // entries[1] → redo branch
        assert!(r.total_list[1].label.starts_with("- \u{00B7} "));
        // entries[0] → HEAD
        assert!(r.total_list[2].label.starts_with("- > "));
    }

    #[test]
    fn timeline_entry_label_provider_op_uses_label() {
        let entry = TimelineEntry::ProviderOp {
            provider_idx: 0,
            command: "radio-toggle".into(),
            payload: FfonElement::Str("payload".into()),
            label: "toggle theme".into(),
        };
        let s = timeline_entry_label(&entry, &[]);
        assert!(s.contains("toggle theme"));
        assert!(s.contains("radio-toggle"));
    }

    fn provider_info(name: &str, fs: bool) -> TimelineProviderInfo {
        TimelineProviderInfo {
            display_name: name.to_owned(),
            path_is_filesystem: fs,
        }
    }

    #[test]
    fn timeline_entry_label_navigate_falls_back_to_provider_name_when_path_none() {
        let from_id = {
            let mut a = sicompass_sdk::ffon::IdArray::new();
            a.push(0);
            a
        };
        let to_id = {
            let mut a = sicompass_sdk::ffon::IdArray::new();
            a.push(1);
            a
        };
        let entry = TimelineEntry::Navigate {
            provider_idx: 1,
            from_id,
            to_id,
            from_path: None,
            to_path: None,
            kind: sicompass_sdk::timeline::NavKind::ArrowDown,
        };
        let providers = vec![
            provider_info("File Browser", true),
            provider_info("Email Client", false),
        ];
        let s = timeline_entry_label(&entry, &providers);
        assert!(
            s.contains("File Browser"),
            "expected origin provider name in {:?}",
            s
        );
        assert!(
            s.contains("Email Client"),
            "expected destination provider name in {:?}",
            s
        );
        assert!(
            !s.contains("?"),
            "no `?` when provider names are available: {:?}",
            s
        );
    }

    #[test]
    fn timeline_entry_label_filesystem_path_keeps_slashes() {
        let mut id = sicompass_sdk::ffon::IdArray::new();
        id.push(0);
        let entry = TimelineEntry::Navigate {
            provider_idx: 0,
            from_id: id.clone(),
            to_id: id,
            from_path: Some("/home/nico".to_owned()),
            to_path: Some("/home/nico/Documents".to_owned()),
            kind: sicompass_sdk::timeline::NavKind::ArrowRight,
        };
        let providers = vec![provider_info("file browser", true)];
        let s = timeline_entry_label(&entry, &providers);
        assert!(s.contains("/home/nico"), "fs paths render verbatim: {s}");
        assert!(
            s.contains("/home/nico/Documents"),
            "fs paths keep slashes: {s}"
        );
        // The outer from→to join is ` > ` for every Navigate label, but the
        // *segments inside an fs path* must NOT be breadcrumb-split.
        assert!(
            !s.contains("home > nico"),
            "fs path segments must not be split by breadcrumb separator: {s}",
        );
    }

    #[test]
    fn timeline_entry_label_non_filesystem_path_uses_breadcrumb() {
        let mut id = sicompass_sdk::ffon::IdArray::new();
        id.push(0);
        let entry = TimelineEntry::Navigate {
            provider_idx: 0,
            from_id: id.clone(),
            to_id: id,
            from_path: Some("/Available programs:".to_owned()),
            to_path: Some("/Available programs:/Email".to_owned()),
            kind: sicompass_sdk::timeline::NavKind::ArrowRight,
        };
        let providers = vec![provider_info("settings", false)];
        let s = timeline_entry_label(&entry, &providers);
        // No leading slashes, no `/section/item` separator — replaced with `›`.
        assert!(
            !s.contains("/Available"),
            "non-fs paths must drop leading slash: {s}"
        );
        assert!(
            !s.contains(":/Email"),
            "non-fs paths must replace `/` with breadcrumb: {s}"
        );
        assert!(
            s.contains("Available programs:"),
            "breadcrumb keeps segment text: {s}"
        );
        assert!(s.contains("Email"), "breadcrumb keeps tail segment: {s}");
        assert!(
            s.contains(" > "),
            "non-fs descent uses ` > ` separator: {s}"
        );
    }

    #[test]
    fn timeline_entry_label_non_filesystem_root_falls_back_to_display_name() {
        // current_path="/" (provider root) on a non-fs provider must read as
        // the display_name, not an empty / slash-only string.
        let mut id = sicompass_sdk::ffon::IdArray::new();
        id.push(0);
        let entry = TimelineEntry::Navigate {
            provider_idx: 0,
            from_id: id.clone(),
            to_id: id,
            from_path: Some("/".to_owned()),
            to_path: Some("/".to_owned()),
            kind: sicompass_sdk::timeline::NavKind::ArrowDown,
        };
        let providers = vec![provider_info("settings", false)];
        let s = timeline_entry_label(&entry, &providers);
        assert!(
            s.contains("settings"),
            "root non-fs path falls back to display_name: {s}"
        );
        assert!(
            !s.contains('/'),
            "root non-fs path must not render a bare slash: {s}"
        );
    }
}

#[cfg(test)]
mod markup_scope_tests {
    use super::*;
    use sicompass_sdk::provider::Provider;

    struct Fixture {
        markup: bool,
    }

    impl Provider for Fixture {
        fn name(&self) -> &str {
            "fixture"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            Vec::new()
        }
        fn markup(&self) -> bool {
            self.markup
        }
    }

    fn id(path: &[usize]) -> IdArray {
        let mut id = IdArray::new();
        for &p in path {
            id.push(p);
        }
        id
    }

    fn tree(markup: bool, root: FfonElement, cursor: &[usize]) -> AppRenderer {
        let mut r = AppRenderer::new();
        r.providers.push(Box::new(Fixture { markup }));
        r.ffon = vec![root];
        r.current_id = id(cursor);
        r
    }

    fn obj(key: &str, children: &[FfonElement]) -> FfonElement {
        let mut element = FfonElement::new_obj(key);
        for child in children {
            element.as_obj_mut().unwrap().push(child.clone());
        }
        element
    }

    fn row(text: &str) -> FfonElement {
        FfonElement::new_str(text)
    }

    /// A provider with `rows`, the cursor on row `at` of them.
    fn renderer(markup: bool, rows: &[&str], at: usize) -> AppRenderer {
        let children: Vec<FfonElement> = rows.iter().map(|text| row(text)).collect();
        let mut r = tree(markup, obj("fixture", &children), &[0, at]);
        create_list_current_layer(&mut r);
        r
    }

    fn labels(r: &AppRenderer) -> Vec<&str> {
        r.total_list.iter().map(|i| i.label.as_str()).collect()
    }

    /// `l` says a row holds a link, whether it is the whole row or one of several.
    #[test]
    fn a_row_holding_links_says_l_in_its_prefix() {
        let prefix = |row: &str, markup: bool| {
            let r = renderer(markup, &[row], 0);
            r.total_list[0]
                .label
                .split(' ')
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        // Several targets are entered with Right, so the mark is an arrow right.
        let two = "First <link>a.ffon</link> second <link>b.ffon</link>";
        assert_eq!(prefix(two, false), "+l");
        assert_eq!(prefix(two, true), "+l");
        assert_eq!(prefix(r#"<a href="u">Go</a>"#, true), "-l");
        assert_eq!(
            prefix(&format!("{two}<video src=\"v.mp4\">V</video>"), true),
            "+lv"
        );
        assert_eq!(prefix("<button>f</button>Go <link>u</link>", false), "+b");
        assert_eq!(prefix("plain", false), "-");
    }

    /// `v` says a video, like `p` says a picture.
    #[test]
    fn a_row_holding_a_video_says_v_in_its_prefix() {
        let prefix = |row: &str, markup: bool| {
            let r = renderer(markup, &[row], 0);
            r.total_list[0]
                .label
                .split(' ')
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(prefix(r#"<video src="a.mp4">Trip</video>"#, true), "-v");
        assert_eq!(prefix(r#"<video>a.mp4</video>"#, true), "-v");
        assert_eq!(
            prefix(
                r#"<div><img src="a.jpg" alt="A"><video src="b.mp4">B</video></div>"#,
                true
            ),
            "+pv"
        );
        assert_eq!(prefix(r#"<img src="a.jpg" alt="A">"#, true), "-p");
        assert_eq!(
            prefix(r#"<button>go</button><video src="b.mp4">B</video>"#, true),
            "+b"
        );
        // Not markup, and an escaped one is only text.
        assert_eq!(prefix(r#"<video src="a.mp4">Trip</video>"#, false), "-");
        assert_eq!(prefix(&tags::escape(r#"<video src="a.mp4">"#), true), "-");

        // A row with a page under it says it too.
        let obj_prefix = |key: &str| {
            let mut folder = FfonElement::new_obj(key);
            folder.as_obj_mut().unwrap().push(FfonElement::new_str("x"));
            let r = tree(true, obj("fixture", &[folder]), &[0, 0]);
            let mut r = r;
            create_list_current_layer(&mut r);
            r.total_list[0]
                .label
                .split(' ')
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(obj_prefix(r#"<video src="a.mp4">Trip</video>"#), "+v");
        assert_eq!(
            obj_prefix(r#"<video src="a.mp4">T</video> <link>u</link>"#),
            "+lv",
            "two targets: Right goes in"
        );
        assert_eq!(obj_prefix("<link>u</link>"), "-l");
    }

    /// A `<b>` typed into a list of markup is text. It must not turn the row bold while
    /// it is typed or after it is saved, and editing the row again shows what was typed.
    #[test]
    fn typed_tags_in_a_list_of_markup_stay_text() {
        let typed = "<b>x</b> <input>y</input>";
        let r = renderer(true, &["<input>a</input>"], 0);
        let stored = tags::format_input(&crate::handlers::typed_for_row(&r, typed));
        assert!(!sicompass_sdk::markup::has_markup(&stored), "{stored}");
        let inner = tags::extract_input(&stored).expect("the row is still one input");
        assert_eq!(tags::strip_display(&inner), typed);

        assert_eq!(
            crate::handlers::value_of_row(&r, &tags::escape(typed)),
            typed
        );

        let r = renderer(false, &["<input>a</input>"], 0);
        assert_eq!(crate::handlers::typed_for_row(&r, "<b>x"), "<b>x");
        assert_eq!(crate::handlers::value_of_row(&r, r"\<b"), r"\<b");
    }

    /// A file named `<b>x` is a file named `<b>x`.
    #[test]
    fn a_provider_that_did_not_opt_in_keeps_every_bracket() {
        let r = renderer(false, &["<b>x</b>", "<style>li { color: red }</style>"], 0);
        assert_eq!(
            labels(&r),
            ["- <b>x</b>", "- <style>li { color: red }</style>"]
        );
        assert!(!r.sheets.markup_here());
    }

    #[test]
    fn a_provider_that_opted_in_shows_the_text_without_the_tags() {
        let r = renderer(true, &[r#"<h1 class="a">Title</h1>"#, "x <b>y</b> z"], 0);
        assert_eq!(labels(&r), ["- Title", "- x y z"]);
        assert!(r.sheets.markup_here());
    }

    #[test]
    fn the_older_tags_still_work_inside_markup() {
        let r = renderer(
            true,
            &["<div><button>f</button>Go</div>", "<p><link>u</link></p>"],
            0,
        );
        assert_eq!(labels(&r), ["-b Go", "-l u"]);
    }

    /// Row number is element number, which a lot of the app relies on.
    #[test]
    fn a_style_row_is_taken_out_of_the_tree() {
        let r = renderer(
            true,
            &["<style>li { color: #111 }</style>", "one", "two"],
            0,
        );
        assert_eq!(labels(&r), ["- one", "- two"]);
        assert_eq!(r.ffon[0].as_obj().unwrap().children.len(), 2);
        assert_eq!(r.current_id.last(), Some(0));
        assert!(r.sheets.markup_here());
    }

    #[test]
    fn the_cursor_stays_on_its_row_when_a_style_row_above_it_goes() {
        let r = renderer(true, &["one", "<style>x {}</style>", "two"], 2);
        assert_eq!(labels(&r), ["- one", "- two"]);
        assert_eq!(r.current_id.last(), Some(1));
        assert_eq!(r.list_index, 1);
    }

    #[test]
    fn a_style_row_applies_to_the_list_it_was_in() {
        let r = renderer(true, &["<style>li { color: #111 }</style>", "one"], 0);
        let style = r.sheets.row_style(None, false, &Default::default());
        assert_eq!(style.li.color, Some(0x111111FF));
    }

    #[test]
    fn a_list_of_only_a_style_row_is_empty_and_does_not_crash() {
        let r = renderer(true, &["<style>x {}</style>"], 0);
        assert!(labels(&r).is_empty());
    }

    /// Inside an FFON document it is markup whatever the provider around it says.
    #[test]
    fn a_document_is_markup_inside_a_provider_that_is_not() {
        let page = obj(
            "Go <link>page.json</link>",
            &[
                row("<style>li { color: #111 }</style>"),
                row("<h1>Hello</h1>"),
            ],
        );
        let root = obj("fixture", &[page, row("<b>literal</b>")]);
        let mut r = tree(false, root, &[0, 0, 0]);
        crate::handlers::mark_document(&mut r, &id(&[0, 0]));
        create_list_current_layer(&mut r);
        assert_eq!(labels(&r), ["- Hello"]);
        assert!(r.sheets.markup_here());
        // The rows beside the document are still the provider's.
        r.current_id = id(&[0, 1]);
        create_list_current_layer(&mut r);
        assert!(!r.sheets.markup_here());
        assert!(labels(&r).contains(&"- <b>literal</b>"), "{:?}", labels(&r));
    }

    #[test]
    fn a_list_takes_the_classes_of_its_row() {
        let album = obj(
            r#"<div class="album">Trip</div>"#,
            &[
                row("<style>ul.album li { color: #111 }</style>"),
                row("photo"),
            ],
        );
        let mut r = tree(true, obj("fixture", &[album]), &[0, 0, 0]);
        create_list_current_layer(&mut r);
        let style = r.sheets.row_style(None, false, &Default::default());
        assert_eq!(style.li.color, Some(0x111111FF));
    }

    /// The levels below too, when a search walks them without visiting.
    #[test]
    fn a_walk_over_levels_below_skips_style_rows_and_tags() {
        let sub = obj(
            "<b>Sub</b>",
            &[row("<style>x {}</style>"), row("<p>inner</p>")],
        );
        let mut r = tree(true, obj("fixture", &[sub]), &[0, 0]);
        create_list_scroll(&mut r);
        assert_eq!(labels(&r), ["+ Sub", "- inner"]);
        create_list_extended_search(&mut r);
        assert_eq!(labels(&r), ["+ Sub", "- inner"]);
    }

    /// The same walk over rows nobody wrote as markup.
    #[test]
    fn a_walk_outside_the_scope_keeps_every_bracket() {
        let sub = obj("<b>Sub</b>", &[row("<style>x {}</style>")]);
        let mut r = tree(false, obj("fixture", &[sub]), &[0, 0]);
        create_list_scroll(&mut r);
        assert_eq!(labels(&r), ["+ <b>Sub</b>", "- <style>x {}</style>"]);
    }

    /// Enter changes the row, so the box or the circle comes first, and the letters
    /// after it say what `i` and `a` reach.
    #[test]
    fn a_toggle_says_what_it_holds_after_its_own_letters() {
        let row = |text: &str, radio: bool| {
            let label = build_str_label(text, radio);
            label.split_once(' ').unwrap().0.to_owned()
        };
        assert_eq!(row("<checkbox>x", false), "-c");
        assert_eq!(row("<checkbox checked>x", false), "-cc");
        assert_eq!(row("<checkbox>x <link>u</link>", false), "-cl");
        assert_eq!(
            row("<checkbox checked>x <button>f</button>y", false),
            "-ccb"
        );
        assert_eq!(row("<checkbox>x <image>a.png</image>", false), "-cp");
        assert_eq!(
            row(
                "<checkbox>x <image>a.png</image> <link>u</link> <button>f</button>y",
                false
            ),
            "-cplb"
        );
        assert_eq!(row("x", true), "-r");
        assert_eq!(row("x <link>u</link>", true), "-rl");
        assert_eq!(row("<checked>x", true), "-rc");
        assert_eq!(row("<checked>x <button>f</button>y", true), "-rcb");
        // An input in a group is still edited with `i`, and says so.
        assert_eq!(row("x <input>y</input>", true), "-i");
    }

    #[test]
    fn a_checkbox_with_a_link_has_a_dash_with_or_without_a_page_under_it() {
        let label = |key: &str| {
            build_obj_label(&FfonObject {
                key: key.to_owned(),
                children: vec![FfonElement::new_str("page")],
            })
        };
        assert_eq!(label("<checkbox>x"), "+c x");
        assert_eq!(label("<checkbox checked>x <button>f</button>y"), "+ccb x y");
        assert_eq!(label("<checkbox>x <link>u</link>"), "-cl x u");
        assert_eq!(label("<checkbox checked>x <link>u</link>"), "-ccl x u");
    }

    #[test]
    fn only_toggle_prefixes_count_as_toggles() {
        for p in [
            "-c", "-cc", "+c", "+cc", "-r", "-rc", "-cl", "-ccb", "-rcl", "-cplbv",
        ] {
            assert!(is_toggle_prefix(p), "{p}");
        }
        for p in ["-", "-l", "-b", "-ci", "+ci", "+R", "+r", "-i", "-rx", "c"] {
            assert!(!is_toggle_prefix(p), "{p}");
        }
    }

    #[test]
    fn a_row_without_its_toggle_tags() {
        let without = |row: &'static str| without_toggle_tags(row).into_owned();
        assert_eq!(without("plain <b>x</b>"), "plain <b>x</b>");
        assert_eq!(
            without("<checkbox>Go <a href=\"u\">t</a>"),
            "Go <a href=\"u\">t</a>"
        );
        assert_eq!(
            without("<checkbox checked>Go</checkbox> <b>x</b>"),
            "Go <b>x</b>"
        );
        assert_eq!(without("<checked>Go</checked> x"), "Go x");
        // Escaped, it is the row's own text.
        assert_eq!(without("\\<checkbox> x"), "\\<checkbox> x");
        assert_eq!(without("<checkbox>\\<checkbox> x"), "\\<checkbox> x");
    }

    /// A file of `lines`, numbered by source line, with the cursor on `at`.
    fn file_renderer(
        lines: &[&str],
        at: usize,
        mode: crate::app_state::LineNumbers,
    ) -> AppRenderer {
        let mut root = FfonElement::new_obj("root");
        for (n, line) in lines.iter().enumerate() {
            let row = tags::format_input(&format!("{}{line}", tags::format_src(n)));
            root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut id = IdArray::new();
        id.push(0);
        id.push(at);
        r.current_id = id;
        r.line_numbers = mode;
        create_list_current_layer(&mut r);
        r
    }

    fn numbers(r: &AppRenderer) -> Vec<Option<usize>> {
        r.total_list
            .iter()
            .enumerate()
            .map(|(at, item)| shown_line_number(r, item, at))
            .collect()
    }

    #[test]
    fn line_numbers_none_shows_no_number() {
        use crate::app_state::LineNumbers;
        let r = file_renderer(&["a", "b"], 0, LineNumbers::None);
        assert_eq!(numbers(&r), [None, None]);
    }

    #[test]
    fn line_numbers_absolute_counts_from_one() {
        use crate::app_state::LineNumbers;
        let r = file_renderer(&["a", "b", "c"], 1, LineNumbers::Absolute);
        assert_eq!(numbers(&r), [Some(1), Some(2), Some(3)]);
    }

    /// The cursor's row says where it is in the file, and the others how far away they are.
    #[test]
    fn line_numbers_relative_counts_from_the_cursor() {
        use crate::app_state::LineNumbers;
        let mut r = file_renderer(&["a", "b", "c", "d", "e"], 2, LineNumbers::Relative);
        assert_eq!(r.list_index, 2);
        assert_eq!(numbers(&r), [Some(2), Some(1), Some(3), Some(1), Some(2)]);
        // Nothing is rebuilt when the cursor moves.
        r.list_index = 4;
        assert_eq!(numbers(&r), [Some(4), Some(3), Some(2), Some(1), Some(5)]);
    }

    #[test]
    fn line_numbers_are_absolute_in_a_search() {
        use crate::app_state::LineNumbers;
        let mut r = file_renderer(&["a", "b", "c"], 0, LineNumbers::Relative);
        r.filtered_list_indices = vec![0, 2];
        assert_eq!(numbers(&r)[2], Some(3));
    }

    /// The setting is the text editor's: the lines of another editor (the
    /// spreadsheet's cells) get no number, and the text editor's still do.
    #[test]
    fn only_the_text_editor_numbers_its_lines() {
        use crate::app_state::LineNumbers;
        struct Named(&'static str);
        impl sicompass_sdk::provider::Provider for Named {
            fn name(&self) -> &str {
                self.0
            }
            fn has_editor_semantics(&self) -> bool {
                true
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                Vec::new()
            }
        }
        for (name, expected) in [("spreadsheet", None), ("texteditor", Some(1))] {
            let mut r = file_renderer(&["a", "b"], 0, LineNumbers::Absolute);
            r.providers.push(Box::new(Named(name)));
            assert_eq!(numbers(&r)[0], expected, "{name}");
        }
    }

    /// Only a line of a file has a number: not a folder's rows, and not an ordinary row.
    #[test]
    fn only_a_line_of_a_file_has_a_number() {
        use crate::app_state::LineNumbers;
        let mut root = FfonElement::new_obj("root");
        for row in ["plain", "<input>name</input>", "<file><input>a.txt</input>"] {
            root.as_obj_mut().unwrap().push(FfonElement::new_str(row));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;
        r.line_numbers = LineNumbers::Absolute;
        create_list_current_layer(&mut r);
        assert_eq!(numbers(&r), [None, None, None]);
    }
}
