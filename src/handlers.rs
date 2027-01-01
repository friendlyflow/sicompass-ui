//! Key handlers — equivalent to `handlers.c`.
//!
//! Each function corresponds to one key action and mutates `AppRenderer`
//! in-place. Rendering is triggered by setting `needs_redraw = true`.

use crate::app_state::{
    AppRenderer, CommandPhase, Coordinate, History, MAX_TABS, Task, WindowAction,
};
use crate::list;
use crate::provider::{LevelTexts, RowSegment, row_id};
use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id, next_layer_exists};
use sicompass_sdk::placeholders::{I_PLACEHOLDER, is_i_placeholder};
use sicompass_sdk::tags;

// ---------------------------------------------------------------------------
// Navigation
// ---------------------------------------------------------------------------

/// True while the Ctrl+O open dialog owns General-mode list navigation.
///
/// In this state `total_list` is a *filtered* view of the layer (non-`.json`
/// files are hidden), so an item's position in the list no longer equals its
/// raw FFON index. Movement therefore has to step `list_index` and derive
/// `current_id` from it via `sync_current_id_from_list`, exactly like the
/// search coordinates do — the raw `current_id ± 1` arithmetic in
/// `state::update_ids` would land the cursor on hidden entries.
fn open_flow_list_nav(r: &AppRenderer) -> bool {
    r.pending_file_browser_open && r.coordinate.is_general()
}

/// Whether moving in the active list moves `current_id` with it. Not in the
/// lists the app builds itself rather than reads off the FFON level: the colon
/// palettes (by `base()`, so the second colon layer too), meta, the timeline,
/// the manual and the tab overlays.
pub(crate) fn list_row_is_cursor_id(r: &AppRenderer) -> bool {
    r.coordinate.base() != Coordinate::Command
        && !matches!(
            r.coordinate,
            Coordinate::Meta
                | Coordinate::TimelineView
                | Coordinate::Manual
                | Coordinate::ModesManual
                | Coordinate::ConfirmCloseTab
                | Coordinate::Confirm
                | Coordinate::Paste
                | Coordinate::TabSwitcher
        )
}

/// Move selection up in the current list.
pub fn handle_up(r: &mut AppRenderer) {
    if open_flow_list_nav(r) {
        r.error_message.clear();
        if r.list_index > 0 {
            r.list_index -= 1;
            r.sync_current_id_from_list();
        }
        r.needs_redraw = true;
        return;
    }
    match r.coordinate.base() {
        Coordinate::VisualList => crate::visual::go(r, r.list_index.saturating_sub(1)),
        Coordinate::ScrollSearch => {
            if r.scroll_search_match_count > 0 {
                if r.scroll_search_current_match > 0 {
                    r.scroll_search_current_match -= 1;
                } else {
                    r.scroll_search_current_match = r.scroll_search_match_count - 1;
                }
                r.scroll_search_snap = true;
                r.scroll_search_needs_position = false; // user took explicit control
            }
            r.needs_redraw = true;
        }
        Coordinate::Scroll => {
            let step = r.cached_line_height.max(1);
            r.text_scroll_offset = (r.text_scroll_offset - step).max(0);
            r.needs_redraw = true;
        }
        Coordinate::SimpleSearch
        | Coordinate::Command
        | Coordinate::ExtendedSearch
        | Coordinate::Meta
        | Coordinate::Manual
        | Coordinate::TimelineView
        | Coordinate::ConfirmCloseTab
        | Coordinate::Paste
        | Coordinate::TabSwitcher => {
            r.error_message.clear();
            if r.list_index > 0 {
                r.list_index -= 1;
                if list_row_is_cursor_id(r) {
                    r.sync_current_id_from_list();
                }
                r.speak_current_element();
            }
            r.needs_redraw = true;
        }
        Coordinate::Insert => {
            r.needs_redraw = true;
        }
        _ => {
            crate::state::update_state(r, Task::ArrowUp, History::None);
            r.needs_redraw = true;
        }
    }
}

/// Move selection down in the current list.
pub fn handle_down(r: &mut AppRenderer) {
    if open_flow_list_nav(r) {
        r.error_message.clear();
        if r.list_index + 1 < r.active_list_len() {
            r.list_index += 1;
            r.sync_current_id_from_list();
        }
        r.needs_redraw = true;
        return;
    }
    match r.coordinate.base() {
        Coordinate::VisualList => crate::visual::go(r, r.list_index + 1),
        Coordinate::ScrollSearch => {
            if r.scroll_search_match_count > 0 {
                if r.scroll_search_current_match < r.scroll_search_match_count - 1 {
                    r.scroll_search_current_match += 1;
                } else {
                    r.scroll_search_current_match = 0;
                }
                r.scroll_search_snap = true;
                r.scroll_search_needs_position = false; // user took explicit control
            }
            r.needs_redraw = true;
        }
        Coordinate::Scroll => {
            let step = r.cached_line_height.max(1);
            let max_offset = (r.text_scroll_total_height - r.text_scroll_viewport_h).max(0);
            r.text_scroll_offset = (r.text_scroll_offset + step).min(max_offset);
            r.needs_redraw = true;
        }
        Coordinate::SimpleSearch
        | Coordinate::Command
        | Coordinate::ExtendedSearch
        | Coordinate::Meta
        | Coordinate::Manual
        | Coordinate::TimelineView
        | Coordinate::ConfirmCloseTab
        | Coordinate::Paste
        | Coordinate::TabSwitcher => {
            r.error_message.clear();
            let max_index = r.active_list_len().saturating_sub(1);
            if r.list_index < max_index {
                r.list_index += 1;
                if list_row_is_cursor_id(r) {
                    r.sync_current_id_from_list();
                }
                r.speak_current_element();
            }
            r.needs_redraw = true;
        }
        Coordinate::Insert => {
            // noop in insert modes
        }
        _ => {
            crate::state::update_state(r, Task::ArrowDown, History::None);
            r.needs_redraw = true;
        }
    }
}

/// Pop the last timeline entry if it is a `Structural` Insert/Append for a
/// transient placeholder that the caller is about to replace with a
/// higher-level `FsOp::Create` entry. Without this, every create flow leaves
/// two undo steps (the placeholder + the create) which would require two
/// ctrl-Z presses to fully reverse.
fn pop_last_placeholder_structural(r: &mut AppRenderer) {
    let tl = r.active_timeline_mut();
    if matches!(
        tl.entries.last(),
        Some(sicompass_sdk::timeline::TimelineEntry::Structural {
            op: sicompass_sdk::timeline::StructuralOp::Insert
                | sicompass_sdk::timeline::StructuralOp::Append,
            ..
        })
    ) {
        tl.entries.pop();
    }
}

/// Drop the per-keystroke `TextChunk` entries recorded while the user typed a
/// file/dir name, so the following `FsOp::Create`/`Rename` is the single undo
/// step for the whole operation. `session_start` is the timeline's mark
/// captured at insert-mode entry (`InsertSession::timeline_mark_at_start`).
/// No-op when there was no insert session.
fn collapse_typed_name_chunks(r: &mut AppRenderer, session_start: Option<usize>) {
    let Some(start) = session_start else { return };
    r.active_timeline_mut().rewind(start);
}

/// Push an `FsOp` entry onto the active tab's timeline.
fn record_fs_op(
    r: &mut AppRenderer,
    id: sicompass_sdk::ffon::IdArray,
    op: sicompass_sdk::timeline::FsOpKind,
    before: Option<FfonElement>,
    after: Option<FfonElement>,
) {
    let provider_idx = id.get(0).unwrap_or(0);
    let entry = sicompass_sdk::timeline::TimelineEntry::FsOp {
        provider_idx,
        id,
        op,
        before,
        after,
        side_effect: sicompass_sdk::timeline::FsSideEffect::None,
    };
    crate::state::record_entry(r, entry);
}

/// Disk layer for the unified placeholder-commit flow.
///
/// When a placeholder commit lands on a filesystem provider (file browser /
/// editor — `path_is_filesystem()`), the provider's `commit_edit` has already
/// created the file/dir on disk. Replace the transient placeholder `Structural`
/// timeline entry with a single `FsOp::Create`, then move the cursor onto the
/// freshly created item by name (filesystem providers do not keep a persistent
/// `I_PLACEHOLDER` after a non-empty directory is re-fetched).
///
/// Returns `true` when the active provider is filesystem-backed (the caller
/// then skips the in-memory repositioning); `false` otherwise.
fn record_placeholder_fs_create(
    r: &mut AppRenderer,
    undo_id: sicompass_sdk::ffon::IdArray,
    name: &str,
    undo_elem: FfonElement,
    session_start: Option<usize>,
    typed: &TypedRow,
) -> bool {
    let is_fs = r
        .current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.path_is_filesystem())
        .unwrap_or(false);
    if !is_fs {
        return false;
    }
    collapse_typed_name_chunks(r, session_start);
    pop_last_placeholder_structural(r);
    record_fs_op(
        r,
        undo_id,
        sicompass_sdk::timeline::FsOpKind::Create,
        None,
        Some(undo_elem),
    );
    reposition_after_placeholder_commit(r, name, typed);
    true
}

/// Rebuild the current list and move the cursor onto the item just committed
/// from a placeholder, located by name. Used after a placeholder commit whose
/// undo step is already recorded — either by `record_placeholder_fs_create`
/// (an `FsOp::Create`) or by the provider itself (e.g. the text editor's
/// first-line write into an empty file, which emits its own `ProviderOp`).
///
/// Several rows may read the same (two notes with one text). Of those it is the one
/// whose id was not there before, and else the one nearest to where it was typed.
fn reposition_after_placeholder_commit(r: &mut AppRenderer, name: &str, typed: &TypedRow) {
    list::create_list_current_layer(r);
    // Labels render as "{prefix} {content}" (e.g. "-i file.txt"); match the
    // content after the first space.
    let reads_as_typed = |item: &crate::app_state::RenderListItem| {
        item.label
            .split_once(' ')
            .map(|(_, c)| c)
            .unwrap_or(&item.label)
            == name
    };
    let is_known = |item: &crate::app_state::RenderListItem| {
        let at = item.id.last().unwrap_or(0);
        get_ffon_at_id(&r.ffon, &item.id)
            .and_then(|rows| rows.get(at))
            .and_then(|row| row_id(elem_key(row)))
            .is_none_or(|id| typed.ids_before.contains(&id))
    };
    if let Some(i) = r
        .total_list
        .iter()
        .enumerate()
        .filter(|(_, item)| reads_as_typed(item))
        .min_by_key(|(_, item)| {
            let at = item.id.last().unwrap_or(0);
            (is_known(item), at.abs_diff(typed.at))
        })
        .map(|(i, _)| i)
        && let Some(id) = r.total_list.get(i).map(|it| it.id.clone())
    {
        r.current_id = id;
        r.list_index = i;
    }
}

/// Where a new row is being typed and which ids its list has, taken before the commit:
/// the refresh after it moves the cursor and gives the row its own id.
struct TypedRow {
    at: usize,
    ids_before: std::collections::HashSet<String>,
}

impl TypedRow {
    fn at_cursor(r: &AppRenderer) -> Self {
        TypedRow {
            at: r.current_id.last().unwrap_or(0),
            ids_before: get_ffon_at_id(&r.ffon, &r.current_id)
                .unwrap_or(&[])
                .iter()
                .filter_map(|row| row_id(elem_key(row)))
                .collect(),
        }
    }
}

fn elem_key(e: &FfonElement) -> &str {
    match e {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => &o.key,
    }
}

/// Push a `Navigate` entry for a search-exit commit (Enter / Right-at-end /
/// Left-at-cursor-0 inside SimpleSearch or ExtendedSearch). `from_id` is
/// supplied by the caller because
/// the logical origin of a search jump is `search_origin_id`, not the
/// renderer's current id at the moment of recording. `from_path` is captured
/// by the caller before any path-changing operation (e.g. `navigate_to_path`)
/// so it accurately reflects the pre-commit path.
fn record_search_exit_navigation(
    r: &mut AppRenderer,
    from_id: sicompass_sdk::ffon::IdArray,
    from_path: Option<String>,
    kind: sicompass_sdk::timeline::NavKind,
) {
    // Walking about in goto mode is choosing where the new tab starts.
    if r.coordinate == Coordinate::Goto {
        return;
    }
    let provider_idx = r.current_id.get(0).unwrap_or(0);
    // to_path follows the same depth gate as callers apply to from_path:
    // path tracking only matters *inside* a provider (depth >= 2). Without
    // this gate, a Tab+Enter at depth=1 on the same provider would yield
    // from_path=None vs to_path=Some(provider_path), falsely tripping the
    // "anything changed" branch and recording a phantom Navigate.
    let to_path = if r.current_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };
    // Skip recording when neither the cursor nor the path moved. The path
    // check is required because filebrowser descent resets `current_id` to
    // `[provider_idx, 0]` in the new directory — numerically equal to the
    // origin even though the user is now somewhere different.
    if from_id == r.current_id && from_path == to_path {
        return;
    }
    let entry = sicompass_sdk::timeline::TimelineEntry::Navigate {
        provider_idx,
        from_id,
        to_id: r.current_id.clone(),
        from_path,
        to_path,
        kind,
    };
    crate::state::record_entry(r, entry);
}

/// Recursively search `arr` for the first element whose key/text contains
/// `<id>{target}</id>`, returning its full path as an `IdArray`.
///
/// `base_id` must end with a dummy slot (e.g. `push(0)`) that gets overwritten
/// with the actual index at each level — mirrors `collect_items_recursive` in list.rs.
fn find_id_path(arr: &[FfonElement], base_id: &IdArray, target: &str) -> Option<IdArray> {
    for (i, elem) in arr.iter().enumerate() {
        let mut item_id = base_id.clone();
        item_id.set_last(i);
        let key = match elem {
            FfonElement::Obj(o) => o.key.as_str(),
            FfonElement::Str(s) => s.as_str(),
        };
        if tags::extract_id(key).as_deref() == Some(target) {
            return Some(item_id);
        }
        if let FfonElement::Obj(obj) = elem
            && !obj.children.is_empty()
        {
            let mut child_base = item_id.clone();
            child_base.push(0);
            if let Some(p) = find_id_path(&obj.children, &child_base, target) {
                return Some(p);
            }
        }
    }
    None
}

/// Whether the active provider's path is a real filesystem path.
pub(crate) fn active_path_is_filesystem(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.path_is_filesystem())
        .unwrap_or(false)
}

/// The path segment the provider is given when the cursor steps into the
/// `Obj` keyed `key`. For filesystem providers it is the `<input>` content,
/// not the display-stripped key: with "show properties" on, a directory key is
/// `drwxr-xr-x … <input>Downloads</input>`, and `strip_display` would keep the
/// permissions prefix and corrupt the path. Shared by Right and scroll mode's
/// prefetch so the two can never walk different paths.
pub(crate) fn nav_segment(key: &str, use_input_name: bool) -> String {
    if use_input_name {
        crate::provider::element_nav_name(key)
    } else {
        tags::strip_display(key).to_string()
    }
}

/// Navigate into the item at `r.current_id` without rebuilding the list.
/// Returns `true` if navigation happened.
pub fn navigate_right_raw(r: &mut AppRenderer) -> bool {
    let item_id = r.current_id.clone();

    if !next_layer_exists(&r.ffon, &item_id) {
        return false;
    }

    // Extract segment name (`nav_segment`, as `push_row` takes it) + whether the
    // Obj already has children (static vs lazy) + link URL.
    let use_input_name = active_path_is_filesystem(r);
    let (segment, has_children, link_url) = {
        let depth = item_id.depth();
        let last_idx = item_id.get(depth.saturating_sub(1)).unwrap_or(0);
        let rows = get_ffon_at_id(&r.ffon, &item_id).unwrap_or(&[]);
        match rows.get(last_idx) {
            Some(FfonElement::Obj(o)) => {
                let link = if tags::has_link(&o.key) {
                    tags::extract_link(&o.key)
                } else {
                    None
                };
                (
                    LevelTexts::of(rows, use_input_name).segment(&o.key),
                    !o.children.is_empty(),
                    link,
                )
            }
            _ => return false,
        }
    };

    // Handle <link> tags: resolve URL and load content as children.
    if let Some(url) = link_url {
        // Fragment-only link: jump the cursor to the matching <id> tag in the current page.
        if let Some(frag) = url.strip_prefix('#') {
            return jump_to_fragment(r, &item_id, frag);
        }

        if !has_children {
            let (children, is_document) = resolve_link(&url);
            if children.is_empty() {
                return false;
            }
            let depth = item_id.depth();
            let last_idx = item_id.get(depth.saturating_sub(1)).unwrap_or(0);
            if let Some(siblings) = crate::provider::get_ffon_at_id_mut(&mut r.ffon, &item_id)
                && let Some(FfonElement::Obj(obj)) = siblings.get_mut(last_idx)
            {
                obj.children = children;
            }
            if is_document {
                mark_document(r, &item_id);
            }
        }
        let mut new_id = item_id;
        new_id.push(0);
        r.current_id = new_id;
        return true;
    }

    if has_children {
        // A list that holds only its meta offers the `i` row too.
        if let Some(FfonElement::Obj(obj)) =
            crate::provider::get_ffon_at_id_mut(&mut r.ffon, &item_id)
                .and_then(|rows| rows.get_mut(item_id.last().unwrap_or(0)))
        {
            crate::provider::seed_insert_placeholder(&mut obj.children);
        }
        // In-place navigation: the object already has children (pre-loaded).
        // Push the path segment so the provider path stays in sync with the navigation
        // depth — mirrors C's providerNavigateRight which always pushes (shouldPushPath =
        // currentId.depth > 1). Skip at depth 1 (that's choosing which provider to enter,
        // not a real path segment).
        if item_id.depth() >= 2 {
            crate::provider::push_row(r, &segment);
        }
        let mut new_id = item_id;
        new_id.push(0);
        r.current_id = new_id;
    } else {
        // A session view has nothing to lazily load: its `fetch()` returns the
        // whole conversation regardless of depth, so grafting it here would fill
        // this Obj with a copy of the list the cursor is standing in. A childless
        // row there, the input slot among them, is simply a dead end, so Right
        // does nothing.
        if in_session_view(r) {
            return false;
        }
        // No children loaded yet. Fetch this Obj's level from the provider and
        // graft it onto the Obj in place, then descend one level. For
        // filesystem/server-backed providers the `fetch()` is the directory or
        // room read — the disk layer riding on top of the in-memory model.
        // In-memory providers whose children are pre-attached take the
        // `has_children` branch above and never reach here. Grafting onto the
        // target Obj (never rebuilding the provider root) keeps user-added
        // sibling nodes intact.
        if item_id.depth() >= 2 {
            crate::provider::push_row(r, &segment);
        }
        let provider_idx = item_id.get(0).unwrap_or(0);
        let mut children = match r.providers.get_mut(provider_idx) {
            Some(p) => {
                let c = p.fetch();
                if let Some(err) = p.take_error() {
                    r.error_message = err;
                }
                c
            }
            None => Vec::new(),
        };
        // Empty container → seed the `i` insert placeholder so the user can
        // create children by typing (renders as "i", not "-i"). In the terminal,
        // whose folder tree is read-only, the placeholder is inert — but the
        // descent itself has to work: `:` runs the shell in the folder being
        // listed, so a folder with no subfolders is only reachable as a working
        // directory by stepping into it first.
        crate::provider::seed_insert_placeholder(&mut children);
        let last_idx = item_id.last().unwrap_or(0);
        if let Some(siblings) = crate::provider::get_ffon_at_id_mut(&mut r.ffon, &item_id)
            && let Some(FfonElement::Obj(obj)) = siblings.get_mut(last_idx)
        {
            obj.children = children;
        }
        let mut new_id = item_id;
        new_id.push(0);
        r.current_id = new_id;
    }

    true
}

/// What a followed link shows while a renderer plugin works on its page.
/// [`apply_rendered_pages`] recognises it to know the link is still waiting.
pub const LINK_LOADING: &str = "Loading…";

/// Put the pages renderer plugins finished under the links that asked for
/// them (see [`sicompass_sdk::url_fetcher`]). Returns `true` when the level the
/// cursor is on changed, after rebuilding its list.
///
/// A link is only filled while it still shows [`LINK_LOADING`]: if the user
/// followed it again, or the tree was rebuilt, the answer has nowhere to go
/// and is dropped.
pub fn apply_rendered_pages(r: &mut AppRenderer) -> bool {
    // Only the pages a link here waits for: another renderer in the process
    // (a second window, a parallel test) may be waiting for the rest.
    // This runs every frame, and the tree can be very large, so the links are only
    // looked for once a page is there.
    if !a_page_is_rendered() {
        return false;
    }
    let mut waiting = Vec::new();
    collect_waiting_links(&r.ffon, &mut waiting);
    if waiting.is_empty() {
        return false;
    }
    let pages =
        sicompass_sdk::url_fetcher::take_rendered_where(|url| waiting.iter().any(|w| w == url));
    if pages.is_empty() {
        return false;
    }
    let mut filled = Vec::new();
    for (url, page) in pages {
        let page = if page.is_empty() {
            vec![FfonElement::new_str(format!("{url} has no content"))]
        } else {
            page
        };
        let mut id = IdArray::new();
        fill_waiting_links(&mut r.ffon, &url, &page, &mut id, &mut filled);
    }
    // The cursor stands on a placeholder that was just replaced when its
    // parent is one of the filled links.
    let cursor_parent = {
        let mut p = r.current_id.clone();
        p.pop();
        p
    };
    if filled.contains(&cursor_parent) {
        r.current_id.set_last(0);
        list::create_list_current_layer(r);
        r.needs_redraw = true;
        return true;
    }
    false
}

/// Whether a renderer plugin has finished a page nobody took yet. Takes none.
fn a_page_is_rendered() -> bool {
    let any = std::cell::Cell::new(false);
    sicompass_sdk::url_fetcher::take_rendered_where(|_| {
        any.set(true);
        false
    });
    any.get()
}

/// Every link's URL in one row. A row can hold several, and only the page that was
/// asked for comes back, so which one it was needs no remembering.
fn links_in(key: &str) -> Vec<String> {
    tags::targets(key)
        .into_iter()
        .filter(|t| t.kind == tags::TargetKind::Link)
        .map(|t| t.value)
        .collect()
}

/// The URLs of every `<link>` still showing [`LINK_LOADING`].
fn collect_waiting_links(elems: &[FfonElement], out: &mut Vec<String>) {
    for e in elems {
        let FfonElement::Obj(o) = e else {
            continue;
        };
        let waiting = matches!(o.children.as_slice(), [FfonElement::Str(s)] if s == LINK_LOADING);
        let links = links_in(&o.key);
        if waiting && !links.is_empty() {
            out.extend(links);
        } else {
            collect_waiting_links(&o.children, out);
        }
    }
}

/// Replace the children of every `<link>` to `url` still showing
/// [`LINK_LOADING`], recording each filled link's id.
fn fill_waiting_links(
    elems: &mut [FfonElement],
    url: &str,
    page: &[FfonElement],
    id: &mut IdArray,
    filled: &mut Vec<IdArray>,
) {
    for (i, e) in elems.iter_mut().enumerate() {
        let FfonElement::Obj(o) = e else {
            continue;
        };
        id.push(i);
        let waiting = matches!(o.children.as_slice(), [FfonElement::Str(s)] if s == LINK_LOADING);
        if waiting && links_in(&o.key).iter().any(|link| link == url) {
            o.children = page.to_vec();
            filled.push(id.clone());
        } else {
            fill_waiting_links(&mut o.children, url, page, id, filled);
        }
        id.pop();
    }
}

/// Resolve a link URL (provider asset, local file, or HTTP) into FFON elements.
/// Mirrors C's `resolveLinkToElements`.
pub(crate) fn resolve_link_to_elements(url: &str) -> Vec<FfonElement> {
    resolve_link(url).0
}

/// The rows a link leads to, and whether they are an FFON document, written as such:
/// its HTML-named tags and `<style>` rows mean what they say. A web page converted to
/// rows is not one.
pub(crate) fn resolve_link(url: &str) -> (Vec<FfonElement>, bool) {
    if sicompass_sdk::assets::is_uri(url) {
        (resolve_asset_link(url), true)
    } else if url.starts_with("http://") || url.starts_with("https://") {
        resolve_http_link(url)
    } else if url.ends_with(".ffon") {
        (
            sicompass_sdk::ffon::load_ffon_file(std::path::Path::new(url)).unwrap_or_default(),
            true,
        )
    } else {
        (
            sicompass_sdk::ffon::load_json_file(std::path::Path::new(url)).unwrap_or_default(),
            true,
        )
    }
}

/// Note that the row at `row` now holds an FFON document.
pub(crate) fn mark_document(r: &mut AppRenderer, row: &IdArray) {
    if let Some(text) = list::text_at(&r.ffon, row) {
        r.sheets.mark_document(row, &text);
    }
}

/// Resolve a `<link>` naming a provider asset — compiled into the binary for a
/// built-in, or a file in a plugin's own install directory.
///
/// Same format dispatch as the on-disk branch above: the binary FFON codec for
/// `.ffon`, JSON otherwise. Every failure returns an empty vec, exactly as
/// `load_json_file(...).unwrap_or_default()` does for a missing file — the caller
/// then leaves the cursor where it was rather than entering an empty node.
fn resolve_asset_link(uri: &str) -> Vec<FfonElement> {
    let Some(bytes) = sicompass_sdk::assets::resolve(uri) else {
        eprintln!("sicompass: no such asset '{uri}'");
        return Vec::new();
    };
    if uri.ends_with(".ffon") {
        return sicompass_sdk::ffon::deserialize_binary(&bytes);
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => sicompass_sdk::ffon::parse_json(text).unwrap_or_else(|e| {
            eprintln!("sicompass: asset '{uri}' is not FFON JSON: {e}");
            Vec::new()
        }),
        Err(e) => {
            eprintln!("sicompass: asset '{uri}' is not UTF-8: {e}");
            Vec::new()
        }
    }
}

/// Resolve an HTTP(S) link.
///
/// The body comes from whatever HTTP client the embedder registered (see
/// [`crate::http`]) and is then inspected: if it parses as JSON and passes
/// `is_ffon` it is a server-hosted FFON tree (parsed directly, no browser).
/// Otherwise it is treated as an HTML page and rendered through the
/// headless-Chromium fetcher. A real network error is reported in place — the
/// browser would not do better — so the link node still renders.
fn resolve_http_link(url: &str) -> (Vec<FfonElement>, bool) {
    let body = match crate::http::fetch_body(url) {
        Ok(b) => b,
        Err(e) => {
            return (
                vec![FfonElement::new_str(format!("Error loading {url}: {e}"))],
                false,
            );
        }
    };
    // A JSON FFON document is a server-hosted tier tree — parse it directly.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body)
        && sicompass_sdk::ffon::is_ffon(&value)
        && let Ok(elems) = serde_json::from_value::<Vec<FfonElement>>(value)
    {
        return (elems, true);
    }
    // Not FFON: an HTML page. A browser plugin renders it with Chrome and
    // answers later (see `apply_rendered_pages`). A renderer compiled into the
    // app answers at once. Without either, the page's plain HTML is what there
    // is: no script runs, so a page built by JavaScript shows little.
    if sicompass_sdk::url_fetcher::request_render(url) {
        return (vec![FfonElement::new_str(LINK_LOADING.to_owned())], false);
    }
    let rendered = sicompass_sdk::fetch_url_to_ffon(url);
    if !rendered.is_empty() {
        return (rendered, false);
    }
    let page = sicompass_sdk::ffon::html_to_ffon(&body, url);
    if page.is_empty() {
        (
            vec![FfonElement::new_str(format!("{url} has no content"))],
            false,
        )
    } else {
        (page, false)
    }
}

/// The raw key of the element the cursor is on, when it is an `Obj`.
///
/// Raw, not display text: the session list encodes each row's identity in an
/// `<id>` tag, which `strip_display` would throw away.
fn focused_obj_key(r: &AppRenderer) -> Option<String> {
    // `get_ffon_at_id` with the item's own id yields the slice *containing* it,
    // which is the idiom every other reader here uses.
    let id = r.current_list_item_id()?;
    let idx = id.last()?;
    match get_ffon_at_id(&r.ffon, &id).and_then(|a| a.get(idx)) {
        Some(sicompass_sdk::ffon::FfonElement::Obj(o)) => Some(o.key.clone()),
        _ => None,
    }
}

/// Put the cursor on the session row that `id` (or failing that `label`) names.
///
/// Called after swapping from a session back to its list, where
/// `apply_view_command` has just snapped the cursor to row 0 — the `new session`
/// button, which is not where the user was.
///
/// By id first, because two sessions can share a title. By label second, which
/// is what covers a session started from the prompt row: it has no row to have
/// come from, but the provider labels the live session with that same prompt
/// until Claude titles it. Once it is titled neither matches and the cursor
/// stays on the button, which is the old behaviour rather than a wrong row.
fn focus_session_row(r: &mut AppRenderer, id: Option<&str>, label: Option<&str>) {
    let Some(arr) = get_ffon_at_id(&r.ffon, &r.current_id) else {
        return;
    };
    // Only the session rows are `Obj`s; the button and any confirmation are
    // `Str`s, so this can never land on one of those.
    let keys: Vec<String> = arr
        .iter()
        .map(|e| match e {
            sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.clone(),
            sicompass_sdk::ffon::FfonElement::Str(_) => String::new(),
        })
        .collect();
    let found = id
        .and_then(|want| {
            keys.iter().position(|k| {
                !k.is_empty() && sicompass_sdk::tags::extract_id(k).as_deref() == Some(want)
            })
        })
        .or_else(|| {
            label.and_then(|want| {
                keys.iter()
                    .position(|k| !k.is_empty() && sicompass_sdk::tags::strip_display(k) == want)
            })
        });
    let Some(idx) = found else {
        return;
    };
    r.current_id.set_last(idx);
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.needs_redraw = true;
}

/// True when the cursor is on an `Obj`.
pub(crate) fn focused_is_obj(r: &AppRenderer) -> bool {
    focused_obj_key(r).is_some()
}

/// Ctrl+D / Delete on a session row: ask the provider about it.
///
/// Removes nothing. The provider answers by rendering a yes/no confirmation in
/// place of the row, and only the `yes` button deletes.
pub fn handle_session_row_delete(r: &mut AppRenderer) {
    let Some(key) = focused_obj_key(r) else {
        return;
    };
    let row = r.current_id.last().unwrap_or(0);
    r.error_message.clear();
    crate::provider::handle_command(r, VIEW_CMD_DELETE_SESSION, &key, 1);
    // Not `apply_view_command_on`: this is not a view swap. That one snaps the
    // cursor to the top of the new list, which here would be the `new session`
    // button — an Enter away from opening a prompt when the user meant to
    // answer a question.
    crate::provider::refresh_current_directory(r);
    // The confirmation stands where the row did: question, `no`, `yes`. Land on
    // `no`, so the answer already under the cursor is the safe one.
    let len = get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|a| a.len())
        .unwrap_or(0);
    r.current_id.set_last((row + 1).min(len.saturating_sub(1)));
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.needs_redraw = true;
}

/// Right on a session row: open that session.
///
/// A view swap, not a descent, and that is load-bearing rather than a
/// convenience. `navigate_right_raw` would push a level, which makes
/// [`below_session_level`] true and so stops `refresh_current_directory` ever
/// refreshing the transcript again — the streaming output would freeze. Swapping
/// in place keeps all three of the provider's lists at the depth every
/// session-view helper in this module assumes.
///
/// Returns `true` when it handled the key.
fn open_session_row(r: &mut AppRenderer) -> bool {
    if !in_session_list(r) {
        return false;
    }
    // Only the session rows are `Obj`s: the button and the new-session prompt
    // are `Str`s and fall through to the ordinary Right, which refuses them.
    let Some(key) = focused_obj_key(r) else {
        return false;
    };
    // Remembered now because the FFON cannot say it afterwards: the transcript
    // replaces this level, so the element above the cursor is the folder.
    r.session_view_parent_label = Some(sicompass_sdk::tags::strip_display(&key));
    r.session_view_row_id = sicompass_sdk::tags::extract_id(&key);
    apply_view_command_on(r, VIEW_CMD_OPEN_SESSION, &key, 1);
    true
}

/// Navigate into the selected item (Right key).
/// A key that has nothing to do on this row.
pub fn ignore_key(_r: &mut AppRenderer) {}

pub fn handle_right(r: &mut AppRenderer) {
    // Before `navigate_right_raw`, so a swap that leaves `current_id` alone does
    // not record a `TimelineEntry::Navigate` describing a move that never
    // happened.
    if open_session_row(r) {
        return;
    }
    let item_id = match r.current_list_item_id() {
        Some(id) => id,
        None => return,
    };
    // Path tracking only applies *inside* a provider (depth >= 2). At depth 1
    // the cursor is on a provider entry in the root list, so from_path stays
    // None to avoid bogus `/ → /` entries in the timeline view. Every plugin
    // reports a meaningful `current_path()` once you're inside it, so we no
    // longer restrict path tracking to the filebrowser.
    let pre_nav_id = item_id.clone();
    let path_before = if pre_nav_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };
    r.current_id = item_id;
    if navigate_right_raw(r) {
        finish_right(r, pre_nav_id, path_before);
    }
}

/// What every step into a level ends with, once `current_id` is inside it.
pub(crate) fn finish_right(r: &mut AppRenderer, pre_nav_id: IdArray, path_before: Option<String>) {
    // Reset the viewport to the top of the child listing — mirrors
    // `handle_left`. Without this, a scrolled-down position carried over
    // from a long parent folder leaves a shorter child list scrolled
    // entirely out of view, rendering as a blank list.
    r.scroll_offset = 0;
    list::create_list_current_layer(r);
    r.sync_current_id_from_list();
    r.caret.reset(sdl_ticks());
    // Emit a TimelineEntry::Navigate for the unified undo stack.
    let provider_idx = r.current_id.get(0).unwrap_or(0);
    // Gate to_path on destination depth too: after navigate_right_raw,
    // the cursor may sit at depth >= 2 even when origin was at depth 1,
    // so the descent into the provider is reflected as `None → /<path>`.
    let to_path = if r.current_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };
    let entry = sicompass_sdk::timeline::TimelineEntry::Navigate {
        provider_idx,
        from_id: pre_nav_id,
        to_id: r.current_id.clone(),
        from_path: path_before,
        to_path,
        kind: sicompass_sdk::timeline::NavKind::ArrowRight,
    };
    crate::state::record_entry(r, entry);
    speak_back_arrow(r);
    r.needs_redraw = true;
}

/// The shallowest depth Left can reach. A launcher's world is its one provider:
/// the list of providers above it is not something its user can do anything with.
fn left_floor(r: &AppRenderer) -> usize {
    // Out of the trash is Escape's, as out of a session is.
    if let Some(top) = crate::trash::top_depth(r) {
        return top;
    }
    if r.launcher_mode { 2 } else { r.top_depth() }
}

/// True when Left would leave the current list for its parent, which is what the
/// back arrow on the parent line says. A session's own level is a dead end for a
/// provider with no session list to step down to.
pub(crate) fn left_leaves_this_list(r: &AppRenderer) -> bool {
    if at_session_input_level(r) {
        return session_list_available(r);
    }
    r.current_id.depth() > left_floor(r)
}

/// What the back arrow says when a list is entered, in either direction: the
/// parent line is not in the accessibility tree, so without this a screen reader
/// user would never hear what the list belongs to. The left arrow is `la`, as the arrow
/// right of a row is `ra` (`accesskit_sdl::list_prefix_to_word`).
fn speak_back_arrow(r: &mut AppRenderer) {
    if !left_leaves_this_list(r) {
        return;
    }
    let parent = list::parent_line_text(r);
    if !parent.is_empty() {
        r.announce_provider_line(format!("la, {parent}"));
    }
}

/// Move the cursor to the element with `<id>fragment</id>` in the provider `from`
/// is in. An unresolved or empty fragment stays put.
pub(crate) fn jump_to_fragment(r: &mut AppRenderer, from: &IdArray, fragment: &str) -> bool {
    if fragment.is_empty() {
        return false;
    }
    let provider_idx = from.get(0).unwrap_or(0);
    let Some(FfonElement::Obj(provider_root)) = r.ffon.get(provider_idx) else {
        return false;
    };
    let mut base = IdArray::new();
    base.push(provider_idx);
    base.push(0); // dummy slot; set_last overwrites it at each level
    let Some(target_path) = find_id_path(&provider_root.children, &base, fragment) else {
        return false;
    };
    r.current_id = target_path;
    true
}

/// Navigate out to the parent level without rebuilding the list.
/// Returns `true` if navigation happened.
pub fn navigate_left_raw(r: &mut AppRenderer) -> bool {
    if r.current_id.depth() <= left_floor(r) {
        return false; // already at root
    }

    // A row with a <link> is no segment of the provider's path, so there is none to
    // take off.
    let parent_is_link = {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        let parent_idx = parent_id.last().unwrap_or(0);
        match get_ffon_at_id(&r.ffon, &parent_id).and_then(|a| a.get(parent_idx)) {
            Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) => tags::has_link(&obj.key),
            _ => false,
        }
    };

    // Unified in-memory navigation: the tree is held in `r.ffon` at full depth,
    // so Left is simply pop the provider path one segment and pop `current_id`
    // one level. No re-fetch — the parent level is already in memory.
    if !parent_is_link {
        crate::provider::pop_path(r);
    }
    r.current_id.pop();

    true
}

/// Navigate out to the parent level (Left key).
pub fn handle_left(r: &mut AppRenderer) {
    // Terminal: the shell's own level is a dead end for Left — leaving is
    // Escape's job alone. Consuming the key here is also what keeps the browse
    // path honest: `push_path`/`pop_path` are inert in the shell view, so
    // popping a level out of the shell would leave `browse_path` one directory
    // deeper than the cursor and the next descent would double the segment.
    // Deeper in (inside a message) Left is unchanged.
    if at_session_input_level(r) {
        // A session's parent is the list it was opened from, so Left goes there
        // — one level, which is Left's job, where Escape's is the whole layer.
        // Shape-gated, not name-gated: a provider with no such list (the
        // terminal) never advertises the id and keeps the flat refusal, which
        // is also what keeps `browse_path` honest there.
        if session_list_available(r) {
            // Taken, not cleared, and used *after* the swap: coming back to the
            // list should land on the session you were just in, the way Left
            // out of a folder lands on the folder you came from.
            let id = r.session_view_row_id.take();
            let label = r.session_view_parent_label.take();
            apply_view_command(r, VIEW_CMD_SESSION_LIST);
            focus_session_row(r, id.as_deref(), label.as_deref());
            return;
        }
        refuse_leaving_command_layer(r);
        return;
    }
    // In the list itself, Left means the folder listing — fired as the view
    // command rather than as a raw level pop, which would leave the provider's
    // browse path a directory deeper than the cursor.
    if r.coordinate.is_general() && in_session_list(r) {
        r.session_view_parent_label = None;
        r.session_view_row_id = None;
        apply_view_command(r, VIEW_CMD_BROWSE);
        return;
    }
    if crate::trash::at_top(r) {
        refuse_leaving_command_layer(r);
        return;
    }
    let parent = r.current_id.depth().saturating_sub(1);
    if leave_to_depth(r, parent) {
        speak_back_arrow(r);
        r.needs_redraw = true;
    }
}

/// Go out of the lists the cursor is in until it stands `depth` levels deep, as one step to
/// undo. Returns whether it got there.
pub(crate) fn leave_to_depth(r: &mut AppRenderer, depth: usize) -> bool {
    let pre_nav_id = r.current_id.clone();
    // Gate from_path on origin depth: at depth 1 (provider list) there is no
    // meaningful path to track. Every plugin reports its `current_path()`
    // once we're inside it, so this is no longer filebrowser-specific.
    let path_before = if pre_nav_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };
    while r.current_id.depth() > depth && navigate_left_raw(r) {}
    let moved = r.current_id.depth() < pre_nav_id.depth();
    if moved {
        r.scroll_offset = 0;
        list::create_list_current_layer(r);
        r.sync_current_id_from_list();
        r.caret.reset(sdl_ticks());
        // Emit a TimelineEntry::Navigate for the unified undo stack.
        let provider_idx = r.current_id.get(0).unwrap_or(0);
        // Gate to_path on destination depth: this can pop back to
        // depth 1, where the cursor leaves the provider's path zone.
        let to_path = if r.current_id.depth() >= 2 {
            Some(crate::provider::current_path(r).to_owned())
        } else {
            None
        };
        let entry = sicompass_sdk::timeline::TimelineEntry::Navigate {
            provider_idx,
            from_id: pre_nav_id,
            to_id: r.current_id.clone(),
            from_path: path_before.clone(),
            to_path,
            kind: sicompass_sdk::timeline::NavKind::ArrowLeft,
        };
        crate::state::record_entry(r, entry);
    }
    moved && r.current_id.depth() == depth
}

/// Walk back from `cur` consuming up to `budget` visual lines.
/// Always retreats at least one index when `cur > 0`.
fn step_back_by_lines(line_counts: &[usize], cur: usize, budget: usize) -> usize {
    if cur == 0 {
        return 0;
    }
    let mut i = cur;
    let mut consumed = 0usize;
    while i > 0 {
        let lines = line_counts.get(i - 1).copied().unwrap_or(1).max(1);
        if consumed > 0 && consumed + lines > budget {
            break;
        }
        consumed += lines;
        i -= 1;
        if consumed >= budget {
            break;
        }
    }
    i
}

/// Walk forward from `cur` consuming up to `budget` visual lines.
/// Always advances at least one index when `cur < max_id`.
fn step_forward_by_lines(line_counts: &[usize], cur: usize, max_id: usize, budget: usize) -> usize {
    if cur >= max_id {
        return max_id;
    }
    let mut i = cur;
    let mut consumed = 0usize;
    while i < max_id {
        let lines = line_counts.get(i).copied().unwrap_or(1).max(1);
        if consumed > 0 && consumed + lines > budget {
            break;
        }
        consumed += lines;
        i += 1;
        if consumed >= budget {
            break;
        }
    }
    i
}

/// Page up: one screen up (see [`page`]).
pub fn handle_page_up(r: &mut AppRenderer) {
    page(r, false);
}

/// Page down: one screen down (see [`page`]).
pub fn handle_page_down(r: &mut AppRenderer) {
    page(r, true);
}

/// PgUp/PgDn. Everywhere the view moves one screen, the way scroll mode moves its
/// text, and the cursor lands on whatever is at about the same height on screen as
/// before: a row, a target in element mode, a line in a text field, a match in
/// scroll search. When the view cannot move any further the cursor goes to the end
/// it was heading for. It always speaks, except in scroll mode and its search,
/// which are for reading with the eyes.
fn page(r: &mut AppRenderer, down: bool) {
    match r.coordinate.base() {
        Coordinate::Scroll => {
            let viewport_h = r.text_scroll_viewport_h;
            let max_offset = (r.text_scroll_total_height - viewport_h).max(0);
            r.text_scroll_offset = if down {
                (r.text_scroll_offset + viewport_h).min(max_offset)
            } else {
                (r.text_scroll_offset - viewport_h).max(0)
            };
        }
        Coordinate::ScrollSearch => {
            let viewport_h = r.text_scroll_viewport_h;
            let max_offset = (r.text_scroll_total_height - viewport_h).max(0);
            let old = r.text_scroll_offset.clamp(0, max_offset);
            let new = if down {
                (old + viewport_h).min(max_offset)
            } else {
                (old - viewport_h).max(0)
            };
            r.text_scroll_offset = new;
            r.scroll_search_needs_position = false;
            r.scroll_search_page = Some(crate::app_state::ScrollSearchPage {
                screen_y: r.scroll_search_current_match_y,
                down,
                moved: new != old,
            });
        }
        Coordinate::Insert | Coordinate::Normal | Coordinate::Visual => page_caret(r, down),
        Coordinate::InElement => crate::in_element::page(r, down),
        Coordinate::VisualList => {
            let len = r.active_list_len();
            if len > 0 {
                let to = page_list(r, r.list_index.min(len - 1), len, down);
                let view = (r.scroll_offset_exact, r.scroll_offset);
                crate::visual::go(r, to);
                (r.scroll_offset_exact, r.scroll_offset) = view;
            }
        }
        // The open dialog lists a filtered subset, so page by list position.
        Coordinate::General if open_flow_list_nav(r) => {
            r.error_message.clear();
            let before = focused_label(r);
            let len = r.active_list_len();
            if len > 0 {
                let cursor = r.list_index.min(len - 1);
                r.list_index = page_list(r, cursor, len, down);
                r.sync_current_id_from_list();
            }
            speak_if_unchanged(r, before);
        }
        Coordinate::General => {
            let before = focused_label(r);
            let hidden = crate::meta::hidden_at(r);
            let len = level_len(r).saturating_sub(usize::from(hidden.is_some()));
            if len > 0 {
                let at = r.current_id.last().unwrap_or(0);
                let cursor = crate::meta::row_of(r, at).unwrap_or(0).min(len - 1);
                let row = page_list(r, cursor, len, down);
                let view = (r.scroll_offset_exact, r.scroll_offset);
                let from = r.current_id.clone();
                // Back from the row on screen to its place in the list.
                let to = row + usize::from(hidden.is_some_and(|hidden| hidden <= row));
                r.current_id.set_last(to);
                list::cursor_moved(r, &from);
                // Rebuilding the list may reset the view: keep the page's.
                (r.scroll_offset_exact, r.scroll_offset) = view;
            }
            speak_if_unchanged(r, before);
        }
        Coordinate::SimpleSearch
        | Coordinate::ExtendedSearch
        | Coordinate::Command
        | Coordinate::Manual
        | Coordinate::Meta
        | Coordinate::TimelineView
        | Coordinate::Paste
        | Coordinate::TabSwitcher
        | Coordinate::ConfirmCloseTab => {
            r.error_message.clear();
            let len = r.active_list_len();
            if len > 0 {
                let cursor = r.list_index.min(len - 1);
                r.list_index = page_list(r, cursor, len, down);
                if list_row_is_cursor_id(r) {
                    r.sync_current_id_from_list();
                }
            }
            r.speak_current_element();
        }
        _ => {}
    }
    r.needs_redraw = true;
}

/// A page in a list of `len` rows with the cursor on `cursor`: sets the view's
/// first row and returns the new cursor ([`crate::layout::page_step`]).
///
/// It pages through the rows as the last frame laid them out, starting from the
/// row the next frame would draw first. Before a frame has drawn this list, each
/// row is as many lines tall as `cached_line_counts` says (one when it says
/// nothing), in the window less its header.
pub(crate) fn page_list(r: &mut AppRenderer, cursor: usize, len: usize, down: bool) -> usize {
    let (heights, viewport_h) =
        if r.cached_row_heights.len() == len && r.cached_list_viewport_h > 0.0 {
            (r.cached_row_heights.clone(), r.cached_list_viewport_h)
        } else {
            let line_height = r.cached_line_height.max(1);
            let heights = (0..len)
                .map(|i| {
                    let lines = r.cached_line_counts.get(i).copied().unwrap_or(1).max(1);
                    (lines as i32 * line_height) as f32
                })
                .collect();
            let lines = ((r.window_height / line_height) - 3).max(1);
            (heights, (lines * line_height) as f32)
        };
    let first = if r.scroll_offset_exact && r.scroll_offset >= 0 {
        crate::layout::first_visible_row_from(
            &heights,
            viewport_h,
            cursor,
            r.scroll_offset as usize,
        )
    } else {
        crate::layout::first_visible_row(&heights, viewport_h, cursor, r.scroll_offset)
    };
    let (new_first, new_cursor) =
        crate::layout::page_step(&heights, viewport_h, first, cursor, down);
    r.scroll_offset = new_first as i32;
    r.scroll_offset_exact = true;
    new_cursor
}

/// How many rows the list the cursor is in has in the tree.
fn level_len(r: &AppRenderer) -> usize {
    get_ffon_at_id(&r.ffon, &r.current_id).map_or(0, <[FfonElement]>::len)
}

/// The text of the row the cursor is on, to tell afterwards whether a key moved
/// the screen reader's focus.
pub(crate) fn focused_label(r: &AppRenderer) -> Option<String> {
    r.current_list_item().map(|item| item.label.clone())
}

/// Say the focused row when a key in General left the cursor on a row with the
/// same text as before: at an end of the list, or on a twin. A move to a row with
/// other text is already spoken, by the focus moving to a fresh node
/// (`ElementIds::for_row` in `accesskit_sdl.rs`), and saying it here as well
/// would say it twice.
pub(crate) fn speak_if_unchanged(r: &mut AppRenderer, before: Option<String>) {
    if focused_label(r) == before {
        r.speak_current_element();
    }
}

/// PgUp/PgDn in a text field: the caret moves a screen of wrapped lines, at the
/// same column, and the line it lands on is spoken. From the first or last line
/// it goes to the start or end of the text, as Up and Down do.
fn page_caret(r: &mut AppRenderer, down: bool) {
    let lines = insert_visual_lines(r);
    let line_height = r.cached_line_height.max(1) as f32;
    let screen = if r.cached_list_viewport_h > 0.0 {
        r.cached_list_viewport_h
    } else {
        r.window_height as f32
    };
    let count = ((screen / line_height) as usize).max(1);
    let mut pos = r.cursor_position.min(r.input_buffer.len());
    let mut goal = r
        .insert_goal
        .filter(|&(at, _)| at == pos)
        .map(|(_, col)| col);
    clear_selection(r);
    for _ in 0..count {
        let (next, next_goal) =
            sicompass_sdk::input::vertical(&r.input_buffer, &lines, pos, goal, down);
        let stuck = next == pos;
        pos = next;
        goal = next_goal;
        if stuck {
            break;
        }
    }
    r.cursor_position = pos;
    r.insert_goal = goal.map(|col| (pos, col));
    r.caret.reset(sdl_ticks());
    announce_caret_line(r);
    r.needs_redraw = true;
}

/// Say the line the caret is on, after Home, End or a page key in a text field
/// or a query. A password says a star a character, the way typing in it does,
/// and an empty line says "blank".
fn announce_caret_line(r: &mut AppRenderer) {
    if r.screen_reader_reads_field() {
        return;
    }
    let query = matches!(
        r.coordinate.base(),
        Coordinate::SimpleSearch | Coordinate::InputSearch
    );
    let buf = active_text_buf(r);
    let pos = r.cursor_position.min(buf.len());
    let lines = if query {
        sicompass_sdk::input::hard_lines(buf)
    } else {
        insert_visual_lines(r)
    };
    let line = lines
        .iter()
        .rev()
        .find(|l| l.start <= pos)
        .and_then(|l| buf.get(l.start..l.end.min(buf.len())))
        .unwrap_or("")
        .trim_end_matches(['\n', '\r']);
    // The stars first: that a password is only spaces is nobody's business.
    let text = if !query && r.masks_input() && !line.is_empty() {
        "*".repeat(line.chars().count())
    } else if line.trim().is_empty() {
        localized("speech-blank-line", "blank")
    } else {
        line.to_string()
    };
    announce_text(r, &text);
}

/// Ctrl+Home: the start of the whole thing, where Home is the start of a line.
/// The first row of a list (where every row is its own line, so Home does the
/// same), the first target of a grid or any row of targets, the first picture in
/// the big view, the start of a text field's whole text, the top in scroll mode.
/// In a search or a colon prompt the query is one line Home already covers, so it
/// is the first row of the list under it.
pub fn handle_ctrl_home(r: &mut AppRenderer) {
    whole_end(r, false);
}

/// Ctrl+End: the end of the whole thing. See [`handle_ctrl_home`].
pub fn handle_ctrl_end(r: &mut AppRenderer) {
    whole_end(r, true);
}

fn whole_end(r: &mut AppRenderer, last: bool) {
    match r.coordinate.base() {
        Coordinate::InElement => crate::in_element::go_to_end(r, last),
        Coordinate::VisualList => visual_end(r, last),
        Coordinate::Insert | Coordinate::Normal | Coordinate::Visual | Coordinate::InputSearch => {
            whole_text_end(r, last, false)
        }
        Coordinate::Scroll => {
            if last {
                handle_end(r);
            } else {
                handle_home(r);
            }
        }
        Coordinate::General
        | Coordinate::SimpleSearch
        | Coordinate::ExtendedSearch
        | Coordinate::Command
        | Coordinate::Manual
        | Coordinate::Meta
        | Coordinate::TimelineView
        | Coordinate::Paste
        | Coordinate::TabSwitcher
        | Coordinate::ConfirmCloseTab => list_end(r, last),
        _ => {}
    }
}

/// The first or last row in visual mode.
fn visual_end(r: &mut AppRenderer, last: bool) {
    let to = if last {
        r.active_list_len().saturating_sub(1)
    } else {
        0
    };
    crate::visual::go(r, to);
    r.scroll_offset = if last { -1 } else { 0 };
}

/// The first or last row of the list on screen, by position, so a filtered list
/// and the open dialog's visible entries count rather than the whole level: in
/// General (where every row is its own line, so the same row as Home and End,
/// without the double Home that climbs to the top), the searches, the colon
/// palettes and the app's own lists (the manual, meta, the timeline, the tab
/// overlays).
fn list_end(r: &mut AppRenderer, last: bool) {
    let len = r.active_list_len();
    if len > 0 {
        r.error_message.clear();
        r.list_index = if last { len - 1 } else { 0 };
        r.scroll_offset = if last { -1 } else { 0 };
        // The searches and the colon palettes have always moved `current_id`
        // with their cursor here, the app's own lists never do.
        if !matches!(
            r.coordinate,
            Coordinate::Meta
                | Coordinate::TimelineView
                | Coordinate::Manual
                | Coordinate::ModesManual
                | Coordinate::ConfirmCloseTab
                | Coordinate::Confirm
                | Coordinate::Paste
                | Coordinate::TabSwitcher
        ) {
            r.sync_current_id_from_list();
        }
        r.speak_current_element();
    }
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Mode transitions
// ---------------------------------------------------------------------------

/// Enter insert mode (cursor at start) on the current item.
pub fn handle_i(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    if on_add_placeholder(r) && refuse_new_row(r) {
        return;
    }
    clear_buffer_ready(r);
    // Stashed rather than assumed to be General: inside a terminal shell or a
    // claude session the at-rest coordinate is one of the colon-command
    // relabellings, and Escape has to land back on the one we came from.
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    // Detect permanent `*` placeholder elements (e.g. from email compose body).
    // `populate_input_buffer` sets input_prefix to the text before the `<input>` tag.
    if r.input_prefix.trim() == "i" {
        r.placeholder_insert_mode = true;
    }
    begin_insert_session(r);
    let ctx = (!r.input_buffer.is_empty()).then(|| r.input_buffer.clone());
    r.speak_mode_change(ctx);
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Enter append mode (cursor at end) on the current item.
pub fn handle_a(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    if on_add_placeholder(r) && refuse_new_row(r) {
        return;
    }
    clear_buffer_ready(r);
    // Stashed rather than assumed to be General: inside a terminal shell or a
    // claude session the at-rest coordinate is one of the colon-command
    // relabellings, and Escape has to land back on the one we came from.
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    // Detect permanent `*` placeholder elements (e.g. from email compose body).
    if r.input_prefix.trim() == "i" {
        r.placeholder_insert_mode = true;
    }
    begin_insert_session(r);
    let ctx = (!r.input_buffer.is_empty()).then(|| r.input_buffer.clone());
    r.speak_mode_change(ctx);
    r.cursor_position = r.input_buffer.len();
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Enter scroll mode (S key in General).
pub fn handle_s(r: &mut AppRenderer) {
    if !r.coordinate.is_general() && r.coordinate.base() != Coordinate::Manual {
        return;
    }
    // From the manual it is the manual that scrolls, with nothing to prefetch.
    r.manual_scroll = r.coordinate.base() == Coordinate::Manual;
    if r.manual_scroll {
        r.manual_index = r.list_index;
    } else {
        crate::scroll_fill::start(r);
    }
    let level = list::set_level_aside(r);
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Scroll;
    r.speak_mode_change(None);
    // Rebuild the list as the recursive flatten of the current list + sublists.
    list::create_list_current_layer(r);
    r.level_aside = level;
    crate::scroll_fill::shown(r);
    r.text_scroll_offset = -1; // sentinel: renderer computes initial offset (selected item at top)
    r.text_scroll_total_height = 0;
    r.needs_redraw = true;
}

/// Enter in a scroll sub-mode — navigate to the highlighted element in General
/// mode. The target is the item at `list_index`; the scroll search renderers
/// keep `list_index` on the current match so this works uniformly across plain
/// scroll mode and both search sub-modes.
pub fn handle_enter_scroll(r: &mut AppRenderer) {
    if !matches!(r.coordinate, Coordinate::Scroll | Coordinate::ScrollSearch) {
        return;
    }
    // The manual's lines are not elements to go to: Enter reads on from there in the
    // manual itself.
    if r.manual_scroll {
        let line = r.list_index;
        r.coordinate = r.manual_open;
        r.text_scroll_offset = 0;
        r.text_scroll_total_height = 0;
        r.scroll_search_match_count = 0;
        r.scroll_search_current_match = 0;
        r.scroll_search_needs_position = false;
        r.scroll_search_snap = false;
        r.input_buffer.clear();
        r.cursor_position = 0;
        list::create_list_current_layer(r);
        r.list_index = line.min(r.total_list.len().saturating_sub(1));
        r.speak_mode_change(None);
        r.needs_redraw = true;
        return;
    }
    let target = r.total_list.get(r.list_index).map(|it| it.id.clone());
    r.coordinate = rest_coordinate(r);
    r.text_scroll_offset = 0;
    r.text_scroll_total_height = 0;
    r.scroll_search_match_count = 0;
    r.scroll_search_current_match = 0;
    r.scroll_search_needs_position = false;
    r.scroll_search_snap = false;
    r.input_buffer.clear();
    r.cursor_position = 0;
    if let Some(id) = target {
        r.current_id = id;
    }
    // Rebuilds the parent layer (get_ffon_at_id strips the last index) and
    // restores list_index to the element matching current_id.last().
    list::create_list_current_layer(r);
    r.scroll_offset = -1;
    r.speak_mode_change(None);
    r.needs_redraw = true;
}

/// Open the list of the keys there are where the cursor is (Ctrl+M). Typing there filters
/// them, the way it filters the tab switcher's tabs.
pub fn handle_meta(r: &mut AppRenderer) {
    if !r.coordinate.is_general()
        && r.coordinate != Coordinate::InElement
        && r.coordinate != Coordinate::VisualList
        && r.coordinate.base() != Coordinate::Manual
    {
        return;
    }
    if r.coordinate.base() == Coordinate::Manual {
        r.manual_index = r.list_index;
    }
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Meta;
    // Typing filters the hints, like the tab switcher: fresh each time it opens.
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.fuzzy_match_positions.clear();
    r.speak_mode_change(None);
    r.list_index = 0;
    list::create_list_current_layer(r);
    r.needs_redraw = true;
}

/// Open the beginner's manual (Tab in General). It is a list of its own with no parent,
/// so it reads from the top whatever the list underneath is.
pub fn handle_manual(r: &mut AppRenderer) {
    if !r.coordinate.is_general() && r.coordinate != Coordinate::InElement {
        return;
    }
    r.manual_return = r.coordinate;
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Manual;
    r.manual_open = Coordinate::Manual;
    r.speak_mode_change(None);
    r.list_index = 0;
    list::create_list_current_layer(r);
    r.needs_redraw = true;
}

/// Open the modes manual (Ctrl+Shift+M): what every mode is for, a line to a mode, with the
/// cursor on the one the user is in. From a field, the field is kept aside the way Ctrl+:
/// keeps it, and refused in a password field like there.
pub fn handle_modes_manual(r: &mut AppRenderer) {
    let from = r.coordinate;
    let from_id = r.mode_id();
    let row = r.list_index;
    match from.base() {
        _ if from == Coordinate::ModesManual => return,
        Coordinate::General
        | Coordinate::InElement
        | Coordinate::VisualList
        | Coordinate::Manual => r.previous_coordinate = from,
        Coordinate::Insert if !r.input_is_password => stash_field(r, Vec::new(), Vec::new()),
        _ => return,
    }
    r.modes_manual_return = (from, row);
    r.coordinate = Coordinate::ModesManual;
    r.manual_open = Coordinate::ModesManual;
    r.scroll_offset = 0;
    list::create_list_current_layer(r);
    let line = |mode: &str| r.modes_manual.iter().position(|&id| id == mode);
    r.list_index = line(from_id)
        .or_else(|| line(from.id()))
        .or_else(|| line(from.base().id()))
        .unwrap_or(0);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.needs_redraw = true;
}

/// Open the per-tab Timeline inspection view (Z key in General).
pub fn handle_z(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::TimelineView;
    r.speak_mode_change(None);
    r.list_index = 0;
    list::create_list_current_layer(r);
    r.needs_redraw = true;
}

/// Ctrl+W — whereami: announce the position of the focus (header + breadcrumb
/// path) via the screen reader. Bound in every mode, since a Ctrl chord never
/// reaches a filter or an editor as typed text.
pub fn handle_whereami_any_mode(r: &mut AppRenderer) {
    r.speak_focus_position();
    r.needs_redraw = true;
}

/// Enter Tab search mode.
pub fn handle_tab(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::Scroll | Coordinate::ScrollSearch => {
            // Tab does nothing in scroll mode: Ctrl+F is its search.
        }
        // Not Insert: there Tab indents (`handle_tab_insert`), and Ctrl+: is
        // what searches the list from a field (`handle_ctrl_colon_insert`).
        Coordinate::General | Coordinate::Manual | Coordinate::VisualList => {
            r.search_in_manual = r.coordinate.base() == Coordinate::Manual;
            if r.search_in_manual {
                r.manual_index = r.list_index;
            }
            r.previous_coordinate = r.coordinate;
            r.search_origin_id = r.current_id.clone();
            r.coordinate = Coordinate::SimpleSearch;
            r.search_string.clear();
            r.cursor_position = 0;
            list::show_current_layer(r);
            let ctx = r
                .current_list_item()
                .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
            r.speak_mode_change(ctx);
            r.needs_redraw = true;
        }
        _ => {}
    }
}

/// A message of this crate's bundles in the language in use, or `fallback` when
/// none is registered.
pub(crate) fn localized(key: &str, fallback: &str) -> String {
    crate::shortcuts::register_translations();
    let text = sicompass_sdk::localize::t(key);
    if text == key {
        fallback.to_owned()
    } else {
        text
    }
}

/// Put an edit of the field's text, caret and selection in place, the way a
/// typed key does: recorded for undo, the caret solid, the row redrawn.
fn apply_field_edit(r: &mut AppRenderer, e: sicompass_sdk::input::Edited) {
    r.input_buffer = e.text;
    r.cursor_position = e.caret;
    r.selection_anchor = e.anchor;
    r.caret.reset(sdl_ticks());
    apply_insert_session_chunk(r);
    r.needs_redraw = true;
}

/// Tab in Insert: four spaces at the caret, or every selected line indented.
/// Nothing in a password field, where four invisible spaces would only ever be
/// a mistake.
pub fn handle_tab_insert(r: &mut AppRenderer) {
    if r.input_is_password {
        return;
    }
    let e = sicompass_sdk::input::indent(&r.input_buffer, r.cursor_position, r.selection_anchor);
    apply_field_edit(r, e);
    announce_text(r, &localized("speak-indent", "indent"));
}

/// Shift+Tab in Insert: the indent off the caret's line, or off every selected
/// line. Says so when there was none.
pub fn handle_shift_tab_insert(r: &mut AppRenderer) {
    match sicompass_sdk::input::unindent(&r.input_buffer, r.cursor_position, r.selection_anchor) {
        Some(e) => {
            apply_field_edit(r, e);
            announce_text(r, &localized("speak-unindent", "unindent"));
        }
        None => announce_text(r, &localized("speak-no-indent", "no indent")),
    }
}

/// Ctrl+: in Insert: one list to search from a field, and the row picked fills
/// it or runs. The rows, in order:
///
/// 1. what the provider completes a line with, words then whole lines (Claude's
///    skills and earlier prompts, the terminal's programs and earlier commands),
///    asked of every provider, not only one with a prompt,
/// 2. the provider's commands, where `:` has a palette of them,
/// 3. the other rows of the list the field is in.
///
/// The field is kept aside in [`crate::app_state::FieldStash`] while the list
/// is up: Escape puts it back as it was, and Enter puts it back with the row in
/// it (see [`handle_enter_field`]). Refused in a password field, and when there
/// is nothing to list.
pub fn handle_ctrl_colon_insert(r: &mut AppRenderer) {
    use crate::app_state::FieldRow;
    if r.coordinate != Coordinate::Insert || r.input_is_password {
        return;
    }
    let mut rows: Vec<crate::app_state::RenderListItem> = Vec::new();
    let mut kinds: Vec<FieldRow> = Vec::new();
    let mut push = |label: String, text: String, kind: FieldRow| {
        let mut id = IdArray::new();
        id.push(rows.len());
        rows.push(crate::app_state::RenderListItem {
            id,
            label,
            data: None,
            nav_path: Some(text),
            ext_prefix: None,
        });
        kinds.push(kind);
    };

    // A label is a prefix and its text: what a provider names is the text, so
    // its first word does not stand in the prefix column. An action is done
    // by Enter, like a command, so it is a button.
    for action in crate::provider::field_actions(r, &field_context(r)) {
        push(
            format!("-b {}", action.label),
            action.data,
            FieldRow::Action,
        );
    }
    let completions = crate::provider::completions(r);
    for w in completions.words {
        push(format!("- {}", w.label), w.data, FieldRow::Word);
    }
    for l in completions.lines {
        push(format!("- {}", l.label), l.data, FieldRow::Line);
    }
    if field_has_command_palette(r) {
        for cmd in crate::provider::get_commands(r) {
            let label = list::build_str_label(&format!("<button>{cmd}</button>{cmd}"), false);
            push(label, cmd, FieldRow::Command);
        }
    }
    let field_idx = r.current_id.last().unwrap_or(0);
    let level: Vec<(String, String)> = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .filter(|(i, _)| *i != field_idx)
                .filter_map(|(i, el)| {
                    let key = match el {
                        FfonElement::Str(s) => s.as_str(),
                        FfonElement::Obj(o) => o.key.as_str(),
                    };
                    let text = if sicompass_sdk::tags::has_input(key) {
                        let raw = sicompass_sdk::tags::extract_input(key).unwrap_or_default();
                        if r.sheets.markup_here() {
                            // As the field would show it, with no tags.
                            sicompass_sdk::markup::field_text(&raw)
                        } else {
                            value_of_row(r, &raw)
                        }
                    } else {
                        sicompass_sdk::tags::strip_display(key)
                    };
                    if text.trim().is_empty() || sicompass_sdk::tags::has_password(key) {
                        return None;
                    }
                    let label = r
                        .total_list
                        .iter()
                        .find(|it| it.id.last() == Some(i) && it.id.depth() == r.current_id.depth())
                        .map(|it| it.label.clone())
                        .unwrap_or_else(|| text.clone());
                    Some((label, text))
                })
                .collect()
        })
        .unwrap_or_default();
    for (label, text) in level {
        push(label, text, FieldRow::Row);
    }

    if rows.is_empty() {
        announce_text(
            r,
            &localized("speak-nothing-to-pick", "nothing to pick from here"),
        );
        return;
    }

    stash_field(r, rows, kinds);
    r.coordinate = Coordinate::Command;
    r.current_command = CommandPhase::Field;
    r.provider_command_name.clear();
    r.cursor_position = 0;
    r.scroll_offset = 0;
    list::create_list_current_layer(r);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Keep the open field aside while a list is up over it, with that list's own rows if it
/// has any. [`restore_field`] puts it back.
fn stash_field(
    r: &mut AppRenderer,
    rows: Vec<crate::app_state::RenderListItem>,
    kinds: Vec<crate::app_state::FieldRow>,
) {
    r.field_stash = Some(crate::app_state::FieldStash {
        input_buffer: std::mem::take(&mut r.input_buffer),
        cursor_position: r.cursor_position,
        selection_anchor: r.selection_anchor.take(),
        current_id: r.current_id.clone(),
        list_index: r.list_index,
        scroll_offset: r.scroll_offset,
        previous_coordinate: r.previous_coordinate,
        rows,
        kinds,
    });
    r.previous_coordinate = Coordinate::Insert;
}

/// The field being edited, as a provider is shown it: its text, caret and
/// selection.
fn field_context(r: &AppRenderer) -> sicompass_sdk::input::FieldContext {
    // The row as the provider sent it: once something is typed the live row is
    // rebuilt from the field and has lost what the provider put in it (`<src=N>`).
    let original = r.insert_session.as_ref().map(|s| &s.original_element);
    let live = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .and_then(|level| level.get(r.current_id.last().unwrap_or(0)));
    let row = original
        .or(live)
        .map(|el| match el {
            FfonElement::Str(s) => s.clone(),
            FfonElement::Obj(o) => o.key.clone(),
        })
        .unwrap_or_default();
    sicompass_sdk::input::FieldContext {
        text: r.input_buffer.clone(),
        caret: r.cursor_position.min(r.input_buffer.len()),
        anchor: r.selection_anchor.map(|a| a.min(r.input_buffer.len())),
        row,
    }
}

/// True where the field layer lists the provider's commands: where `:` in
/// general mode would open a palette of them. Not in a session (Claude, the
/// terminal) or a repository, whose commands swap views and are the app's to
/// run, and not in a provider with a prompt, whose completions are listed
/// instead.
fn field_has_command_palette(r: &AppRenderer) -> bool {
    !is_browse_then_session_provider(r)
        && !browse_then_view_is_open(r)
        && !browse_then_view_is_browsing(r)
        && !crate::provider::get_commands(r)
            .iter()
            .any(|c| c == sicompass_sdk::plugin_abi::COMPOSE_COMMAND)
}

/// Put the field back the way Ctrl+: or Ctrl+Shift+V found it, in Insert. `None` when no field
/// layer was open.
fn restore_field(r: &mut AppRenderer) -> Option<(Vec<crate::app_state::FieldRow>, usize)> {
    let stash = r.field_stash.take()?;
    // What was highlighted, as an index into the layer's own rows.
    let picked = field_pick(r);
    r.current_command = CommandPhase::None;
    r.provider_command_name.clear();
    r.coordinate = Coordinate::Insert;
    r.previous_coordinate = stash.previous_coordinate;
    r.input_buffer = stash.input_buffer;
    r.cursor_position = stash.cursor_position;
    r.selection_anchor = stash.selection_anchor;
    r.current_id = stash.current_id;
    list::create_list_current_layer(r);
    r.list_index = stash.list_index;
    r.scroll_offset = stash.scroll_offset;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
    Some((stash.kinds, picked.unwrap_or(usize::MAX)))
}

/// The highlighted row of the field layer, as an index into its rows. `None`
/// when the search matched nothing.
fn field_pick(r: &AppRenderer) -> Option<usize> {
    if r.filtered_list_indices.is_empty() {
        if r.search_found_nothing() || r.total_list.is_empty() {
            return None;
        }
        return Some(r.list_index);
    }
    r.filtered_list_indices.get(r.list_index).copied()
}

/// Escape in a list opened from a field: the field as it was, still being edited.
pub fn handle_escape_field(r: &mut AppRenderer) {
    if restore_field(r).is_none() {
        return;
    }
    let line = r.input_buffer.clone();
    r.speak_mode_change(Some(line));
}

/// Enter in the field layer, by the kind of row picked:
///
/// - a word goes in place of the word at the field's caret, with a space after
///   it, as Tab completes in second command mode,
/// - a line takes the place of the field's whole text,
/// - a row of the list goes in at the caret, in place of a selection,
/// - a command saves the field, as Enter in Insert does, then runs on its row,
/// - an action of the provider changes the field (the highlighted text made
///   bold), which stays in Insert with the caret and selection it gives.
///
/// Every fill is one more edit of the field, so Ctrl+Z takes it back.
pub fn handle_enter_field(r: &mut AppRenderer) {
    use crate::app_state::FieldRow;
    let text = r.current_list_item().and_then(|it| it.nav_path.clone());
    let Some((kinds, picked)) = restore_field(r) else {
        return;
    };
    let (Some(kind), Some(text)) = (kinds.get(picked).copied(), text) else {
        let line = r.input_buffer.clone();
        r.speak_mode_change(Some(line));
        return;
    };
    match kind {
        FieldRow::Word | FieldRow::Line => {
            r.selection_anchor = None;
            put_completion(
                &mut r.input_buffer,
                &mut r.cursor_position,
                &text,
                kind == FieldRow::Word,
            );
        }
        FieldRow::Row => {
            if has_selection(r) {
                delete_selection(r);
            }
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, &text);
            r.cursor_position = pos + text.len();
        }
        FieldRow::Action => {
            let field = field_context(r);
            if let Some(edited) = crate::provider::apply_field_action(r, &text, &field) {
                let len = edited.text.len();
                let boundary = |pos: usize, text: &str| {
                    let mut pos = pos.min(len);
                    while !text.is_char_boundary(pos) {
                        pos -= 1;
                    }
                    pos
                };
                r.cursor_position = boundary(edited.caret, &edited.text);
                r.selection_anchor = edited
                    .anchor
                    .map(|a| boundary(a, &edited.text))
                    .filter(|&a| a != r.cursor_position);
                r.input_buffer = edited.text;
            }
        }
        FieldRow::Command => {
            handle_enter_insert(r);
            if r.coordinate == Coordinate::Insert {
                // The field refused to save: stay in it, with what it said.
                return;
            }
            r.previous_coordinate = r.coordinate;
            r.coordinate = Coordinate::Command;
            r.current_command = CommandPhase::None;
            r.input_buffer.clear();
            r.cursor_position = 0;
            run_palette_command(r, text);
            return;
        }
    }
    apply_insert_session_chunk(r);
    let line = r.input_buffer.clone();
    r.speak_mode_change(Some(line));
}

/// Enter command mode (:).
pub fn handle_colon(r: &mut AppRenderer) {
    if r.current_id.depth() <= 1 {
        return;
    }
    // A session with a prompt: the second `:` writes a line for it. Asked
    // before the view swap below, which in a session only refuses.
    if compose_available(r) {
        open_compose(r);
        return;
    }
    // A browse-then-session provider's only two commands are the two halves of
    // one view swap (folder listing ⇄ session), so a one-item palette would be
    // pure ceremony: `:` fires the transition directly and never enters Command
    // mode.
    if is_browse_then_session_provider(r) {
        open_session_view(r);
        return;
    }
    // The same "a one-item palette would be pure ceremony" argument, for a
    // provider whose opened view *does* have a palette. Guarded on the command
    // being on offer, which is true only in the folder listing.
    if browse_then_view_is_browsing(r) {
        apply_view_command(r, VIEW_CMD_OPEN);
        return;
    }
    r.previous_coordinate = r.coordinate;
    // A browse-then-view provider's palette is the second colon layer: the
    // first one opened the view it belongs to. Naming it apart from an ordinary
    // palette is the only thing that tells the two layers apart by ear, and the
    // header reads "second command mode" to match the "first command mode" it
    // was opened from. Behaviour is identical — `base()` is `Command`.
    r.coordinate = if browse_then_view_is_open(r) {
        Coordinate::SecondCommand
    } else {
        Coordinate::Command
    };
    r.current_command = CommandPhase::None;
    r.provider_command_name.clear();
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.needs_redraw = true;
}

/// Command id every browse-then-session provider exposes to swap its list back
/// to the folder listing.
///
/// The *enter* half deliberately has no constant here: the terminal calls it
/// `shell` and claude calls it `session`, and [`open_session_view`] fires
/// whichever single transition the provider is currently advertising rather than
/// naming either. Only this one is shared, because it is what the app reads to
/// tell the two views apart.
pub(crate) const VIEW_CMD_BROWSE: &str = "browse";

/// Command id for the list of past sessions a browse-then-session provider can
/// offer between its folder listing and a session.
///
/// Advertised in three different states, which is what makes it useful to the
/// app rather than just to the provider: offered *alone* it is the transition
/// `:` fires; offered *with* `browse` and nothing else it says "this level is
/// the list"; offered alongside a further command it says "a session is up and
/// there is a list to go back to", which is what lets Left be decided by the
/// shape of `commands()` rather than by the provider's name. A provider with no
/// such list never mentions it and every path below leaves it alone.
pub(crate) const VIEW_CMD_SESSION_LIST: &str = "session list";

/// Command id that opens one row of that list. Dispatched with the row's key,
/// so unlike the swaps it is never fired blind.
pub(crate) const VIEW_CMD_OPEN_SESSION: &str = "session";

/// Command id asking to delete one row of that list. The provider answers by
/// rendering a confirmation; nothing is removed until that is answered.
pub(crate) const VIEW_CMD_DELETE_SESSION: &str = "delete session";

/// Command id for Enter on a `<button>` row of that list. The provider owns the
/// button vocabulary; the app only forwards the row.
pub(crate) const VIEW_CMD_ACTIVATE_ROW: &str = "activate row";

/// True for the providers laid out as "browse a folder tree, then `:` opens a
/// live session in the folder being listed": the terminal (a shell) and claude
/// (a `claude` child). Both expose the same two-view `commands()` contract, so
/// every helper below is written against the contract and only this pair of
/// functions names them.
///
/// Matched by name rather than a trait method: `sicompass-sdk` is consumed from
/// crates.io at a pinned version, so a new `Provider` hook would need a publish
/// round-trip. The app already identifies these this way for the live input
/// slot, the tab-switcher label, and the redraw path.
pub(crate) fn is_browse_then_session_name(name: &str) -> bool {
    matches!(name, "terminal" | "claude")
}

/// [`is_browse_then_session_name`] for the active provider. The by-name variant
/// exists because `restorable_nav` sees a bare provider slice, not the renderer.
pub(crate) fn is_browse_then_session_provider(r: &AppRenderer) -> bool {
    crate::provider::get_active_provider_ref(r)
        .is_some_and(|p| is_browse_then_session_name(p.name()))
}

/// Command id a browse-then-view provider offers while its folder listing is up.
pub(crate) const VIEW_CMD_OPEN: &str = "open repository";

/// Providers laid out as "browse a folder tree, then `:` opens a *view* on the
/// folder being listed", where that view is an ordinary tree with a command
/// palette of its own: the git client.
///
/// The browse half behaves exactly like [`is_browse_then_session_name`] — one
/// command on offer, so `:` fires it rather than showing a one-item palette.
/// The difference is what `:` means afterwards. A session has no palette and
/// `:` swaps back out of it; a repository has a palette full of git commands,
/// so joining the pair above would make every one of them unreachable.
///
/// Matched by name for the same reason as the pair above: `sicompass-sdk` is
/// consumed from crates.io at a pinned version, so a new `Provider` hook would
/// need a publish round-trip.
pub(crate) fn is_browse_then_view_name(name: &str) -> bool {
    matches!(name, "gitclient")
}

/// Command id that takes a browse-then-view provider back to its folder
/// listing, from any depth inside it.
///
/// Dispatched by name and deliberately **not** advertised in `commands()`:
/// Escape is the way out, and a palette entry doing the same thing would be a
/// second name for one action. `handle_command` matches the id whether or not
/// it is listed, the same way `"delete"` and `"toggle bookmark"` are reached.
pub(crate) const VIEW_CMD_CLOSE: &str = "close repository";

/// [`is_browse_then_view_name`] for the active provider, and only while it is
/// still in its folder listing. The opened view never offers `open repository`,
/// so `:` there falls through to the ordinary palette.
pub(crate) fn browse_then_view_is_browsing(r: &AppRenderer) -> bool {
    crate::provider::get_active_provider_ref(r).is_some_and(|p| is_browse_then_view_name(p.name()))
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == VIEW_CMD_OPEN)
}

/// True in a browse-then-view provider's opened view: the git client with a
/// repository open, at any depth inside it.
///
/// Read off the provider's identity plus the absence of `open repository`,
/// which is exactly how `in_session_view` reads its own state.
pub(crate) fn browse_then_view_is_open(r: &AppRenderer) -> bool {
    crate::provider::get_active_provider_ref(r).is_some_and(|p| is_browse_then_view_name(p.name()))
        && !browse_then_view_is_browsing(r)
}

/// True when the provider is currently showing its session rather than folders.
///
/// Read off `commands()`: the provider offers `browse` only while the session is
/// up, so the app never has to ask it for view state directly.
pub(crate) fn in_session_view(r: &AppRenderer) -> bool {
    is_browse_then_session_provider(r)
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == VIEW_CMD_BROWSE)
}

/// True when the provider is showing its list of past sessions.
///
/// Read off `commands()` like [`in_session_view`]: the list is the one state
/// that offers the session-list id *and* `browse` and nothing else.
pub(crate) fn in_session_list(r: &AppRenderer) -> bool {
    if !is_browse_then_session_provider(r) {
        return false;
    }
    let cmds = crate::provider::get_commands(r);
    cmds.iter().any(|c| c == VIEW_CMD_BROWSE)
        && cmds.iter().any(|c| c == VIEW_CMD_SESSION_LIST)
        && !cmds
            .iter()
            .any(|c| c != VIEW_CMD_BROWSE && c != VIEW_CMD_SESSION_LIST)
}

/// True when the provider advertises a session list — so a session has a parent
/// level to step back to, and Left there means something.
///
/// Shape, not name: the terminal never offers the id and keeps Left inert in its
/// shell, which is also what keeps its browse path in step with the cursor.
pub(crate) fn session_list_available(r: &AppRenderer) -> bool {
    in_session_view(r)
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == VIEW_CMD_SESSION_LIST)
}

/// The coordinate the app is *at rest* in right now: [`Coordinate::General`],
/// [`Coordinate::SessionFirstCommand`] in a view reached by `:`, or
/// [`Coordinate::Trash`] where the list is what is in the trash.
///
/// The single place the label for those views is decided, so every entry,
/// every exit and every return from a sub-mode agrees. A shell used to call
/// itself "general mode", which is what this fixes.
///
/// One ordinal per `:`: a shell, claude's list of past sessions, a session
/// opened from it and the git client's opened repository were all reached by
/// one `:`, so all are "first command mode", and what a second `:` opens is
/// "second command mode".
pub(crate) fn rest_coordinate(r: &AppRenderer) -> Coordinate {
    if crate::trash::here(r) {
        return Coordinate::Trash;
    }
    if crate::provider::get_active_provider_ref(r)
        .is_some_and(|p| is_browse_then_view_name(p.name()))
    {
        return if browse_then_view_is_browsing(r) {
            Coordinate::General
        } else {
            Coordinate::SessionFirstCommand
        };
    }
    if in_session_view(r) {
        Coordinate::SessionFirstCommand
    } else {
        Coordinate::General
    }
}

// ---------------------------------------------------------------------------
// Second command mode: writing a line for a session's prompt
// ---------------------------------------------------------------------------
//
// A provider opts in by listing `COMPOSE_COMMAND` in `commands()` while its
// list ends in a prompt (the terminal's shell, a claude session). `:` then
// opens `Coordinate::SecondCommand` with `CommandPhase::Compose`: the buffer is
// the line, the rows are what it can be written from (`Provider::completions`,
// asked once), Tab completes from the highlighted row, and Enter puts the line
// in the prompt and starts editing it there, so a second Enter runs or sends
// it. The app never learns what a program or a skill is.

/// Index of this level's trailing `<input>`, the live prompt, if it has one.
///
/// The `Obj` arm is by shape (an older terminal sends its prompt as an Obj with
/// its history under it). A browse listing never produces one (its directories
/// carry no tag).
///
/// Deliberately not [`snap_to_trailing_input`]: that one routes through
/// `is_live_input_slot`, which is keyed to the terminal and claude by name.
/// Loosening *it* is not an option, since it also decides whether Enter runs a
/// slot or commits an edit, and every `<input>` in the file browser is a file
/// name.
fn trailing_input_slot_index(r: &AppRenderer) -> Option<usize> {
    let arr = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)?;
    let is_slot = match arr.last()? {
        FfonElement::Obj(o) => sicompass_sdk::tags::has_input(&o.key),
        // This arm alone is keyed by name: an `<input>` Str is a far more
        // common shape (editor file content, a file-browser file, an email
        // compose field), and treating every trailing one as a live prompt
        // would make Enter run rows that are not prompts at all.
        //
        // The `i` placeholder the app seeds into every empty container is an
        // `<input>` Str too, and it belongs to whichever provider is active,
        // so the name gate alone does not exclude it.
        FfonElement::Str(s) => {
            !sicompass_sdk::placeholders::is_i_placeholder(s) && is_live_input_slot(r, s)
        }
    };
    is_slot.then(|| arr.len() - 1)
}

/// True when the cursor is standing on the provider's live prompt, the last
/// row of the session's level.
///
/// A `Str` only counts as the *last* row of its level. Elsewhere an editable
/// `Str` is an ordinary field, which Enter must edit rather than run.
fn cursor_on_live_input_slot(r: &AppRenderer, elem_text: &str, is_obj: bool) -> bool {
    if !is_live_input_slot(r, elem_text) {
        return false;
    }
    is_obj || (trailing_input_slot_index(r) == r.current_id.last())
}

/// True while a line is being written in second command mode.
pub(crate) fn in_compose(r: &AppRenderer) -> bool {
    r.coordinate.base() == Coordinate::Command && r.current_command == CommandPhase::Compose
}

/// True where `:` opens second command mode: the active provider lists
/// `COMPOSE_COMMAND`, and the user is browsing the list (not typing, where `:`
/// is a typed colon).
pub(crate) fn compose_available(r: &AppRenderer) -> bool {
    r.coordinate.is_general()
        && r.current_id.depth() > 1
        && crate::provider::get_commands(r)
            .iter()
            .any(|c| c == sicompass_sdk::plugin_abi::COMPOSE_COMMAND)
}

/// `:` in a session that has a prompt: open second command mode, with an empty
/// line and every row to write it from.
pub fn open_compose(r: &mut AppRenderer) {
    if !compose_available(r) {
        return;
    }
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::SecondCommand;
    r.current_command = CommandPhase::Compose;
    r.provider_command_name.clear();
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.scroll_offset = 0;
    r.compose = crate::provider::completions(r);
    list::create_list_current_layer(r);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// The highlighted row's text and whether it is a word (completed at the
/// caret) rather than a whole line. `None` when nothing is highlighted, or the
/// line matched nothing.
fn compose_selection(r: &AppRenderer) -> Option<(String, bool)> {
    let raw = if r.filtered_list_indices.is_empty() {
        if r.search_found_nothing() {
            return None;
        }
        r.list_index
    } else {
        *r.filtered_list_indices.get(r.list_index)?
    };
    let item = r.total_list.get(raw)?;
    let text = item.nav_path.clone()?;
    Some((text, raw < r.compose.words.len()))
}

/// Put the highlighted row in the line: a word in place of the word at the
/// caret, followed by a space (never a second one), a whole line in place of
/// everything. Returns `false` when there was nothing to put in.
fn complete_from_selection(r: &mut AppRenderer) -> bool {
    let Some((text, is_word)) = compose_selection(r) else {
        return false;
    };
    put_completion(&mut r.input_buffer, &mut r.cursor_position, &text, is_word);
    r.selection_anchor = None;
    true
}

/// Put a completion in `line`: a word in place of the word at the caret,
/// followed by a space (never a second one), a whole line in place of
/// everything. The caret ends up after what went in.
fn put_completion(line: &mut String, caret: &mut usize, text: &str, is_word: bool) {
    if is_word {
        let span = list::word_span_at(line, *caret);
        let followed_by_space = line[span.end..].starts_with(char::is_whitespace);
        let insert = if followed_by_space {
            text.to_owned()
        } else {
            format!("{text} ")
        };
        line.replace_range(span.clone(), &insert);
        *caret = span.start + insert.len();
        if followed_by_space {
            // Past the space that was already there.
            *caret += line[*caret..].chars().next().map_or(0, char::len_utf8);
        }
    } else {
        *line = text.to_owned();
        *caret = line.len();
    }
}

/// Tab in second command mode: complete the line from the highlighted row, and
/// say the line as it now reads.
pub fn handle_tab_compose(r: &mut AppRenderer) {
    if !complete_from_selection(r) {
        return;
    }
    list::create_list_current_layer(r);
    list::filter_compose(r);
    let line = r.input_buffer.clone();
    announce_text(r, &line);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// The id of the prompt for the level `id` is on, or the nearest level above it
/// that ends in one: the last row, an `<input>` that is not the `i` placeholder.
/// Not keyed by name, since the provider said it has a prompt by listing
/// `COMPOSE_COMMAND`.
fn prompt_slot_from(r: &AppRenderer, id: &IdArray) -> Option<IdArray> {
    let mut level = id.clone();
    while level.depth() > 1 {
        if let Some(arr) = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &level)
            && let Some(last) = arr.last()
        {
            let key = match last {
                FfonElement::Obj(o) => o.key.as_str(),
                FfonElement::Str(s) => s.as_str(),
            };
            if sicompass_sdk::tags::has_input(key)
                && !sicompass_sdk::placeholders::is_i_placeholder(key)
            {
                level.set_last(arr.len() - 1);
                return Some(level);
            }
        }
        let _ = level.pop();
    }
    None
}

/// Write `value` into the `<input>` of the row at `slot` (a Str or an Obj) and
/// tell the provider, so a refetch driven by streaming output keeps it.
fn fill_input_slot(r: &mut AppRenderer, slot: &IdArray, value: &str) {
    let idx = slot.last().unwrap_or(0);
    let typed = typed_for_row(r, value);
    let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, slot) else {
        return;
    };
    let Some(elem) = arr.get_mut(idx) else {
        return;
    };
    let key = match elem {
        FfonElement::Obj(o) => &mut o.key,
        FfonElement::Str(s) => s,
    };
    let (open, close) = ("<input>", "</input>");
    if let (Some(op), Some(cp)) = (key.find(open), key.rfind(close))
        && cp >= op
    {
        *key = format!(
            "{}{}{}",
            &key[..op],
            sicompass_sdk::tags::format_input(&typed),
            &key[cp + close.len()..],
        );
    }
    if let Some(p) = crate::provider::get_active_provider(r) {
        p.set_input_value(&typed);
    }
}

/// Leave second command mode for the mode it was opened from, with the line
/// and the rows dropped.
fn leave_compose(r: &mut AppRenderer) {
    r.current_command = CommandPhase::None;
    r.provider_command_name.clear();
    r.compose = Default::default();
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.coordinate = r.previous_coordinate;
    r.previous_coordinate = Coordinate::General;
}

/// Enter in second command mode: take the highlighted row as Tab would, put
/// the line in the prompt and start editing it there with the caret at the end,
/// so the next Enter runs or sends it.
///
/// The focus is what Enter takes, the way it is in every list. The line goes in
/// as written only when no row matches it.
pub fn handle_enter_compose(r: &mut AppRenderer) {
    complete_from_selection(r);
    let line = r.input_buffer.clone();
    leave_compose(r);
    let Some(slot) = prompt_slot_from(r, &r.current_id.clone()) else {
        list::create_list_current_layer(r);
        r.speak_mode_change(None);
        r.needs_redraw = true;
        return;
    };
    fill_input_slot(r, &slot, &line);
    r.current_id = slot;
    r.coordinate = rest_coordinate(r);
    r.previous_coordinate = Coordinate::General;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    // Bottom-anchor, so the prompt stays in view like every other path that
    // lands on it.
    r.scroll_offset = -1;
    // Reads the line back out of the row, opens a clean edit with the caret at
    // the end, and says "insert mode" with the line.
    handle_a(r);
}

/// True when the cursor has descended *below* the level the session list
/// occupies — into an assistant message's lines, a tool call, or the session
/// header.
///
/// A session provider's `fetch()` returns the **whole** conversation whatever
/// the cursor's depth, unlike a path-scoped provider that returns the children
/// of `current_path()`. Grafting that below the level it belongs to buries a
/// second copy of the conversation inside one of its own rows, which is what
/// both the streaming refresh and the lazy Right-fetch used to do.
///
/// The session's own depth is the depth `:` was pressed at, which
/// [`open_session_view`] records precisely because it cannot be recovered later.
/// With no record (a tab restored straight into a session) there is nothing to
/// compare against, so the caller keeps its previous behaviour.
pub(crate) fn below_session_level(r: &AppRenderer) -> bool {
    if !in_session_view(r) {
        return false;
    }
    r.session_view_return_id
        .as_ref()
        .is_some_and(|id| r.current_id.depth() > id.depth())
}

/// True when the cursor sits on the session's *own* list level — the one holding
/// the live input slot — rather than inside one of its rows.
///
/// The distinction matters for every "back out of the session" path: swapping
/// the view rebuilds whichever level the cursor is on, so doing it from inside
/// a row would graft the folder listing over that row's children instead.
/// Detected by the trailing element carrying `<input>`, which the browse
/// listing never produces (its directories carry no tag). Either element type
/// counts: the slot is a `-i` Str, and an older terminal sends a `+i` Obj with
/// its history under it.
pub(crate) fn at_session_input_level(r: &AppRenderer) -> bool {
    if !in_session_view(r) {
        return false;
    }
    sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .and_then(|arr| arr.last())
        .is_some_and(|e| match e {
            FfonElement::Obj(o) => sicompass_sdk::tags::has_input(&o.key),
            FfonElement::Str(s) => sicompass_sdk::tags::has_input(s),
        })
}

/// True in a colon command layer that only Escape may leave: a session view
/// (terminal shell, claude session) or the git client's opened repository, at
/// any depth inside it.
///
/// Read off the coordinate, which `rest_coordinate` keeps accurate on every list
/// rebuild, so a new provider adopting either pattern is covered for free.
pub(crate) fn in_escape_only_layer(r: &AppRenderer) -> bool {
    r.coordinate.is_session_view()
}

/// Refuse a key that would leave a colon command layer, and say why.
///
/// Every such refusal used to be silent (or, for a double Home, an endless
/// loop), which reads as a frozen app. The error lands in the header and is
/// spoken once by `announce_error_if_new`, naming the layer to escape.
pub(crate) fn refuse_leaving_command_layer(r: &mut AppRenderer) {
    crate::shortcuts::register_translations();
    let mode = r.coordinate.display_label();
    let mut args = sicompass_sdk::localize::Args::new();
    args.set("mode", mode.clone());
    let msg = sicompass_sdk::localize::t_args("escape-command-mode-first", &args);
    r.error_message = if msg == "escape-command-mode-first" {
        format!("press Escape to leave {mode} first")
    } else {
        msg
    };
    r.needs_redraw = true;
}

/// `:` in a browse-then-session provider — swap its list between the folder
/// browser and the session.
///
/// Direction *and identity* come from the provider's own `commands()`, which
/// offers exactly the transition that is available right now. That is why the
/// terminal's `shell` and claude's `session` are never named here: the app fires
/// whatever the provider is advertising, so a third provider adopting the
/// pattern needs no change on this side.
///
/// The session runs in the folder **being listed**, never in the one under the
/// cursor: the session replaces that listing in place, so it sits at the depth
/// the listing occupied and the working directory is the one whose contents the
/// user was just reading. Wanting a session one level deeper is a Right away.
pub(crate) fn open_session_view(r: &mut AppRenderer) {
    // Already in the session: `:` does nothing. Escape is the one way out, so
    // there is a single key to learn and no way to lose the session by reflex.
    if in_session_view(r) {
        refuse_leaving_command_layer(r);
        return;
    }
    // Safe to take the first: every caller gates on
    // `is_browse_then_session_provider`, and those providers advertise exactly
    // one transition per view.
    let Some(cmd) = crate::provider::get_commands(r).into_iter().next() else {
        return;
    };
    // Remembered now because it cannot be recovered later: once the session is
    // grafted, the cursor's index is a position in it, not a folder row.
    r.session_view_return_id = Some(r.current_id.clone());
    apply_view_command(r, &cmd);
}

/// Fire one of a provider's view-swap commands and rebuild the list around it.
///
/// `refresh_current_directory` replaces the *current level's* slice in place, so
/// the breadcrumb above stays intact: pressing `:` inside `/home/nico/Projects`
/// puts the session where that folder's subdirectories were, and the provider's
/// `current_path()` still reads `/home/nico/Projects` — the folder the session
/// is actually running in.
fn apply_view_command(r: &mut AppRenderer, cmd: &str) {
    apply_view_command_on(r, cmd, "", 0);
}

/// [`apply_view_command`] with the row the command is about.
///
/// The two swaps need no payload, but opening and deleting one session do: they
/// name a row. Everything after the dispatch is identical, which is the point of
/// sharing one body — the refusal handling, the rebuild-from-root branch and the
/// cursor snap all have to behave the same whichever command got here.
fn apply_view_command_on(r: &mut AppRenderer, cmd: &str, element_key: &str, element_type: i32) {
    // Only an error the command itself raises is a refusal. One left over from
    // an earlier key (a Left refused in the shell, say) must not block Escape.
    r.error_message.clear();
    crate::provider::handle_command(r, cmd, element_key, element_type);

    // A view-swap command can refuse: the git client's `:` on a folder that is
    // not a repository has nothing to open. Every exit below rebuilds the list,
    // and `create_list_current_layer` clears `error_message`, so the reason has
    // to be carried across it or it is silently thrown away and `:` looks like
    // it did nothing at all.
    let refused = std::mem::take(&mut r.error_message);
    if !refused.is_empty() {
        list::create_list_current_layer(r);
        r.error_message = refused;
        r.needs_redraw = true;
        return;
    }

    // The mode name follows the swap on its own: both exits below go through
    // `list::create_list_current_layer`, which reconciles the at-rest coordinate
    // against `rest_coordinate`. So entering the session relabels General to the
    // session's own name and leaving puts it back, and the announcements at the
    // end of each branch already read the new label.

    // Leaving the session: the provider has just pointed `current_path()` at the
    // folder the session actually ended in, which a `cd` typed at a shell prompt
    // may have moved. Rebuild the tree down to it, so the current level lists
    // that folder's own contents — the level the session was covering — and the
    // breadcrumb above describes where the user really is.
    // Also rebuild when the swap left the provider at its own root while the
    // cursor is deeper: every level the cursor is sitting in is a listing of the
    // view being left, so re-fetching them in place would graft the new view's
    // content into stale levels. That is the git client opening the repository
    // it was standing several folders inside.
    let now_at_root = r.current_id.depth() > 2
        && crate::provider::get_active_provider_ref(r).is_some_and(|p| p.at_root());
    // `close repository` takes the same path for the same reason `browse` does:
    // the folder listing it lands on has to have its ancestors above it, or
    // Left from there leaves the provider entirely instead of walking up the
    // directory tree. `refresh_current_directory` replaces one level and builds
    // no ancestors, which is what left the restored tab stranded.
    if cmd == VIEW_CMD_BROWSE || cmd == VIEW_CMD_CLOSE || now_at_root {
        // Consumed either way: a remembered row that outlives one swap is stale.
        let origin = r.session_view_return_id.take();
        if crate::provider::rebuild_path_from_root(r) {
            restore_row_within_level(r, origin.as_ref());
            r.scroll_offset = 0;
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
            speak_view_swap(r);
            r.needs_redraw = true;
            return;
        }
    }

    land_in_swapped_view(r);
    speak_view_swap(r);
    r.needs_redraw = true;
}

/// Rebuild the current level after a view swap that keeps its depth, and put
/// the cursor where the new view starts.
fn land_in_swapped_view(r: &mut AppRenderer) {
    crate::provider::refresh_current_directory(r);
    // The two views have unrelated lengths, so a carried-over index could point
    // past the end of the new list. Entering the shell lands on the live input
    // slot (bottom-anchored, ready to type); anything else lands on the first row.
    if !snap_to_trailing_input(r) {
        r.current_id.set_last(0);
        r.scroll_offset = 0;
    }
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
}

/// Announce a browse-then-session view swap the way every other mode entry is
/// announced: the mode name, then the row the cursor landed on.
///
/// Deliberately not a bare `speak_current_element`. `:` into a shell used to
/// speak the prompt row and nothing else, so the view you had just entered never
/// named itself and the header was the only place the name appeared.
fn speak_view_swap(r: &mut AppRenderer) {
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
}

/// Move the cursor back to the row `saved` was on, but only if the rebuilt
/// `current_id` sits on the same level — every index above the last one matches.
///
/// A `cd` typed in the shell moves the rebuild to a different level entirely
/// (usually a different depth too), where the saved row means nothing and the
/// top of the listing is the honest place to land. The prefix includes the
/// provider index, so another provider's row can never be adopted either.
fn restore_row_within_level(r: &mut AppRenderer, saved: Option<&IdArray>) {
    let Some(saved) = saved else {
        return;
    };
    let depth = saved.depth();
    if depth == 0 || depth != r.current_id.depth() {
        return;
    }
    if saved.as_slice()[..depth - 1] != r.current_id.as_slice()[..depth - 1] {
        return;
    }
    let Some(row) = saved.last() else {
        return;
    };
    // The listing is re-read from disk, so it can have shrunk while the shell
    // was up. A row past the end would resolve to nothing at all.
    let len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|slice| slice.len())
        .unwrap_or(0);
    if row < len {
        r.current_id.set_last(row);
    }
}

/// Open the window-controls palette (`c` key) — minimize / maximize / close.
///
/// Reuses the `Coordinate::Command` machinery via `CommandPhase::Controls`, so
/// it inherits type-to-filter search, navigation, and the `-b ` button
/// rendering/announcement for free. Unlike `handle_colon` it is available at any
/// depth (window controls are global, not element-scoped).
pub fn handle_controls(r: &mut AppRenderer) {
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Command;
    r.current_command = CommandPhase::Controls;
    r.provider_command_name.clear();
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.needs_redraw = true;
}

/// Execute the selected command or its secondary selection (Return in Command mode).
///
/// Two-phase flow:
/// 1. `CommandPhase::None` → user selected a command name; record it and ask the
///    provider whether it needs a secondary list (e.g. "open with" app list).
/// 2. `CommandPhase::Provider` → user selected from the secondary list; execute.
pub fn handle_enter_command(r: &mut AppRenderer) {
    match r.current_command {
        // Its own Enter row takes the key, ahead of this one.
        CommandPhase::Compose => handle_enter_compose(r),
        CommandPhase::Field => handle_enter_field(r),
        CommandPhase::Controls => {
            // Window-controls palette: map the selected button's action key
            // (stashed in `nav_path`) to a `WindowAction` and hand it to the
            // main loop, which owns the SDL window. Then leave the palette.
            let action = r
                .current_list_item()
                .and_then(|item| item.nav_path.as_deref())
                .and_then(WindowAction::from_key);
            if let Some(action) = action {
                r.pending_window_action = Some(action);
            }
            r.current_command = CommandPhase::None;
            handle_escape(r);
        }
        CommandPhase::None => {
            // Phase 1: user chose a command name from the list. The display label
            // carries a `-b ` button prefix, so the bare command name lives in
            // `nav_path` (set by `build_command_list`); fall back to the label for
            // robustness.
            let cmd = match r.current_list_item() {
                Some(item) => item.nav_path.clone().unwrap_or_else(|| item.label.clone()),
                None => {
                    handle_escape(r);
                    return;
                }
            };
            run_palette_command(r, cmd);
        }

        CommandPhase::Provider => {
            // Phase 2: user chose a secondary item (e.g. an application to open with)
            let selection = match r.current_list_item() {
                Some(item) => item
                    .nav_path
                    .clone()
                    .or_else(|| item.data.clone())
                    .unwrap_or_else(|| item.label.clone()),
                None => {
                    handle_escape(r);
                    return;
                }
            };
            let cmd = r.provider_command_name.clone();
            r.error_message.clear();
            crate::provider::execute_command(r, &cmd, &selection);
            // A failure's reason, carried across the rebuild that clears it.
            let failed = std::mem::take(&mut r.error_message);

            r.current_command = CommandPhase::None;
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            list::create_list_current_layer(r);
            r.error_message = failed;
            r.sync_list_index_from_current_id();
            r.scroll_offset = 0;
            r.needs_redraw = true;
        }
    }
}

/// Run the command `cmd` of the palette on the row the cursor is on, as Enter
/// on its row in command mode does. Called in command mode, with
/// `previous_coordinate` the mode to go back to.
fn run_palette_command(r: &mut AppRenderer, cmd: String) {
    if cmd == sicompass_sdk::plugin_abi::EMPTY_TRASH_COMMAND && crate::trash::here(r) {
        crate::trash::ask_empty(r);
        return;
    }
    // As the key `r` does it.
    if cmd == sicompass_sdk::plugin_abi::REVERT_COMMAND && crate::trash::here(r) {
        r.current_command = CommandPhase::None;
        r.previous_coordinate = Coordinate::General;
        r.input_buffer.clear();
        r.cursor_position = 0;
        r.coordinate = rest_coordinate(r);
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.speak_mode_change(None);
        crate::trash::revert(r);
        return;
    }
    // The bookmark toggle re-labels a row and nothing else. The generic
    // state-toggle path below would unwind the cursor to the provider
    // root and rebuild the whole tree for that — fine for the commands
    // that reload the page anyway, but here it would throw the reader
    // out of what they were reading. Route it to the `b` key's handler
    // so both entry points behave identically.
    if cmd == CMD_TOGGLE_BOOKMARK {
        r.current_command = CommandPhase::None;
        r.coordinate = r.previous_coordinate;
        r.previous_coordinate = Coordinate::General;
        handle_toggle_bookmark(r);
        return;
    }

    // Get the current element key for the provider
    let (element_key, element_type) = {
        let arr = get_ffon_at_id(&r.ffon, &r.current_id);
        let idx = r.current_id.last().unwrap_or(0);
        match arr.and_then(|a| a.get(idx)) {
            Some(sicompass_sdk::ffon::FfonElement::Str(s)) => (s.clone(), 0),
            Some(sicompass_sdk::ffon::FfonElement::Obj(o)) => (o.key.clone(), 1),
            None => {
                handle_escape(r);
                return;
            }
        }
    };

    r.provider_command_name = cmd.clone();
    r.current_command = CommandPhase::Provider;

    // Only an error the command itself raises is a refusal, as in
    // `apply_view_command_on`. One left over from an earlier key would send
    // every command down the refusal branch below, which skips the refresh.
    r.error_message.clear();
    let from = (!crate::trash::here(r)).then(|| crate::trash::TrashReturn::of(r));
    let result = crate::provider::handle_command(r, &cmd, &element_key, element_type);
    if let Some(from) = from.filter(|_| r.error_message.is_empty() && crate::trash::here(r)) {
        crate::trash::entered(r, from);
        return;
    }

    if let Some(new_elem) = result {
        insert_returned_element(r, new_elem);
    } else if !r.error_message.is_empty() {
        // The provider refused and said why. `create_list_current_layer`
        // clears `error_message`, so the reason is carried across it, or `:`
        // would look like it did nothing.
        let refused = std::mem::take(&mut r.error_message);
        r.current_command = CommandPhase::None;
        r.coordinate = rest_coordinate(r);
        r.speak_mode_change(None);
        list::create_list_current_layer(r);
        r.error_message = refused;
        r.needs_redraw = true;
    } else {
        // No result, no error → provider needs a secondary selection
        r.input_buffer.clear();
        r.cursor_position = 0;
        list::create_list_current_layer(r); // now shows secondary items
        r.scroll_offset = 0;

        if r.total_list.is_empty() {
            // Command was a state toggle (e.g. show/hide properties,
            // sort order) — return to previous mode and refresh.
            r.current_command = CommandPhase::None;
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.previous_coordinate = Coordinate::General;

            let is_fs = crate::provider::get_active_provider_ref(r)
                .map(|p| p.path_is_filesystem())
                .unwrap_or(false);
            if is_fs {
                // Path-backed providers (filebrowser, editor): keep the
                // cursor in the current directory and re-fetch every
                // level along the visible path, so the toggle persists
                // at all depths instead of snapping the view back to the
                // filesystem root.
                crate::provider::refresh_visible_path(r);
            } else {
                // Other providers' `fetch()` rebuilds their whole tree,
                // so staying deep is meaningless — unwind to the provider
                // root and rebuild (matches C: while depth > 2).
                while r.current_id.depth() > 2 {
                    navigate_left_raw(r);
                }
                crate::provider::refresh_current_directory(r);
            }
            list::create_list_current_layer(r);
        }
        r.needs_redraw = true;
    }
}

/// Append a new empty element after the current one (Ctrl+A / Enter in General).
pub fn handle_append(r: &mut AppRenderer) {
    crate::state::update_state(r, Task::Append, History::None);
    r.needs_redraw = true;
}

/// Insert a new empty element before the current one (Ctrl+I in General).
pub fn handle_insert(r: &mut AppRenderer) {
    crate::state::update_state(r, Task::Insert, History::None);
    r.needs_redraw = true;
}

/// Put a row a provider handed back into the tree, focus it, and start editing.
///
/// Shared by the `:` palette and by Enter on a session-list button, so both get
/// the same Escape-undoes-the-insertion contract: `placeholder_cancel` is
/// stashed *before* the mutation, and an empty placeholder is replaced in place
/// rather than pushed down.
fn insert_returned_element(r: &mut AppRenderer, new_elem: sicompass_sdk::ffon::FfonElement) {
    let current_idx = r.current_id.last().unwrap_or(0);

    // If the current element is an empty placeholder, replace it in-place;
    // otherwise insert after the current position.
    // (mirrors C handlers.c:2724-2751)
    let current_is_placeholder = {
        let arr = get_ffon_at_id(&r.ffon, &r.current_id);
        match arr.and_then(|a| a.get(current_idx)) {
            Some(sicompass_sdk::ffon::FfonElement::Str(s)) => is_empty_placeholder(s),
            _ => false,
        }
    };

    // Stash cancel state before mutating so Escape can undo the insertion.
    let return_id = r.current_id.clone();
    if current_is_placeholder {
        // Clone the original placeholder so Escape can put it back.
        let orig = get_ffon_at_id(&r.ffon, &r.current_id)
            .and_then(|a| a.get(current_idx))
            .cloned();
        r.placeholder_cancel = Some(crate::app_state::PlaceholderCancel {
            insertion_id: r.current_id.clone(),
            replaced_element: orig,
            return_id,
        });
        replace_ffon_element(r, current_idx, new_elem);
    } else {
        let insert_idx = current_idx + 1;
        insert_ffon_element(r, insert_idx, new_elem);
        r.current_id.set_last(insert_idx);
        r.placeholder_cancel = Some(crate::app_state::PlaceholderCancel {
            insertion_id: r.current_id.clone(),
            replaced_element: None,
            return_id,
        });
    }
    r.current_command = CommandPhase::None;
    r.coordinate = rest_coordinate(r);
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    // Enter insert mode on the new element
    handle_i(r);
}

/// Enter in General — toggle checkbox/radio, activate input, or open file. A checkbox
/// or a radio choice holding a link or a button still toggles, see [`focused_is_toggle`].
pub fn handle_enter_general(r: &mut AppRenderer) {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    let elem_clone = {
        let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
            Some(a) => a,
            None => {
                r.needs_redraw = true;
                return;
            }
        };
        let idx = r.current_id.last().unwrap_or(0);
        match arr.get(idx) {
            Some(e) => e.clone(),
            None => {
                r.needs_redraw = true;
                return;
            }
        }
    };

    // Enter on a `<button>` row of a session list, routed through
    // `handle_command` rather than `on_button_press`, which returns `()` and so
    // could not hand back a row. One command covers every button the list has,
    // which keeps the button vocabulary entirely inside the provider.
    if in_session_list(r) {
        let key = match &elem_clone {
            FfonElement::Str(s) => s.clone(),
            FfonElement::Obj(o) => o.key.clone(),
        };
        if tags::has_button(&key) {
            match crate::provider::handle_command(r, VIEW_CMD_ACTIVATE_ROW, &key, 0) {
                Some(row) => insert_returned_element(r, row),
                // The button opened a session (claude's `new session`): land on
                // its prompt row in the session's own mode, not typing, so `:`
                // (a prompt written from the skills) and `i` are both one key
                // away. It has no name yet; the first prompt gives it one.
                None if in_session_view(r) && !in_session_list(r) => {
                    r.session_view_parent_label = None;
                    r.session_view_row_id = None;
                    land_in_swapped_view(r);
                    speak_view_swap(r);
                }
                None => {
                    // A confirmation answered: the list changed length under the
                    // cursor, so refresh and clamp rather than leaving it past
                    // the end.
                    crate::provider::refresh_current_directory(r);
                    let len = get_ffon_at_id(&r.ffon, &r.current_id)
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let idx = r.current_id.last().unwrap_or(0);
                    r.current_id.set_last(idx.min(len.saturating_sub(1)));
                    list::create_list_current_layer(r);
                    r.sync_list_index_from_current_id();
                    r.needs_redraw = true;
                }
            }
            return;
        }
    }

    // A file in the trash is not opened. A folder there is looked into, as everywhere.
    if elem_clone.as_obj().is_none()
        && crate::visual::checkable(&elem_clone)
        && crate::trash::here(r)
    {
        crate::trash::refuse(r);
        return;
    }

    // Toggle checkbox
    if let Some(new_text) = toggle_checkbox(&elem_clone) {
        let idx = r.current_id.last().unwrap_or(0);
        if let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
            && let Some(elem) = arr.get_mut(idx)
        {
            *elem = match &elem_clone {
                FfonElement::Str(_) => FfonElement::new_str(new_text.clone()),
                FfonElement::Obj(o) => {
                    let mut new_obj = FfonElement::new_obj(new_text.clone());
                    for c in &o.children {
                        new_obj.as_obj_mut().unwrap().push(c.clone());
                    }
                    new_obj
                }
            };
        }
        crate::provider::notify_checkbox_changed(r, elem_clone.clone(), &new_text);
        list::create_list_current_layer(r);
        r.needs_redraw = true;
        return;
    }

    // Toggle radio — add <checked> to selected, remove from siblings.
    // Snapshot the radio-group parent *before* the mutation so notify_radio_changed
    // can record a fallback Structural::Replace if the provider emits nothing.
    let radio_parent_snapshot = snapshot_radio_parent(r);
    if toggle_radio(r) {
        if let Some((parent_before, parent_id)) = radio_parent_snapshot {
            crate::provider::notify_radio_changed(r, parent_before, parent_id);
        }
        list::create_list_current_layer(r);
        r.needs_redraw = true;
        return;
    }

    // Button press
    if tags::has_button(&match &elem_clone {
        FfonElement::Str(s) => s.clone(),
        FfonElement::Obj(o) => o.key.clone(),
    }) {
        let row = list::CursorRow::of(r);
        crate::provider::notify_button_pressed(r);
        // A web-browser URL-history row starts a page load and arms the
        // provider's "enter the content" request. That request is applied later
        // by `apply_navigation_requests`, which descends from wherever the
        // cursor is — still on the row just pressed, which after the
        // move-to-top reorder is a *different* URL's button, and is a Str with
        // no children, so the descent would silently do nothing. The page
        // always lands under the URL bar at index 0, so park the cursor there
        // now: exactly where typing the same URL into the bar would leave it.
        if r.current_id.depth() == 2 && is_webbrowser(r) {
            r.current_id.set_last(0);
            r.scroll_offset = 0;
        }
        // Preserve any error set by the button handler — create_list_current_layer clears it.
        let button_error = std::mem::take(&mut r.error_message);
        list::create_list_current_layer(r);
        if r.error_message.is_empty() && !button_error.is_empty() {
            r.error_message = button_error;
        }
        r.sync_list_index_from_current_id();
        if let Some(row) = row {
            row.follow(r);
        }
        r.needs_redraw = true;
        return;
    }

    // Activate <input> element (commit existing content — triggers provider refresh).
    // In the filebrowser, elements with <input> tags represent files — open them instead of editing.
    let (elem_text, _is_obj_elem) = match &elem_clone {
        FfonElement::Str(s) => (s.clone(), false),
        FfonElement::Obj(o) => (o.key.clone(), true),
    };
    let is_filebrowser = crate::provider::get_active_provider_ref(r)
        .map(|p| p.name() == "filebrowser")
        .unwrap_or(false);
    // A provider that owns its row editing renders every row as an `<input>` so
    // `i`/`a` can rename in place. That must not turn Enter into a no-op commit:
    // on a tree, Enter opens the row. Used to be a filebrowser name check.
    let row_editing_is_provider_owned = provider_declared_structural_edit(r);

    // General-mode Enter on the live input slot itself runs the command —
    // identical to an Insert-mode commit. The <input> may be pre-filled from
    // history, but to the provider it is always the *live* input, so commit
    // with old="". (Right arrow, not Enter, navigates into the history
    // buttons.)
    //
    // Checked *before* the generic `<input>` Str edit below: a slot with no
    // history is a `-i` Str, and committing it as a field (old == new) is
    // exactly what the provider's `commit_edit` rejects, so Enter would do
    // nothing at all.
    if cursor_on_live_input_slot(r, &elem_text, _is_obj_elem) {
        let content = tags::extract_input(&elem_text).unwrap_or_default();
        let content = value_of_row(r, &content);
        crate::provider::commit_edit(r, "", &content);
        crate::provider::refresh_current_directory(r);
        snap_to_trailing_input(r);
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.needs_redraw = true;
        return;
    }

    // Activate a plain `<input>` field — commit its existing content, which
    // triggers the provider's refresh.
    if !_is_obj_elem && tags::has_input(&elem_text) && !row_editing_is_provider_owned {
        let content = tags::extract_input(&elem_text).unwrap_or_default();
        let typed = value_of_row(r, &content);
        crate::provider::commit_edit(r, &content, &typed);
        crate::provider::refresh_current_directory(r);
        list::create_list_current_layer(r);
        r.needs_redraw = true;
        return;
    }

    // File-browser open (Ctrl+O flow): user selected a file → load it into source provider.
    if r.pending_file_browser_open && is_filebrowser {
        // A folder with no `.json` files and no subdirectories renders empty,
        // so there is nothing for the cursor to sit on and `elem_clone` is
        // whatever raw entry it was left parked on. Say so rather than
        // reporting the parked file.
        if r.current_list_item().is_none() {
            r.error_message = "No .json files in this folder".to_owned();
            r.needs_redraw = true;
            return;
        }
    }
    if r.pending_file_browser_open && is_filebrowser && matches!(elem_clone, FfonElement::Str(_)) {
        let fname_opt = if tags::has_input(&elem_text) {
            tags::extract_input(&elem_text).map(|name| unescaped(&name))
        } else {
            Some(elem_text.clone())
        };

        if let Some(fname) = fname_opt {
            // Backstop, not the primary UX path: the list is already filtered
            // to `.json` files by `create_list_current_layer`. It stays because
            // provider paths that bypass the list builder could still park the
            // cursor on another file, and loading an arbitrary file into the
            // user's config tree is worse than an error message.
            if list::open_flow_hides_name(&fname) {
                r.error_message = "Please select a .json file".to_owned();
                r.needs_redraw = true;
                return;
            }

            let cur_path = crate::provider::current_path(r).to_owned();
            let full_path = std::path::Path::new(&cur_path)
                .join(&fname)
                .to_string_lossy()
                .into_owned();

            let src_idx = r.save_as_source_root_idx;
            let return_id = r.save_as_return_id.clone();

            // Reset filebrowser to root
            let fb_idx = r.current_id.get(0).unwrap_or(0);
            if let Some(p) = r.providers.get_mut(fb_idx) {
                p.set_current_path("/");
            }
            if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                obj.children.clear();
            }
            if let Some(p) = r.providers.get_mut(fb_idx) {
                let children = p.fetch();
                if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                    obj.children = children;
                }
            }

            // Load the JSON file into the source provider
            let load_ok = {
                match sicompass_sdk::ffon::load_json_file(std::path::Path::new(&full_path)) {
                    Ok(new_children) => {
                        if let Some(FfonElement::Obj(root_obj)) = r.ffon.get_mut(src_idx) {
                            root_obj.children = new_children;
                        }
                        if let Some(p) = r.providers.get_mut(src_idx) {
                            p.set_current_path("/");
                        }
                        for tl in r.tab_timelines.iter_mut() {
                            tl.entries.clear();
                            tl.position = 0;
                            tl.last_text_id = None;
                            tl.last_text_edit_at = None;
                            tl.coalesce_break = false;
                        }
                        r.current_save_path = full_path.clone();
                        r.error_message = format!("Loaded from {full_path}");
                        true
                    }
                    Err(e) => {
                        r.error_message = format!("Failed to load: {e}");
                        false
                    }
                }
            };

            // Navigate back: on success go to src provider root, on failure restore return id
            if load_ok {
                r.current_id = sicompass_sdk::ffon::IdArray::new();
                r.current_id.push(src_idx);
                r.current_id.push(0);
            } else {
                r.current_id = return_id;
            }

            r.pending_file_browser_open = false;
            let saved_error = r.error_message.clone();
            list::create_list_current_layer(r);
            r.error_message = saved_error;
            r.sync_list_index_from_current_id();
            r.scroll_offset = 0;
            r.needs_redraw = true;
            return;
        }
    }

    // For filebrowser string elements: open file with the system default program.
    if matches!(elem_clone, FfonElement::Str(_)) {
        let filename = if tags::has_input(&elem_text) {
            tags::extract_input(&elem_text).map(|name| unescaped(&name))
        } else {
            None
        };
        if let Some(fname) = filename {
            let path = crate::provider::current_path(r).to_owned();
            let full_path = format!("{}/{}", path.trim_end_matches('/'), fname);
            sicompass_sdk::platform::open_with_default(&full_path);
        }
    }

    r.needs_redraw = true;
}

/// Enter in SimpleSearch / ExtendedSearch — navigate to selected item and return to previous mode.
pub fn handle_enter_search(r: &mut AppRenderer) {
    // In the manual a match is a line to read on from, not an element to go to.
    if r.search_in_manual {
        let line = r
            .current_list_item()
            .and_then(|it| it.id.get(0))
            .unwrap_or(0);
        r.coordinate = r.manual_open;
        r.search_in_manual = false;
        r.search_string.clear();
        r.input_buffer.clear();
        r.cursor_position = 0;
        list::create_list_current_layer(r);
        r.list_index = line.min(r.total_list.len().saturating_sub(1));
        r.scroll_offset = -1;
        r.speak_mode_change(None);
        r.needs_redraw = true;
        return;
    }
    if r.visual.is_some() {
        crate::visual::enter_search(r);
        return;
    }
    if r.coordinate == Coordinate::ExtendedSearch {
        handle_enter_extended_search(r);
        return;
    }

    let selected_id = match r.current_list_item_id() {
        Some(id) => id,
        None => {
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.search_string.clear();
            list::create_list_current_layer(r);
            r.needs_redraw = true;
            return;
        }
    };

    // Enter on the live input slot (terminal/claude) runs it, as General-mode
    // Enter does.
    if try_handle_live_input_search_enter(r, &selected_id) {
        return;
    }

    let is_fb = active_provider_is_filebrowser(r);
    let search_from_id = r.search_origin_id.clone();
    // Path tracking only applies *inside* a provider (depth >= 2). At depth 1
    // the cursor is on a provider entry in the root list — "outside" the
    // provider's navigable zone — so from_path stays None even when the
    // active provider is filebrowser. Without this gate, depth-1 → depth-2
    // descents record `from_path == to_path == "/"` and look like a no-op
    // in the timeline view.
    let path_before = if is_fb && search_from_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };

    // Checkboxes and radios are *not* activated here: Enter in search always
    // means "go to this element". The user toggles it with a second Enter once
    // the cursor has landed, in General mode (`handle_enter_general`).
    r.current_id = selected_id;
    // Search jumped the cursor deep into the tree without walking navigate_right,
    // so re-sync the in-memory provider's path to the new cursor. Otherwise the
    // next path-dependent op (e.g. a button press → refresh) re-fetches the layer
    // where search was opened and snaps focus back up.
    crate::provider::sync_inmemory_provider_path_to_cursor(r);
    r.coordinate = r.previous_coordinate;
    r.speak_mode_change(None);
    r.search_string.clear();
    list::show_current_layer(r);
    // The Ctrl+O open dialog is still filtered at this point (the flag is only
    // cleared once the file loads), so the raw index is not a list position.
    r.sync_list_index_from_current_id();
    record_search_exit_navigation(
        r,
        search_from_id,
        path_before,
        sicompass_sdk::timeline::NavKind::ArrowRight,
    );
    r.needs_redraw = true;

    // If a file-browser open is pending, immediately process the selected item as a
    // file to load (same logic as Enter in General).
    if r.pending_file_browser_open {
        handle_enter_general(r);
    }
}

fn handle_enter_extended_search(r: &mut AppRenderer) {
    // Whatever Enter does next, the search is over.
    crate::live_search::stop(r);
    let item = match r.current_list_item().cloned() {
        Some(i) => i,
        None => {
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.input_buffer.clear();
            r.cursor_position = 0;
            list::create_list_current_layer(r);
            r.needs_redraw = true;
            return;
        }
    };

    let selected_id = item.id.clone();

    // Enter on the live input slot runs it, as General-mode Enter does.
    if try_handle_live_input_search_enter(r, &selected_id) {
        return;
    }

    let is_fb = active_provider_is_filebrowser(r);
    let search_from_id = r.search_origin_id.clone();
    // See handle_enter_search: skip path tracking when search started at
    // depth 1 (root provider list) so the timeline entry doesn't show a
    // bogus `/ → /` self-loop.
    let path_before = if is_fb && search_from_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };

    // Validate ancestor radio groups along the path to the selected item.
    // Any radio group ancestor must have only string children and at most one <checked>.
    {
        use sicompass_sdk::ffon::get_ffon_at_id;
        use sicompass_sdk::tags;

        let depth = selected_id.depth();
        let mut blocked_error: Option<&'static str> = None;
        let mut blocked_ancestor_id = selected_id.clone();

        'outer: for d in 1..depth.saturating_sub(1) {
            let mut ancestor_id = sicompass_sdk::ffon::IdArray::new();
            for i in 0..=d {
                if let Some(v) = selected_id.get(i) {
                    ancestor_id.push(v);
                }
            }
            let ancestor_idx = ancestor_id.last().unwrap_or(0);

            let radio_key = get_ffon_at_id(&r.ffon, &ancestor_id)
                .and_then(|a| a.get(ancestor_idx))
                .and_then(|e| e.as_obj())
                .filter(|o| tags::has_radio(&o.key))
                .map(|o| o.key.clone());

            if radio_key.is_some() {
                let children = get_ffon_at_id(&r.ffon, &ancestor_id)
                    .and_then(|a| a.get(ancestor_idx))
                    .and_then(|e| e.as_obj())
                    .map(|o| o.children.clone())
                    .unwrap_or_default();

                let mut checked_count = 0usize;
                for child in &children {
                    // A followed link's page is the one thing a choice can hold.
                    if child.is_obj() && !tags::has_link(list::element_text(child)) {
                        blocked_error = Some("Radio group children must be strings, not objects");
                        blocked_ancestor_id = ancestor_id.clone();
                        break 'outer;
                    }
                    if tags::has_checked(list::element_text(child)) {
                        checked_count += 1;
                    }
                }
                if checked_count > 1 {
                    blocked_error = Some("Radio group must have at most one checked item");
                    blocked_ancestor_id = ancestor_id.clone();
                    break 'outer;
                }
            }
        }

        if let Some(err) = blocked_error {
            r.current_id = blocked_ancestor_id;
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.input_buffer.clear();
            r.cursor_position = 0;
            list::create_list_current_layer(r);
            r.error_message = err.to_owned();
            r.sync_list_index_from_current_id();
            r.scroll_offset = -1;
            r.needs_redraw = true;
            return;
        }
    }

    // Checkboxes and radios are *not* activated here — see handle_enter_search.
    // Enter in extended search always means "go to this element".

    // Extended search item: teleport via nav_path
    if let Some(ref nav_path) = item.nav_path {
        go_to_found(r, item.id.get(0).unwrap_or(0), nav_path);
        r.coordinate = r.previous_coordinate;
        r.speak_mode_change(None);
        r.input_buffer.clear();
        r.cursor_position = 0;
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.scroll_offset = -1;
        record_search_exit_navigation(
            r,
            search_from_id,
            path_before,
            sicompass_sdk::timeline::NavKind::ArrowRight,
        );
        r.needs_redraw = true;
        return;
    }

    // Regular FFON-tree item: navigate by id
    push_filesystem_path_to(r, &search_from_id, &item.id);
    r.current_id = item.id;
    // Re-sync the in-memory provider path to the jumped-to cursor (see
    // sync_inmemory_provider_path_to_cursor). Without this, activating a matched
    // button re-fetches the layer where search was opened and snaps focus up.
    crate::provider::sync_inmemory_provider_path_to_cursor(r);
    r.coordinate = r.previous_coordinate;
    r.speak_mode_change(None);
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    record_search_exit_navigation(
        r,
        search_from_id,
        path_before,
        sicompass_sdk::timeline::NavKind::ArrowRight,
    );
    r.needs_redraw = true;
}

/// Go to what a provider's own search found at `nav_path`: a path, or in trash mode the
/// id of a row.
fn go_to_found(r: &mut AppRenderer, root_idx: usize, nav_path: &str) {
    if crate::trash::here(r) {
        crate::trash::go_to(r, nav_path);
        return;
    }
    let (parent_dir, filename) = split_nav_path(nav_path);
    crate::provider::navigate_to_path(r, root_idx, parent_dir, filename);
}

/// Bring a filesystem provider's path down to the list holding `target`, a row
/// of an extended search opened at `origin`.
///
/// Right and Left keep a provider's path in step with the cursor, but a search
/// jumps the cursor to a row deep in what is loaded. A provider whose path is
/// not a filesystem path is re-synced from the tree afterwards
/// (`sync_inmemory_provider_path_to_cursor`); a filesystem path cannot be
/// rebuilt from display keys, so it is walked down here from where the search
/// opened, one `push_path` per level, as Right would have. A row outside the
/// list the search opened in (after a double Ctrl+F) is left as it was.
fn push_filesystem_path_to(r: &mut AppRenderer, origin: &IdArray, target: &IdArray) {
    if crate::trash::here(r) {
        crate::trash::tell_place(r, origin, target);
        return;
    }
    if origin.depth() < 2 || target.depth() <= origin.depth() || !active_path_is_filesystem(r) {
        return;
    }
    let list = origin.depth() - 1;
    if origin.as_slice()[..list] != target.as_slice()[..list] {
        return;
    }
    let mut segments = Vec::new();
    let mut prefix = IdArray::new();
    for (level, &i) in target.as_slice()[..target.depth() - 1].iter().enumerate() {
        prefix.push(i);
        if level < list {
            continue;
        }
        let key = get_ffon_at_id(&r.ffon, &prefix)
            .and_then(|s| s.get(i))
            .and_then(|e| e.as_obj())
            .map(|o| o.key.clone());
        match key {
            // Right pushes nothing for a link: its page is grafted in place.
            Some(key) if tags::has_link(&key) => {}
            Some(key) => segments.push(nav_segment(&key, true)),
            None => return,
        }
    }
    for segment in &segments {
        crate::provider::push_path(r, segment);
    }
}

/// Split a nav_path like `/a/b/c` into (`/a/b`, `c`).
///
/// On Windows a file path from the file browser is native (`C:\a\b\c`), so
/// there `\` separates too, but only in such a path: elsewhere a `\` can be
/// part of a name (a note's title). A file at the top of a drive keeps the
/// drive's own `\`, since `C:` alone means the current folder on C.
pub fn split_nav_path(nav_path: &str) -> (&str, &str) {
    let native = cfg!(windows) && crate::provider::is_windows_absolute(nav_path);
    let sep = if native {
        nav_path.rfind(['/', '\\'])
    } else {
        nav_path.rfind('/')
    };
    match sep {
        Some(pos) if native && nav_path[..pos].ends_with(':') => {
            (&nav_path[..=pos], &nav_path[pos + 1..])
        }
        Some(pos) if pos > 0 => (&nav_path[..pos], &nav_path[pos + 1..]),
        Some(_) => ("/", &nav_path[1..]),
        None => ("", nav_path),
    }
}

// ---------------------------------------------------------------------------
// Checkbox / radio helpers
// ---------------------------------------------------------------------------

/// Snapshot the radio-group parent Obj at `r.current_id`'s parent slot.
///
/// Returns `(parent_before, parent_id)` where `parent_id` is `r.current_id`
/// with the trailing child index popped. The element at `parent_id` (looked
/// up via `get_ffon_at_id(&ffon, &parent_id)[parent_id.last()]`) is the
/// radio-group Obj being snapshotted. Returns `None` if depth < 2 or the
/// lookup fails.
fn snapshot_radio_parent(
    r: &AppRenderer,
) -> Option<(
    sicompass_sdk::ffon::FfonElement,
    sicompass_sdk::ffon::IdArray,
)> {
    use sicompass_sdk::ffon::get_ffon_at_id;
    if r.current_id.depth() < 2 {
        return None;
    }
    let mut parent_id = r.current_id.clone();
    let _ = parent_id.pop();
    let idx = parent_id.last().unwrap_or(0);
    let before = get_ffon_at_id(&r.ffon, &parent_id).and_then(|a| a.get(idx).cloned())?;
    Some((before, parent_id))
}

/// The focused row changes when Enter is pressed on it: a checkbox, or a choice in a
/// radio group. Whatever else it holds, a link or a button say, is for `i` and `a`.
pub(crate) fn focused_is_toggle(r: &AppRenderer) -> bool {
    parent_is_radio(r, &r.current_id)
        || focused_element_raw(r)
            .is_some_and(|raw| tags::has_checkbox(&raw) || tags::has_checkbox_checked(&raw))
}

/// Only the tag changes, so what the row holds besides its text stays.
fn toggle_checkbox(elem: &sicompass_sdk::ffon::FfonElement) -> Option<String> {
    let text = list::element_text(elem);
    if tags::has_checkbox_checked(text) {
        Some(list::replace_tag(text, "<checkbox checked>", "<checkbox>"))
    } else if tags::has_checkbox(text) {
        Some(list::replace_tag(text, "<checkbox>", "<checkbox checked>"))
    } else {
        None
    }
}

fn set_element_text(elem: &mut FfonElement, text: String) {
    match elem {
        FfonElement::Str(s) => *s = text,
        FfonElement::Obj(o) => o.key = text,
    }
}

/// Pick the focused choice of a radio group. A choice can hold a link and the page
/// that link opened, so only its `<checked>` changes.
fn toggle_radio(r: &mut AppRenderer) -> bool {
    // Validate: must be depth ≥ 2 and parent must have <radio> tag
    if r.current_id.depth() < 2 || !parent_is_radio(r, &r.current_id) {
        return false;
    }
    let child_idx = r.current_id.last().unwrap_or(0);
    let Some(choices) = crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id) else {
        return false;
    };

    // Uncheck all siblings, check the target
    for choice in choices.iter_mut() {
        let text = list::element_text(choice);
        if tags::has_checked(text) {
            let text = list::replace_tag(text, "<checked>", "");
            let text = list::replace_tag(&text, "</checked>", "");
            set_element_text(choice, text);
        }
    }
    if let Some(choice) = choices.get_mut(child_idx) {
        let text = list::element_text(choice);
        let text = if tags::has_one_opt(text) {
            tags::strip_one_opt(text)
        } else if tags::has_many_opt(text) {
            tags::strip_many_opt(text)
        } else {
            text
        };
        let text = tags::format_checked(text);
        set_element_text(choice, text);
    }

    true
}

/// True when `key` is a live input slot key: an `<input>` belonging to a
/// provider whose list ends in a prompt (the terminal and claude providers).
/// Enter runs such a slot. Mirrors the `is_filebrowser` provider checks
/// elsewhere in this module.
fn is_live_input_slot(r: &AppRenderer, key: &str) -> bool {
    sicompass_sdk::tags::has_input(key)
        && crate::provider::get_active_provider_ref(r)
            .map(|p| matches!(p.name(), "terminal" | "claude"))
            .unwrap_or(false)
}

/// True when the active provider is the web browser. Keyed off the name like
/// `is_live_input_slot` and the `is_filebrowser` checks elsewhere in this
/// module: the app crate reaches providers only through the SDK trait and never
/// knows their concrete types.
fn is_webbrowser(r: &AppRenderer) -> bool {
    crate::provider::get_active_provider_ref(r)
        .map(|p| p.name() == "webbrowser")
        .unwrap_or(false)
}

/// If `selected_id` is the live input slot, exit search mode, move the cursor
/// there, and run `handle_enter_general` so Enter in Tab / Ctrl+F search runs
/// the line exactly as Enter in General mode does. Returns `true` when it
/// handled the press.
fn try_handle_live_input_search_enter(
    r: &mut AppRenderer,
    selected_id: &sicompass_sdk::ffon::IdArray,
) -> bool {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};

    let elem = get_ffon_at_id(&r.ffon, selected_id)
        .and_then(|a| a.get(selected_id.last().unwrap_or(0)))
        .cloned();
    let elem_is_slot = match elem.as_ref() {
        Some(FfonElement::Obj(o)) => is_live_input_slot(r, &o.key),
        Some(FfonElement::Str(s)) => {
            is_live_input_slot(r, s) && trailing_input_slot_index(r) == selected_id.last()
        }
        None => false,
    };
    if !elem_is_slot {
        return false;
    }
    r.current_id = selected_id.clone();
    r.coordinate = r.previous_coordinate;
    r.speak_mode_change(None);
    r.search_string.clear();
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    handle_enter_general(r);
    r.needs_redraw = true;
    true
}

/// Commit the input buffer to the active provider (Enter in Insert / Insert).
///
/// For elements with `<input>` or `<input-all>` tags, calls `commit_edit` on
/// the provider with old/new content, then updates the FFON element and exits
/// insert mode. Falls back to a direct FFON update for providers without
/// `commit_edit` support.
/// Whether the provider refused a placeholder commit and said why, as the file
/// browser does in a folder that needs sudo. The edit is then left as it was
/// before Enter, still in Insert with the typed name, so the error is heard
/// over it and Escape cancels it as usual. A refusal with no reason is a
/// provider without a commit of its own, which the caller handles.
fn refused(
    r: &mut AppRenderer,
    committed: bool,
    session: Option<crate::app_state::InsertSession>,
    cancel: Option<crate::app_state::PlaceholderCancel>,
) -> bool {
    if committed || r.error_message.is_empty() {
        return false;
    }
    r.placeholder_insert_mode = true;
    r.placeholder_cancel = cancel;
    r.insert_session = session;
    r.needs_redraw = true;
    true
}

pub fn handle_enter_insert(r: &mut AppRenderer) {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    if crate::visual::editing(r) {
        crate::visual::commit_edit(r);
        return;
    }
    // Consume the per-keystroke insert session: the FFON is already in its
    // committed state (mutated during typing) and the typing TextChunks are
    // already in the timeline. Clearing here means the failure paths below
    // that funnel through `handle_escape` won't revert the FFON — Escape
    // means cancel, Enter means commit.
    let session = r.insert_session.take();
    // Timeline mark of the first per-keystroke TextChunk for this edit — used
    // to retarget those chunks once a provider commit shifts the element.
    let session_start = session.as_ref().map(|s| s.timeline_mark_at_start);

    // Get current element's raw key/value. When a session is active, prefer
    // the session's original snapshot so downstream reads (`old_content`,
    // `prev_elem_for_rename`) see the genuine pre-typing state instead of
    // the live FFON, which was mutated keystroke-by-keystroke.
    let (elem_text, is_obj) = if let Some(s) = &session {
        match &s.original_element {
            FfonElement::Str(s) => (s.clone(), false),
            FfonElement::Obj(o) => (o.key.clone(), true),
        }
    } else {
        let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
            Some(a) => a,
            None => {
                handle_escape(r);
                return;
            }
        };
        let idx = r.current_id.last().unwrap_or(0);
        match arr.get(idx) {
            Some(FfonElement::Str(s)) => (s.clone(), false),
            Some(FfonElement::Obj(o)) => (o.key.clone(), true),
            None => {
                handle_escape(r);
                return;
            }
        }
    };

    // Extract the old content from the tag (`<input>` or its masked sibling
    // `<password>` — both edit identically; `input_is_password` drives masking).
    let old_content = if tags::has_password(&elem_text) {
        tags::extract_password(&elem_text)
    } else if tags::has_input(&elem_text) {
        tags::extract_input(&elem_text)
    } else {
        // No input tag — just escape
        handle_escape(r);
        return;
    };
    let old_content = old_content.unwrap_or_default();
    // The live input slot (terminal/claude) may carry a value put there by
    // second command mode, but to the provider it is always the *live* input. Commit with old="" so the provider's `commit_edit` (which
    // rejects a non-empty `old`) accepts it.
    let is_live_slot = cursor_on_live_input_slot(r, &elem_text, is_obj);
    let old_content = if is_live_slot {
        String::new()
    } else {
        old_content
    };
    let new_content = r.input_buffer.clone();

    // `*` placeholder mode: resolve to Str or Obj at commit time.
    // All three arms return early; the normal commit path below only runs for non-placeholder edits.
    if old_content.is_empty() && r.placeholder_insert_mode {
        match parse_placeholder(&new_content) {
            PlaceholderKind::Empty => {
                r.error_message = sicompass_sdk::localize::t("placeholder-needs-name");
                r.needs_redraw = true;
                return; // stay in insert mode
            }
            PlaceholderKind::Str(name) => {
                r.placeholder_insert_mode = false;
                let cancel = r.placeholder_cancel.take();
                let undo_id = r.current_id.clone();
                let typed = TypedRow::at_cursor(r);
                let tl_before = r.active_timeline().mark();
                let committed = crate::provider::commit_edit(r, &old_content, &name);
                if refused(r, committed, session, cancel) {
                    return;
                }
                // A provider that owns its tree hears about the new row here,
                // before the refresh below re-fetches from it and would
                // otherwise render away what the user just typed. The
                // placeholder branch returns early, so the sync on the ordinary
                // commit path further down is never reached from here.
                if provider_declared_structural_edit(r) {
                    crate::state::sync_provider_children(r, &r.current_id.clone());
                }
                // When the provider recorded its own timeline entry during the
                // commit (e.g. the text editor writing the first line of an
                // empty file — a content edit, not a file creation), that entry
                // owns the undo step; the app must not also record an
                // `FsOp::Create` for it.
                let provider_recorded = r.active_timeline().mark() > tl_before;
                if committed {
                    // Prefer a sub-tree refresh (updates only the parent Obj's children)
                    // because `refresh_current_directory` rebuilds the entire provider root
                    // and misroutes deep paths like email compose /compose/Body: [text].
                    if !crate::provider::refresh_subtree_parent(r) {
                        crate::provider::refresh_current_directory(r);
                    }
                    // Disk layer: on a filesystem provider, `commit_edit` created
                    // the file on disk — record an `FsOp::Create` and move onto it.
                    if provider_recorded {
                        reposition_after_placeholder_commit(r, &name, &typed);
                    } else if record_placeholder_fs_create(
                        r,
                        undo_id,
                        &name,
                        FfonElement::new_str(name.clone()),
                        session_start,
                        &typed,
                    ) {
                        // handled by the filesystem path
                    } else {
                        // After refresh the `*` placeholder may have shifted position — repoint.
                        let new_star_idx = {
                            let arr =
                                crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id);
                            arr.and_then(|a| {
                                a.iter().position(
                                    |e| matches!(e, FfonElement::Str(s) if is_i_placeholder(s)),
                                )
                            })
                        };
                        if let Some(star_idx) = new_star_idx {
                            r.current_id.set_last(star_idx);
                        } else if provider_declared_structural_edit(r) {
                            // A provider that owns its tree re-rendered the whole
                            // level, and its row count need not match the one the
                            // placeholder went into: an empty level shows a
                            // "nothing here yet" line that disappears the moment it
                            // holds something, so every row below shifts up by one.
                            // The index the placeholder was inserted at is stale, so
                            // the cursor is put back on the row by what the user
                            // typed rather than by where they typed it.
                            reposition_after_placeholder_commit(r, &name, &typed);
                        }
                        // Retarget the per-keystroke TextChunks onto the committed
                        // Str. The I_PLACEHOLDER seeded for this edit collapses away
                        // when the body Obj is re-fetched, so the keystroke ids are
                        // stale; the chunk whose `before` is the I_PLACEHOLDER then
                        // carries insert/delete undo semantics (see the TextChunk
                        // arms in `state::apply_undo`) — no separate Structural.
                        if crate::provider::is_in_email_compose_body(r) {
                            let target = format!("<input>{name}</input>");
                            let found = {
                                let arr =
                                    crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id);
                                arr.and_then(|a| {
                                    a.iter()
                                        .rposition(
                                            |e| matches!(e, FfonElement::Str(s) if *s == target),
                                        )
                                        .map(|pos| {
                                            let mut cid = r.current_id.clone();
                                            cid.set_last(pos);
                                            (cid, a[pos].clone())
                                        })
                                })
                            };
                            if let (Some((cid, elem)), Some(start)) = (found, session_start) {
                                retarget_insert_session_chunks(r, start, &cid, &elem);
                            }
                        }
                    }
                } else {
                    // No provider — update the FFON element in-place with <input> wrapping.
                    // The per-keystroke session already recorded TextChunks tracking the
                    // I_PLACEHOLDER → typed-preview transitions; rewrite the tail chunk's
                    // `after` to point at the final committed Str so ctrl-Z lands on the
                    // previous typing burst (or I_PLACEHOLDER if there were no pauses),
                    // not on the unhelpful "i <input>name</input>" preview.
                    let idx = r.current_id.last().unwrap_or(0);
                    let after = FfonElement::new_str(format!("<input>{name}</input>"));
                    if let Some(arr) =
                        crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
                        && let Some(e) = arr.get_mut(idx)
                    {
                        *e = after.clone();
                    }
                    rewrite_last_text_chunk_after(r, &after);
                }
                list::create_list_current_layer(r);
                let prev = r.previous_coordinate;
                r.coordinate = prev;
                r.speak_mode_change(None);
                r.previous_coordinate = prev;
                r.input_buffer.clear();
                r.cursor_position = 0;
                r.sync_list_index_from_current_id();
                r.scroll_offset = 0;
                r.needs_redraw = true;
                return;
            }
            PlaceholderKind::Obj(key) => {
                r.placeholder_insert_mode = false;
                let cancel = r.placeholder_cancel.take();
                // Passes `key:` — the trailing colon signals Obj creation to `update_body_leaf`.
                let undo_id = r.current_id.clone();
                let typed = TypedRow::at_cursor(r);
                let tl_before = r.active_timeline().mark();
                let committed = crate::provider::commit_edit(r, &old_content, &format!("{key}:"));
                if refused(r, committed, session, cancel) {
                    return;
                }
                // A provider that owns its tree hears about the new row here,
                // before the refresh below re-fetches from it and would
                // otherwise render away what the user just typed. The
                // placeholder branch returns early, so the sync on the ordinary
                // commit path further down is never reached from here.
                if provider_declared_structural_edit(r) {
                    crate::state::sync_provider_children(r, &r.current_id.clone());
                }
                // See the `PlaceholderKind::Str` arm: a provider-recorded entry
                // (e.g. a `header:` typed as the first line of an empty file)
                // owns the undo step, so skip the `FsOp::Create`.
                let provider_recorded = r.active_timeline().mark() > tl_before;
                if committed {
                    if !crate::provider::refresh_subtree_parent(r) {
                        crate::provider::refresh_current_directory(r);
                    }
                    // Disk layer: on a filesystem provider, `commit_edit` created
                    // the directory on disk — record an `FsOp::Create`.
                    if provider_recorded {
                        reposition_after_placeholder_commit(r, &key, &typed);
                    } else if record_placeholder_fs_create(
                        r,
                        undo_id,
                        &key,
                        FfonElement::new_obj(&key),
                        session_start,
                        &typed,
                    ) {
                        // handled by the filesystem path
                    } else {
                        let new_star_idx = {
                            let arr =
                                crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id);
                            arr.and_then(|a| {
                                a.iter().position(
                                    |e| matches!(e, FfonElement::Str(s) if is_i_placeholder(s)),
                                )
                            })
                        };
                        if let Some(star_idx) = new_star_idx {
                            r.current_id.set_last(star_idx);
                        } else if provider_declared_structural_edit(r) {
                            // See the `PlaceholderKind::Str` arm.
                            reposition_after_placeholder_commit(r, &key, &typed);
                        }
                        // Retarget the per-keystroke TextChunks onto the committed
                        // Obj (see the PlaceholderKind::Str arm above).
                        if crate::provider::is_in_email_compose_body(r) {
                            let key_trimmed = key.trim().to_owned();
                            let found = {
                                let arr =
                                    crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id);
                                arr.and_then(|a| {
                                    a.iter()
                                        .rposition(|e| {
                                            if let FfonElement::Obj(o) = e {
                                                let k = sicompass_sdk::tags::extract_input(&o.key)
                                                    .unwrap_or_else(|| o.key.clone());
                                                k.trim() == key_trimmed
                                            } else {
                                                false
                                            }
                                        })
                                        .map(|pos| {
                                            let mut cid = r.current_id.clone();
                                            cid.set_last(pos);
                                            (cid, a[pos].clone())
                                        })
                                })
                            };
                            if let (Some((cid, elem)), Some(start)) = (found, session_start) {
                                retarget_insert_session_chunks(r, start, &cid, &elem);
                            }
                        }
                    }
                } else {
                    // No provider — mutate the FFON element directly. Rewrite the
                    // tail TextChunk's `after` to point at the final committed Obj
                    // (see the PlaceholderKind::Str arm above for the rationale).
                    let idx = r.current_id.last().unwrap_or(0);
                    let after = {
                        let mut obj = FfonElement::new_obj(&key);
                        obj.as_obj_mut()
                            .unwrap()
                            .push(FfonElement::new_str(String::new()));
                        obj
                    };
                    if let Some(arr) =
                        crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
                        && let Some(e) = arr.get_mut(idx)
                    {
                        *e = after.clone();
                    }
                    rewrite_last_text_chunk_after(r, &after);
                }
                list::create_list_current_layer(r);
                let prev = r.previous_coordinate;
                r.coordinate = prev;
                r.speak_mode_change(None);
                r.previous_coordinate = prev;
                r.input_buffer.clear();
                r.cursor_position = 0;
                r.sync_list_index_from_current_id();
                r.scroll_offset = 0;
                r.needs_redraw = true;
                return;
            }
        }
    }

    if old_content == new_content {
        // Match C: wasInput → refresh even when content unchanged, then exit cleanly.
        crate::provider::refresh_current_directory(r);
        handle_escape(r);
        r.input_buffer.clear();
        r.cursor_position = 0;
        let saved_error = r.error_message.clone();
        list::create_list_current_layer(r);
        if !saved_error.is_empty() {
            r.error_message = saved_error;
        }
        r.sync_list_index_from_current_id();
        r.scroll_offset = 0;
        return;
    }

    // File-browser save-as: user typed a filename → write source provider data
    if r.pending_file_browser_save_as && old_content.is_empty() {
        if new_content.is_empty() {
            r.needs_redraw = true;
            return; // stay in insert mode
        }

        let save_dir = resolve_save_folder(r);

        // Build collision-free destination filename (append .json, handle duplicates)
        let base = new_content.trim_end_matches(".json");
        let mut dest_name = format!("{base}.json");
        let mut n = 0u32;
        loop {
            let full = std::path::Path::new(&save_dir).join(&dest_name);
            if !full.exists() {
                break;
            }
            n += 1;
            dest_name = format!("{base} (copy {n}).json");
        }
        let dest_full = std::path::Path::new(&save_dir)
            .join(&dest_name)
            .to_string_lossy()
            .into_owned();

        // Save source provider FFON children to file (matching C: saves children, not root wrapper)
        let src_idx = r.save_as_source_root_idx;
        let save_result =
            if let Some(sicompass_sdk::ffon::FfonElement::Obj(root_obj)) = r.ffon.get(src_idx) {
                sicompass_sdk::ffon::save_json_file(
                    &root_obj.children,
                    std::path::Path::new(&dest_full),
                )
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "source provider not found",
                ))
            };

        // Remove the placeholder element from the filebrowser
        let remove_idx = r.current_id.last().unwrap_or(0);
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        let parent_idx = parent_id.last().unwrap_or(0);
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id)
            && let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx)
            && remove_idx < obj.children.len()
        {
            obj.children.remove(remove_idx);
        }

        // Reset filebrowser to root
        let fb_idx = r.current_id.get(0).unwrap_or(0);
        if let Some(p) = r.providers.get_mut(fb_idx) {
            p.set_current_path("/");
        }
        if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
            obj.children.clear();
        }
        if let Some(p) = r.providers.get_mut(fb_idx) {
            let children = p.fetch();
            if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                obj.children = children;
            }
        }

        // Navigate back to source provider
        let return_id = r.save_as_return_id.clone();
        r.current_id = return_id;
        r.pending_file_browser_save_as = false;
        r.coordinate = Coordinate::General;
        r.speak_mode_change(None);
        r.previous_coordinate = Coordinate::General;
        r.input_buffer.clear();
        r.cursor_position = 0;

        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.scroll_offset = 0;

        match save_result {
            Ok(()) => {
                r.current_save_path = dest_full.clone();
                r.error_message = format!("Saved to {dest_full}");
            }
            Err(e) => {
                r.error_message = format!("Failed to save: {e}");
            }
        }
        r.needs_redraw = true;
        return;
    }

    // Empty old content, no prefix, Obj element: create directory via provider.
    if old_content.is_empty() && r.input_prefix.is_empty() && is_obj && !new_content.is_empty() {
        let undo_id = r.current_id.clone();
        if crate::provider::create_directory(r, &new_content) {
            collapse_typed_name_chunks(r, session_start);
            pop_last_placeholder_structural(r);
            let dir_elem = FfonElement::new_obj(&new_content);
            record_fs_op(
                r,
                undo_id.clone(),
                sicompass_sdk::timeline::FsOpKind::Create,
                None,
                Some(dir_elem),
            );
            r.placeholder_cancel = None;
            crate::provider::refresh_current_directory(r);
            list::create_list_current_layer(r);
            {
                let name = new_content.as_str();
                let found = r.total_list.iter().position(|item| {
                    let content = item
                        .label
                        .split_once(' ')
                        .map(|(_, c)| c)
                        .unwrap_or(&item.label);
                    content == name
                });
                if let Some(i) = found
                    && let Some(id) = r.total_list.get(i).map(|it| it.id.clone())
                {
                    r.current_id = id;
                }
            }
            r.coordinate = Coordinate::General;
            r.speak_mode_change(None);
            r.previous_coordinate = Coordinate::General;
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.sync_list_index_from_current_id();
            r.needs_redraw = true;
        } else if !r.error_message.is_empty() {
            r.insert_session = session;
            r.needs_redraw = true;
        }
        return;
    }

    // Empty old content, no prefix, Str element: create file via provider or FFON update.
    if old_content.is_empty() && r.input_prefix.is_empty() && !is_obj && !new_content.is_empty() {
        let undo_id = r.current_id.clone();
        if crate::provider::create_file(r, &new_content) {
            collapse_typed_name_chunks(r, session_start);
            pop_last_placeholder_structural(r);
            let file_elem = FfonElement::new_str(new_content.clone());
            record_fs_op(
                r,
                undo_id.clone(),
                sicompass_sdk::timeline::FsOpKind::Create,
                None,
                Some(file_elem),
            );
            crate::provider::refresh_current_directory(r);
            list::create_list_current_layer(r);
            {
                let name = new_content.as_str();
                let found = r.total_list.iter().position(|item| {
                    let content = item
                        .label
                        .split_once(' ')
                        .map(|(_, c)| c)
                        .unwrap_or(&item.label);
                    content == name
                });
                if let Some(i) = found
                    && let Some(id) = r.total_list.get(i).map(|it| it.id.clone())
                {
                    r.current_id = id;
                }
            }
            r.coordinate = Coordinate::General;
            r.speak_mode_change(None);
            r.previous_coordinate = Coordinate::General;
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.sync_list_index_from_current_id();
            r.needs_redraw = true;
            return;
        } else if r.error_message.is_empty() {
            // Provider has no createFile: try commit_edit first (e.g. chat client sending a
            // message via an empty <input></input> field), then fall back to FFON-only update.
            let committed = crate::provider::commit_edit(r, &old_content, &new_content);
            if committed {
                if !crate::provider::refresh_subtree_parent(r) {
                    crate::provider::refresh_current_directory(r);
                }
                handle_escape(r);
                r.input_buffer.clear();
                r.cursor_position = 0;
                let saved_error = r.error_message.clone();
                // After commit, terminal/chat-style providers re-emit a trailing
                // <input></input> placeholder. Move the cursor onto it so the
                // user can type the next command immediately, and request a
                // bottom-anchored scroll (sentinel -1) so the input sits at the
                // bottom of the viewport with prior output above it.
                if !snap_to_trailing_input(r) {
                    r.scroll_offset = 0;
                }
                list::create_list_current_layer(r);
                if !saved_error.is_empty() {
                    r.error_message = saved_error;
                }
                r.sync_list_index_from_current_id();
                return;
            }
            // No provider handled it: update FFON element key directly.
            let new_key = tags::format_input(&typed_for_row(r, &new_content));
            let idx = r.current_id.last().unwrap_or(0);
            if let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
                && let Some(e) = arr.get_mut(idx)
            {
                *e = FfonElement::new_str(new_key);
            }
            handle_escape(r);
            return;
        } else {
            r.insert_session = session;
            r.needs_redraw = true;
            return;
        }
    }

    // For flat "label: <input>value</input>" items, temporarily push the prefix label
    // onto the provider path so commit_edit can locate the correct setting entry.
    // Only the colon-suffixed field-label form qualifies; decorative prefixes
    // (e.g. a shell PS1 like "nico@verysilly:~$ " in front of the terminal's
    // input slot) do not represent a navigable path component and must NOT be
    // pushed — doing so would mislead the provider's path lookup.
    let prefix_trimmed = r.input_prefix.trim_end();
    let prefix_label = prefix_trimmed
        .strip_suffix(':')
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let prefix_path_pushed = if !prefix_label.is_empty() {
        crate::provider::push_path(r, &prefix_label);
        true
    } else {
        false
    };

    // Capture prev element before commit (for FsRename undo).
    // Track filebrowser renames AND editor edits/renames (but not structural inserts).
    let is_filebrowser_rename = active_provider_is_filebrowser(r) && !old_content.is_empty();
    // Same "a rename must not descend into its target" rule, for providers that
    // own their row editing through the capability. Kept separate from
    // `is_filebrowser_rename` because that one also drives FsRename undo, which
    // a non-filesystem provider must not get.
    let is_structural_rename = provider_declared_structural_edit(r) && !old_content.is_empty();
    // Editor: track undo for line edits and directory renames, but NOT for structural inserts
    // (<srcins=N> placeholders). Structural inserts get undo via Task::Insert instead.
    let is_editor_commit = active_provider_is_editor(r)
        && !old_content.is_empty()
        && sicompass_sdk::tags::extract_src_insert(&old_content).is_none();
    let track_undo = is_filebrowser_rename || is_editor_commit;

    let rename_id = r.current_id.clone();
    let prev_elem_for_rename = if track_undo {
        // Prefer the session snapshot when present — the live FFON has been
        // mutated to the typed state, so reading it here would yield
        // before == after and break FsRename undo.
        if let Some(s) = &session {
            Some(s.original_element.clone())
        } else {
            let idx = rename_id.last().unwrap_or(0);
            sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &rename_id)
                .and_then(|arr| arr.get(idx))
                .cloned()
        }
    } else {
        None
    };

    // Read before the commit, which adds the prompt to the transcript: a
    // session with no name yet is one the `new session` button just opened.
    let starting_a_session =
        in_session_view(r) && !in_session_list(r) && r.session_view_parent_label.is_none();

    // Try provider commit first
    let committed = crate::provider::commit_edit(r, &old_content, &new_content);

    if committed && starting_a_session {
        // Name the line above the list after the session that was just started.
        // The typed prompt is the best label there is until Claude writes a
        // title of its own, and it is what the row will fall back to anyway.
        let typed = new_content.trim();
        if !typed.is_empty() {
            r.session_view_parent_label = Some(typed.to_owned());
            // No row to have come from: this session was typed into being.
            r.session_view_row_id = None;
        }
    }

    if prefix_path_pushed {
        crate::provider::pop_path(r);
    }

    // Refused with a reason (a line of a file that needs sudo): nothing was
    // saved, so the row must not show it was. The edit stays open as it was
    // before Enter, the reason in the header, as `refused` does for a new row.
    // Escape cancels it as usual.
    if !committed && !r.error_message.is_empty() {
        r.insert_session = session;
        r.needs_redraw = true;
        return;
    }

    // Build replacement element text (re-wrap in tag format). Keep `<password>`
    // for secret fields so the element stays masked until the provider refresh
    // re-emits it (avoids a one-frame plaintext flash).
    let new_elem_text = {
        let prefix = &r.input_prefix;
        let suffix = &r.input_suffix;
        let typed = typed_for_row(r, &new_content);
        if r.input_is_password {
            format!("{prefix}<password>{typed}</password>{suffix}")
        } else {
            format!("{prefix}<input>{typed}</input>{suffix}")
        }
    };

    // Update FFON element regardless of commit result (provider may not implement commit_edit).
    // For Obj elements, rewrite the key in place so existing children survive — using
    // FfonElement::new_obj here would wipe them, breaking right-arrow navigation into
    // children of edited containers (e.g. an `+i input example <input></input>` Obj
    // whose only child is an I_PLACEHOLDER).
    let idx = r.current_id.last().unwrap_or(0);
    if let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
        && let Some(elem) = arr.get_mut(idx)
    {
        if is_obj {
            if let FfonElement::Obj(o) = elem {
                o.key = new_elem_text;
            } else {
                *elem = FfonElement::new_obj(new_elem_text);
            }
        } else {
            *elem = FfonElement::new_str(new_elem_text);
        }
    }

    // Record FsRename undo entry for filebrowser renames (before refresh).
    if committed && is_filebrowser_rename {
        let new_idx = rename_id.last().unwrap_or(0);
        let new_elem_for_rename = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &rename_id)
            .and_then(|arr| arr.get(new_idx))
            .cloned();
        if let (Some(prev), Some(new)) = (prev_elem_for_rename.clone(), new_elem_for_rename) {
            collapse_typed_name_chunks(r, session_start);
            record_fs_op(
                r,
                rename_id.clone(),
                sicompass_sdk::timeline::FsOpKind::Rename,
                Some(prev),
                Some(new),
            );
        }
    }

    if committed {
        // Providers that own their tree learn about the typed text the same way
        // they learn about every other edit: the list, with each row's `<id>`
        // still attached. That has to happen *before* the refresh below, which
        // re-fetches from the provider and would otherwise overwrite what the
        // user just typed with the provider's stale copy.
        //
        // It also makes `commit_edit`'s ambiguous `old` argument non-load-bearing.
        // `old` is only the previous display text, so two identically titled
        // siblings are indistinguishable through it; the id-carrying list is not.
        if is_structural_rename || provider_declared_structural_edit(r) {
            crate::state::sync_provider_children(r, &r.current_id.clone());
        }

        // The placeholder (if any) has been replaced by the committed value;
        // clearing `placeholder_cancel` prevents the trailing `handle_escape`
        // from treating commit as cancellation and stripping the new element
        // (e.g. Ctrl+A in editor file view inserts a `<srcins=N>` placeholder
        // and registers a cancel hook — without this clear, the second line
        // disappears immediately after Enter).
        r.placeholder_cancel = None;

        // Prefer sub-tree refresh for providers that support it (e.g. email client at
        // deep paths like /compose/Body: [ffon]/foo). refresh_current_directory rebuilds
        // the entire provider root and misroutes those paths, leaving the nested list empty.
        if !crate::provider::refresh_subtree_parent(r) {
            crate::provider::refresh_current_directory(r);
        }
        // Auto-navigate into the element if it now has children after refresh
        // (e.g. web browser URL bar gains page content after load).
        // Skip for filebrowser and editor — renaming must not navigate into the target.
        // Skip the live input slot too (an older terminal's has its history
        // under it): the cursor belongs on the fresh trailing input slot, set by
        // `snap_to_trailing_input`.
        // Not in a session view either. A commit there has just replaced the
        // whole level (the session list became a transcript), so "descend into
        // the element you just edited" names nothing — and the row now at the
        // cursor's index may well be an assistant message with children, which
        // would descend a level and freeze the streaming refresh.
        if !is_filebrowser_rename
            && !is_editor_commit
            && !is_live_slot
            && !is_structural_rename
            && !in_session_view(r)
        {
            navigate_right_raw(r);
        }

        // Record FsRename undo for editor edits AFTER refresh so the new element has
        // the fresh <src=N> annotation that commit_edit needs for undo replay.
        if is_editor_commit {
            let new_idx = rename_id.last().unwrap_or(0);
            let new_elem_for_undo = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &rename_id)
                .and_then(|arr| arr.get(new_idx))
                .cloned();
            if let (Some(prev), Some(new)) = (prev_elem_for_rename, new_elem_for_undo) {
                record_fs_op(
                    r,
                    rename_id.clone(),
                    sicompass_sdk::timeline::FsOpKind::Rename,
                    Some(prev),
                    Some(new),
                );
            }
        }
    }

    // On a successful commit, restore the coordinate the user was in before
    // entering Insert — `handle_escape`'s Insert branch hard-
    // codes a transition to General, which would prevent subsequent
    // editor-specific shortcuts (e.g. Ctrl+A in an editor file view) from
    // matching their General-only bindings on the next keystroke. The
    // failure path still falls through to `handle_escape` so a not-yet-saved
    // placeholder can be cleaned up via `placeholder_cancel`.
    if committed {
        r.placeholder_insert_mode = false;
        let prev = r.previous_coordinate;
        r.coordinate = prev;
        r.previous_coordinate = prev;
        r.speak_mode_change(None);
    } else {
        handle_escape(r);
    }
    wipe_input_buffer(r);
    r.cursor_position = 0;
    r.input_is_password = false;

    let saved_error = r.error_message.clone();
    // Terminal/chat-style providers re-emit a trailing `<input></input>` slot
    // after every commit. Snap the cursor onto it (with bottom-anchored scroll)
    // so the user keeps typing where the prompt sits, even if the new entry's
    // prompt prefix shifts the slot's index in the rebuilt FFON.
    let snapped = committed && snap_to_trailing_input(r);
    list::create_list_current_layer(r);
    if !saved_error.is_empty() {
        r.error_message = saved_error;
    }
    r.sync_list_index_from_current_id();
    if !snapped {
        r.scroll_offset = 0;
    }
}

/// If the slice at `current_id` ends with an `<input></input>` placeholder
/// (matched by suffix to allow a prompt prefix), move `current_id` onto it and
/// arm the bottom-anchor scroll sentinel. Returns `true` if the snap fired.
///
/// Only the *last* element qualifies — a re-emitted command/compose prompt
/// (terminal, chat). An empty `<input></input>` sitting mid-list — e.g. a
/// blank Cc/Bcc/Subject field, or the Attachments slot, in the email compose
/// view — is a real form field, not a prompt, and must not steal the cursor
/// away from the field the user just committed.
fn snap_to_trailing_input(r: &mut AppRenderer) -> bool {
    // Clone the trailing element first so the `r.ffon` borrow is released
    // before the `is_live_input_slot` provider lookup re-borrows `r`.
    let trailing = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .and_then(|arr| arr.last().map(|e| (arr.len() - 1, e.clone())));
    let idx = match trailing {
        Some((i, FfonElement::Str(s))) if s.ends_with("<input></input>") => Some(i),
        // The live input slot: a `-i` Str, or an older terminal's `+i` Obj with
        // its history under it. The Str arm above only catches an *empty* one,
        // so a filled `-i` slot needs this too.
        Some((i, FfonElement::Str(s))) if is_live_input_slot(r, &s) => Some(i),
        Some((i, FfonElement::Obj(o))) if is_live_input_slot(r, &o.key) => Some(i),
        _ => None,
    };
    if let Some(idx) = idx {
        r.current_id.set_last(idx);
        r.scroll_offset = -1;
        true
    } else {
        false
    }
}

/// Outcome of interpreting text typed into a `*` placeholder.
enum PlaceholderKind {
    /// Resolve to a plain string with this content.
    Str(String),
    /// Resolve to an object (dict entry) with this key.
    Obj(String),
    /// Nothing or only whitespace was typed — stay in insert mode.
    Empty,
}

/// Parse text typed into a `*` placeholder:
/// - `"foo"`                                  → `Str("foo")`
/// - `"foo:"` (trailing colon)                → `Obj("foo")`
/// - `""` / whitespace-only / a lone colon    → `Empty`
///
/// Anything else is kept as typed, a leading `-` or `+` included: `- milk` is a
/// line of a list in a text file, not a mark for what to make.
fn parse_placeholder(input: &str) -> PlaceholderKind {
    let t = input.trim();
    if t.is_empty() {
        return PlaceholderKind::Empty;
    }
    if let Some(name) = t.strip_suffix(':') {
        let name = name.trim().to_owned();
        return if name.is_empty() {
            PlaceholderKind::Empty
        } else {
            PlaceholderKind::Obj(name)
        };
    }
    PlaceholderKind::Str(t.to_owned())
}

/// Undo the last edit action.
pub fn handle_undo(r: &mut AppRenderer) {
    crate::state::walk_back(r);
    r.needs_redraw = true;
}

/// Redo the last undone action.
pub fn handle_redo(r: &mut AppRenderer) {
    crate::state::walk_forward(r);
    r.needs_redraw = true;
}

/// Ctrl+U — apply the staged app update (if any). Spawns the platform
/// installer and terminates the process on Windows; on other platforms
/// opens the release URL in the browser.
pub fn handle_apply_update(r: &mut AppRenderer) {
    let hooks = std::mem::replace(&mut r.hooks, Box::new(crate::registry::NoHooks));
    hooks.handle_apply_app_update(r);
    r.hooks = hooks;
    r.needs_redraw = true;
}

/// Cancel a freshly-inserted placeholder (Ctrl+I/A or :create command):
/// remove the element from the FFON tree, restore the prior selection, and
/// return to `target_general`. Returns `true` when a `placeholder_cancel`
/// was consumed; `false` if there was nothing to cancel.
fn try_cancel_inserted_placeholder(r: &mut AppRenderer, target_general: Coordinate) -> bool {
    let cancel = match r.placeholder_cancel.take() {
        Some(c) => c,
        None => return false,
    };
    use sicompass_sdk::ffon::FfonElement;
    let idx = cancel.insertion_id.last().unwrap_or(0);
    let mut parent_id = cancel.insertion_id.clone();
    parent_id.pop();
    if parent_id.depth() == 0 {
        match cancel.replaced_element {
            Some(orig) if idx < r.ffon.len() => r.ffon[idx] = orig,
            Some(_) => {}
            None if idx < r.ffon.len() => {
                r.ffon.remove(idx);
            }
            None => {}
        }
    } else if let Some(slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id) {
        let parent_idx = parent_id.last().unwrap_or(0);
        if let Some(FfonElement::Obj(obj)) = slice.get_mut(parent_idx) {
            match cancel.replaced_element {
                Some(orig) if idx < obj.children.len() => obj.children[idx] = orig,
                Some(_) => {}
                None if idx < obj.children.len() => {
                    obj.children.remove(idx);
                }
                None => {}
            }
        }
    }
    r.current_id = cancel.return_id;
    r.placeholder_insert_mode = false;
    r.coordinate = target_general;
    r.previous_coordinate = target_general;
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.speak_mode_change(None);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
    true
}

/// Return to the previous mode (Escape).
pub fn handle_escape(r: &mut AppRenderer) {
    clear_selection(r);
    // Leaving any edit clears the password-masking flag; the next field edit
    // re-derives it in `populate_input_buffer`.
    //
    // The buffer is deliberately NOT wiped here: `handle_escape` also ends an
    // in-input *search*, which must return to Insert with what was typed still
    // in place. The wipe belongs on the paths that actually discard the edit,
    // below and in `handle_enter`.
    let was_password = r.input_is_password;
    r.input_is_password = false;
    if r.coordinate == Coordinate::Insert && crate::visual::editing(r) {
        crate::visual::cancel_edit(r);
        return;
    }
    if r.coordinate == Coordinate::VisualList {
        crate::visual::leave(r);
        return;
    }
    // Terminal: Escape backs out of the shell view to the folder listing. The
    // shell itself keeps running, so `:` resumes the same session with its
    // scrollback intact. Only General mode — inside Insert, Escape still means
    // "cancel this edit".
    if r.coordinate.is_general() && at_session_input_level(r) {
        r.session_view_parent_label = None;
        r.session_view_row_id = None;
        apply_view_command(r, VIEW_CMD_BROWSE);
        return;
    }
    if r.coordinate.is_general() && crate::trash::here(r) {
        crate::trash::leave(r);
        return;
    }
    // The session list is the rung above the transcript, and Escape leaves the
    // whole command layer from either one. Escape unwinds *modes*, so it goes
    // all the way out in one press; Left is what steps down a single rung.
    if r.coordinate.is_general() && in_session_list(r) {
        r.session_view_parent_label = None;
        r.session_view_row_id = None;
        apply_view_command(r, VIEW_CMD_BROWSE);
        return;
    }
    // Git client: Escape leaves the repository from any depth inside it, the
    // same way it leaves a shell.
    //
    // Escape unwinds *modes*, Left unwinds levels — that split is what the rest
    // of the app does, and the repository is a mode the user pressed `:` to
    // enter. Stepping out one level at a time here would make Escape a second
    // Left in this one provider and nowhere else. `apply_view_command` rebuilds
    // the folder tree from its root afterwards, so the depth being left makes
    // no difference to what is landed on.
    if r.coordinate.is_general() && browse_then_view_is_open(r) {
        apply_view_command(r, VIEW_CMD_CLOSE);
        return;
    }
    // The list Ctrl+: opened from a field: back to the field as it was.
    if r.coordinate.base() == Coordinate::Command && r.current_command == CommandPhase::Field {
        handle_escape_field(r);
        return;
    }
    if r.coordinate == Coordinate::Goto {
        leave_goto(r);
        return;
    }
    match r.coordinate.base() {
        Coordinate::Insert => {
            // Discard any per-keystroke `<input>` edit session: restore the
            // FFON snapshot and drop the TextChunks recorded during typing.
            // No-op when there's no active session.
            cancel_insert_session(r);
            // Cancel file-browser save-as: remove placeholder and return to source provider
            if r.pending_file_browser_save_as {
                use sicompass_sdk::ffon::FfonElement;
                let remove_idx = r.current_id.last().unwrap_or(0);
                let mut parent_id = r.current_id.clone();
                parent_id.pop();
                let parent_idx = parent_id.last().unwrap_or(0);
                if let Some(parent_slice) =
                    crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id)
                    && let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx)
                    && remove_idx < obj.children.len()
                {
                    obj.children.remove(remove_idx);
                }
                // Reset filebrowser to root
                let fb_idx = r.current_id.get(0).unwrap_or(0);
                if let Some(p) = r.providers.get_mut(fb_idx) {
                    p.set_current_path("/");
                }
                if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                    obj.children.clear();
                }
                if let Some(p) = r.providers.get_mut(fb_idx) {
                    let children = p.fetch();
                    if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                        obj.children = children;
                    }
                }
                let return_id = r.save_as_return_id.clone();
                r.current_id = return_id;
                r.pending_file_browser_save_as = false;
                r.coordinate = Coordinate::General;
                r.speak_mode_change(None);
                r.previous_coordinate = Coordinate::General;
                r.input_is_password = was_password;
                wipe_input_buffer(r);
                r.input_is_password = false;
                r.cursor_position = 0;
                list::create_list_current_layer(r);
                r.sync_list_index_from_current_id();
                r.scroll_offset = 0;
                r.caret.reset(sdl_ticks());
                r.needs_redraw = true;
                return;
            }
            if try_cancel_inserted_placeholder(r, rest_coordinate(r)) {
                return;
            }
            // Discard the input buffer (Esc cancels) and return to General.
            r.placeholder_insert_mode = false;
            // Restore the flag just long enough for the wipe to know whether
            // these bytes were a secret.
            r.input_is_password = was_password;
            wipe_input_buffer(r);
            r.input_is_password = false;
            r.cursor_position = 0;
            r.coordinate = rest_coordinate(r);
            // Rebuild, because `cancel_insert_session` above may have put a
            // different element back than the one the rendered row was built
            // from. Per-keystroke typing never refreshes the row — the caret is
            // drawn from `input_buffer` while Insert is active — so a plain
            // cancel used to land on a row that happened to still be correct.
            // Anything that *does* refresh the row mid-edit left the old text on
            // screen after Escape, over an element that had already been
            // restored. Every other arm here rebuilds; this one was the
            // exception.
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
        }
        Coordinate::Command => {
            r.coordinate = r.previous_coordinate;
            // Back to the command list, not into a phase of it, and the rows a
            // line was being written from go with it. The line itself goes
            // too: Escape leaves the prompt as it was.
            r.current_command = CommandPhase::None;
            r.provider_command_name.clear();
            r.compose = Default::default();
            // Consume the baseline. `handle_colon` saves whatever mode it was called from, so opening
            // the palette from a dashboard leaves `previous_coordinate` pointing
            // at Dashboard. `handle_dashboard_leave` reads the same field, so
            // without this reset the next Escape puts the user straight back on
            // the dashboard they were trying to leave, and double-Ctrl+C -- which
            // goes through that same function -- stops working too.
            r.previous_coordinate = Coordinate::General;
            r.speak_mode_change(None);
            r.input_buffer.clear();
            r.cursor_position = 0;
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
            r.scroll_offset = 0;
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
            return;
        }
        Coordinate::SimpleSearch => {
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.search_string.clear();
            r.current_id = r.search_origin_id.clone();
            list::show_current_layer(r);
            if r.search_in_manual {
                r.list_index = r.manual_index;
            } else {
                r.sync_list_index_from_current_id();
            }
            r.search_in_manual = false;
            r.scroll_offset = 0;
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
            return;
        }
        Coordinate::ExtendedSearch => {
            crate::live_search::stop(r);
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.current_id = r.search_origin_id.clone();
            list::show_current_layer(r);
            if r.search_in_manual {
                r.list_index = r.manual_index;
            } else {
                r.sync_list_index_from_current_id();
            }
            r.search_in_manual = false;
            r.scroll_offset = 0;
            r.needs_redraw = true;
            return;
        }
        Coordinate::Meta | Coordinate::Manual => {
            if r.coordinate == Coordinate::ModesManual && r.field_stash.is_some() {
                // Out of a field, the field as it was.
                handle_escape_field(r);
                return;
            }
            // And the row, when that is a manual again.
            let (back, row) = match r.coordinate {
                Coordinate::Manual => (r.manual_return, 0),
                Coordinate::ModesManual => r.modes_manual_return,
                _ => (r.previous_coordinate, r.manual_index),
            };
            r.coordinate = back;
            if back.base() == Coordinate::Manual {
                r.manual_open = back;
            }
            // Meta's filter query.
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.speak_mode_change(None);
            list::create_list_current_layer(r);
            if back.base() == Coordinate::Manual {
                r.list_index = row;
            } else {
                r.sync_list_index_from_current_id();
            }
            r.scroll_offset = 0;
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
            return;
        }
        Coordinate::TabSwitcher => {
            // Cancel the switcher without changing tabs.
            r.coordinate = r.tab_overlay_return;
            r.tab_switcher_held = false;
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.speak_mode_change(None);
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
            r.scroll_offset = 0;
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
            return;
        }
        Coordinate::Paste => {
            // Out of a field, the field as it was. Out of a list, the list.
            if r.field_stash.is_some() {
                handle_escape_field(r);
            } else {
                close_buffers(r);
                r.speak_mode_change(None);
            }
            return;
        }
        Coordinate::TimelineView => {
            r.coordinate = r.previous_coordinate;
            r.speak_mode_change(None);
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
            r.scroll_offset = 0;
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
            return;
        }
        Coordinate::ConfirmCloseTab => {
            if r.coordinate == Coordinate::Confirm {
                crate::trash::cancel(r);
                return;
            }
            // Cancel the close: restore the prior mode (or the switcher) and its list.
            cancel_confirm_close_tab(r);
            return;
        }
        Coordinate::Dashboard => {
            handle_dashboard_leave(r);
            return;
        }
        Coordinate::ScrollSearch => {
            r.coordinate = Coordinate::Scroll;
            r.scroll_search_match_count = 0;
            r.scroll_search_current_match = 0;
            // Discard the query, matching `handle_enter_scroll`'s cleanup on the
            // commit path. Without this the stale query survives back into
            // Scroll and reappears the moment search is re-entered.
            r.scroll_search_needs_position = false;
            r.scroll_search_snap = false;
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.selection_anchor = None;
        }
        Coordinate::InputSearch => {
            // Cancel the search: back to editing with the caret exactly where
            // Ctrl+F found it. `input_buffer` is the edit and must not be
            // touched — only the query is discarded.
            r.coordinate = Coordinate::Insert;
            r.cursor_position = r.input_search_origin_cursor.min(r.input_buffer.len());
            r.selection_anchor = None;
            r.search_string.clear();
            r.input_search_match_count = 0;
            r.input_search_current_match = 0;
        }
        Coordinate::Scroll => {
            r.coordinate = r.previous_coordinate;
            r.text_scroll_offset = 0;
            r.text_scroll_total_height = 0;
            // Back to the plain current-layer list — total_list still holds the
            // recursively-flattened scroll list otherwise.
            list::take_level_back(r);
            if r.coordinate.base() == Coordinate::Manual {
                r.list_index = r.manual_index;
            }
        }
        _ => {
            // Cancel file-browser open: reset filebrowser and return to source provider
            if r.pending_file_browser_open {
                use sicompass_sdk::ffon::FfonElement;
                let fb_idx = r.current_id.get(0).unwrap_or(0);
                if let Some(p) = r.providers.get_mut(fb_idx) {
                    p.set_current_path("/");
                }
                if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                    obj.children.clear();
                }
                if let Some(p) = r.providers.get_mut(fb_idx) {
                    let children = p.fetch();
                    if let Some(FfonElement::Obj(obj)) = r.ffon.get_mut(fb_idx) {
                        obj.children = children;
                    }
                }
                let return_id = r.save_as_return_id.clone();
                r.current_id = return_id;
                r.pending_file_browser_open = false;
                r.speak_mode_change(None);
                list::create_list_current_layer(r);
                r.sync_list_index_from_current_id();
                r.scroll_offset = 0;
                r.caret.reset(sdl_ticks());
                r.needs_redraw = true;
                return;
            }
            // Fallback for any remaining mode (Scroll/Search/etc. were handled above):
            // return to General.
            r.coordinate = rest_coordinate(r);
        }
    }
    r.speak_mode_change(None);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Text input (while in an editing mode)
// ---------------------------------------------------------------------------

/// Handle a printable text input event.
pub fn handle_input(r: &mut AppRenderer, text: &str) {
    if text.is_empty() {
        return;
    }

    // Interactive-dashboard fast-path: hand the typed text to the active
    // provider verbatim. The provider also receives a separate `dashboard_key`
    // for the underlying keysym; printable bytes flow through here.
    if r.coordinate == Coordinate::Dashboard && active_dashboard_is_interactive(r) {
        // A canvas had the key itself, as a key down.
        if r.canvas.is_some() {
            return;
        }
        if let Some(p) = crate::provider::get_active_provider(r) {
            p.dashboard_text(text);
        }
        // Same as every other typed character in the app: the caret is solid
        // while you type and only blinks once you stop.
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
        return;
    }

    // When entering Command mode via handle_colon, SDL fires both a key event and
    // a text input event for the ':' key. Ignore the text event so the colon is
    // not inserted into the command buffer.
    if r.coordinate.base() == Coordinate::Command && r.input_buffer.is_empty() && text == ":" {
        return;
    }

    // Same idea for the tab switcher: the `t` that opened the palette also fires
    // a text event once text input is enabled — don't seed the filter with it.
    if r.coordinate == Coordinate::TabSwitcher && r.input_buffer.is_empty() && text == "t" {
        return;
    }

    match r.coordinate.base() {
        Coordinate::SimpleSearch => {
            let pos = r.cursor_position.min(r.search_string.len());
            r.search_string.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            list::search_current_layer(r);
            r.list_index = 0;
            r.sync_current_id_from_list();
            r.speak_typed_then_element(text);
            r.needs_redraw = true;
        }
        Coordinate::Command => {
            if has_selection(r) {
                delete_selection(r);
            }
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            r.caret.reset(sdl_ticks());
            list::create_list_current_layer(r);
            list::refilter_command(r);
            if in_compose(r) {
                // A line is typed like a search: the key, then the row it
                // landed on.
                r.speak_typed_then_element(text);
            } else {
                r.speak_current_element();
            }
            r.needs_redraw = true;
        }
        Coordinate::TabSwitcher | Coordinate::Paste | Coordinate::Meta => {
            // Type-to-filter the MRU tab list by name, or meta mode's hints. `create_list_current_layer`
            // rebuilds the tab buttons; `populate_list_current_layer` fuzzy-filters
            // them into `filtered_list_indices`.
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            r.caret.reset(sdl_ticks());
            let filter = r.input_buffer.clone();
            list::create_list_current_layer(r);
            list::populate_list_current_layer(r, &filter);
            r.list_index = 0;
            r.speak_current_element();
            r.needs_redraw = true;
        }
        Coordinate::Insert => {
            // Replace selection if active
            if has_selection(r) {
                delete_selection(r);
            }
            // Insert text at cursor position (byte offset)
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            r.caret.reset(sdl_ticks());
            apply_insert_session_chunk(r);
            // Echo the typed character(s) to the screen reader. Unlike the
            // filter modes above (which speak the newly selected list item),
            // Insert is a plain text field, so the right feedback is the key
            // just typed — matching the per-character cursor handlers.
            announce_typed_text(r, text);
            r.needs_redraw = true;
        }
        Coordinate::ScrollSearch => {
            if has_selection(r) {
                delete_selection(r);
            }
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            r.caret.reset(sdl_ticks());
            announce_typed_text(r, text);
            r.needs_redraw = true;
        }
        Coordinate::InputSearch => {
            // The query goes into `search_string`; `input_buffer` holds the
            // element text being searched and is never modified here.
            if has_selection(r) {
                delete_selection(r);
            }
            let pos = r.cursor_position.min(r.search_string.len());
            r.search_string.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            r.caret.reset(sdl_ticks());
            recompute_input_search_matches(r);
            announce_typed_text(r, text);
            r.needs_redraw = true;
        }
        Coordinate::ExtendedSearch => {
            let pos = r.cursor_position.min(r.input_buffer.len());
            r.input_buffer.insert_str(pos, text);
            r.cursor_position = pos + text.len();
            let filter = r.input_buffer.clone();
            list::create_list_extended_search(r);
            list::populate_list_current_layer(r, &filter);
            r.list_index = 0;
            r.sync_current_id_from_list();
            r.speak_typed_then_element(text);
            r.needs_redraw = true;
        }
        _ => {}
    }
}

/// Handle Backspace in editing modes.
pub fn handle_backspace(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::SimpleSearch => {
            if has_selection(r) {
                delete_selection(r);
                r.caret.reset(sdl_ticks());
                maybe_update_search(r);
                r.list_index = 0;
                r.sync_current_id_from_list();
                r.speak_current_element();
                r.needs_redraw = true;
            } else if r.cursor_position > 0 {
                // Remove char before cursor_position (UTF-8 aware)
                let pos = r.cursor_position.min(r.search_string.len());
                let before = &r.search_string[..pos];
                let new_pos = before
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                r.search_string.replace_range(new_pos..pos, "");
                r.cursor_position = new_pos;
                list::search_current_layer(r);
                r.list_index = 0;
                r.sync_current_id_from_list();
                r.speak_current_element();
                r.needs_redraw = true;
            }
        }
        Coordinate::InputSearch => {
            // Deliberately not folded into the arm below: that one edits
            // `input_buffer` and runs `apply_insert_session_chunk`, which would
            // corrupt the edit session InputSearch is searching within.
            let deleted = if has_selection(r) {
                let deleted = selected_text(r);
                delete_selection(r);
                announce_deleted(r, &deleted);
                None
            } else if r.cursor_position > 0 {
                let pos = r.cursor_position.min(r.search_string.len());
                let before = &r.search_string[..pos];
                let new_pos = before
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                let ch = r.search_string[new_pos..pos].chars().next();
                r.search_string.replace_range(new_pos..pos, "");
                r.cursor_position = new_pos;
                ch
            } else {
                return;
            };
            r.caret.reset(sdl_ticks());
            recompute_input_search_matches(r);
            if let Some(ch) = deleted {
                announce_char(r, ch);
            }
            r.needs_redraw = true;
        }
        Coordinate::Command
        | Coordinate::Insert
        | Coordinate::ScrollSearch
        | Coordinate::ExtendedSearch
        | Coordinate::Paste
        | Coordinate::TabSwitcher
        | Coordinate::Meta => {
            let buffer_changed = if has_selection(r) {
                let deleted = selected_text(r);
                delete_selection(r);
                r.caret.reset(sdl_ticks());
                maybe_update_search(r);
                if matches!(
                    r.coordinate,
                    Coordinate::Command
                        | Coordinate::ExtendedSearch
                        | Coordinate::Paste
                        | Coordinate::TabSwitcher
                        | Coordinate::Meta
                ) {
                    r.speak_current_element();
                } else {
                    announce_deleted(r, &deleted);
                }
                r.needs_redraw = true;
                true
            } else if r.cursor_position > 0 {
                // Find the char boundary before cursor. In a field, the spaces
                // that start a line go back to the previous multiple of four, so
                // one press takes back a Tab.
                let new_end = if r.coordinate == Coordinate::Insert {
                    sicompass_sdk::input::backspace_from(&r.input_buffer, r.cursor_position)
                } else {
                    r.input_buffer[..r.cursor_position]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0)
                };
                let removed = &r.input_buffer[new_end..r.cursor_position];
                let took_indent = removed.chars().nth(1).is_some();
                let deleted = removed.chars().next();
                r.input_buffer.replace_range(new_end..r.cursor_position, "");
                r.cursor_position = new_end;
                r.caret.reset(sdl_ticks());
                maybe_update_search(r);
                if matches!(
                    r.coordinate,
                    Coordinate::Command
                        | Coordinate::ExtendedSearch
                        | Coordinate::Paste
                        | Coordinate::TabSwitcher
                        | Coordinate::Meta
                ) {
                    r.speak_current_element();
                } else if took_indent && !r.screen_reader_reads_field() {
                    announce_text(r, &localized("speak-unindent", "unindent"));
                } else if let Some(ch) = deleted {
                    // Insert / scroll-search have no list selection to speak —
                    // echo the character just deleted, matching typing feedback.
                    announce_char(r, ch);
                }
                r.needs_redraw = true;
                true
            } else {
                false
            };
            if buffer_changed {
                apply_insert_session_chunk(r);
            }
        }
        _ => {}
    }
}

/// Delete the currently selected item.
pub fn handle_delete(r: &mut AppRenderer, history: crate::app_state::History) {
    crate::state::update_state(r, crate::app_state::Task::Delete, history);
    r.needs_redraw = true;
}

/// Ctrl+D / Delete for a provider that declared `supports_structural_edit()`.
///
/// The generic FFON delete has no veto — `Task::Delete` removes the row and
/// there is nothing a provider can say about it. That is fine for a compose
/// body, where every row is the user's own text, and wrong for a tree that
/// renders rows the user must not remove (the meta of the list, a computed
/// summary). So the provider is asked first, through the same `delete_item`
/// channel the file browser already uses, and `false` cancels the delete with
/// whatever error the provider set.
///
/// A provider that declares the capability therefore has to implement
/// `delete_item`; the trait default returns `false`, which reads as "always
/// refuse". Providers that reach the generic row without the capability (the
/// compose body, createElement providers) skip the ask entirely and keep their
/// existing unconditional behaviour.
pub fn handle_structural_delete(r: &mut AppRenderer) {
    if provider_declared_structural_edit(r) {
        // Tags intact, so a provider can decode whatever it encoded into the
        // row (an `<id>`, a `<src=N>`) rather than matching on display text.
        let raw = focused_element_raw(r).unwrap_or_default();
        if !crate::provider::delete_item_by_name(r, &raw) {
            if r.error_message.is_empty() {
                r.error_message = "cannot delete this element".to_owned();
            }
            r.needs_redraw = true;
            return;
        }
    }
    handle_delete(r, crate::app_state::History::None);
}

/// Whether the active provider opted into the generic structural-edit keymap.
pub fn provider_declared_structural_edit(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.supports_structural_edit())
        .unwrap_or(false)
}

/// Delete via active provider (file browser delete — mirrors C's `handleFileDelete`).
///
/// Calls `provider::delete_item` which invokes the provider's `delete_item` method
/// (e.g. removes the file from disk) and refreshes the directory listing.
pub fn handle_file_delete(r: &mut AppRenderer) {
    if crate::visual::delete(r) {
        return;
    }
    let ok = crate::provider::delete_item(r);
    if ok {
        // If the directory is now empty, insert the `i` placeholder so the user
        // can create files by typing (renders as "i", not "-i").
        let provider_idx = r.current_id.get(0).unwrap_or(0);
        if let Some(root) = r.ffon.get_mut(provider_idx)
            && let Some(obj) = root.as_obj_mut()
            && obj.children.is_empty()
        {
            obj.children
                .push(FfonElement::Str(I_PLACEHOLDER.to_owned()));
            r.current_id.set_last(0);
        }
        crate::provider::seed_insert_placeholder_here(r);
        // Clamp current_id to valid range after deletion + refresh
        let new_len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
            .map(|a| a.len())
            .unwrap_or(0);
        let cur = r.current_id.last().unwrap_or(0);
        if new_len > 0 && cur >= new_len {
            r.current_id.set_last(new_len - 1);
        }
        list::create_list_current_layer(r);
        r.needs_redraw = true;
    } else {
        if r.error_message.is_empty() {
            r.error_message = "cannot delete this element".to_owned();
        }
        r.needs_redraw = true;
    }
}

/// Delete the focused body element and keep the provider's compose state in sync.
///
/// Uses the standard FFON Task::Delete path (so undo/redo work) then notifies the
/// provider about the updated body children via `sync_ffon_body_children`.
pub fn handle_delete_body_element(r: &mut AppRenderer) {
    crate::state::update_state(
        r,
        crate::app_state::Task::Delete,
        crate::app_state::History::None,
    );

    // update_ffon's non-editor empty-list fallback inserts a bare "<input></input>".
    // Compose body needs the typed I_PLACEHOLDER ("i <input></input>") so the user
    // sees "i" (inviting insertion) rather than "-i " (a plain input field).
    {
        let bare = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.previous_id).and_then(|arr| {
            crate::meta::only_row(arr)
                .filter(|&at| matches!(&arr[at], FfonElement::Str(s) if s == "<input></input>"))
        });
        if let Some(at) = bare
            && let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &r.previous_id)
        {
            arr[at] = FfonElement::Str(I_PLACEHOLDER.to_owned());
        }
    }

    // Sync provider's compose.draft.body with the updated FFON body children.
    // r.previous_id is the id of the deleted element (set by update_ids inside update_state).
    let body_children =
        sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.previous_id).map(|arr| arr.to_vec());
    if let (Some(children), Some(provider_idx)) = (body_children, r.previous_id.get(0))
        && let Some(p) = r.providers.get_mut(provider_idx)
    {
        p.sync_ffon_body_children(&children);
    }

    // Clamp cursor to new length.
    let new_len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|a| a.len())
        .unwrap_or(0);
    let cur = r.current_id.last().unwrap_or(0);
    if new_len > 0 && cur >= new_len {
        r.current_id.set_last(new_len - 1);
    }
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.needs_redraw = true;
}

/// Invoke the provider's `delete` command on the focused element (Ctrl+D / Delete shortcut).
///
/// Mirrors the state-toggle command path in `handle_enter_command`: after calling the
/// provider the current depth is unwound to the folder list and the directory is refreshed
/// so the deleted message disappears from the list.
pub fn invoke_provider_delete(r: &mut AppRenderer) {
    // Before deleting: navigate back to the message list so that cursor position
    // is restored to the message's index in the list.  This must happen BEFORE
    // the delete so the message still exists when navigate_left_raw re-fetches
    // and restores the cursor (path-match logic in navigate_left_raw).
    //
    // For hierarchical FFON (compose/non-lazy providers at depth > 2) unwind to
    // depth 3.  For the flat email FFON (always depth 2) check the provider path:
    // 2+ segments means we are inside a message body.
    while r.current_id.depth() > 3 {
        navigate_left_raw(r);
    }
    {
        let seg_count = crate::provider::current_path(r)
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .count();
        if seg_count >= 2 {
            // navigate_left_raw re-fetches at "/INBOX" and places the cursor on
            // the message we were viewing because the message still exists.
            navigate_left_raw(r);
        }
    }

    // Now at the message list: extract the message Obj the cursor is on.
    let (element_key, element_type) = {
        let arr = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id);
        let idx = r.current_id.last().unwrap_or(0);
        match arr.and_then(|a| a.get(idx)) {
            Some(sicompass_sdk::ffon::FfonElement::Str(s)) => (s.clone(), 0),
            Some(sicompass_sdk::ffon::FfonElement::Obj(o)) => (o.key.clone(), 1),
            None => return,
        }
    };

    let mut error = String::new();
    let provider_idx = r.current_id.get(0);
    if let Some(idx) = provider_idx
        && let Some(provider) = r.providers.get_mut(idx)
    {
        provider.handle_command("delete", &element_key, element_type, &mut error);
    }
    if !error.is_empty() {
        r.error_message = error;
        r.needs_redraw = true;
        return;
    }
    // Push undo descriptor if the provider queued one (e.g. soft email delete).
    if let Some(idx) = provider_idx {
        crate::provider::push_provider_descriptor_if_present(r, idx);
    }

    // Refresh the message list in-place (cursor index is already correct — the
    // deleted message is gone and the next one shifts into the same slot).
    if !crate::provider::refresh_subtree_parent(r) {
        crate::provider::refresh_current_directory(r);
    }
    list::create_list_current_layer(r);

    // Clamp cursor to the new list length.
    let new_len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|a| a.len())
        .unwrap_or(0);
    let cur = r.current_id.last().unwrap_or(0);
    if new_len > 0 && cur >= new_len {
        r.current_id.set_last(new_len - 1);
    }
    r.sync_list_index_from_current_id();
    r.needs_redraw = true;
}

/// Copy the selected file's path into `file_clipboard_path` (no move).
///
/// Only works when the active provider is "filebrowser".
/// Mirrors C `handleFileCopy`.
pub fn handle_file_copy(r: &mut AppRenderer) {
    let current_path = crate::provider::current_path(r).to_owned();
    let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(a) => a,
        None => return,
    };
    let idx = r.current_id.last().unwrap_or(0);
    let elem = match arr.get(idx) {
        Some(e) => e,
        None => return,
    };
    let key = match elem {
        sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
        sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
    };
    let name = tags::strip_display(key);
    if name.is_empty() {
        return;
    }
    let path = format!("{current_path}/{name}");
    crate::buffers::set_copied_files(r, vec![path.clone()], false);
    if r.current_id.depth() > 1 {
        crate::buffers::record_file(r, &name, &path, &path, false);
    } else {
        // The file browser itself, in the list of programs, is no file.
        crate::buffers::record_text(r, &name, false);
    }
    r.needs_redraw = true;
}

/// Cut the selected file: copy to clipboard cache, delete original.
///
/// Only works when the active provider is "filebrowser".
/// Mirrors C `handleFileCut`.
pub fn handle_file_cut(r: &mut AppRenderer) {
    let current_path = crate::provider::current_path(r).to_owned();
    let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(a) => a,
        None => return,
    };
    let idx = r.current_id.last().unwrap_or(0);
    let elem = match arr.get(idx) {
        Some(e) => e,
        None => return,
    };
    let key = match elem {
        sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
        sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
    };
    let name = tags::strip_display(key).to_owned();
    if name.is_empty() {
        return;
    }

    let Some(cut_folder) = crate::buffers::new_cut_folder(r) else {
        r.error_message = "Cut: failed to copy file to clipboard cache".to_owned();
        return;
    };
    let cache_dir = cut_folder.to_string_lossy().into_owned();

    if !crate::provider::copy_item(r, &current_path, &name, &cache_dir, &name) {
        r.error_message = "Cut: failed to copy file to clipboard cache".to_owned();
        let _ = std::fs::remove_dir_all(&cut_folder);
        return;
    }
    if !crate::provider::delete_item_by_name(r, &name) {
        r.error_message = "Cut: failed to delete original file".to_owned();
        let _ = std::fs::remove_dir_all(&cut_folder);
        return;
    }

    crate::buffers::set_copied_files(r, vec![format!("{cache_dir}/{name}")], true);
    let file = r.file_clipboard_path.clone();
    crate::buffers::record_file(r, &name, &format!("{current_path}/{name}"), &file, true);

    crate::state::update_state(r, Task::Delete, History::None);
    r.sync_list_index_from_current_id();
    r.needs_redraw = true;
}

/// Paste the file from `file_clipboard_path` into the current directory.
///
/// Resolves name collisions by appending " (copy N)". Mirrors C `handleFilePaste`.
pub fn handle_file_paste(r: &mut AppRenderer) {
    if r.file_clipboard_path.is_empty() {
        return;
    }

    let src_path = r.file_clipboard_path.clone();
    let slash = match src_path.rfind('/') {
        Some(p) => p,
        None => return,
    };
    let src_dir = &src_path[..slash];
    let src_name = &src_path[slash + 1..];
    if src_name.is_empty() {
        return;
    }

    let dest_dir = crate::provider::current_path(r).to_owned();

    // Resolve collision-free destination name
    let dest_name = {
        let mut candidate = src_name.to_owned();
        let mut n = 0u32;
        loop {
            let full = format!("{dest_dir}/{candidate}");
            if !std::path::Path::new(&full).exists() {
                break;
            }
            n += 1;
            candidate = format!("{src_name} (copy {n})");
        }
        candidate
    };

    if !crate::provider::copy_item(r, src_dir, src_name, &dest_dir, &dest_name) {
        r.error_message = "Paste: failed to copy file".to_owned();
        return;
    }

    crate::provider::refresh_current_directory(r);
    list::create_list_current_layer(r);

    // Move cursor to the newly pasted element and record FsPaste undo entry.
    let paste_id = r.current_id.clone();
    let src_path_elem = sicompass_sdk::ffon::FfonElement::new_str(format!("{src_dir}/{src_name}"));
    if let Some(arr) = get_ffon_at_id(&r.ffon, &r.current_id) {
        for (i, elem) in arr.iter().enumerate() {
            let key = match elem {
                sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
                sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
            };
            if tags::strip_display(key) == dest_name {
                r.current_id.set_last(i);
                let dest_elem = elem.clone();
                // prev_element = source path (for redo), new_element = dest element (for undo delete)
                let mut record_id = paste_id.clone();
                record_id.set_last(i);
                record_fs_op(
                    r,
                    record_id.clone(),
                    sicompass_sdk::timeline::FsOpKind::Paste,
                    Some(src_path_elem),
                    Some(dest_elem),
                );
                break;
            }
        }
    }
    r.sync_list_index_from_current_id();
    r.needs_redraw = true;
}

/// Ctrl+A in General — double-tap undo+append.
///
/// A single tap appends a new element after the current one.
/// A double tap (within DELTA_MS) undoes the previous append and performs append-append.
/// Mirrors C `handleCtrlA`.
pub fn handle_ctrl_a(r: &mut AppRenderer, history: crate::app_state::History) {
    let now = sdl_ticks();
    if now.saturating_sub(r.last_keypress_time) <= DELTA_MS {
        r.last_keypress_time = 0;
        crate::state::walk_back(r);
        crate::state::update_state(r, Task::AppendAppend, History::None);
    } else {
        crate::state::update_state(r, Task::Append, history);
    }
    r.last_keypress_time = now;
    r.needs_redraw = true;
}

/// Ctrl+I in General — double-tap undo+insert.
///
/// A single tap inserts a new item (same as `handle_ctrl_i_general`).
/// A double tap (within DELTA_MS) undoes the previous insert and re-enters insert.
/// Mirrors C `handleCtrlI`.
pub fn handle_ctrl_i(r: &mut AppRenderer, history: crate::app_state::History) {
    let now = sdl_ticks();
    if now.saturating_sub(r.last_keypress_time) <= DELTA_MS {
        r.last_keypress_time = 0;
        crate::state::walk_back(r);
        crate::state::update_state(r, Task::InsertInsert, History::None);
    } else {
        crate::state::update_state(r, Task::Insert, history);
    }
    r.last_keypress_time = now;
    r.needs_redraw = true;
}

/// Ctrl+Enter — insert a newline character in insert modes.
///
/// Mirrors C `handleCtrlEnter`.
pub fn handle_ctrl_enter(r: &mut AppRenderer) {
    // The names or lines edited together in visual mode are one line each.
    if matches!(r.coordinate, Coordinate::Insert) && !crate::visual::editing(r) {
        handle_input(r, "\n");
    }
}

/// Save the active provider's FFON tree to `current_save_path` (Ctrl+S).
///
/// If no save path is set, launches the save-as dialog (filebrowser navigation).
/// Mirrors C `handleSaveProviderConfig`.
pub fn handle_save_provider_config(r: &mut AppRenderer) {
    if r.current_save_path.is_empty() {
        handle_save_as_provider_config(r);
        return;
    }
    let idx = match r.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    let path = r.current_save_path.clone();
    if let Some(sicompass_sdk::ffon::FfonElement::Obj(root_obj)) = r.ffon.get(idx) {
        match sicompass_sdk::ffon::save_json_file(&root_obj.children, std::path::Path::new(&path)) {
            Ok(()) => {
                r.error_message = format!("Saved to {path}");
            }
            Err(e) => {
                r.error_message = format!("Failed to save: {e}");
            }
        }
    } else {
        r.error_message = "Nothing to save".to_owned();
    }
    r.needs_redraw = true;
}

/// Save-as: navigate to filebrowser save-folder, insert a filename `<input>` placeholder,
/// and enter insert mode so the user can type a filename.
///
/// On Enter (in `handle_enter_insert`), the typed name is used to write the
/// source provider's FFON data to `<save_folder>/<name>.json`, then navigation returns
/// to the original provider.
///
/// Mirrors C `handleSaveAsProviderConfig` → `handleFileBrowserSaveAs`.
/// Save-as and open pick a place through the file browser, which is a
/// program from the store: said plainly when it is not installed.
pub const NO_FILE_BROWSER: &str =
    "Saving and opening a file need the file browser. Install it from the store, under programs.";

pub fn handle_save_as_provider_config(r: &mut AppRenderer) {
    // Record which provider we're saving from, and where to return
    let src_idx = match r.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    r.save_as_source_root_idx = src_idx;
    r.save_as_return_id = r.current_id.clone();

    // Find the filebrowser provider index
    let Some(fb_idx) = r.providers.iter().position(|p| p.name() == "filebrowser") else {
        r.error_message = NO_FILE_BROWSER.to_owned();
        r.needs_redraw = true;
        return;
    };

    // Resolve the save folder
    let save_dir = resolve_save_folder(r);
    if !std::path::Path::new(&save_dir).is_dir() {
        r.error_message = format!("Save folder does not exist: {save_dir}");
        r.needs_redraw = true;
        return;
    }

    // Navigate filebrowser to the save folder
    crate::provider::navigate_to_path(r, fb_idx, &save_dir, "");
    list::create_list_current_layer(r);

    // Insert an empty <input></input> placeholder at position 0 in the current dir
    use sicompass_sdk::ffon::FfonElement;
    let depth = r.current_id.depth();
    if depth >= 2 {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        let parent_idx = parent_id.last().unwrap_or(0);
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id)
            && let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx)
        {
            obj.children
                .insert(0, FfonElement::Str("<input></input>".to_owned()));
        }
    }

    // Point cursor at position 0 (the new placeholder)
    r.current_id.set_last(0);
    r.pending_file_browser_save_as = true;
    r.coordinate = Coordinate::General;
    list::create_list_current_layer(r);
    r.list_index = 0;
    r.scroll_offset = 0;

    // Immediately enter insert mode
    handle_i(r);
    r.needs_redraw = true;
}

/// Open a JSON config file into the current provider (Ctrl+O).
///
/// Navigates the filebrowser to the save folder so the user can select a file.
/// Mirrors C `handleFileBrowserOpen`.
pub fn handle_file_browser_open(r: &mut AppRenderer) {
    // Record which provider we're loading into, and where to return
    let src_idx = match r.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    r.save_as_source_root_idx = src_idx;
    r.save_as_return_id = r.current_id.clone();

    // Find the filebrowser provider index
    let Some(fb_idx) = r.providers.iter().position(|p| p.name() == "filebrowser") else {
        r.error_message = NO_FILE_BROWSER.to_owned();
        r.needs_redraw = true;
        return;
    };

    // Resolve the save folder
    let save_dir = resolve_save_folder(r);
    if !std::path::Path::new(&save_dir).is_dir() {
        r.error_message = format!("Save folder does not exist: {save_dir}");
        r.needs_redraw = true;
        return;
    }

    // Navigate filebrowser to the save folder
    crate::provider::navigate_to_path(r, fb_idx, &save_dir, "");

    r.pending_file_browser_open = true;
    list::create_list_current_layer(r);
    // Open on the first row. The listing is filtered to `.json` files, so the
    // raw index the filebrowser left behind may point at a hidden entry —
    // derive `current_id` from the visible list instead of assuming they match.
    r.list_index = 0;
    r.sync_current_id_from_list();
    r.scroll_offset = 0;
    r.needs_redraw = true;
}

/// Resolve the configured save folder to an absolute path.
///
/// Empty or relative paths are resolved relative to the user's home directory.
/// Falls back to the platform downloads directory or `/tmp`.
fn resolve_save_folder(r: &AppRenderer) -> String {
    let folder = r.save_folder_path.trim();
    if folder.is_empty() {
        // Default to Downloads directory
        return sicompass_sdk::platform::downloads_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/tmp".to_owned());
    }
    let path = std::path::Path::new(folder);
    if path.is_absolute() {
        return folder.to_owned();
    }
    // Relative → <home>/<folder>, using the platform-native path separator
    let Some(home) = sicompass_sdk::platform::home_dir() else {
        return folder.to_owned();
    };
    home.join(folder).to_string_lossy().into_owned()
}

/// Load a JSON config file into the current provider (Ctrl+O).
///
/// Mirrors C `handleLoadProviderConfig` → `handleFileBrowserOpen` → `loadProviderConfigFromFile`.
pub fn handle_load_provider_config(r: &mut AppRenderer, path: &str) {
    if path.is_empty() {
        return;
    }
    let idx = match r.current_id.get(0) {
        Some(i) => i,
        None => return,
    };

    match sicompass_sdk::ffon::load_json_file(std::path::Path::new(path)) {
        Ok(new_children) => {
            if let Some(sicompass_sdk::ffon::FfonElement::Obj(root_obj)) = r.ffon.get_mut(idx) {
                root_obj.children = new_children;
            }
            if let Some(p) = r.providers.get_mut(idx) {
                p.set_current_path("/");
            }
            // Clear undo history across all tabs
            for tl in r.tab_timelines.iter_mut() {
                tl.entries.clear();
                tl.position = 0;
                tl.last_text_id = None;
                tl.last_text_edit_at = None;
                tl.coalesce_break = false;
            }

            r.current_save_path = path.to_owned();
            list::create_list_current_layer(r);
            r.error_message = format!("Loaded from {path}");
        }
        Err(e) => {
            r.error_message = format!("Failed to load: {e}");
        }
    }
    r.needs_redraw = true;
}

/// The provider command behind the `b` key. Hardcoded here the same way
/// `"delete"` is by [`invoke_provider_delete`]: the SDK boundary means the app
/// reaches a provider only by command name, and advertising the name in
/// `commands()` is how a provider opts into the key.
pub(crate) const CMD_TOGGLE_BOOKMARK: &str = "toggle bookmark";

/// Handle `b` — ask the active provider to toggle the bookmark on whatever the
/// cursor identifies. Also where the `toggle bookmark` colon command lands, so
/// the two entry points cannot drift apart.
pub fn handle_toggle_bookmark(r: &mut AppRenderer) {
    let Some((element_key, element_type)) = focused_element_key(r) else {
        return;
    };
    // A page reached by following an in-page <link> was fetched and grafted
    // entirely app-side (`resolve_link_to_elements`), so the provider's notion
    // of the loaded URL is still the last one it navigated to itself. Hand it
    // the nearest enclosing link instead, which names the page actually being
    // read. Ancestors only: sitting *on* an unfollowed link should bookmark the
    // page containing it, not the link's destination.
    let element_key = if tags::has_button(&element_key) || tags::has_link(&element_key) {
        element_key
    } else {
        nearest_link_ancestor_key(r).unwrap_or(element_key)
    };

    crate::provider::handle_command(r, CMD_TOGGLE_BOOKMARK, &element_key, element_type);
    // `create_list_current_layer` clears `error_message` unconditionally, and
    // that slot is how the provider's confirmation reaches
    // `announce_error_if_new`. Carry it across the rebuild.
    let message = std::mem::take(&mut r.error_message);
    crate::provider::refresh_provider_root_rows(r);
    list::create_list_current_layer(r);
    r.sync_current_id_from_list();
    r.error_message = message;
    r.needs_redraw = true;
}

/// The focused element's raw FFON key, plus its type tag (`0` = `Str`,
/// `1` = `Obj`) in the encoding [`Provider::handle_command`] expects.
fn focused_element_key(r: &AppRenderer) -> Option<(String, i32)> {
    let arr = get_ffon_at_id(&r.ffon, &r.current_id)?;
    match arr.get(r.current_id.last().unwrap_or(0))? {
        FfonElement::Str(s) => Some((s.clone(), 0)),
        FfonElement::Obj(o) => Some((o.key.clone(), 1)),
    }
}

/// The key of the innermost ancestor `Obj` carrying a `<link>` tag, searching
/// upward from the cursor and stopping above the provider's own top level
/// (depth 2, where the container is the provider root itself).
fn nearest_link_ancestor_key(r: &AppRenderer) -> Option<String> {
    let mut id = r.current_id.clone();
    while id.depth() > 2 {
        id.pop();
        let arr = get_ffon_at_id(&r.ffon, &id)?;
        if let Some(FfonElement::Obj(o)) = arr.get(id.last().unwrap_or(0))
            && tags::has_link(&o.key)
        {
            return Some(o.key.clone());
        }
    }
    None
}

/// Handle F5 — hard-refresh current provider (clear caches then re-fetch).
pub fn handle_f5(r: &mut AppRenderer) {
    crate::provider::dispatch_refresh_command(r);
    crate::provider::refresh_current_directory(r);
    list::create_list_current_layer(r);
    r.sync_current_id_from_list();
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Input buffer population
// ---------------------------------------------------------------------------

/// Empty the insert buffer, wiping its bytes first when it held a password.
///
/// `String::clear` only sets the length to zero; the bytes stay in the
/// allocation until something else happens to reuse it. For a `<password>`
/// that is the difference between the secret surviving in freed memory and
/// being gone now.
///
/// Called from every path that ends an edit, because any of them can be the
/// one that ends a password edit: committing it, escaping out of it, and
/// starting the next edit on top of it.
///
/// What this does **not** buy, stated plainly so nobody assumes more: the live
/// FFON element holds the typed value while the field is being edited (that is
/// how the provider is handed it on commit), the OS may have paged it out, and
/// PAM keeps its own copy. It closes the "same process, freed allocation"
/// window, which is the one worth closing.
pub(crate) fn wipe_input_buffer(r: &mut AppRenderer) {
    if r.input_is_password {
        use zeroize::Zeroize;
        r.input_buffer.zeroize();
    }
    r.input_buffer.clear();
}

/// What the user typed, as it goes into a row. In a list of markup a typed `<b>` is two
/// letters and a bracket like any other text, so it is escaped. [`populate_input_buffer`]
/// reads it back through `strip_display`, which undoes that.
pub(crate) fn typed_for_row(r: &AppRenderer, typed: &str) -> String {
    if r.sheets.markup_here() {
        tags::escape(typed)
    } else {
        typed.to_owned()
    }
}

/// [`typed_for_row`] backwards: a value read out of a row, as the user would type it.
/// A provider is told the new value in this form, however it got there. Only the
/// escapes go, not annotations like `<src=N>`.
pub(crate) fn value_of_row(r: &AppRenderer, raw: &str) -> String {
    if r.sheets.markup_here() {
        unescaped(raw)
    } else {
        raw.to_owned()
    }
}

/// A row's text without its `\<` and `\>`, which is the real value: a file's name, a
/// line of text. Only the escapes go, not annotations like `<src=N>`.
pub(crate) fn unescaped(raw: &str) -> String {
    tags::unescape(raw)
}

/// What a field shows of its row's `content`, to edit it.
///
/// Internal annotations (`<src=N>`, `<srcins=N>`) go, so the user edits clean text. In a
/// list of markup the tags go too: a field is edited as the text it shows, and the
/// provider puts its markup back round what comes back.
pub(crate) fn field_value(r: &AppRenderer, content: &str) -> String {
    if r.sheets.markup_here() {
        sicompass_sdk::markup::field_text(content)
    } else {
        tags::strip_display(content)
    }
}

/// Populate `input_buffer`, `input_prefix`, `input_suffix` from the current element.
///
/// Called by `handle_i` and `handle_a` before entering insert mode.
pub(crate) fn populate_input_buffer(r: &mut AppRenderer) {
    // The previous edit's bytes are still in here, and it may have been a
    // password field.
    wipe_input_buffer(r);
    r.input_prefix.clear();
    r.input_suffix.clear();
    r.input_is_password = false;
    r.field_view = crate::layout::FieldView::default();
    r.field_is_tall = r.cursor_row_is_tall();

    let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(a) => a,
        None => return,
    };
    let idx = r.current_id.last().unwrap_or(0);
    let elem = match arr.get(idx) {
        Some(e) => e,
        None => return,
    };

    let element_key: &str = match elem {
        sicompass_sdk::ffon::FfonElement::Str(s) => s,
        sicompass_sdk::ffon::FfonElement::Obj(o) => &o.key,
    };

    // A `<password>` field edits exactly like `<input>` (the buffer holds the
    // real value), but it carries `input_is_password` so the renderer masks
    // the typed value and the commit re-wraps it as `<password>`.
    let (extracted, open_tag, close_tag, is_password) = if tags::has_password(element_key) {
        (
            tags::extract_password(element_key),
            "<password>",
            "</password>",
            true,
        )
    } else {
        (
            tags::extract_input(element_key),
            "<input>",
            "</input>",
            false,
        )
    };

    if let Some(content) = extracted {
        r.input_is_password = is_password;
        r.input_buffer = field_value(r, &content);

        // Extract prefix (text before the opening tag) and suffix (text after closing tag)
        if let Some(open_pos) = element_key.find(open_tag) {
            r.input_prefix = element_key[..open_pos].to_owned();
            let after_open = open_pos + open_tag.len();
            if let Some(close_pos) = element_key[after_open..].find(close_tag) {
                let after_close = after_open + close_pos + close_tag.len();
                r.input_suffix = element_key[after_close..].to_owned();
            }
        }
    } else {
        match elem {
            sicompass_sdk::ffon::FfonElement::Str(s) => {
                r.input_buffer = s.clone();
            }
            sicompass_sdk::ffon::FfonElement::Obj(o) => {
                r.input_buffer = format!("{}:", o.key);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// InsertSession helpers (per-keystroke FFON mutation + TextChunk recording)
// ---------------------------------------------------------------------------

/// Capture FFON snapshot + timeline position at insert-mode entry so each
/// keystroke can mutate the FFON element directly and record a TextChunk via
/// `state::record_entry`. Skips non-`<input>` elements (their commit goes
/// through a different path). Placeholder mode (`i <input></input>`) is
/// included: typing into the placeholder mutates the FFON live (visually
/// "i <input>typed</input>"), and the Enter-time placeholder branch then
/// records a Structural::Replace turning the buffered preview into a Str/Obj.
///
/// Called from `handle_i` / `handle_a` after `populate_input_buffer` so
/// `input_prefix` / `input_suffix` reflect the current element.
pub(crate) fn begin_insert_session(r: &mut AppRenderer) {
    use crate::app_state::InsertSession;
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    let idx = r.current_id.last().unwrap_or(0);
    let elem = match get_ffon_at_id(&r.ffon, &r.current_id).and_then(|a| a.get(idx)) {
        Some(e) => e.clone(),
        None => return,
    };
    let key: &str = match &elem {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => &o.key,
    };
    if !tags::has_input(key) && !tags::has_password(key) {
        return;
    }
    r.insert_session = Some(InsertSession {
        original_element: elem,
        original_id: r.current_id.clone(),
        timeline_mark_at_start: r.active_timeline().mark(),
    });
}

/// Apply the current `input_buffer` to the FFON element being edited and
/// record a TextChunk. Called from every buffer-mutating handler in Insert
/// mode (typing, backspace, delete, paste, …). No-op if there's no active
/// session, the FFON element is missing, or the synthesized state matches
/// what's already there. The TextChunk merge logic in `state::record_entry`
/// (`TEXT_CHUNK_IDLE_MS`) collapses consecutive calls within 500 ms into one
/// entry — an idle gap splits typing into separate undoable chunks.
pub(crate) fn apply_insert_session_chunk(r: &mut AppRenderer) {
    use sicompass_sdk::ffon::FfonElement;
    use sicompass_sdk::timeline::TimelineEntry;

    if crate::visual::editing(r) {
        crate::visual::edited(r);
        return;
    }
    let session_id = match r.insert_session.as_ref() {
        Some(s) => s.original_id.clone(),
        None => return,
    };
    let idx = session_id.last().unwrap_or(0);

    // Read the current FFON element — this is `before` for the new chunk
    // (TextChunk merge keeps the existing tail's `before` and updates only
    // `after`, so passing the live state on every keystroke is correct).
    let before = match crate::state::navigate_to_slice_pub(&mut r.ffon, &session_id)
        .and_then(|arr| arr.get(idx).cloned())
    {
        Some(e) => e,
        None => return,
    };

    // In I_PLACEHOLDER mode the prefix is "i " — strip it during typing so
    // intermediate FFON states (and the chunks recorded for them) render as a
    // plain `<input>typed</input>` rather than `i <input>typed</input>`,
    // which would look like an in-progress placeholder marker on undo/redo
    // navigation. The original "i " lives on in `session.original_element` and
    // the very first chunk's `before` (the I_PLACEHOLDER itself), so Escape
    // and the final undo step still restore the marker.
    let effective_prefix: &str = if r.placeholder_insert_mode {
        ""
    } else {
        &r.input_prefix
    };
    // Preserve the tag type so the live FFON (and the list label rebuilt from
    // it) keeps masking a password while it is being typed.
    let typed = typed_for_row(r, &r.input_buffer);
    let new_key = if r.input_is_password {
        format!(
            "{}<password>{}</password>{}",
            effective_prefix, typed, r.input_suffix
        )
    } else {
        format!(
            "{}<input>{}</input>{}",
            effective_prefix, typed, r.input_suffix
        )
    };
    let after = match &before {
        FfonElement::Str(_) => FfonElement::new_str(new_key),
        FfonElement::Obj(o) => {
            let mut new_obj = o.clone();
            new_obj.key = new_key;
            FfonElement::Obj(new_obj)
        }
    };
    if before == after {
        return;
    }

    // Mutate FFON in place.
    if let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &session_id)
        && let Some(elem) = arr.get_mut(idx)
    {
        *elem = after.clone();
    }

    crate::state::record_entry(
        r,
        TimelineEntry::TextChunk {
            id: session_id,
            before,
            after,
            chunk_seq: 0,
        },
    );
}

/// Rewrite the tail TextChunk's `after` field to `final_state`. Called from
/// the I_PLACEHOLDER commit paths so the per-keystroke chunk recorded during
/// typing ends at the final committed Str/Obj instead of the
/// "i <input>name</input>" preview — ctrl-Z then jumps from the committed
/// element straight back to the previous typing burst (or to the
/// I_PLACEHOLDER if there were no pauses), with no extra Structural::Replace
/// entry cluttering the timeline. No-op if the tail isn't a TextChunk.
pub(crate) fn rewrite_last_text_chunk_after(
    r: &mut AppRenderer,
    final_state: &sicompass_sdk::ffon::FfonElement,
) {
    use sicompass_sdk::timeline::TimelineEntry;
    let tl = r.active_timeline_mut();
    if let Some(TimelineEntry::TextChunk { after, .. }) = tl.entries.last_mut() {
        *after = final_state.clone();
    }
}

/// Retarget the per-keystroke TextChunks of the just-finished insert session
/// (timeline entries recorded since `session_start`) onto `committed_id`, and
/// point the tail chunk's `after` at `committed`. `commit_edit` plus the
/// sub-tree refresh can shift the edited element's index — the transient
/// I_PLACEHOLDER seeded for the edit collapses away when the body Obj is
/// re-fetched — leaving the keystroke ids stale. After retargeting, the
/// I_PLACEHOLDER-origin chunk drives insert/delete undo in
/// `state::apply_undo`/`apply_redo` without a separate Structural entry.
fn retarget_insert_session_chunks(
    r: &mut AppRenderer,
    session_start: usize,
    committed_id: &sicompass_sdk::ffon::IdArray,
    committed: &sicompass_sdk::ffon::FfonElement,
) {
    use sicompass_sdk::timeline::TimelineEntry;
    let tl = r.active_timeline_mut();
    let end = tl.entries.len();
    for i in tl.since(session_start)..end {
        if let Some(TimelineEntry::TextChunk { id, after, .. }) = tl.entries.get_mut(i) {
            *id = committed_id.clone();
            if i + 1 == end {
                *after = committed.clone();
            }
        }
    }
}

/// Discard the active insert session: restore the FFON snapshot taken at
/// insert-mode entry and rewind the timeline to where it was.
/// Called from `handle_escape` (cancel) so per-keystroke TextChunks recorded
/// during the abandoned edit don't survive into undo history.
pub(crate) fn cancel_insert_session(r: &mut AppRenderer) {
    let session = match r.insert_session.take() {
        Some(s) => s,
        None => return,
    };
    let idx = session.original_id.last().unwrap_or(0);
    let restored_key = match &session.original_element {
        FfonElement::Obj(o) => Some(o.key.clone()),
        FfonElement::Str(s) => Some(s.clone()),
    };
    if let Some(arr) = crate::state::navigate_to_slice_pub(&mut r.ffon, &session.original_id)
        && let Some(elem) = arr.get_mut(idx)
    {
        *elem = session.original_element;
    }
    // A provider that keeps its own copy of the pending input — a live prompt,
    // where `fetch()` rebuilds the slot from that copy rather than from the FFON
    // — must be told the edit was abandoned too. Restoring only the FFON leaves
    // the two disagreeing, and the next refetch quietly resurrects the text the
    // user just cancelled. Providers without a live prompt no-op here.
    if let Some(key) = restored_key.filter(|k| sicompass_sdk::tags::has_input(k)) {
        let restored = sicompass_sdk::tags::extract_input(&key).unwrap_or_default();
        let restored = value_of_row(r, &restored);
        if let Some(p) = crate::provider::get_active_provider(r) {
            p.set_input_value(&restored);
        }
    }
    r.active_timeline_mut()
        .rewind(session.timeline_mark_at_start);
}

// ---------------------------------------------------------------------------
// Utility
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Text selection helpers
// ---------------------------------------------------------------------------

pub fn has_selection(r: &AppRenderer) -> bool {
    r.selection_anchor.is_some_and(|a| a != r.cursor_position)
}

pub fn clear_selection(r: &mut AppRenderer) {
    r.selection_anchor = None;
}

pub fn selection_range(r: &AppRenderer) -> Option<(usize, usize)> {
    let a = r.selection_anchor?;
    let b = r.cursor_position;
    if a <= b { Some((a, b)) } else { Some((b, a)) }
}

/// Delete the selected text, placing cursor at the start of the deleted range.
fn delete_selection(r: &mut AppRenderer) {
    if let Some((start, end)) = selection_range(r) {
        active_text_buf_mut(r).replace_range(start..end, "");
        r.cursor_position = start;
        r.selection_anchor = None;
        if r.coordinate == Coordinate::Insert && crate::visual::editing(r) {
            // What is typed over it is a change of its own, so each is seen as it was.
            crate::visual::edited(r);
        }
    }
}

// ---------------------------------------------------------------------------
// Multiline line-boundary helpers
// ---------------------------------------------------------------------------

fn find_line_start(buf: &str, pos: usize) -> usize {
    let bytes = buf.as_bytes();
    for i in (0..pos).rev() {
        if bytes[i] == b'\n' {
            return i + 1;
        }
    }
    0
}

fn find_line_end(buf: &str, pos: usize) -> usize {
    buf.bytes()
        .enumerate()
        .skip(pos)
        .find(|(_, b)| *b == b'\n')
        .map_or(buf.len(), |(i, _)| i)
}

/// Count UTF-8 characters in `buf[from..to]`.
fn utf8_count_chars(buf: &str, from: usize, to: usize) -> usize {
    buf[from..to].chars().count()
}

/// Advance `col` UTF-8 chars from `from`, clamped to `limit`.
fn utf8_advance_n(buf: &str, from: usize, n: usize, limit: usize) -> usize {
    let mut pos = from;
    for _ in 0..n {
        if pos >= limit {
            break;
        }
        let ch = buf[pos..].chars().next().unwrap();
        pos += ch.len_utf8();
    }
    pos.min(limit)
}

// ---------------------------------------------------------------------------
// Selection-extending handlers
// ---------------------------------------------------------------------------

/// Returns a reference to the active text buffer for the current coordinate.
/// SimpleSearch and InputSearch edit `search_string` (in InputSearch,
/// `input_buffer` holds the element text being searched, not the query); all
/// other text-edit modes use `input_buffer`.
fn active_text_buf(r: &AppRenderer) -> &str {
    if matches!(
        r.coordinate.base(),
        Coordinate::SimpleSearch | Coordinate::InputSearch
    ) {
        &r.search_string
    } else {
        &r.input_buffer
    }
}

/// Mutable counterpart of [`active_text_buf`].
fn active_text_buf_mut(r: &mut AppRenderer) -> &mut String {
    if matches!(
        r.coordinate.base(),
        Coordinate::SimpleSearch | Coordinate::InputSearch
    ) {
        &mut r.search_string
    } else {
        &mut r.input_buffer
    }
}

/// Ctrl+A in text-input modes — select all.
pub fn handle_select_all(r: &mut AppRenderer) {
    let len = active_text_buf(r).len();
    if len == 0 {
        return;
    }
    r.selection_anchor = Some(0);
    r.cursor_position = len;
    crate::visual::selected_to_a_side(r);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Set the pending screen-reader announcement to a single character.
/// Called by the cursor-movement handlers when the cursor steps over a char
/// in a text-input mode. Centralised so future verbalisation tweaks
/// (e.g. "space" → "space") have one home.
///
/// Toggles `announcement_parity` on every call so that reversing direction
/// (and thus re-announcing the same character) still produces an AccessKit
/// tree diff. The zero-width space sentinel appended when parity is true is
/// universally ignored by screen readers in speech output.
pub(crate) fn announce_char(r: &mut AppRenderer, ch: char) {
    if r.screen_reader_reads_field() {
        return;
    }
    // While editing a password field, echo every character (typed or
    // cursored-over) as a masking `*` so the screen reader never speaks the
    // secret. Newlines pass through (passwords are single-line anyway).
    let ch = if r.masks_input() && ch != '\n' {
        '*'
    } else {
        ch
    };
    announce_text(r, &ch.to_string());
}

/// Queue `text` as the next screen-reader announcement, verbatim.
///
/// Callers are responsible for any password masking — see [`announce_char`].
/// Toggling `announcement_parity` (and appending the zero-width-space sentinel
/// on odd calls) is what makes a repeat of an identical string still produce an
/// AccessKit tree diff; screen readers ignore U+200B in speech output.
pub(crate) fn announce_text(r: &mut AppRenderer, text: &str) {
    r.announcement_parity = !r.announcement_parity;
    let sentinel = if r.announcement_parity {
        "\u{200B}"
    } else {
        ""
    };
    r.pending_announcement = Some(format!("{text}{sentinel}"));
}

/// Echo just-typed text to the screen reader. A single keypress reuses
/// [`announce_char`] (one character, password-masked); a multi-character
/// insertion (clipboard paste or an IME commit) is announced as one run, masked
/// to `*` per character in password fields. No-op on empty text.
///
/// A key is heard once. A screen reader that hears the keyboard says a single key itself if
/// it is set to, and the app says it if not (`typing_echo`), unless the user turned that
/// echo off in NVDA: then no key is said, a password's `*` included. In a field the
/// screen reader reads, that is speech alone where it can be: the key is in braille already,
/// in its place in the line, and a message would cover it. In a password field the screen
/// reader stays silent on purpose and the `*` is all there is, and a paste or an IME commit
/// is not one key.
pub(crate) fn announce_typed_text(r: &mut AppRenderer, text: &str) {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return;
    };
    if chars.next().is_none() {
        if r.typing_echo.quiet() {
            return;
        }
        if !r.masks_input()
            && r.keys_heard_by_screen_reader
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            let in_field = r.screen_reader_reads_field();
            if r.typing_echo.says(first, in_field) {
                return;
            }
            if in_field {
                if !r.typing_echo.speak(text) {
                    announce_text(r, text);
                }
                return;
            }
        }
        announce_char(r, first);
        return;
    }
    announce_run(r, text);
}

/// Say text that did not come from one key, as one run, masked in a password field.
fn announce_run(r: &mut AppRenderer, text: &str) {
    if text.is_empty() {
        return;
    }
    let spoken = if r.masks_input() {
        "*".repeat(text.chars().count())
    } else {
        text.to_owned()
    };
    announce_text(r, &spoken);
}

/// Shift+Left — extend selection one character to the left.
pub fn handle_shift_left(r: &mut AppRenderer) {
    if r.cursor_position == 0 {
        return;
    }
    if r.selection_anchor.is_none() {
        r.selection_anchor = Some(r.cursor_position);
    }
    let pos = r.cursor_position.min(active_text_buf(r).len());
    let before = &active_text_buf(r)[..pos];
    if let Some((i, ch)) = before.char_indices().next_back() {
        r.cursor_position = i;
        announce_char(r, ch);
    } else {
        r.cursor_position = 0;
    }
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Shift+Right — extend selection one character to the right.
pub fn handle_shift_right(r: &mut AppRenderer) {
    if r.cursor_position >= active_text_buf(r).len() {
        return;
    }
    if r.selection_anchor.is_none() {
        r.selection_anchor = Some(r.cursor_position);
    }
    let ch = active_text_buf(r)[r.cursor_position..]
        .chars()
        .next()
        .unwrap();
    r.cursor_position += ch.len_utf8();
    announce_char(r, ch);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// The start or the end of the line the caret is on. In a field being edited that is the
/// line on screen, wrapped or not. A query is one line.
fn line_side(r: &AppRenderer, end: bool) -> usize {
    use sicompass_sdk::input;
    let buf = active_text_buf(r);
    let pos = r.cursor_position.min(buf.len());
    let lines = match r.coordinate.base() {
        Coordinate::Insert | Coordinate::Normal | Coordinate::Visual => insert_visual_lines(r),
        _ => input::hard_lines(buf),
    };
    if !end {
        return input::line_home(&lines, pos);
    }
    let to = input::line_end(&lines, pos).min(buf.len());
    // A word longer than the line goes on right where the line stops, and a caret there
    // is on the next line. The place before the last letter is the last on this one.
    let goes_on = lines.iter().any(|l| l.start == to && l.start > pos);
    match buf[..to].char_indices().next_back() {
        Some((before, _)) if goes_on => before.max(pos),
        _ => to,
    }
}

/// Home and End in text: the caret goes to a side of its line, and says the line.
fn go_to_line_side(r: &mut AppRenderer, end: bool) {
    clear_selection(r);
    let to = line_side(r, end);
    r.cursor_position = to;
    // Editing several rows at once, the others wrap elsewhere: only a side of a typed
    // line is a side of theirs.
    let buf = active_text_buf(r);
    let typed_side = if end {
        find_line_end(buf, to) == to
    } else {
        find_line_start(buf, to) == to
    };
    if typed_side {
        crate::visual::count_from(r, end);
    }
    r.caret.reset(sdl_ticks());
    // Scroll search is read with the eyes, like scroll mode.
    if r.coordinate.base() != Coordinate::ScrollSearch {
        announce_caret_line(r);
    }
    r.needs_redraw = true;
}

/// Home: the start of the current line. The first row of a list (every row is
/// its own line), the first target on a grid's row, a text field's line start.
pub fn handle_home(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::Manual
        | Coordinate::Meta
        | Coordinate::TimelineView
        | Coordinate::Paste
        | Coordinate::TabSwitcher
        | Coordinate::ConfirmCloseTab => list_end(r, false),
        // The first target on the line the selected one is drawn on: the start
        // of a grid's row, whatever grid or row of targets it is.
        Coordinate::InElement => crate::in_element::go_to_line_end(r, false),
        Coordinate::VisualList => visual_end(r, false),
        Coordinate::Scroll => {
            r.text_scroll_offset = 0;
            r.needs_redraw = true;
        }
        Coordinate::General => {
            let before = focused_label(r);
            let from = r.current_id.clone();
            let now = sdl_ticks();
            if now.saturating_sub(r.last_keypress_time) <= DELTA_MS
                && r.current_id.depth() > r.top_depth()
            {
                // Double-tap: navigate to root — but never out of a colon
                // command layer, which only Escape leaves.
                if in_escape_only_layer(r) {
                    r.last_keypress_time = 0;
                    refuse_leaving_command_layer(r);
                    return;
                }
                let floor = crate::trash::top_depth(r).unwrap_or(r.top_depth());
                while r.current_id.depth() > floor {
                    let depth = r.current_id.depth();
                    handle_left(r);
                    if r.current_id.depth() >= depth {
                        // Left refused: stop rather than spin forever.
                        break;
                    }
                }
            } else {
                let len = level_len(r);
                let top = crate::meta::shown_place(r, 0, len, true).unwrap_or(0);
                r.current_id.set_last(top);
            }
            r.last_keypress_time = now;
            list::cursor_moved(r, &from);
            // Show the list from the top so all items above the cursor remain
            // visible. The renderer snaps forward only if the cursor would
            // otherwise be off-screen, so this stays correct for very long
            // lists too.
            r.scroll_offset = 0;
            speak_if_unchanged(r, before);
            r.needs_redraw = true;
        }
        _ => {
            // Text cursor: start of current line, in whichever buffer this mode
            // edits (the query in SimpleSearch/InputSearch, else the element).
            go_to_line_side(r, false);
        }
    }
}

/// End: the end of the current line. See [`handle_home`].
pub fn handle_end(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::Manual
        | Coordinate::Meta
        | Coordinate::TimelineView
        | Coordinate::Paste
        | Coordinate::TabSwitcher
        | Coordinate::ConfirmCloseTab => list_end(r, true),
        Coordinate::InElement => crate::in_element::go_to_line_end(r, true),
        Coordinate::VisualList => visual_end(r, true),
        Coordinate::Scroll => {
            let max_offset = (r.text_scroll_total_height - r.text_scroll_viewport_h).max(0);
            r.text_scroll_offset = max_offset;
            r.needs_redraw = true;
        }
        Coordinate::General => {
            let before = focused_label(r);
            if let Some(slice) = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id) {
                let max_id = slice.len().saturating_sub(1);
                let from = r.current_id.clone();
                let end = crate::meta::shown_place(r, max_id, max_id + 1, false);
                r.current_id.set_last(end.unwrap_or(max_id));
                list::cursor_moved(r, &from);
                r.scroll_offset = -1;
            }
            speak_if_unchanged(r, before);
            r.needs_redraw = true;
        }
        _ => {
            go_to_line_side(r, true);
        }
    }
}

/// Shift+Home — extend selection to start of current line.
pub fn handle_shift_home(r: &mut AppRenderer) {
    if r.selection_anchor.is_none() {
        r.selection_anchor = Some(r.cursor_position);
    }
    let pos = r.cursor_position.min(active_text_buf(r).len());
    let to = line_side(r, false);
    r.cursor_position = to;
    crate::visual::selected_to_a_side(r);
    announce_passed(r, pos, to);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Shift+End — extend selection to end of current line.
pub fn handle_shift_end(r: &mut AppRenderer) {
    if r.selection_anchor.is_none() {
        r.selection_anchor = Some(r.cursor_position);
    }
    let pos = r.cursor_position.min(active_text_buf(r).len());
    let to = line_side(r, true);
    r.cursor_position = to;
    crate::visual::selected_to_a_side(r);
    announce_passed(r, pos, to);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Word and whole-text keys (Ctrl+Left/Right, Ctrl+Backspace/Delete, Ctrl+Home/End)
// ---------------------------------------------------------------------------

/// Where a word key lands from the caret: the start of the word before it or
/// the end of the word after it (`sicompass_sdk::input::word_left/right`). In a
/// password field there are no words to give away, so it is the start or the
/// end of the whole field, as browsers do.
fn word_target(r: &AppRenderer, forward: bool) -> usize {
    let buf = active_text_buf(r);
    let pos = r.cursor_position.min(buf.len());
    match (r.masks_input(), forward) {
        (true, false) => 0,
        (true, true) => buf.len(),
        (false, false) => sicompass_sdk::input::word_left(buf, pos),
        (false, true) => sicompass_sdk::input::word_right(buf, pos),
    }
}

/// Move the caret to `to`, growing the selection when `extend` (and always in
/// visual mode, where the caret is one end of it), else dropping it. Says what
/// was moved over, as one run (masked in a password field).
fn move_caret_over(r: &mut AppRenderer, to: usize, extend: bool) {
    let from = r.cursor_position.min(active_text_buf(r).len());
    if extend || r.coordinate == Coordinate::Visual {
        r.selection_anchor.get_or_insert(from);
    } else {
        clear_selection(r);
    }
    r.cursor_position = to;
    announce_passed(r, from, to);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Say the text between two places in the field, after the caret went from one to the
/// other. Nothing when it did not move.
fn announce_passed(r: &mut AppRenderer, from: usize, to: usize) {
    let passed = active_text_buf(r)[from.min(to)..from.max(to)].to_owned();
    announce_stretch(r, &passed);
}

/// Say a stretch of the field as one run, without the space round it. A stretch of
/// nothing but space and line breaks says "blank", as an empty line does. In a password
/// field every character is a star, the space round it too.
fn announce_stretch(r: &mut AppRenderer, text: &str) {
    if text.is_empty() || r.screen_reader_reads_field() {
        return;
    }
    if r.masks_input() {
        announce_run(r, text);
        return;
    }
    match text.trim() {
        "" => announce_text(r, &localized("speech-blank-line", "blank")),
        trimmed => announce_run(r, trimmed),
    }
}

/// The mouse: put the caret at byte `to` of the field being edited, with the
/// selection from `anchor` to it (`None` drops the selection). Quiet, since a drag
/// calls it at every motion: [`announce_pointer_selection`] speaks once it ends.
pub(crate) fn place_caret(r: &mut AppRenderer, to: usize, anchor: Option<usize>) {
    let len = active_text_buf(r).len();
    let floor = |b: usize| {
        let buf = active_text_buf(r);
        (0..=b.min(len))
            .rev()
            .find(|&i| buf.is_char_boundary(i))
            .unwrap_or(0)
    };
    let to = floor(to);
    let anchor = anchor.map(floor).filter(|&a| a != to);
    r.selection_anchor = anchor;
    r.cursor_position = to;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// The mouse let go of a selection: say what it holds (masked in a password).
pub(crate) fn announce_pointer_selection(r: &mut AppRenderer) {
    let Some((a, b)) = selection_range(r) else {
        return;
    };
    let buf = active_text_buf(r);
    let (a, b) = (a.min(buf.len()), b.min(buf.len()));
    let text = buf.get(a..b).unwrap_or("").trim().to_owned();
    announce_run(r, &text);
}

/// The word round byte `at` of the field being edited, for a double click. A
/// password field has no words to give away, so it is the whole field.
pub(crate) fn word_around(r: &AppRenderer, at: usize) -> (usize, usize) {
    let buf = active_text_buf(r);
    if r.masks_input() {
        return (0, buf.len());
    }
    let at = at.min(buf.len());
    let end = sicompass_sdk::input::word_right(buf, at);
    let start = sicompass_sdk::input::word_left(buf, end);
    (start.min(at), end)
}

/// Ctrl+Left: to the start of the word before the caret.
pub fn handle_word_left(r: &mut AppRenderer) {
    let to = word_target(r, false);
    move_caret_over(r, to, false);
}

/// Ctrl+Right: to the end of the word after the caret.
pub fn handle_word_right(r: &mut AppRenderer) {
    let to = word_target(r, true);
    move_caret_over(r, to, false);
}

/// Ctrl+Shift+Left: grow the selection to the start of the word before.
pub fn handle_shift_word_left(r: &mut AppRenderer) {
    let to = word_target(r, false);
    move_caret_over(r, to, true);
}

/// Ctrl+Shift+Right: grow the selection to the end of the word after.
pub fn handle_shift_word_right(r: &mut AppRenderer) {
    let to = word_target(r, true);
    move_caret_over(r, to, true);
}

/// Ctrl+Home in a text field: the start of the whole text, saying its first line.
pub fn handle_text_start(r: &mut AppRenderer) {
    whole_text_end(r, false, false);
}

/// Ctrl+End in a text field: the end of the whole text, saying its last line.
pub fn handle_text_end(r: &mut AppRenderer) {
    whole_text_end(r, true, false);
}

/// Ctrl+Shift+Home: grow the selection to the start of the whole text.
pub fn handle_shift_text_start(r: &mut AppRenderer) {
    whole_text_end(r, false, true);
}

/// Ctrl+Shift+End: grow the selection to the end of the whole text.
pub fn handle_shift_text_end(r: &mut AppRenderer) {
    whole_text_end(r, true, true);
}

fn whole_text_end(r: &mut AppRenderer, end: bool, extend: bool) {
    let len = active_text_buf(r).len();
    let from = r.cursor_position.min(len);
    if extend || r.coordinate == Coordinate::Visual {
        r.selection_anchor.get_or_insert(from);
    } else {
        clear_selection(r);
    }
    r.cursor_position = if end { len } else { 0 };
    if extend {
        crate::visual::selected_to_a_side(r);
    } else {
        crate::visual::count_from(r, end);
    }
    r.caret.reset(sdl_ticks());
    if r.coordinate.base() != Coordinate::ScrollSearch {
        announce_caret_line(r);
    }
    r.needs_redraw = true;
}

/// Ctrl+Backspace: delete the selection, or back to the start of the word.
///
/// The word is selected and handed to Backspace, so each mode keeps what its
/// Backspace does after an edit (refilter the list, record the insert session,
/// recount the matches) and the word goes as one step.
pub fn handle_delete_word_back(r: &mut AppRenderer) {
    if !has_selection(r) {
        let pos = r.cursor_position.min(active_text_buf(r).len());
        let from = word_target(r, false);
        if from == pos {
            return;
        }
        r.cursor_position = pos;
        r.selection_anchor = Some(from);
    }
    handle_backspace(r);
}

/// Ctrl+Delete: delete the selection, or on to the end of the word.
pub fn handle_delete_word_forward(r: &mut AppRenderer) {
    if !has_selection(r) {
        let pos = r.cursor_position.min(active_text_buf(r).len());
        let to = word_target(r, true);
        if to == pos {
            return;
        }
        r.cursor_position = pos;
        r.selection_anchor = Some(to);
    }
    handle_delete_forward(r);
}

/// The selected text, empty when nothing is selected.
fn selected_text(r: &AppRenderer) -> String {
    selection_range(r)
        .and_then(|(a, b)| active_text_buf(r).get(a..b))
        .unwrap_or_default()
        .to_owned()
}

/// Say what Backspace or Delete took out, where the field has no list row to speak
/// instead (insert, scroll search, the search in an element). One character is said as
/// a typed one is, a selection as one run.
fn announce_deleted(r: &mut AppRenderer, deleted: &str) {
    if !matches!(
        r.coordinate.base(),
        Coordinate::Insert | Coordinate::ScrollSearch | Coordinate::InputSearch
    ) {
        return;
    }
    let mut chars = deleted.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => announce_char(r, ch),
        _ => announce_stretch(r, deleted),
    }
}

// ---------------------------------------------------------------------------
// Multiline insert-mode navigation
// ---------------------------------------------------------------------------

/// The visual lines of the field being edited, as the last frame drew them.
///
/// Up/Down have to follow the wrapping the user sees, and only the view can
/// measure text, so it leaves its layout in `insert_lines`. When that layout
/// is for a different buffer (typed since the last frame, or a masked
/// password), the `\n`-only split is used instead: it is always a valid view of
/// the text, just without the soft wraps.
pub(crate) fn insert_visual_lines(r: &AppRenderer) -> Vec<sicompass_sdk::input::InputLine> {
    if !r.insert_lines.is_empty() && r.insert_lines_text == r.input_buffer {
        r.insert_lines.clone()
    } else {
        sicompass_sdk::input::hard_lines(&r.input_buffer)
    }
}

/// Up/Down in insert mode: same column on the adjacent visual line, to the
/// start of the text from the first line and to the end from the last. Says the line it
/// lands on, or what it passed over when it grows the selection.
fn move_vertically_insert(r: &mut AppRenderer, down: bool, extend: bool) {
    let lines = insert_visual_lines(r);
    let pos = r.cursor_position.min(r.input_buffer.len());
    // The goal column only carries over while the caret is still where the
    // previous Up/Down left it. Any other move or edit shifts the caret, which
    // retires the goal without every other handler having to reset it.
    let goal = r
        .insert_goal
        .filter(|&(at, _)| at == pos)
        .map(|(_, col)| col);
    if extend {
        r.selection_anchor.get_or_insert(pos);
    } else {
        clear_selection(r);
    }
    let (new_pos, goal) = sicompass_sdk::input::vertical(&r.input_buffer, &lines, pos, goal, down);
    r.cursor_position = new_pos;
    if !extend && new_pos == if down { r.input_buffer.len() } else { 0 } {
        crate::visual::count_from(r, down);
    }
    r.insert_goal = goal.map(|col| (new_pos, col));
    if extend {
        announce_passed(r, pos, new_pos);
    } else {
        announce_caret_line(r);
    }
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Up in insert mode — same column on the previous visual line.
pub fn handle_up_insert(r: &mut AppRenderer) {
    move_vertically_insert(r, false, false);
}

/// Down in insert mode — same column on the next visual line.
pub fn handle_down_insert(r: &mut AppRenderer) {
    move_vertically_insert(r, true, false);
}

/// Shift+Up in insert mode — extend selection to the previous visual line.
pub fn handle_shift_up_insert(r: &mut AppRenderer) {
    move_vertically_insert(r, false, true);
}

/// Shift+Down in insert mode — extend selection to the next visual line.
pub fn handle_shift_down_insert(r: &mut AppRenderer) {
    move_vertically_insert(r, true, true);
}

// ---------------------------------------------------------------------------
// Delete-forward (Delete key in insert modes)
// ---------------------------------------------------------------------------

/// Delete the character at the cursor (or selected range) in insert modes.
pub fn handle_delete_forward(r: &mut AppRenderer) {
    if has_selection(r) {
        let deleted = selected_text(r);
        delete_selection(r);
        r.caret.reset(sdl_ticks());
        edited_text_to_row(r);
        maybe_update_search(r);
        announce_deleted(r, &deleted);
        r.needs_redraw = true;
        return;
    }
    let pos = r.cursor_position;
    if pos < active_text_buf(r).len() {
        let deleted = active_text_buf_mut(r).remove(pos); // byte-correct: removes a whole char
        r.caret.reset(sdl_ticks());
        edited_text_to_row(r);
        maybe_update_search(r);
        announce_deleted(r, deleted.encode_utf8(&mut [0; 4]));
        r.needs_redraw = true;
    }
}

/// [`apply_insert_session_chunk`] for the keys that also work in a search (paste, cut,
/// Delete), where the text being edited is no row's.
fn edited_text_to_row(r: &mut AppRenderer) {
    if r.coordinate == Coordinate::Insert {
        apply_insert_session_chunk(r);
    }
}

/// Re-filter the list when editing in search/command modes.
fn maybe_update_search(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::Command => {
            list::create_list_current_layer(r);
            list::refilter_command(r);
        }
        Coordinate::SimpleSearch => list::search_current_layer(r),
        Coordinate::TabSwitcher | Coordinate::Paste | Coordinate::Meta => {
            let s = r.input_buffer.clone();
            list::create_list_current_layer(r);
            list::populate_list_current_layer(r, &s);
            r.list_index = 0;
        }
        Coordinate::ExtendedSearch => {
            let s = r.input_buffer.clone();
            list::create_list_extended_search(r);
            list::populate_list_current_layer(r, &s);
            r.list_index = 0;
            r.sync_current_id_from_list();
        }
        // No list to filter — re-run the substring scan over the edited element.
        Coordinate::InputSearch => recompute_input_search_matches(r),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Clipboard — Ctrl+X / Ctrl+C / Ctrl+V
// ---------------------------------------------------------------------------

pub(crate) fn sdl_set_clipboard(text: &str) {
    use std::ffi::CString;
    if let Ok(c) = CString::new(text) {
        unsafe {
            sdl3::sys::clipboard::SDL_SetClipboardText(c.as_ptr());
        }
    }
}

pub(crate) fn sdl_get_clipboard() -> Option<String> {
    unsafe {
        if !sdl3::sys::clipboard::SDL_HasClipboardText() {
            return None;
        }
        let ptr = sdl3::sys::clipboard::SDL_GetClipboardText();
        if ptr.is_null() {
            return None;
        }
        let s = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
        sdl3::sys::stdinc::SDL_free(ptr as *mut _);
        if s.is_empty() { None } else { Some(s) }
    }
}

/// Data offered to the OS clipboard when an image is copied. Held alive by SDL
/// (via `userdata`) until the clipboard is cleared or replaced, at which point
/// `clipboard_image_cleanup` drops it.
///
/// Four flavors are offered so the picture (and any text around it) pastes as
/// richly as each target allows:
/// - `text/html`: prefix text + embedded `<img>` + suffix text. Apps that
///   accept HTML clipboard (LibreOffice, Pages, Word) render text and picture
///   together. Served on Linux (compositor) and macOS (UTI `public.html`).
/// - `image/png`: the bare picture. Linux serves it directly; macOS maps it to
///   `public.png`.
/// - `image/bmp`: Windows turns this into `CF_DIB`, the format every Office /
///   paint app accepts (SDL's `image/png` path only registers a custom "PNG").
/// - `text/plain`: prefix + suffix text, for text-only paste targets.
///
/// Windows note: SDL routes every `text/*` mime to `CF_UNICODETEXT` and has no
/// `CF_HTML` path, so on Windows this yields image (`CF_DIB`) + plain text, not
/// rich HTML. Listing `text/plain` last makes it win `CF_UNICODETEXT` there.
struct ClipboardImagePayload {
    html: Vec<u8>,
    png: Vec<u8>,
    bmp: Vec<u8>,
    text: Vec<u8>,
}

/// SDL pull callback: hand back the bytes for the requested mime-type.
unsafe extern "C" fn clipboard_image_cb(
    userdata: *mut std::ffi::c_void,
    mime_type: *const std::ffi::c_char,
    size: *mut usize,
) -> *const std::ffi::c_void {
    if userdata.is_null() || mime_type.is_null() {
        return std::ptr::null();
    }
    let payload = unsafe { &*(userdata as *const ClipboardImagePayload) };
    let mime = unsafe { std::ffi::CStr::from_ptr(mime_type) }.to_bytes();
    let data: &[u8] = if mime.starts_with(b"text/html") {
        &payload.html
    } else if mime.starts_with(b"image/bmp") {
        &payload.bmp
    } else if mime.starts_with(b"image/") {
        &payload.png
    } else {
        &payload.text
    };
    if !size.is_null() {
        unsafe {
            *size = data.len();
        }
    }
    data.as_ptr() as *const std::ffi::c_void
}

/// SDL cleanup callback: reclaim and drop the payload box.
unsafe extern "C" fn clipboard_image_cleanup(userdata: *mut std::ffi::c_void) {
    if !userdata.is_null() {
        drop(unsafe { Box::from_raw(userdata as *mut ClipboardImagePayload) });
    }
}

/// Offer `text/html` (prefix+image+suffix) plus a plain-`text` fallback to the
/// OS clipboard. When `image` is `Some((png, bmp))` the bare picture flavors are
/// offered too. Returns whether SDL accepted the offer.
///
/// The bare image flavors are deliberately omitted when the element carries
/// surrounding text: word processors (LibreOffice, Word) prefer a bitmap flavor
/// over `text/html` on a normal paste, so offering the picture alongside would
/// make them paste only the image and drop the prefix/suffix text. Without a
/// competing image flavor they fall back to the rich HTML (which embeds the
/// image as a `data:` URI), pasting text and picture together. Bare images (no
/// surrounding text) keep the image flavors so they still paste as a picture.
/// Copy the text of the line the cursor is on, without its list mark: what Ctrl+C does in
/// the manual and in a search, where there is no element to copy.
fn copy_focused_line(r: &mut AppRenderer) {
    let Some(item) = r.current_list_item() else {
        return;
    };
    let text = item
        .label
        .split_once(' ')
        .map_or(item.label.as_str(), |(_, rest)| rest)
        .to_owned();
    if !text.is_empty() {
        sdl_set_clipboard(&text);
        // In a search the row can be a password, shown as asterisks.
        let password = r.coordinate.base() != Coordinate::Manual
            && focused_element_raw(r).is_some_and(|raw| tags::has_password(&raw));
        if !password {
            crate::buffers::record_text(r, &text, false);
        }
    }
    r.needs_redraw = true;
}

fn sdl_set_clipboard_image(html: Vec<u8>, image: Option<(Vec<u8>, Vec<u8>)>, text: String) -> bool {
    use std::ffi::CString;
    let include_image = image.is_some();
    let (png, bmp) = image.unwrap_or_default();
    let payload = Box::new(ClipboardImagePayload {
        html,
        png,
        bmp,
        text: text.into_bytes(),
    });
    let userdata = Box::into_raw(payload) as *mut std::ffi::c_void;
    // SDL copies the mime list during the call, so these CStrings need only live
    // until SDL_SetClipboardData returns. text/plain is listed last so it wins
    // CF_UNICODETEXT on Windows (where SDL collapses all text/* mimes).
    let mut cmimes = vec![CString::new("text/html").unwrap()];
    if include_image {
        cmimes.push(CString::new("image/png").unwrap());
        cmimes.push(CString::new("image/bmp").unwrap());
    }
    cmimes.push(CString::new("text/plain;charset=utf-8").unwrap());
    let mimes: Vec<*const std::ffi::c_char> = cmimes.iter().map(|c| c.as_ptr()).collect();
    let ok = unsafe {
        sdl3::sys::clipboard::SDL_SetClipboardData(
            Some(clipboard_image_cb),
            Some(clipboard_image_cleanup),
            userdata,
            mimes.as_ptr(),
            mimes.len(),
        )
    };
    if !ok {
        // SDL rejected the offer and will not call cleanup — reclaim the box.
        drop(unsafe { Box::from_raw(userdata as *mut ClipboardImagePayload) });
    }
    ok
}

/// Split an image element's raw string into the display text before and after
/// the `<image>…</image>` tag — e.g. `"Image with prefix: <image>/p.png</image>and suffix"`
/// → `("Image with prefix: ", "and suffix")`. Each side is run through
/// `strip_display` so any other markup resolves to plain text.
fn image_prefix_suffix(raw: &str) -> (String, String) {
    const OPEN: &str = "<image>";
    const CLOSE: &str = "</image>";
    if let Some(open) = raw.find(OPEN) {
        let prefix = &raw[..open];
        let rest = &raw[open..];
        if let Some(close) = rest.find(CLOSE) {
            let suffix = &rest[close + CLOSE.len()..];
            return (tags::strip_display(prefix), tags::strip_display(suffix));
        }
    }
    (String::new(), String::new())
}

/// HTML-escape `&`, `<`, `>` for safe interpolation into clipboard HTML.
fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Build the `text/html` clipboard fragment: prefix text, the image embedded as
/// a base64 `data:` URI, then suffix text.
fn build_image_html(prefix: &str, png: &[u8], suffix: &str) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    format!(
        "{}<img src=\"data:image/png;base64,{}\">{}",
        html_escape(prefix),
        b64,
        html_escape(suffix),
    )
}

/// Resolve an `<image>` value (`asset:` URI, local path, or http(s) URL) to a
/// decoded image. Fetches/reads the source and decodes it (PNG, JPEG, WebP, …).
fn load_clipboard_image(value: &str) -> Result<::image::DynamicImage, String> {
    let raw: Vec<u8> = if sicompass_sdk::assets::is_uri(value) {
        sicompass_sdk::assets::resolve(value)
            .ok_or_else(|| format!("no such asset: {value}"))?
            .into_owned()
    } else if value.starts_with("http://") || value.starts_with("https://") {
        crate::http::fetch_bytes(value)?
    } else {
        std::fs::read(value).map_err(|e| e.to_string())?
    };
    ::image::load_from_memory(&raw).map_err(|e| e.to_string())
}

/// Encode a decoded image to the given format as a byte buffer.
fn encode_image(img: &::image::DynamicImage, fmt: ::image::ImageFormat) -> Result<Vec<u8>, String> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, fmt).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// Resolve an `<image>` value to PNG-encoded bytes (re-encoded for paste
/// compatibility). Thin wrapper over [`load_clipboard_image`] + [`encode_image`].
fn image_path_to_png(value: &str) -> Result<Vec<u8>, String> {
    encode_image(&load_clipboard_image(value)?, ::image::ImageFormat::Png)
}

pub(crate) fn is_text_edit_mode(r: &AppRenderer) -> bool {
    matches!(
        r.coordinate.base(),
        Coordinate::Insert
            | Coordinate::SimpleSearch
            | Coordinate::ExtendedSearch
            | Coordinate::Command
            | Coordinate::ScrollSearch
            | Coordinate::InputSearch
    )
}

/// Returns true when the active provider is the file browser.
///
/// Used to route Ctrl+C/X/V to filesystem clipboard ops in General.
pub(crate) fn active_provider_is_filebrowser(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.name() == "filebrowser")
        .unwrap_or(false)
}

pub(crate) fn active_provider_is_editor(r: &AppRenderer) -> bool {
    r.current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.has_editor_semantics())
        .unwrap_or(false)
}

/// True when the editor provider is active and the current FFON slice contains
/// src-annotated elements (indicating a file is open, not a directory listing).
fn editor_slice_has_src(r: &AppRenderer) -> bool {
    use sicompass_sdk::ffon::get_ffon_at_id;
    get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|slice| {
            slice.iter().any(|e| {
                let k = match e {
                    sicompass_sdk::ffon::FfonElement::Str(s) => s.as_str(),
                    sicompass_sdk::ffon::FfonElement::Obj(o) => o.key.as_str(),
                };
                sicompass_sdk::tags::has_src(k)
            })
        })
        .unwrap_or(false)
}

/// Press `i` in the editor provider — enter Insert so Enter calls
/// `commit_edit`, which writes changes to disk.
pub fn handle_editor_provider_i(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    if on_add_placeholder(r) && refuse_new_row(r) {
        return;
    }
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    if r.input_prefix.trim() == "i" {
        r.placeholder_insert_mode = true;
    }
    let ctx = (!r.input_buffer.is_empty()).then(|| r.input_buffer.clone());
    r.speak_mode_change(ctx);
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Press `a` in the editor provider — enter Insert with cursor at end.
pub fn handle_editor_provider_a(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    if on_add_placeholder(r) && refuse_new_row(r) {
        return;
    }
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    if r.input_prefix.trim() == "i" {
        r.placeholder_insert_mode = true;
    }
    let ctx = (!r.input_buffer.is_empty()).then(|| r.input_buffer.clone());
    r.speak_mode_change(ctx);
    r.cursor_position = r.input_buffer.len();
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Ctrl+I in the editor provider — insert before (directory or file view).
pub fn handle_editor_ctrl_i(r: &mut AppRenderer) {
    if refuse_new_row(r) {
        return;
    }
    let in_file_view = editor_slice_has_src(r);
    let slice_len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|s| s.len())
        .unwrap_or(0);
    if in_file_view {
        insert_editor_file_line(r, false);
    } else {
        if slice_len == 0 && r.current_id.depth() <= 1 {
            return;
        }
        let insert_idx = if slice_len == 0 {
            0
        } else {
            r.current_id
                .last()
                .unwrap_or(0)
                .min(slice_len.saturating_sub(1))
        };
        insert_editor_dir_placeholder(r, insert_idx);
    }
}

/// Ctrl+A in the editor provider — insert after (directory or file view).
pub fn handle_editor_ctrl_a(r: &mut AppRenderer) {
    if refuse_new_row(r) {
        return;
    }
    let in_file_view = editor_slice_has_src(r);
    let slice_len = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|s| s.len())
        .unwrap_or(0);
    if in_file_view {
        insert_editor_file_line(r, true);
    } else {
        if slice_len == 0 && r.current_id.depth() <= 1 {
            return;
        }
        let insert_idx = if slice_len == 0 {
            0
        } else {
            r.current_id
                .last()
                .unwrap_or(0)
                .min(slice_len.saturating_sub(1))
                + 1
        };
        insert_editor_dir_placeholder(r, insert_idx);
    }
}

/// Insert a file/folder placeholder in the editor directory view.
/// Enters Insert on the typed `i` placeholder — the unified insert flow; the
/// editor's `commit_edit` performs the on-disk file/dir creation.
fn insert_editor_dir_placeholder(r: &mut AppRenderer, insert_idx: usize) {
    use crate::app_state::PlaceholderCancel;
    use sicompass_sdk::ffon::FfonElement;

    let depth = r.current_id.depth();
    let placeholder = FfonElement::Str(I_PLACEHOLDER.to_owned());
    let return_id = r.current_id.clone();

    if depth == 1 {
        r.ffon.insert(insert_idx, placeholder);
    } else {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id) {
            let parent_idx = parent_id.last().unwrap_or(0);
            if let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx) {
                obj.children.insert(insert_idx, placeholder);
            } else {
                return;
            }
        } else {
            return;
        }
    }

    r.current_id.set_last(insert_idx);
    r.placeholder_cancel = Some(PlaceholderCancel {
        insertion_id: r.current_id.clone(),
        replaced_element: None,
        return_id,
    });
    r.placeholder_insert_mode = true;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Insert a blank-line placeholder in the editor file view.
/// Encodes the target source-line index as `<srcins=N>` inside the placeholder.
/// `after = false` → insert before current element; `after = true` → insert after.
fn insert_editor_file_line(r: &mut AppRenderer, after: bool) {
    use crate::app_state::PlaceholderCancel;
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    use sicompass_sdk::tags;

    let (elem_key, _is_obj) = {
        let arr = match get_ffon_at_id(&r.ffon, &r.current_id) {
            Some(a) => a,
            None => return,
        };
        let idx = r.current_id.last().unwrap_or(0);
        match arr.get(idx) {
            Some(FfonElement::Str(s)) => (s.clone(), false),
            Some(FfonElement::Obj(o)) => (o.key.clone(), true),
            None => return,
        }
    };

    let inner = tags::extract_input(&elem_key).unwrap_or_default();
    let src_line = match tags::extract_src(&inner) {
        Some((n, _)) => n,
        None => return, // no src annotation on this element
    };

    let insert_src_line = if after { src_line + 1 } else { src_line };
    // "ci " prefix sits outside <input> (parallel to I_PLACEHOLDER's "i ") so the
    // list-label builder can render this placeholder as the bare label "ci".
    let placeholder_key = format!(
        "ci <input>{}</input>",
        tags::format_src_insert(insert_src_line)
    );

    let current_ffon_idx = r.current_id.last().unwrap_or(0);
    let insert_ffon_idx = if after {
        current_ffon_idx + 1
    } else {
        current_ffon_idx
    };
    let return_id = r.current_id.clone();
    let placeholder = FfonElement::new_str(placeholder_key);
    let depth = r.current_id.depth();

    if depth == 1 {
        r.ffon.insert(insert_ffon_idx, placeholder);
    } else {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id) {
            let parent_idx = parent_id.last().unwrap_or(0);
            if let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx) {
                obj.children.insert(insert_ffon_idx, placeholder);
            } else {
                return;
            }
        } else {
            return;
        }
    }

    r.current_id.set_last(insert_ffon_idx);
    r.placeholder_cancel = Some(PlaceholderCancel {
        insertion_id: r.current_id.clone(),
        replaced_element: None,
        return_id,
    });
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.previous_coordinate = r.coordinate;
    r.coordinate = Coordinate::Insert;
    populate_input_buffer(r);
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Ctrl+X — cut selected text (insert modes) or cut FFON element (general mode).
pub fn handle_ctrl_x(r: &mut AppRenderer) {
    // The manual is read-only: there is nothing to cut, so it copies the line.
    if r.coordinate.base() == Coordinate::Manual {
        copy_focused_line(r);
        return;
    }
    if is_text_edit_mode(r) {
        if !has_selection(r) {
            // A search with no text selected: the result the cursor is on.
            if matches!(
                r.coordinate.base(),
                Coordinate::SimpleSearch | Coordinate::ExtendedSearch
            ) {
                copy_focused_line(r);
            }
            return;
        }
        if let Some((start, end)) = selection_range(r) {
            let text = active_text_buf(r)[start..end].to_owned();
            sdl_set_clipboard(&text);
            crate::buffers::record_text(r, &text, true);
        }
        delete_selection(r);
        r.caret.reset(sdl_ticks());
        edited_text_to_row(r);
        maybe_update_search(r);
        r.needs_redraw = true;
        return;
    }
    if on_rows(r) && crate::visual::cut(r) {
        return;
    }
    // File browser: filesystem cut
    if r.coordinate.is_general() && active_provider_is_filebrowser(r) {
        handle_file_cut(r);
        return;
    }
    // Compose body: copy element to internal clipboard then delete via provider
    if r.coordinate.is_general() && crate::provider::is_in_email_compose_body(r) {
        let idx = r.current_id.last().unwrap_or(0);
        if let Some(slice) = get_ffon_at_id(&r.ffon, &r.current_id) {
            let row = slice.get(idx).cloned();
            crate::buffers::set_copied_rows(r, row.into_iter().collect());
        }
        if let Some(elem) = r.clipboard.clone() {
            crate::buffers::record_row(r, &elem, true);
        }
        handle_delete_body_element(r);
        return;
    }
    if r.coordinate.is_general() {
        // Cut FFON element into internal clipboard
        if let Some(item) = r.current_list_item().cloned()
            && let Some(slice) = get_ffon_at_id(&r.ffon, &item.id)
            && let Some(idx) = item.id.last()
        {
            let row = slice.get(idx).cloned();
            crate::buffers::set_copied_rows(r, row.into_iter().collect());
            if let Some(elem) = r.clipboard.clone() {
                crate::buffers::record_row(r, &elem, true);
            }
        }
        crate::state::update_state(r, Task::Cut, History::None);
        r.needs_redraw = true;
    }
}

/// The keys act on rows here, not on text: general mode, and visual mode's checked ones.
fn on_rows(r: &AppRenderer) -> bool {
    r.coordinate.is_general() || r.coordinate == Coordinate::VisualList
}

/// The focused (highlighted) list element, resolved from `current_list_item`
/// so it honours `list_index` and any active search filter — the same source
/// the previous Ctrl+C used.
fn focused_list_element(r: &AppRenderer) -> Option<FfonElement> {
    let id = r.current_list_item()?.id.clone();
    let idx = id.last()?;
    get_ffon_at_id(&r.ffon, &id)?.get(idx).cloned()
}

/// Raw key/string (tags intact) of the focused list element, if any.
pub(crate) fn focused_element_raw(r: &AppRenderer) -> Option<String> {
    focused_list_element(r).map(|e| match e {
        FfonElement::Str(s) => s,
        FfonElement::Obj(o) => o.key,
    })
}

/// Plain display text put on the system clipboard by Ctrl+C — all tags stripped.
/// A `<password>` field is masked to one asterisk per character (mirroring the
/// rendered list, see `list::masked_password_display`), so the real secret never
/// reaches the OS clipboard.
pub(crate) fn copy_display_text(raw: &str) -> String {
    if tags::has_password(raw) {
        let value = tags::extract_password(raw).unwrap_or_default();
        let masked = raw.replacen(
            &tags::format_password(&value),
            &tags::format_password(&tags::mask_password(&value)),
            1,
        );
        return tags::strip_display(&masked);
    }
    tags::strip_display(raw)
}

/// Underlying value put on the system clipboard by Ctrl+Shift+C: link URL,
/// image path, or input value; falls back to (masked) display text otherwise.
/// Deliberately never extracts `<password>` — real passwords must not reach
/// the OS clipboard.
pub(crate) fn copy_underlying_value(raw: &str) -> String {
    tags::extract_link(raw)
        .or_else(|| tags::extract_image(raw))
        .or_else(|| tags::extract_input(raw).map(|value| unescaped(&value)))
        .unwrap_or_else(|| copy_display_text(raw))
}

/// Put a row on the system clipboard. For an `<image>`, offer the actual picture
/// bytes (so it pastes into Word / LibreOffice as an image); for everything else,
/// the display text.
pub(crate) fn put_row_on_clipboard(r: &mut AppRenderer, raw: &str) {
    let mut copied_image = false;
    if let Some(path) = tags::extract_image(raw) {
        match load_clipboard_image(&path).and_then(|img| {
            let png = encode_image(&img, ::image::ImageFormat::Png)?;
            let bmp = encode_image(&img, ::image::ImageFormat::Bmp)?;
            Ok((png, bmp))
        }) {
            Ok((png, bmp)) => {
                // Carry the text around the image too: rich HTML (image
                // embedded) for image-aware apps, plain prefix+suffix for
                // text targets. When there IS surrounding text, omit the bare
                // image flavors so word processors use the HTML (text+image)
                // instead of pasting just the picture.
                let (prefix, suffix) = image_prefix_suffix(raw);
                let html = build_image_html(&prefix, &png, &suffix);
                let plain = format!("{prefix}{suffix}");
                let image_flavors = if prefix.is_empty() && suffix.is_empty() {
                    Some((png, bmp))
                } else {
                    None
                };
                copied_image = sdl_set_clipboard_image(html.into_bytes(), image_flavors, plain);
            }
            Err(e) => {
                r.error_message = format!("could not copy image: {e}");
            }
        }
    }
    if !copied_image {
        // Plain text (also the fallback when an image fails to load).
        let display = copy_display_text(raw);
        if !display.is_empty() {
            sdl_set_clipboard(&display);
        }
    }
}

/// Ctrl+C — copy selected text (insert modes) or, in General mode, the focused
/// element's display text to the system clipboard (all providers). Also preserves
/// the filebrowser file-copy and compose/structural internal-clipboard behaviors.
pub fn handle_ctrl_c(r: &mut AppRenderer) {
    if r.coordinate.base() == Coordinate::Manual {
        copy_focused_line(r);
        return;
    }
    if is_text_edit_mode(r) {
        if !has_selection(r) {
            // A search with no text selected: the result the cursor is on.
            if matches!(
                r.coordinate.base(),
                Coordinate::SimpleSearch | Coordinate::ExtendedSearch
            ) {
                copy_focused_line(r);
            }
            return;
        }
        if let Some((start, end)) = selection_range(r) {
            let text = active_text_buf(r)[start..end].to_owned();
            sdl_set_clipboard(&text);
            crate::buffers::record_text(r, &text, false);
        }
        r.needs_redraw = true;
        return;
    }
    if on_rows(r) && crate::visual::copy(r) {
        return;
    }
    if !r.coordinate.is_general() {
        return;
    }

    let focused = focused_list_element(r);

    if let Some(elem) = &focused {
        let raw = match elem {
            FfonElement::Str(s) => s.as_str(),
            FfonElement::Obj(o) => o.key.as_str(),
        };
        put_row_on_clipboard(r, raw);
    }

    // File browser: also record filesystem copy path (preserves file paste).
    if active_provider_is_filebrowser(r) {
        handle_file_copy(r);
        return;
    }
    // Compose body / generic structural: also keep the focused element in the
    // internal clipboard (preserves structural paste).
    if let Some(elem) = focused {
        crate::buffers::record_row(r, &elem, false);
        crate::buffers::set_copied_rows(r, vec![elem]);
    }
    r.needs_redraw = true;
}

/// Ctrl+Shift+C — copy the focused element's underlying value (link URL, image
/// path, input value) to the system clipboard; falls back to display text.
pub fn handle_ctrl_shift_c(r: &mut AppRenderer) {
    if !r.coordinate.is_general() {
        return;
    }
    let Some(raw) = focused_element_raw(r) else {
        return;
    };
    let value = copy_underlying_value(&raw);
    if !value.is_empty() {
        sdl_set_clipboard(&value);
        if !tags::has_password(&raw) {
            crate::buffers::record_text(r, &value, false);
        }
    }
    r.needs_redraw = true;
}

/// Ctrl+V — paste from system clipboard (insert modes), file paste (filebrowser), or FFON paste.
/// Put pasted text at the caret and say it, since no key says it. A filter mode goes on
/// to speak the row it landed on.
pub fn insert_pasted_text(r: &mut AppRenderer, text: &str) {
    let pos = r.cursor_position.min(active_text_buf(r).len());
    active_text_buf_mut(r).insert_str(pos, text);
    r.cursor_position = pos + text.len();
    r.caret.reset(sdl_ticks());
    edited_text_to_row(r);
    announce_run(r, text);
    maybe_update_search(r);
    r.needs_redraw = true;
}

pub fn handle_ctrl_v(r: &mut AppRenderer) {
    if is_text_edit_mode(r) {
        let text = match sdl_get_clipboard() {
            Some(t) => t,
            None => return,
        };
        if has_selection(r) {
            delete_selection(r);
        }
        insert_pasted_text(r, &text);
        return;
    }
    if on_rows(r) && crate::visual::paste(r) {
        return;
    }
    // File browser: paste file from clipboard
    if r.coordinate.is_general() && active_provider_is_filebrowser(r) {
        handle_file_paste(r);
        return;
    }
    // Compose body: paste internal clipboard element via commit_edit
    if r.coordinate.is_general() && crate::provider::is_in_email_compose_body(r) {
        let mut committed = false;
        for row in crate::buffers::copied_rows(r) {
            let new_content = compose_body_text(Some(&row));
            if !new_content.is_empty() {
                committed |= crate::provider::commit_edit(r, "", &new_content);
            }
        }
        if committed {
            if !crate::provider::refresh_subtree_parent(r) {
                crate::provider::refresh_current_directory(r);
            }
            list::create_list_current_layer(r);
            r.needs_redraw = true;
        }
        return;
    }
    // Providers that own a tree: insert after the cursor rather than replacing
    // it. Must come before the generic `Task::Paste` below, which replaces.
    if r.coordinate.is_general() && provider_declared_structural_edit(r) {
        if crate::state::paste_structural_elements(r) {
            crate::state::sync_provider_children(r, &r.current_id.clone());
            list::create_list_current_layer(r);
            r.needs_redraw = true;
        }
        return;
    }
    if r.coordinate.is_general() {
        crate::state::update_state(r, Task::Paste, History::None);
        r.needs_redraw = true;
    }
}

/// What Ctrl+V writes in a mail body for a copied row. Empty when there is nothing.
fn compose_body_text(elem: Option<&FfonElement>) -> String {
    match elem {
        Some(FfonElement::Str(s)) => tags::extract_input(s).unwrap_or_default(),
        Some(FfonElement::Obj(o)) => format!("{}:", o.key),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// The cut and copy buffers (Ctrl+Shift+V)
// ---------------------------------------------------------------------------

/// Ctrl+Shift+V: the list of the last cuts and copies, newest first and narrowed down by
/// typing. From a field, the field is kept aside the way Ctrl+: keeps it, and refused in a
/// password field like there.
pub fn handle_ctrl_shift_v(r: &mut AppRenderer) {
    if r.coordinate == Coordinate::Insert {
        if r.input_is_password {
            return;
        }
        crate::buffers::load(r);
        stash_field(r, Vec::new(), Vec::new());
    } else if r.coordinate.is_general() {
        crate::buffers::load(r);
        r.previous_coordinate = r.coordinate;
    } else {
        return;
    }
    r.coordinate = Coordinate::Paste;
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.scroll_offset = 0;
    r.fuzzy_match_positions.clear();
    list::create_list_current_layer(r);
    r.list_index = 0;
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Back to the list the buffers were opened over. Says nothing.
fn close_buffers(r: &mut AppRenderer) {
    r.coordinate = r.previous_coordinate;
    r.input_buffer.clear();
    r.cursor_position = 0;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Enter in the buffers: paste the highlighted one, as Ctrl+V does with what was copied
/// last. In a field its text goes in at the caret. In a list Ctrl+V itself runs, so where
/// that pastes nothing this does not either, and says the buffer is ready for it.
pub fn handle_enter_buffers(r: &mut AppRenderer) {
    let picked = r.current_list_item().and_then(|it| it.id.last());
    let Some(idx) = picked else {
        // Nothing copied yet, or nothing found.
        handle_escape(r);
        return;
    };
    if restore_field(r).is_some() {
        let Some(buffer) = crate::buffers::make_current(r, idx) else {
            return;
        };
        if has_selection(r) {
            delete_selection(r);
        }
        insert_pasted_text(r, &buffer.text);
        return;
    }
    close_buffers(r);
    if crate::buffers::make_current(r, idx).is_none() {
        return;
    }
    let fits = if let Some(can) = crate::visual::can_paste(r) {
        can
    } else if active_provider_is_filebrowser(r) {
        !r.file_clipboard_path.is_empty()
    } else if crate::provider::is_in_email_compose_body(r) {
        crate::buffers::copied_rows(r)
            .iter()
            .any(|row| !compose_body_text(Some(row)).is_empty())
    } else {
        r.clipboard.is_some()
    };
    let pasted =
        fits && crate::shortcuts::dispatch_table(r, sdl3::keyboard::Keycode::V, true, false);
    if pasted {
        let ctx = r
            .current_list_item()
            .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
        r.speak_mode_change(ctx);
    } else {
        // Spoken from the header, like every message there.
        r.error_message = buffer_ready_message();
    }
    r.needs_redraw = true;
}

fn buffer_ready_message() -> String {
    localized("buffers-ready", "Ready to paste with Ctrl+V")
}

/// The message above has done its work once a field is open. Left standing it would read
/// as the reason a program gives for refusing the edit.
fn clear_buffer_ready(r: &mut AppRenderer) {
    if !r.error_message.is_empty() && r.error_message == buffer_ready_message() {
        r.error_message.clear();
    }
}

/// Delete / Ctrl+D in the buffers: take the highlighted one out, on disk too. The
/// highlight stays where it is, on the next one down.
pub fn handle_buffers_delete(r: &mut AppRenderer) {
    let Some(idx) = r.current_list_item().and_then(|it| it.id.last()) else {
        return;
    };
    let row = r.list_index;
    crate::buffers::remove(r, idx);
    list::create_list_current_layer(r);
    if !r.input_buffer.is_empty() {
        let filter = r.input_buffer.clone();
        list::populate_list_current_layer(r, &filter);
    }
    r.list_index = row.min(r.active_list_len().saturating_sub(1));
    r.speak_current_element();
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Substring search (shared by ScrollSearch rendering and InputSearch)
// ---------------------------------------------------------------------------

/// Find all case-insensitive occurrences of `query` in `text`.
/// Returns `(byte_offset, match_len)` pairs — both are byte indices into the
/// original `text` and always land on char boundaries (matching is done
/// char-by-char on the original text, so multi-byte characters such as `—` do
/// not produce invalid slice indices).
pub(crate) fn find_matches_ci(text: &str, query: &str) -> Vec<(usize, usize)> {
    if query.is_empty() {
        return Vec::new();
    }
    let query_lower = query.to_lowercase();
    if text.is_ascii() {
        // A letter is a byte here, in lower case too. A search looks at every row of a
        // list, and most rows are like this.
        let mut matches = Vec::new();
        if !query_lower.is_ascii() {
            return matches;
        }
        let text = text.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = text[from..].find(query_lower.as_str()) {
            matches.push((from + at, query_lower.len()));
            from += at + 1;
        }
        return matches;
    }
    // Per original char: (byte offset, byte length, lowercased form).
    let chars: Vec<(usize, usize, String)> = text
        .char_indices()
        .map(|(i, c)| (i, c.len_utf8(), c.to_lowercase().collect::<String>()))
        .collect();
    let mut matches = Vec::new();
    for start in 0..chars.len() {
        let mut q = query_lower.as_str();
        let mut ci = start;
        let mut ok = true;
        while !q.is_empty() {
            match chars.get(ci) {
                Some((_, _, lc)) => match q.strip_prefix(lc.as_str()) {
                    Some(rest) => {
                        q = rest;
                        ci += 1;
                    }
                    None => {
                        ok = false;
                        break;
                    }
                },
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok && ci > start {
            let start_off = chars[start].0;
            let end_off = chars[ci - 1].0 + chars[ci - 1].1;
            matches.push((start_off, end_off - start_off));
        }
    }
    matches
}

// ---------------------------------------------------------------------------
// InputSearch — Ctrl+F within the text of the element being edited
// ---------------------------------------------------------------------------

/// Hits of the current query inside the buffer being edited.
/// Cheap enough to recompute on demand (one element's text), so no `Vec` of
/// matches is cached in `AppRenderer` — the renderer calls this too.
pub(crate) fn input_search_matches(r: &AppRenderer) -> Vec<(usize, usize)> {
    find_matches_ci(&r.input_buffer, &r.search_string)
}

/// Recompute the match count after the query changed, and pick the current
/// match as the first hit at or after the caret position search started from.
///
/// This mirrors scroll search's "first match in/after the current viewport"
/// rule: while the user is still typing, the selected hit should be the one
/// nearest where they were, not the first one in the element.
fn recompute_input_search_matches(r: &mut AppRenderer) {
    let matches = input_search_matches(r);
    r.input_search_match_count = matches.len();
    let origin = r.input_search_origin_cursor;
    r.input_search_current_match = matches
        .iter()
        .position(|&(off, _)| off >= origin)
        .unwrap_or(0);
}

/// Announce the line of the edited buffer that holds the current match.
///
/// The containing line (rather than a "match N of M" phrase) is what a
/// screen-reader user needs to judge the hit, and it adds no locale strings.
fn announce_input_search_match(r: &mut AppRenderer) {
    let matches = input_search_matches(r);
    let Some(&(off, _)) = matches.get(r.input_search_current_match) else {
        return;
    };
    let buf = &r.input_buffer;
    let off = off.min(buf.len());
    let start = buf[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let end = buf[off..].find('\n').map(|i| off + i).unwrap_or(buf.len());
    let line = buf[start..end].to_owned();
    announce_text(r, &line);
}

/// Enter — leave InputSearch and drop the caret at the start of the current
/// match, so the next keystroke types there. With no matches the caret returns
/// to where Ctrl+F was pressed.
pub fn handle_enter_input_search(r: &mut AppRenderer) {
    if r.coordinate != Coordinate::InputSearch {
        return;
    }
    let target = input_search_matches(r)
        .get(r.input_search_current_match)
        .map(|&(off, _)| off)
        .unwrap_or(r.input_search_origin_cursor);
    r.cursor_position = target.min(r.input_buffer.len());
    r.selection_anchor = None;
    r.search_string.clear();
    r.input_search_match_count = 0;
    r.input_search_current_match = 0;
    r.coordinate = Coordinate::Insert;
    r.caret.reset(sdl_ticks());
    r.speak_mode_change(None);
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Ctrl+F — find / enter search mode
// ---------------------------------------------------------------------------

/// The longest gap between the two presses of a double tap, in milliseconds
/// of [`sdl_ticks`]: Ctrl+A, Ctrl+I and Ctrl+F twice here, and Super+S twice
/// in the desicompass superkey (mirrors C DELTA_MS).
pub const DELTA_MS: u64 = 400;

/// Ctrl+F — in Scroll mode enters ScrollSearch; in insert modes enters InputSearch;
/// otherwise enters SimpleSearch.
pub fn handle_ctrl_f(r: &mut AppRenderer) {
    match r.coordinate.base() {
        Coordinate::Scroll => {
            r.coordinate = Coordinate::ScrollSearch;
            r.speak_mode_change(None);
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.selection_anchor = None;
            r.scroll_search_match_count = 0;
            r.scroll_search_current_match = 0;
            r.scroll_search_needs_position = true;
            r.needs_redraw = true;
        }
        Coordinate::ScrollSearch | Coordinate::InputSearch => {
            // noop
        }
        Coordinate::Insert => {
            // Never search a masked field: the query and its highlights would
            // leak the secret that `input_is_password` exists to hide.
            if r.masks_input() {
                return;
            }
            r.previous_coordinate = r.coordinate;
            r.coordinate = Coordinate::InputSearch;
            r.speak_mode_change(None);
            // `input_buffer` is the text being edited — it must survive. Only
            // the query (`search_string`) and the caret move into search.
            r.input_search_origin_cursor = r.cursor_position;
            r.input_search_match_count = 0;
            r.input_search_current_match = 0;
            r.search_string.clear();
            r.cursor_position = 0;
            r.selection_anchor = None;
            r.needs_redraw = true;
        }
        Coordinate::Command => {
            // noop in command mode
        }
        Coordinate::ExtendedSearch => {
            // Double-tap: reset to root of current provider
            let now = sdl_ticks();
            if now.saturating_sub(r.last_keypress_time) <= DELTA_MS {
                // The provider's path stays where the search began, so it does no
                // walk from up here: the search covers what is loaded, and the
                // first rows of the other programs.
                crate::live_search::stop(r);
                while r.current_id.depth() > r.top_depth() {
                    r.current_id.pop();
                }
                if r.current_id.depth() < 2 {
                    crate::live_search::prepare(r);
                }
                r.input_buffer.clear();
                r.cursor_position = 0;
                r.selection_anchor = None;
                r.scroll_offset = 0;
                list::create_list_extended_search(r);
                r.list_index = 0;
                let ctx = r
                    .current_list_item()
                    .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
                r.speak_mode_change(ctx);
            }
            r.last_keypress_time = now;
            r.needs_redraw = true;
        }
        _ => {
            // From SimpleSearch: preserve previous_coordinate and search_origin_id (don't overwrite)
            if r.coordinate != Coordinate::SimpleSearch {
                r.search_in_manual = r.coordinate.base() == Coordinate::Manual;
                if r.search_in_manual {
                    r.manual_index = r.list_index;
                }
                r.previous_coordinate = r.coordinate;
                r.search_origin_id = r.current_id.clone();
            }
            r.coordinate = Coordinate::ExtendedSearch;
            r.input_buffer.clear();
            r.cursor_position = 0;
            r.selection_anchor = None;
            r.scroll_offset = 0;
            // Reach below what the user has opened.
            crate::live_search::prepare(r);
            list::create_list_extended_search(r);
            // The extended-search list is a recursive flatten of the subtree,
            // so `current_id.last()` (an index into the immediate layer) does
            // not address it. Select the flattened-list item whose id matches
            // the focused element so search opens on it, not the first row.
            r.list_index = if r.search_in_manual {
                r.manual_index
            } else {
                list::row_of_cursor(r).unwrap_or(0)
            };
            let ctx = r
                .current_list_item()
                .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
            r.speak_mode_change(ctx);
            r.last_keypress_time = sdl_ticks();
            r.needs_redraw = true;
        }
    }
}

/// True if the active provider currently advertises an interactive (cell-grid)
/// dashboard. Assumes `dashboard_kind()` is stable for the duration of a
/// dashboard session, which is how every existing provider behaves.
pub(crate) fn active_dashboard_is_interactive(r: &AppRenderer) -> bool {
    !r.element_image_view
        && crate::provider::get_active_provider_ref(r)
            .map(|p| p.dashboard_kind() == sicompass_sdk::DashboardKind::Interactive)
            .unwrap_or(false)
}

/// True while the active dashboard is a canvas the provider draws
/// (`sicompass_sdk::canvas`) rather than a cell grid.
pub(crate) fn active_canvas(r: &AppRenderer) -> bool {
    r.coordinate == Coordinate::Dashboard && r.canvas.is_some()
}

/// Ask the active provider whether its dashboard is a canvas, once per visit, on
/// the visit's first frame: a tab switch starts a new visit without entering the
/// dashboard again. A canvas is announced with what it shows and how to leave it,
/// since every key now goes to the game.
pub fn ensure_canvas(r: &mut AppRenderer) {
    if r.canvas_asked {
        return;
    }
    r.canvas_asked = true;
    let Some(spec) = crate::provider::get_active_provider(r).and_then(|p| p.canvas_spec()) else {
        return;
    };
    match crate::canvas::CanvasRun::new(spec) {
        Ok(run) => {
            crate::shortcuts::register_translations();
            let hint = sicompass_sdk::localize::t("canvas-leave-hint");
            let context = if run.description.is_empty() {
                hint
            } else {
                format!("{}. {hint}", run.description)
            };
            r.canvas = Some(run);
            r.speak_mode_change(Some(context));
        }
        Err(e) => {
            tracing::warn!("canvas: {e}");
            r.error_message = e;
        }
    }
}

/// One frame of the canvas: tell its provider what happened since the last, in
/// `area` (physical pixels), and act on the frame it gives back: its words are
/// said and its `leave` leaves. `false` once there is no canvas left to draw.
pub fn canvas_step(
    r: &mut AppRenderer,
    area: [f32; 4],
    palette: sicompass_sdk::DashboardPalette,
    now_ms: u64,
) -> bool {
    let reduce_motion = r.reduce_motion;
    let px_per_pt = r.hit_map.px_per_pt;
    let Some(run) = r.canvas.as_mut() else {
        return false;
    };
    let lb = crate::canvas::letterbox(area, run.size, px_per_pt);
    let Some(input) = run.input(now_ms, lb, palette, reduce_motion) else {
        return true;
    };
    let frame = crate::provider::get_active_provider(r).and_then(|p| p.canvas_frame(input));
    let Some(run) = r.canvas.as_mut() else {
        return false;
    };
    let asked = run.take(frame);
    if let Some(line) = asked.announce {
        r.announce_provider_line(line);
    }
    if asked.leave {
        handle_dashboard_leave(r);
        return false;
    }
    true
}

/// Manual `d`-keypress entry into the dashboard. Honors
/// [`Provider::manual_dashboard_entry_allowed`] so providers like the
/// terminal (which can only be cleanly exited via the program emitting
/// `ESC[?1049l`) can refuse manual entry while still being auto-launched.
pub fn handle_dashboard(r: &mut AppRenderer) {
    let allowed = r
        .current_id
        .get(0)
        .and_then(|i| r.providers.get(i))
        .map(|p| p.manual_dashboard_entry_allowed())
        .unwrap_or(false);
    if !allowed {
        return;
    }
    enter_dashboard_for_active(r);
}

/// Enter dashboard mode for the active provider unconditionally — bypasses
/// the manual-entry guard. Used by both [`handle_dashboard`] (after the
/// guard passes) and the auto-launch path in `view.rs` (which polls
/// [`sicompass_sdk::Provider::take_dashboard_request`]).
///
/// Always switches to `Coordinate::Dashboard`. The image-vs-interactive
/// distinction is delegated to `Provider::dashboard_kind` and re-checked at
/// the dispatch sites that actually need it (render, input forwarding,
/// lifecycle hooks).
pub fn enter_dashboard_for_active(r: &mut AppRenderer) {
    use sicompass_sdk::DashboardKind;

    let provider_idx = match r.current_id.get(0) {
        Some(i) => i,
        None => return,
    };
    let p = match r.providers.get_mut(provider_idx) {
        Some(p) => p,
        None => return,
    };

    let kind = p.dashboard_kind();
    match kind {
        DashboardKind::Interactive => {
            // Where the cursor is, in the provider's own terms: the leading
            // component is the provider's index in the root list, which is the
            // app's bookkeeping and means nothing to it. The inbound counterpart
            // of `NavigationRequest::SelectPath`, so a provider showing a second
            // view of its tree can open on what the user was looking at.
            let entry: Vec<usize> = (1..r.current_id.depth())
                .filter_map(|d| r.current_id.get(d))
                .collect();
            let p = match r.providers.get_mut(provider_idx) {
                Some(p) => p,
                None => return,
            };
            p.set_dashboard_entry(&entry);
            p.enter_dashboard();
            // Asked again on the first frame, see `ensure_canvas`.
            r.canvas = None;
            r.canvas_asked = false;
            r.previous_coordinate = r.coordinate;
            r.coordinate = Coordinate::Dashboard;
            r.dashboard_cell_size = (0, 0);
            r.dashboard_last_ctrl_c = 0;
            r.speak_mode_change(None);
            r.needs_redraw = true;
        }
        DashboardKind::Image | DashboardKind::None => {
            if let Some(path) = p.dashboard_image_path().map(|s| s.to_owned()) {
                r.dashboard_image_path = path;
                r.previous_coordinate = r.coordinate;
                r.coordinate = Coordinate::Dashboard;
                r.speak_mode_change(None);
                r.needs_redraw = true;
            }
        }
    }
}

/// Leave the dashboard back to `previous_coordinate`. Idempotent — no-op if
/// not currently in a dashboard. Used by both Esc handling and the auto-leave
/// dispatch when an interactive program emits `ESC[?1049l` / `?47l` / `?1047l`.
pub fn handle_dashboard_leave(r: &mut AppRenderer) {
    if r.coordinate != Coordinate::Dashboard {
        return;
    }
    if active_dashboard_is_interactive(r) {
        if let Some(p) = crate::provider::get_active_provider(r) {
            p.leave_dashboard();
        }
        r.dashboard_cell_size = (0, 0);
    }
    // Dropping the run stops its sounds.
    r.canvas = None;
    r.canvas_asked = false;
    r.dashboard_last_ctrl_c = 0;
    if r.video_open.take().is_some() {
        r.video_request = Some(crate::video::Request::Stop);
    }
    if r.element_image_view {
        r.element_image_view = false;
        r.dashboard_image_path.clear();
    }
    // Never back into the dashboard we are leaving. `previous_coordinate` is a
    // single slot that several modes write, so anything entered *from* the
    // dashboard -- the colon palette, a search -- can leave it naming Dashboard
    // itself. Honouring that would make Escape and double-Ctrl+C no-ops and trap
    // the user on the board with no way out.
    r.coordinate = if r.previous_coordinate == Coordinate::Dashboard {
        rest_coordinate(r)
    } else {
        r.previous_coordinate
    };
    r.speak_mode_change(None);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

// ---------------------------------------------------------------------------
// Generic structural insert/append placeholders (Ctrl+I / Ctrl+A in General)
// ---------------------------------------------------------------------------

/// Ctrl+I in General — insert a placeholder before the current item.
///
/// In email compose body: inserts a `i` typed placeholder (commit resolves to Str or Obj).
/// Elsewhere: inserts a plain `<input></input>` and enters insert mode immediately.
pub fn handle_ctrl_i_general(r: &mut AppRenderer) {
    let slice = match sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(s) => s,
        None => return,
    };
    let insert_idx = if slice.is_empty() {
        if r.current_id.depth() <= 1 {
            return;
        }
        0
    } else {
        r.current_id
            .last()
            .unwrap_or(0)
            .min(slice.len().saturating_sub(1))
    };
    if crate::provider::is_in_email_compose_body(r) {
        insert_placeholder_typed(r, insert_idx);
    } else {
        insert_general_placeholder(r, insert_idx);
    }
}

/// Ctrl+A in General — append a placeholder after the current item.
///
/// In email compose body: appends a `i` typed placeholder (commit resolves to Str or Obj).
/// Elsewhere: appends a plain `<input></input>` and enters insert mode immediately.
pub fn handle_ctrl_a_general(r: &mut AppRenderer) {
    let slice = match sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(s) => s,
        None => return,
    };
    let insert_idx = if slice.is_empty() {
        if r.current_id.depth() <= 1 {
            return;
        }
        0
    } else {
        r.current_id
            .last()
            .unwrap_or(0)
            .min(slice.len().saturating_sub(1))
            + 1
    };
    if crate::provider::is_in_email_compose_body(r) {
        insert_placeholder_typed(r, insert_idx);
    } else {
        insert_general_placeholder(r, insert_idx);
    }
}

/// Ctrl+Shift+I in General / General — insert a `*` placeholder before
/// the current item and enter insert mode. At commit time the typed text determines the
/// final type: `Str` or `Obj` (see `parse_placeholder`).
pub fn handle_ctrl_shift_i_placeholder(r: &mut AppRenderer) {
    let slice = match sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(s) => s,
        None => return,
    };
    let insert_idx = if slice.is_empty() {
        if r.current_id.depth() <= 1 {
            return;
        }
        0
    } else {
        r.current_id
            .last()
            .unwrap_or(0)
            .min(slice.len().saturating_sub(1))
    };
    insert_placeholder_typed(r, insert_idx);
}

/// Ctrl+Shift+A in General / General — append a `*` placeholder after
/// the current item and enter insert mode.
pub fn handle_ctrl_shift_a_placeholder(r: &mut AppRenderer) {
    let slice = match sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id) {
        Some(s) => s,
        None => return,
    };
    let insert_idx = if slice.is_empty() {
        if r.current_id.depth() <= 1 {
            return;
        }
        0
    } else {
        r.current_id
            .last()
            .unwrap_or(0)
            .min(slice.len().saturating_sub(1))
            + 1
    };
    insert_placeholder_typed(r, insert_idx);
}

/// Whether the active provider refuses a new row where the cursor is (the
/// file browser in a folder that needs sudo), putting its reason in the
/// header. Asked before a key opens a row to type into, so the user hears it
/// at once rather than after typing a name.
fn refuse_new_row(r: &mut AppRenderer) -> bool {
    if r.current_id.depth() < 2 {
        return false;
    }
    let Some(why) = crate::provider::get_active_provider(r).and_then(|p| p.cannot_add_here())
    else {
        return false;
    };
    r.error_message = why;
    r.needs_redraw = true;
    true
}

/// Whether the cursor is on the `i` row an empty level offers for adding.
fn on_add_placeholder(r: &AppRenderer) -> bool {
    let idx = r.current_id.last().unwrap_or(0);
    matches!(
        sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id).and_then(|a| a.get(idx)),
        Some(sicompass_sdk::ffon::FfonElement::Str(s)) if s == I_PLACEHOLDER
    )
}

/// Insert an `<input></input>` placeholder at `insert_idx`, set `placeholder_insert_mode`,
/// and enter the appropriate insert mode via `handle_i`. This is the `*`-placeholder variant of `insert_general_placeholder`.
fn insert_placeholder_typed(r: &mut AppRenderer, insert_idx: usize) {
    use crate::app_state::PlaceholderCancel;
    use sicompass_sdk::ffon::FfonElement;

    if refuse_new_row(r) {
        return;
    }

    let depth = r.current_id.depth();
    // Use I_PLACEHOLDER so build_str_label renders it as the "i" placeholder label.
    let placeholder = FfonElement::Str(I_PLACEHOLDER.to_owned());

    // Stash current_id before mutating — used to restore on Escape.
    let return_id = r.current_id.clone();

    if depth == 1 {
        r.ffon.insert(insert_idx, placeholder);
    } else {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id) {
            let parent_idx = parent_id.last().unwrap_or(0);
            if let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx) {
                obj.children.insert(insert_idx, placeholder);
            } else {
                return;
            }
        } else {
            return;
        }
    }

    r.current_id.set_last(insert_idx);
    r.placeholder_cancel = Some(PlaceholderCancel {
        insertion_id: r.current_id.clone(),
        replaced_element: None,
        return_id,
    });
    r.placeholder_insert_mode = true;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    handle_i(r);
}

/// Insert a placeholder at `insert_idx` in the current parent.
///
/// For providers with `create_element` support: find the "Add element:" sibling object,
/// clone it, and insert the clone at `insert_idx`. Stays in General — the user
/// then navigates into the clone and presses Enter on a button to create the element.
///
/// For other providers (e.g. filebrowser): insert a `<input></input>` string placeholder
/// and immediately enter insert mode.
///
/// Mirrors C `insertOperatorPlaceholder`.
fn insert_general_placeholder(r: &mut AppRenderer, insert_idx: usize) {
    use sicompass_sdk::ffon::FfonElement;

    if refuse_new_row(r) {
        return;
    }

    let depth = r.current_id.depth();

    // Check for "Add element:" among siblings (indicates a createElement provider).
    // navigate_to_slice_pub(current_id) returns the Vec that contains the current item.
    // Must be done before any mutation due to borrow checker.
    let add_elem_clone: Option<FfonElement> = {
        let siblings: Vec<FfonElement> = if depth == 1 {
            r.ffon.clone()
        } else {
            crate::state::navigate_to_slice_pub(&mut r.ffon, &r.current_id)
                .map(|s| s.to_vec())
                .unwrap_or_default()
        };
        siblings.into_iter().find(|e| {
            if let FfonElement::Obj(obj) = e {
                obj.key == "Add element:"
            } else {
                false
            }
        })
    };

    if let Some(clone) = add_elem_clone {
        // createElement provider: insert the cloned "Add element:" section.
        if depth == 1 {
            r.ffon.insert(insert_idx, clone);
        } else {
            let mut parent_id = r.current_id.clone();
            parent_id.pop();
            if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id)
            {
                let parent_idx = parent_id.last().unwrap_or(0);
                if let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx) {
                    obj.children.insert(insert_idx, clone);
                } else {
                    return;
                }
            } else {
                return;
            }
        }
        r.current_id.set_last(insert_idx);
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
        r.scroll_offset = 0;
        r.needs_redraw = true;
        return;
    }

    // Fallback: seed the typed `i` placeholder + enter insert mode. Uniform
    // for every provider — the on-disk file/dir creation happens inside the
    // filesystem providers' `commit_edit`, layered on top of this in-memory
    // placeholder flow.
    let placeholder = FfonElement::Str(I_PLACEHOLDER.to_owned());

    // Stash current_id before mutating — used to restore on Escape.
    let return_id = r.current_id.clone();

    if depth == 1 {
        r.ffon.insert(insert_idx, placeholder);
    } else {
        let mut parent_id = r.current_id.clone();
        parent_id.pop();
        if let Some(parent_slice) = crate::state::navigate_to_slice_pub(&mut r.ffon, &parent_id) {
            let parent_idx = parent_id.last().unwrap_or(0);
            if let Some(FfonElement::Obj(obj)) = parent_slice.get_mut(parent_idx) {
                obj.children.insert(insert_idx, placeholder);
            } else {
                return;
            }
        } else {
            return;
        }
    }

    r.current_id.set_last(insert_idx);
    r.placeholder_cancel = Some(crate::app_state::PlaceholderCancel {
        insertion_id: r.current_id.clone(),
        replaced_element: None,
        return_id,
    });
    r.placeholder_insert_mode = true;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = 0;
    handle_i(r);
}

/// Get current time in milliseconds (used to reset caret blink).
pub fn sdl_ticks() -> u64 {
    // SDL3 provides SDL_GetTicks() returning u64 ms.
    // sdl3-rs exposes this via the timer subsystem, but since we don't carry
    // a TimerSubsystem here, we fall back to std::time.
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Text-cursor movement handlers (extracted from inline events.rs logic)
// ---------------------------------------------------------------------------

/// Left-arrow in insert text modes — collapse selection or move cursor left one char.
pub fn handle_text_cursor_left(r: &mut AppRenderer) {
    if has_selection(r) {
        if let Some((start, _)) = selection_range(r) {
            r.cursor_position = start;
        }
        clear_selection(r);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    } else if r.cursor_position > 0 {
        let buf = active_text_buf(r);
        let before = &buf[..r.cursor_position.min(buf.len())];
        if let Some((i, ch)) = before.char_indices().next_back() {
            r.cursor_position = i;
            announce_char(r, ch);
        } else {
            r.cursor_position = 0;
        }
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    }
}

/// Right-arrow in insert text modes — collapse selection or move cursor right one char.
pub fn handle_text_cursor_right(r: &mut AppRenderer) {
    if has_selection(r) {
        if let Some((_, end)) = selection_range(r) {
            r.cursor_position = end;
        }
        clear_selection(r);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    } else {
        let pos = r.cursor_position;
        let buf = active_text_buf(r);
        if pos < buf.len() {
            let ch = buf[pos..].chars().next().unwrap();
            r.cursor_position = pos + ch.len_utf8();
            announce_char(r, ch);
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
        }
    }
}

/// Right-arrow in Command mode — like `handle_text_cursor_right` but also tries tree
/// navigation right when the cursor is already at the end of the command buffer.
pub fn handle_command_right(r: &mut AppRenderer) {
    if has_selection(r) {
        if let Some((_, end)) = selection_range(r) {
            r.cursor_position = end;
        }
        clear_selection(r);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    } else {
        let pos = r.cursor_position;
        if pos < r.input_buffer.len() {
            let ch = r.input_buffer[pos..].chars().next().unwrap();
            r.cursor_position = pos + ch.len_utf8();
            announce_char(r, ch);
            r.caret.reset(sdl_ticks());
            r.needs_redraw = true;
        } else if !in_compose(r) {
            // A line being written has no tree to go right into: its rows are
            // not elements.
            handle_right(r);
        }
    }
}

/// Left-arrow in SimpleSearch / ExtendedSearch — cursor left in the search string or
/// tree-navigate up when the cursor is already at position 0.
pub fn handle_search_left(r: &mut AppRenderer) {
    if has_selection(r) {
        if let Some((start, _)) = selection_range(r) {
            r.cursor_position = start;
        }
        clear_selection(r);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
        return;
    }
    let buf_len = if r.coordinate == Coordinate::ExtendedSearch {
        r.input_buffer.len()
    } else {
        r.search_string.len()
    };
    if r.cursor_position > 0 {
        let buf = if r.coordinate == Coordinate::ExtendedSearch {
            &r.input_buffer
        } else {
            &r.search_string
        };
        let before = &buf[..r.cursor_position.min(buf_len)];
        if let Some((i, ch)) = before.char_indices().next_back() {
            r.cursor_position = i;
            announce_char(r, ch);
        } else {
            r.cursor_position = 0;
        }
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    } else if r.visual.is_some() {
        // The checks are for this list, so its search stays in it.
    } else {
        let path_before = if active_provider_is_filebrowser(r) {
            Some(crate::provider::current_path(r).to_owned())
        } else {
            None
        };
        let search_from_id = r.search_origin_id.clone();
        if navigate_left_raw(r) {
            if r.coordinate == Coordinate::ExtendedSearch {
                r.input_buffer.clear();
                r.cursor_position = 0;
                crate::live_search::prepare(r);
                list::create_list_extended_search(r);
            } else {
                r.search_string.clear();
                r.cursor_position = 0;
                list::create_list_current_layer(r);
            }
            // The folder just left. In an extended search the rows of the folders above
            // it that were opened before come in between.
            r.list_index = list::row_of_cursor(r).unwrap_or(0);
            record_search_exit_navigation(
                r,
                search_from_id,
                path_before,
                sicompass_sdk::timeline::NavKind::ArrowLeft,
            );
            r.search_origin_id = r.current_id.clone();
            if r.coordinate == Coordinate::Goto {
                speak_back_arrow(r);
            }
            r.needs_redraw = true;
        }
    }
}

/// Right-arrow in SimpleSearch / ExtendedSearch — cursor right in the search string or
/// navigate into the selected item when the cursor is at the end.
pub fn handle_search_right(r: &mut AppRenderer) {
    if has_selection(r) {
        if let Some((_, end)) = selection_range(r) {
            r.cursor_position = end;
        }
        clear_selection(r);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
        return;
    }
    let buf = if r.coordinate == Coordinate::ExtendedSearch {
        r.input_buffer.clone()
    } else {
        r.search_string.clone()
    };
    if r.cursor_position < buf.len() {
        let ch = buf[r.cursor_position..].chars().next().unwrap();
        r.cursor_position += ch.len_utf8();
        announce_char(r, ch);
        r.caret.reset(sdl_ticks());
        r.needs_redraw = true;
    } else if r.coordinate == Coordinate::ExtendedSearch {
        let search_from_id = r.search_origin_id.clone();
        let path_before = if active_provider_is_filebrowser(r) && search_from_id.depth() >= 2 {
            Some(crate::provider::current_path(r).to_owned())
        } else {
            None
        };
        if let Some(item) = r.current_list_item().cloned() {
            if let Some(ref nav_path) = item.nav_path {
                go_to_found(r, item.id.get(0).unwrap_or(0), nav_path);
            } else {
                push_filesystem_path_to(r, &search_from_id, &item.id);
                r.current_id = item.id;
            }
            if navigate_right_raw(r) {
                r.input_buffer.clear();
                r.cursor_position = 0;
                record_search_exit_navigation(
                    r,
                    search_from_id,
                    path_before,
                    sicompass_sdk::timeline::NavKind::ArrowRight,
                );
                r.search_origin_id = r.current_id.clone();
                crate::live_search::prepare(r);
                list::create_list_extended_search(r);
                r.list_index = list::row_of_cursor(r).unwrap_or(0);
                r.scroll_offset = r.list_index as i32;
                r.needs_redraw = true;
            }
        }
    } else if r.visual.is_none() {
        // SimpleSearch at cursor end — navigate into selected item. In visual mode the
        // search stays in the list the checks are for.
        descend_in_simple_search(r);
    }
}

/// SimpleSearch: enter the selected row and go on searching inside it, with an
/// empty query. Returns whether the cursor moved in (the row was an object).
///
/// Shared by Right at the end of the query and by Enter in launcher mode.
fn descend_in_simple_search(r: &mut AppRenderer) -> bool {
    let choosing = r.coordinate == Coordinate::Goto;
    if choosing && !goto_can_enter(r) {
        return false;
    }
    let search_from_id = r.search_origin_id.clone();
    let path_before = if active_provider_is_filebrowser(r) && search_from_id.depth() >= 2 {
        Some(crate::provider::current_path(r).to_owned())
    } else {
        None
    };
    r.search_string.clear();
    r.cursor_position = 0;
    if let Some(item_id) = r.current_list_item_id() {
        r.current_id = item_id;
    }
    if !navigate_right_raw(r) {
        return false;
    }
    record_search_exit_navigation(
        r,
        search_from_id,
        path_before,
        sicompass_sdk::timeline::NavKind::ArrowRight,
    );
    r.search_origin_id = r.current_id.clone();
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = r.list_index as i32;
    if choosing {
        speak_back_arrow(r);
    }
    r.needs_redraw = true;
    true
}

// ---------------------------------------------------------------------------
// Launcher mode (`AppRenderer::launcher_mode`)
// ---------------------------------------------------------------------------

/// Open a launcher on `id` and start searching there.
///
/// `id` names the row the cursor should land on: `[provider, i]` is row `i` of
/// the provider's own list, `[provider, i, j]` is row `j` inside row `i`, and
/// so on. Whatever the renderer was doing before (a query, a deeper level, an
/// error) is dropped, and the provider is re-fetched from its root, so what the
/// user sees is current: a launcher stays resident between showings.
///
/// Levels that do not exist (a section with nothing in it) stop the descent
/// where it is, and an out-of-range row is clamped, so a stale `id` still opens
/// somewhere sensible.
pub fn open_in_search(r: &mut AppRenderer, id: &IdArray) {
    let Some(provider) = id.get(0) else {
        return;
    };
    r.search_string.clear();
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.selection_anchor = None;
    r.scroll_offset = 0;
    r.error_message.clear();
    r.coordinate = Coordinate::General;
    r.previous_coordinate = Coordinate::General;

    let mut at = IdArray::new();
    at.push(provider);
    at.push(0);
    r.current_id = at;
    crate::provider::set_provider_path(r, "/");
    crate::provider::refresh_current_directory(r);

    for level in 1..id.depth().saturating_sub(1) {
        r.current_id.set_last(id.get(level).unwrap_or(0));
        if !navigate_right_raw(r) {
            break;
        }
    }
    let len = get_ffon_at_id(&r.ffon, &r.current_id)
        .map(|a| a.len())
        .unwrap_or(0);
    r.current_id
        .set_last(id.last().unwrap_or(0).min(len.saturating_sub(1)));

    // From General, Tab enters SimpleSearch, builds the list and tells the
    // screen reader where it landed.
    handle_tab(r);
}

/// Ask the embedder to dismiss the window (`HostHooks::dismiss`): Escape in
/// General in a launcher's window (`AppRenderer::launcher_window`).
pub fn handle_dismiss(r: &mut AppRenderer) {
    r.dismiss_requested = true;
}

/// Enter in launcher mode: do what the row under the cursor is for.
///
/// An object is entered, and search goes on inside it (a radio group opens on
/// its options). A button is pressed, a checkbox toggled, a radio option
/// chosen, by the same code Enter runs in General mode, so a provider hears
/// about it exactly as the app's own settings page does. Then search goes on
/// at the same level with the query cleared and the cursor on that row.
/// Anything else is not an action and Enter does nothing. Unlike
/// [`handle_enter_search`], the row is never just "gone to": a launcher has no
/// General mode to press it from.
pub fn handle_enter_launcher(r: &mut AppRenderer) {
    use sicompass_sdk::ffon::FfonElement;

    if r.coordinate != Coordinate::SimpleSearch {
        return;
    }
    let Some(item_id) = r.current_list_item_id() else {
        return; // nothing matches the query
    };
    let idx = item_id.last().unwrap_or(0);
    let elem = get_ffon_at_id(&r.ffon, &item_id).and_then(|a| a.get(idx).cloned());
    let actionable = |s: &str| {
        tags::has_button(s)
            || tags::has_checkbox(s)
            || tags::has_checkbox_checked(s)
            || parent_is_radio(r, &item_id)
    };
    match elem {
        Some(FfonElement::Obj(_)) => {
            descend_in_simple_search(r);
        }
        Some(FfonElement::Str(s)) if actionable(&s) => {
            r.current_id = item_id;
            handle_enter_general(r);
            r.coordinate = Coordinate::SimpleSearch;
            r.search_string.clear();
            r.cursor_position = 0;
            r.selection_anchor = None;
            r.search_origin_id = r.current_id.clone();
            // A button may have reported an error, and a rebuild clears the
            // header, so carry it across (as `handle_enter_general` does).
            let error = std::mem::take(&mut r.error_message);
            list::create_list_current_layer(r);
            if r.error_message.is_empty() {
                r.error_message = error;
            }
            r.sync_list_index_from_current_id();
            r.needs_redraw = true;
        }
        _ => {}
    }
}

/// Whether the row at `id` is an option of a `<radio>` group.
fn parent_is_radio(r: &AppRenderer, id: &IdArray) -> bool {
    if id.depth() < 2 {
        return false;
    }
    let mut parent = id.clone();
    parent.pop();
    let pi = parent.last().unwrap_or(0);
    matches!(
        get_ffon_at_id(&r.ffon, &parent).and_then(|a| a.get(pi)),
        Some(sicompass_sdk::ffon::FfonElement::Obj(o)) if tags::has_radio(&o.key)
    )
}

/// Up in InputSearch mode — select the previous match, wrapping to the last.
/// Mirrors the ScrollSearch arm of [`handle_up`].
pub fn handle_input_search_up(r: &mut AppRenderer) {
    if r.input_search_match_count > 0 {
        if r.input_search_current_match > 0 {
            r.input_search_current_match -= 1;
        } else {
            r.input_search_current_match = r.input_search_match_count - 1;
        }
        announce_input_search_match(r);
    }
    r.needs_redraw = true;
}

/// Down in InputSearch mode — select the next match, wrapping to the first.
/// Mirrors the ScrollSearch arm of [`handle_down`].
pub fn handle_input_search_down(r: &mut AppRenderer) {
    if r.input_search_match_count > 0 {
        if r.input_search_current_match < r.input_search_match_count - 1 {
            r.input_search_current_match += 1;
        } else {
            r.input_search_current_match = 0;
        }
        announce_input_search_match(r);
    }
    r.needs_redraw = true;
}

/// Return in Insert / Normal — commit the input buffer and exit insert mode.
pub fn handle_return_in_normal(r: &mut AppRenderer) {
    crate::state::update_state(r, Task::Input, History::None);
    handle_escape(r);
}

/// Ctrl+Return in Insert / Insert — insert a literal newline character.
pub fn handle_ctrl_enter_insert(r: &mut AppRenderer) {
    handle_input(r, "\n");
}

/// Ctrl+Shift+A in Insert — escape insert mode, append after, then re-enter insert.
pub fn handle_ctrl_shift_a_insert(r: &mut AppRenderer) {
    handle_escape(r);
    handle_ctrl_a(r, History::None);
    handle_a(r);
}

/// Ctrl+Shift+I in Insert — escape insert mode, insert before, then re-enter insert.
pub fn handle_ctrl_shift_i_insert(r: &mut AppRenderer) {
    handle_escape(r);
    handle_ctrl_i(r, History::None);
    handle_i(r);
}

// ---------------------------------------------------------------------------
// FFON insertion/replacement helpers (for handle_enter_command)
// ---------------------------------------------------------------------------

/// Returns true if `key` is an empty `<input></input>` placeholder.
fn is_empty_placeholder(key: &str) -> bool {
    use sicompass_sdk::tags;
    if let Some(content) = tags::extract_input(key) {
        return content.is_empty();
    }
    false
}

/// Replace the element at `replace_idx` in the FFON tree at the current navigation depth.
fn replace_ffon_element(
    r: &mut AppRenderer,
    replace_idx: usize,
    elem: sicompass_sdk::ffon::FfonElement,
) {
    if r.current_id.depth() <= 1 {
        if replace_idx < r.ffon.len() {
            r.ffon[replace_idx] = elem;
        }
        return;
    }

    let mut parent_id = r.current_id.clone();
    parent_id.pop();

    let parent_idx = parent_id.last().unwrap_or(0);
    if get_ffon_at_id(&r.ffon, &parent_id)
        .and_then(|s| s.get(parent_idx))
        .is_none()
    {
        return;
    }

    let mut current: &mut Vec<sicompass_sdk::ffon::FfonElement> = &mut r.ffon;
    let depth = parent_id.depth();
    for d in 0..depth {
        let idx = parent_id.get(d).unwrap_or(0);
        if d + 1 == depth {
            if let Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) = current.get_mut(idx)
                && replace_idx < obj.children.len()
            {
                obj.children[replace_idx] = elem;
            }
            return;
        }
        match current.get_mut(idx) {
            Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) => {
                current = &mut obj.children;
            }
            _ => return,
        }
    }
}

/// Insert `elem` at `insert_idx` in the FFON tree at the current navigation depth.
///
/// - Depth 1 (root level): inserts directly into `r.ffon`.
/// - Depth > 1: finds the parent object and inserts into its children.
fn insert_ffon_element(
    r: &mut AppRenderer,
    insert_idx: usize,
    elem: sicompass_sdk::ffon::FfonElement,
) {
    if r.current_id.depth() <= 1 {
        r.ffon.insert(insert_idx, elem);
        return;
    }

    // Build parent id (current_id minus last component)
    let mut parent_id = r.current_id.clone();
    parent_id.pop();

    // Bounds-check the parent exists before walking mutably
    let parent_idx = parent_id.last().unwrap_or(0);
    if get_ffon_at_id(&r.ffon, &parent_id)
        .and_then(|s| s.get(parent_idx))
        .is_none()
    {
        return;
    }

    // Re-walk mutably — we need a mutable reference to the parent object's children
    // Navigate step by step through the id chain
    let mut current: &mut Vec<sicompass_sdk::ffon::FfonElement> = &mut r.ffon;
    let depth = parent_id.depth();
    for d in 0..depth {
        let idx = parent_id.get(d).unwrap_or(0);
        if d + 1 == depth {
            // `current[idx]` is the parent object — insert into its children
            if let Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) = current.get_mut(idx)
                && insert_idx <= obj.children.len()
            {
                obj.children.insert(insert_idx, elem);
            }
            return;
        }
        // Step into the Obj at this level
        match current.get_mut(idx) {
            Some(sicompass_sdk::ffon::FfonElement::Obj(obj)) => {
                current = &mut obj.children;
            }
            _ => return,
        }
    }
}

// ---------------------------------------------------------------------------
// Tab management
// ---------------------------------------------------------------------------

/// How a tab's live navigation should be written down so it can be restored.
///
/// `on_path` asks the restore to locate `path` by rebuilding the tree from the
/// filesystem root, rather than replaying the saved cursor down the tree the
/// user browsed. (The name is kept for the `onPath` key already written to
/// settings.json by earlier builds.)
pub struct RestorableNav {
    pub current_id: IdArray,
    pub path: String,
    pub on_path: bool,
}

/// Map a tab's live navigation onto what can actually be restored next launch.
///
/// The terminal's shell view cannot be: the shell process dies with the app, so
/// after a restart `fetch()` returns a folder listing where the scrollback used
/// to be. Two things follow.
///
/// First, the cursor must come back *inside* the folder the shell was running
/// in, listing its contents — `:` opens a shell in the folder being listed, so
/// landing on the folder within its parent would reopen the next shell one
/// level up. That is what `on_path` asks for.
///
/// Second, that folder is whatever `current_path()` reports, which follows a
/// typed `cd`. So it need not be anywhere in the tree the user browsed: `cd` can
/// jump clean across the filesystem. Rebuilding from the root locates it by name
/// at every level, which a simple "pop one level off the saved cursor" could not.
///
/// A browse-then-view provider's opened view goes the same way, for the same
/// two reasons. The git client does not restore an open repository either (it
/// would start the app in a colon mode the user never entered this session, see
/// its `set_current_path`), so what comes back is the repository's own folder,
/// and `:` opens the repository of the folder being *listed* — land on it
/// instead of inside it and the next `:` tries the parent directory.
///
/// Everything else is passed through untouched.
pub fn restorable_nav(
    providers: &[Box<dyn sicompass_sdk::provider::Provider>],
    current_id: &IdArray,
    provider_path: &str,
) -> RestorableNav {
    let active = current_id.get(0).and_then(|i| providers.get(i));
    let in_session = active.is_some_and(|p| {
        is_browse_then_session_name(p.name()) && p.commands().iter().any(|c| c == VIEW_CMD_BROWSE)
    });
    // The opened view, read off `commands()` exactly as `browse_then_view_is_open`
    // reads it from the renderer: `open repository` is on offer only while the
    // folder listing is up.
    let in_view = active.is_some_and(|p| {
        is_browse_then_view_name(p.name()) && !p.commands().iter().any(|c| c == VIEW_CMD_OPEN)
    });
    // Trash mode is not come back to either, and the cursor is a row of the trash.
    let in_trash = active.is_some_and(|p| p.trash_here());
    RestorableNav {
        current_id: current_id.clone(),
        path: provider_path.to_owned(),
        on_path: (in_session || in_view || in_trash) && current_id.depth() >= 2,
    }
}

/// Persist `tabs`, `activeTab` and `tabMru` to settings.json via the settings
/// provider.
///
/// Stores the tab list as a JSON-encoded string so each tab can carry both
/// its `current_id` indices and the provider path to restore on next launch.
/// `tabMru` is the switcher's most-recent-first order (`tab_mru`), also a
/// JSON-encoded array, so the `t` list comes back in the order it was left.
pub(crate) fn persist_tabs(r: &mut AppRenderer) {
    let arr: Vec<serde_json::Value> = r
        .tabs
        .iter()
        .enumerate()
        .map(|(i, t)| {
            // The active tab's providers are the live set; the rest are parked in
            // their own slot.
            let providers: &[Box<dyn sicompass_sdk::provider::Provider>] = if i == r.active_tab {
                &r.providers
            } else {
                &t.providers
            };
            let nav = restorable_nav(providers, &t.current_id, &t.provider_path);
            let ids: Vec<serde_json::Value> = nav
                .current_id
                .as_slice()
                .iter()
                .map(|&n| serde_json::Value::from(n as u64))
                .collect();
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_string(), serde_json::Value::Array(ids));
            obj.insert("path".to_string(), serde_json::Value::String(nav.path));
            // `id[0]` is a position in the program list, which moves between
            // runs whenever a program before it is added or fails to start.
            // The name lets the reader find the program wherever it now is.
            // A parked tab's set has no settings provider, so a cursor on
            // settings there has no name to save and keeps its position.
            if let Some(p) = nav.current_id.get(0).and_then(|i| providers.get(i)) {
                obj.insert(
                    "program".to_string(),
                    serde_json::Value::String(p.name().to_owned()),
                );
            }
            if nav.on_path {
                // Absent in configs written by older builds, which is exactly the
                // `false` default the reader applies.
                obj.insert("onPath".to_string(), serde_json::Value::Bool(true));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    let serialized = serde_json::to_string(&serde_json::Value::Array(arr))
        .unwrap_or_else(|_| String::from("[]"));
    let active = r.active_tab.to_string();
    let mru = serde_json::to_string(&r.tab_mru).unwrap_or_else(|_| String::from("[]"));
    for p in r.providers.iter_mut() {
        if p.name() == "settings" {
            p.write_text_setting("sicompass", "tabs", &serialized);
            p.write_text_setting("sicompass", "activeTab", &active);
            p.write_text_setting("sicompass", "tabMru", &mru);
            break;
        }
    }
}

/// Provider display_name for the active tab, truncated to 20 chars; "—" if none.
fn active_tab_label(r: &AppRenderer) -> String {
    r.program_name()
        .map(|name| name.chars().take(20).collect::<String>())
        .unwrap_or_else(|| "—".to_string())
}

/// Refresh the rendered list, request a redraw, announce the tab, and persist.
fn after_tab_change(r: &mut AppRenderer) {
    list::create_list_current_layer(r);
    r.needs_redraw = true;
    let label = active_tab_label(r);
    r.speak_tab_change(&label);
    persist_tabs(r);
}

/// Ctrl+T — open a new tab to the right of the active tab with its own fresh,
/// independent set of content providers (its own shell process, file browser,
/// etc.). The new tab opens on the same provider as the current one (e.g. a
/// fresh terminal if you were in the terminal) and becomes active.
pub fn handle_tab_new(r: &mut AppRenderer) {
    if !settle_mode_for_tab_action(r) {
        return;
    }
    open_tab(r, NewTab::LikeThisOne);
    let closed = close_oldest_tabs(r);
    after_tab_change(r);
    tell_closed_tabs(r, &closed);
}

/// Close the tabs there are too many of ([`MAX_TABS`]), the one used longest ago first, and
/// never the active one. A tab in which something runs is only closed when something runs
/// in all of them. Returns what the closed tabs were called.
pub fn close_oldest_tabs(r: &mut AppRenderer) -> Vec<String> {
    let mut closed = Vec::new();
    while r.tabs.len() > MAX_TABS {
        let oldest = || r.tab_mru.iter().rev().filter(|&&i| i != r.active_tab);
        let Some(&idx) = oldest()
            .find(|&&i| !tab_busy(r, i))
            .or_else(|| oldest().next())
        else {
            break;
        };
        closed.push(list::tab_pid_and_path(r, idx).1);
        remove_tab(r, idx);
    }
    closed
}

/// Say which tabs [`close_oldest_tabs`] closed, in the header and after what is being said.
fn tell_closed_tabs(r: &mut AppRenderer, closed: &[String]) {
    if closed.is_empty() {
        return;
    }
    let text = crate::visual::say(
        "tabs-oldest-closed",
        &[
            ("count", &MAX_TABS.to_string()),
            ("name", &closed.join(", ")),
        ],
    );
    let said = r.pending_announcement.take().unwrap_or_default();
    let said = said.trim_end_matches('\u{200B}');
    announce_text(r, &format!("{said}. {text}"));
    // It is said already.
    r.last_spoken_error = text.clone();
    r.error_message = text;
}

/// Where a new tab starts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NewTab {
    /// At the place the tab it is opened from is at.
    LikeThisOne,
    /// On the list of programs, at the program that tab is in.
    Programs,
}

/// Make a new tab right of the active one, with content providers of its own, and make
/// it the active tab. The caller builds the list, announces and saves.
fn open_tab(r: &mut AppRenderer, start: NewTab) {
    let active = r.active_tab;

    // Capture the content provider names while the live set is still intact
    // (detach_content leaves only the shared settings provider behind).
    let content_n = r.providers.len().saturating_sub(1);
    let content_names: Vec<String> = r.providers[..content_n]
        .iter()
        .map(|p| p.name().to_owned())
        .collect();

    // Save the outgoing tab's navigation, then park its live content providers.
    r.tabs[active].current_id = r.current_id.clone();
    r.tabs[active].provider_path = crate::app_state::active_provider_path(r);
    let (cp, cf) = r.detach_content();
    r.tabs[active].providers = cp;
    r.tabs[active].ffon = cf;
    r.park_active_mode();

    // Build a fresh content-provider set mirroring the source tab and make it
    // the live working set.
    let (np, nf) = {
        let hooks = std::mem::replace(&mut r.hooks, Box::new(crate::registry::NoHooks));
        let built = hooks.build_content_set(r, &content_names);
        r.hooks = hooks;
        built
    };
    r.attach_content(np, nf);

    // Open the new tab on the same provider AND location as the source tab
    // (e.g. a fresh terminal in the same cwd, or the file browser in the same
    // directory) — "a tab like it is now", but with its own provider instances.
    let src_id = r.tabs[active].current_id.clone();
    let src_path = r.tabs[active].provider_path.clone();
    match start {
        NewTab::LikeThisOne => r.rebuild_and_clamp(&src_path, src_id),
        NewTab::Programs => {
            // The new providers start at their root. The shared settings provider is
            // where some tab left it, and goes back when that tab does
            // (`restore_shared_path`).
            if let Some(settings) = r.providers.last_mut() {
                settings.set_current_path("/");
            }
            let mut id = IdArray::new();
            id.push(src_id.get(0).unwrap_or(0));
            r.current_id = id;
        }
    }
    let new_id = r.current_id.clone();
    let new_path = crate::app_state::active_provider_path(r);

    let insert_at = active + 1;
    r.tabs.insert(
        insert_at,
        crate::app_state::TabSnapshot::nav_only(new_id, new_path),
    );
    // Keep `tab_timelines` parallel to `tabs`. New tabs start with an empty
    // timeline — a fresh tab carries no history.
    r.tab_timelines
        .insert(insert_at, crate::app_state::Timeline::new());
    // Keep `tab_mru` parallel and consistent: existing indices at or past the
    // insertion point shift up by one, then the new tab becomes most-recent.
    for idx in r.tab_mru.iter_mut() {
        if *idx >= insert_at {
            *idx += 1;
        }
    }
    r.tab_mru.insert(0, insert_at);
    r.active_tab = insert_at;
    // A fresh tab starts at rest, on the list, whatever the source tab showed.
    r.restore_active_mode();
}

/// `g` (general mode): goto mode. A new tab on the list of programs, at the one you are
/// in, to search and walk to where the tab should be. The tab it is opened from, a
/// session running in it included, stays as it is.
pub fn handle_goto(r: &mut AppRenderer) {
    if !r.coordinate.is_general() || r.providers.is_empty() {
        return;
    }
    open_tab(r, NewTab::Programs);
    r.goto_return = Some(crate::app_state::GotoReturn {
        session_view_return_id: r.session_view_return_id.take(),
        session_view_parent_label: r.session_view_parent_label.take(),
        session_view_row_id: r.session_view_row_id.take(),
    });
    r.coordinate = Coordinate::Goto;
    r.search_in_manual = false;
    r.search_origin_id = r.current_id.clone();
    clear_goto_query(r);
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

fn clear_goto_query(r: &mut AppRenderer) {
    r.search_string.clear();
    r.cursor_position = 0;
    r.selection_anchor = None;
}

/// Whether the row goto mode is on has something inside to go into. A link does not: its
/// page would be loaded for it.
fn goto_can_enter(r: &AppRenderer) -> bool {
    let Some(id) = r.current_list_item_id() else {
        return false;
    };
    id.last()
        .and_then(|i| get_ffon_at_id(&r.ffon, &id)?.get(i))
        .is_some_and(|row| row.is_obj() && !tags::has_link(list::element_text(row)))
}

/// Enter in goto mode: the new tab is at rest inside the row, or on it when there is
/// nothing inside. Nothing happens when the search found no row.
pub fn handle_enter_goto(r: &mut AppRenderer) {
    let Some(id) = r.current_list_item_id() else {
        return;
    };
    let can_enter = goto_can_enter(r);
    r.current_id = id;
    let inside = can_enter && navigate_right_raw(r);
    clear_goto_query(r);
    r.goto_return = None;
    r.previous_coordinate = Coordinate::General;
    r.coordinate = rest_coordinate(r);
    // Why a folder could not be read, which building the list would clear.
    let error = std::mem::take(&mut r.error_message);
    list::create_list_current_layer(r);
    if r.error_message.is_empty() {
        r.error_message = error;
    }
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    let parent = inside
        .then(|| list::parent_line_text(r))
        .filter(|parent| !parent.is_empty())
        .map(|parent| format!("la, {parent}"));
    r.speak_mode_change(parent);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
    // The tab is saved from here on (`events::with_tab_sync`).
    let path = crate::app_state::active_provider_path(r);
    if let Some(slot) = r.tabs.get_mut(r.active_tab) {
        slot.current_id = r.current_id.clone();
        slot.provider_path = path;
    }
    // Only now, because Escape would have closed the new tab again.
    let closed = close_oldest_tabs(r);
    persist_tabs(r);
    tell_closed_tabs(r, &closed);
}

/// Escape in goto mode: close the tab it opened and go back to the one before it, which
/// is as it was. Nothing was started in the new tab, so there is nothing to confirm.
fn leave_goto(r: &mut AppRenderer) {
    clear_goto_query(r);
    // The tab `g` was pressed in is the one to the left, which this makes active.
    remove_tab(r, r.active_tab);
    let back = r.goto_return.take().unwrap_or_default();
    r.session_view_return_id = back.session_view_return_id;
    r.session_view_parent_label = back.session_view_parent_label;
    r.session_view_row_id = back.session_view_row_id;
    list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    r.scroll_offset = -1;
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.caret.reset(sdl_ticks());
    r.needs_redraw = true;
}

/// Whether any of the active tab's content providers (everything except the
/// trailing shared settings provider) is busy — e.g. a terminal running a
/// foreground command or a full-screen interactive program.
fn active_tab_busy(r: &AppRenderer) -> bool {
    if crate::file_jobs::busy(r, r.active_tab) {
        return true;
    }
    let n = r.providers.len();
    if n <= 1 {
        return false;
    }
    r.providers[..n - 1].iter().any(|p| p.is_busy())
}

/// Ctrl+Shift+T — close the active tab and tear down its providers (killing any
/// shell process). No-op when only one tab remains. Always asks first, busy or
/// not: a closed tab cannot be brought back with Ctrl+Z.
pub fn handle_tab_close(r: &mut AppRenderer) {
    // Goto mode's tab is not kept yet, so closing it is cancelling it.
    if r.coordinate == Coordinate::Goto {
        leave_goto(r);
        return;
    }
    if r.tabs.len() <= 1 || !settle_mode_for_tab_action(r) {
        return;
    }
    let active = r.active_tab;
    enter_confirm_close_tab(r, active);
}

/// Whether tab `idx` is busy. The active tab's content is live in
/// `r.providers`, any other tab's content is parked in its snapshot (which never
/// holds the shared settings provider).
fn tab_busy(r: &AppRenderer, idx: usize) -> bool {
    if idx == r.active_tab {
        return active_tab_busy(r);
    }
    crate::file_jobs::busy(r, idx)
        || r.tabs
            .get(idx)
            .is_some_and(|t| t.providers.iter().any(|p| p.is_busy()))
}

/// Enter the modal close-tab confirmation (`Coordinate::ConfirmCloseTab`) for
/// tab `idx`. Opened from the tab switcher, it remembers where the switcher
/// itself returns to, so leaving the prompt lands back in the switcher. The
/// prompt (shown and spoken) names the tab and says whether a running program
/// would be killed.
fn enter_confirm_close_tab(r: &mut AppRenderer, idx: usize) {
    r.pending_close_tab = Some(idx);
    r.pending_close_busy = tab_busy(r, idx);
    r.close_confirm_switcher_return =
        (r.coordinate == Coordinate::TabSwitcher).then_some(r.tab_overlay_return);
    r.tab_overlay_return = r.coordinate;
    r.coordinate = Coordinate::ConfirmCloseTab;
    list::create_list_current_layer(r);
    r.list_index = list::CONFIRM_CLOSE_KILL_INDEX; // default to the close button
    let prompt = list::confirm_close_tab_prompt(r);
    r.speak_mode_change(Some(prompt));
    r.needs_redraw = true;
}

/// Enter handler for `Coordinate::ConfirmCloseTab`: activate the highlighted
/// button. "Cancel" returns to the prior mode; "Close" tears the tab down.
pub fn handle_enter_confirm_close_tab(r: &mut AppRenderer) {
    if r.coordinate == Coordinate::Confirm {
        crate::trash::answer(r);
        return;
    }
    // [0]=Close tab (and kill process), [1]=Cancel
    if r.list_index == list::CONFIRM_CLOSE_KILL_INDEX {
        confirm_close_tab(r);
    } else {
        cancel_confirm_close_tab(r);
    }
}

/// Leave the close prompt without closing anything (Cancel button or Escape).
fn cancel_confirm_close_tab(r: &mut AppRenderer) {
    let target = r.pending_close_tab.take();
    r.coordinate = r.tab_overlay_return;
    if let Some(ret) = r.close_confirm_switcher_return.take() {
        r.tab_overlay_return = ret;
        refresh_tab_switcher(r, 1);
        if let Some(row) = target.and_then(|t| tab_switcher_row_of(r, t)) {
            r.list_index = row;
        }
    } else {
        list::create_list_current_layer(r);
        r.sync_list_index_from_current_id();
    }
    r.scroll_offset = 0;
    r.caret.reset(sdl_ticks());
    r.speak_mode_change(None);
    r.needs_redraw = true;
}

/// Close the tab the prompt was opened for ("Close" button).
fn confirm_close_tab(r: &mut AppRenderer) {
    let Some(idx) = r
        .pending_close_tab
        .filter(|&i| i < r.tabs.len() && r.tabs.len() > 1)
    else {
        cancel_confirm_close_tab(r);
        return;
    };
    r.pending_close_tab = None;
    r.coordinate = r.tab_overlay_return;
    match r.close_confirm_switcher_return.take() {
        Some(ret) => {
            r.tab_overlay_return = ret;
            refresh_tab_switcher(r, 1);
            let row = tab_switcher_row_of(r, idx).unwrap_or(1);
            close_tab_in_switcher(r, idx, row);
        }
        None => {
            remove_tab(r, idx);
            after_tab_change(r);
        }
    }
}

/// Remove tab `idx` and tear down its content providers (their Drop impls kill
/// shells). Closing the active tab swaps the neighbouring tab's parked providers
/// in. Callers refresh the list and announce.
fn remove_tab(r: &mut AppRenderer, idx: usize) {
    let was_active = idx == r.active_tab;
    if was_active {
        // Drop the active tab's live content providers — this fires each
        // provider's Drop impl, killing the terminal's child shell process. The
        // trailing shared settings provider stays in `r.providers`.
        let (content_providers, _content_ffon) = r.detach_content();
        drop(content_providers);
    }
    // An inactive tab's parked providers are dropped along with its snapshot.
    r.tabs.remove(idx);
    r.tab_timelines.remove(idx);
    if r.active_tab > idx || (was_active && r.active_tab > 0) {
        r.active_tab -= 1;
    }

    // Keep `tab_mru` parallel: drop the closed index and shift indices past it
    // down by one.
    r.tab_mru.retain(|&x| x != idx);
    for i in r.tab_mru.iter_mut() {
        if *i > idx {
            *i -= 1;
        }
    }

    if was_active {
        // Make the new active tab most-recent and swap its parked content into
        // the live working set.
        r.touch_mru(r.active_tab);
        let a = r.active_tab;
        let np = std::mem::take(&mut r.tabs[a].providers);
        let nf = std::mem::take(&mut r.tabs[a].ffon);
        r.attach_content(np, nf);
        r.current_id = r.tabs[a].current_id.clone();
        r.sync_list_index_from_current_id();
        r.restore_shared_path();
        // The neighbour comes back in its own mode. When the tab switcher stays
        // open over it, that mode becomes what the switcher returns to.
        let overlay = r.coordinate;
        r.restore_active_mode();
        if overlay == Coordinate::TabSwitcher {
            r.tab_overlay_return = r.coordinate;
            r.coordinate = overlay;
        }
    }
}

/// Bring the current mode to rest before a tab action (switch, new, close), so
/// the tab being left is parked in a mode it can come back to. Returns `false`
/// when it cannot, and the caller then does nothing.
///
/// - The General family and a dashboard are already at rest. The tab overlays
///   are the tab action's own modes.
/// - An edit (Insert, Normal, Visual, the in-field search) is committed, the way
///   Enter commits it, unless committing would send something (see
///   [`commit_would_send`]). Then the key is ignored and the edit stays open.
/// - Every other mode (searches, scroll, command palette, meta, timeline) runs
///   its own Escape, so each keeps exactly one way out.
pub fn settle_mode_for_tab_action(r: &mut AppRenderer) -> bool {
    // A list opened from a field goes back to it first, and the field is then committed.
    let editing = r.field_stash.is_some()
        || matches!(
            r.coordinate.base(),
            Coordinate::Insert | Coordinate::Normal | Coordinate::Visual | Coordinate::InputSearch
        );
    if editing && commit_would_send(r) {
        return false;
    }
    // A row's big view is not the tab's dashboard, so it does not travel with it.
    if r.element_image_view {
        handle_dashboard_leave(r);
    }
    // Normal and Visual step down to Insert and InputSearch back up to it before
    // the commit, so a few rounds are needed. The bound only guards against a
    // mode whose Escape leads nowhere.
    if r.coordinate == Coordinate::Confirm {
        crate::trash::cancel(r);
    }
    for _ in 0..4 {
        match r.coordinate.base() {
            Coordinate::General
            | Coordinate::Dashboard
            | Coordinate::TabSwitcher
            | Coordinate::ConfirmCloseTab => return true,
            Coordinate::Insert => handle_enter_insert(r),
            _ => {
                crate::shortcuts::dispatch_key(
                    r,
                    Some(sdl3::keyboard::Keycode::Escape),
                    sdl3::keyboard::Mod::NOMOD,
                );
            }
        }
    }
    matches!(
        r.coordinate.base(),
        Coordinate::General | Coordinate::Dashboard
    )
}

/// Whether committing the open edit would send or run something rather than
/// store it: a terminal or claude prompt runs, and the chat client sends a
/// message or executes a pending command. Ordinary fields just store.
fn commit_would_send(r: &AppRenderer) -> bool {
    use sicompass_sdk::ffon::{FfonElement, get_ffon_at_id};
    if crate::provider::get_active_provider_ref(r).is_some_and(|p| p.name() == "chatclient") {
        return true;
    }
    let elem = r
        .insert_session
        .as_ref()
        .map(|s| s.original_element.clone())
        .or_else(|| {
            let arr = get_ffon_at_id(&r.ffon, &r.current_id)?;
            arr.get(r.current_id.last()?).cloned()
        });
    match elem {
        Some(FfonElement::Str(text)) => cursor_on_live_input_slot(r, &text, false),
        Some(FfonElement::Obj(o)) => cursor_on_live_input_slot(r, &o.key, true),
        None => false,
    }
}

/// Open the `Coordinate::TabSwitcher` overlay, building the MRU-ordered list and
/// placing the highlight on `start_index` (clamped). Shared by both the sticky
/// `t` entry and the held Ctrl+Tab entry. Announces the mode plus the
/// highlighted tab (mirrors `handle_colon`).
fn open_tab_switcher(r: &mut AppRenderer, held: bool, start_index: usize) {
    r.tab_overlay_return = r.coordinate;
    r.coordinate = Coordinate::TabSwitcher;
    r.tab_switcher_held = held;
    // Fresh, unfiltered search each time the overlay opens.
    r.input_buffer.clear();
    r.cursor_position = 0;
    r.fuzzy_match_positions.clear();
    list::create_list_current_layer(r);
    let max = r.total_list.len().saturating_sub(1);
    r.list_index = start_index.min(max);
    let ctx = r
        .current_list_item()
        .map(|it| crate::accesskit_sdl::label_to_speech(&it.label));
    r.speak_mode_change(ctx);
    r.needs_redraw = true;
}

/// `t` (general mode) — open the sticky MRU tab switcher. Row 0 is the new-tab
/// button, so the highlight starts on row 1, the current tab (`tab_mru[0]`).
/// Enter confirms, Escape cancels. Works with a single tab too.
pub fn handle_t_tab_switcher(r: &mut AppRenderer) {
    if !r.coordinate.is_general() && r.coordinate != Coordinate::Dashboard {
        return;
    }
    open_tab_switcher(r, false, 1);
}

/// Ctrl+Tab — open the held switcher (if not already open) and move the
/// highlight down one (wrapping). Releasing Ctrl commits (see
/// `handle_tab_switcher_commit`).
pub fn handle_ctrl_tab(r: &mut AppRenderer) {
    if r.tabs.len() < 2 {
        return;
    }
    if r.coordinate != Coordinate::TabSwitcher {
        // Settling goto mode closes its tab.
        if !settle_mode_for_tab_action(r) || r.tabs.len() < 2 {
            return;
        }
        // Row 0 is the new-tab button and row 1 the current tab.
        open_tab_switcher(r, true, 2);
        return;
    }
    let len = r.active_list_len();
    if len == 0 {
        return;
    }
    r.list_index = (r.list_index + 1) % len;
    skip_new_tab_row_when_held(r, true);
    r.speak_current_element();
    r.needs_redraw = true;
}

/// Ctrl+Shift+Tab — open the held switcher (if not already open) and move the
/// highlight up one (wrapping). Opening highlights the last (least-recently-used)
/// tab, i.e. one step up from the active tab with wraparound.
pub fn handle_ctrl_shift_tab(r: &mut AppRenderer) {
    if r.tabs.len() < 2 {
        return;
    }
    if r.coordinate != Coordinate::TabSwitcher {
        if !settle_mode_for_tab_action(r) || r.tabs.len() < 2 {
            return;
        }
        // `usize::MAX` clamps to the last item in `open_tab_switcher`.
        open_tab_switcher(r, true, usize::MAX);
        return;
    }
    let len = r.active_list_len();
    if len == 0 {
        return;
    }
    r.list_index = (r.list_index + len - 1) % len;
    skip_new_tab_row_when_held(r, false);
    r.speak_current_element();
    r.needs_redraw = true;
}

/// Commit the highlighted tab in the switcher and leave the overlay. Switches
/// (and refreshes MRU) only if the highlighted tab differs from the active one.
fn confirm_tab_switcher(r: &mut AppRenderer) {
    // `current_list_item` honours the active filter (`filtered_list_indices`),
    // so the right tab is picked even when a search query is narrowing the list.
    // The leading new-tab row is the only row without a tab index in its id.
    let (new_tab, target) = match r.current_list_item() {
        Some(it) => (it.id.last().is_none(), it.id.last()),
        None => (false, None),
    };
    r.coordinate = r.tab_overlay_return;
    r.tab_switcher_held = false;
    r.input_buffer.clear();
    r.cursor_position = 0;
    if new_tab {
        handle_tab_new(r);
        return;
    }
    match target {
        Some(t) if t != r.active_tab && t < r.tabs.len() => {
            r.switch_to_tab(t);
            r.touch_mru(t);
            after_tab_change(r);
        }
        _ => {
            list::create_list_current_layer(r);
            r.sync_list_index_from_current_id();
            r.needs_redraw = true;
        }
    }
}

/// Held Ctrl+Tab / Ctrl+Shift+Tab cycling steps over the new-tab row, so
/// releasing Ctrl never opens a tab by accident. The sticky `t` palette (and
/// the arrow keys) can still reach it.
fn skip_new_tab_row_when_held(r: &mut AppRenderer, forward: bool) {
    let len = r.active_list_len();
    if !r.tab_switcher_held || len < 2 {
        return;
    }
    if r.current_list_item()
        .is_some_and(|it| it.id.last().is_none())
    {
        r.list_index = if forward {
            (r.list_index + 1) % len
        } else {
            (r.list_index + len - 1) % len
        };
    }
}

/// The tab index behind the highlighted switcher row. `None` for the new-tab
/// row (its id is empty) and for an empty list.
fn tab_switcher_target(r: &AppRenderer) -> Option<usize> {
    r.current_list_item().and_then(|it| it.id.last())
}

/// The visible (filter-aware) switcher row that shows tab `tab`.
fn tab_switcher_row_of(r: &AppRenderer, tab: usize) -> Option<usize> {
    let shows = |raw: usize| r.total_list.get(raw).and_then(|it| it.id.last()) == Some(tab);
    if r.filtered_list_indices.is_empty() {
        (0..r.total_list.len()).find(|&i| shows(i))
    } else {
        r.filtered_list_indices.iter().position(|&raw| shows(raw))
    }
}

/// Rebuild the switcher rows, re-applying any typed query, and put the
/// highlight on `row` (clamped).
fn refresh_tab_switcher(r: &mut AppRenderer, row: usize) {
    list::create_list_current_layer(r);
    if !r.input_buffer.is_empty() {
        let filter = r.input_buffer.clone();
        list::populate_list_current_layer(r, &filter);
    }
    r.list_index = row.min(r.active_list_len().saturating_sub(1));
}

/// Delete / Ctrl+D (in `Coordinate::TabSwitcher`) — close the highlighted tab,
/// active or not, and stay in the switcher. A busy tab asks first. No-op on the
/// new-tab row and when only one tab remains.
pub fn handle_tab_switcher_delete(r: &mut AppRenderer) {
    if r.tabs.len() <= 1 {
        return;
    }
    let Some(idx) = tab_switcher_target(r).filter(|&i| i < r.tabs.len()) else {
        return;
    };
    if tab_busy(r, idx) {
        enter_confirm_close_tab(r, idx);
        return;
    }
    let row = r.list_index;
    close_tab_in_switcher(r, idx, row);
}

/// Close tab `idx` while the switcher stays open. The highlight stays on `row`,
/// which now shows the next tab down (or the last one).
fn close_tab_in_switcher(r: &mut AppRenderer, idx: usize, row: usize) {
    remove_tab(r, idx);
    refresh_tab_switcher(r, row);
    persist_tabs(r);
    r.speak_current_element();
    r.needs_redraw = true;
}

/// Enter (in `Coordinate::TabSwitcher`) — confirm the highlighted tab.
pub fn handle_enter_tab_switcher(r: &mut AppRenderer) {
    confirm_tab_switcher(r);
}

/// Ctrl release while the held switcher is open — commit the highlighted tab.
/// No-op for the sticky `t` palette (which commits on Enter instead).
pub fn handle_tab_switcher_commit(r: &mut AppRenderer) {
    if r.coordinate == Coordinate::TabSwitcher && r.tab_switcher_held {
        confirm_tab_switcher(r);
    }
}

fn handle_tab_select_n(r: &mut AppRenderer, n: usize) {
    // Goto mode's tab closes first, so the numbers are those of the tabs before it.
    if r.coordinate == Coordinate::Goto {
        leave_goto(r);
    }
    if n >= r.tabs.len() || n == r.active_tab || !settle_mode_for_tab_action(r) {
        return;
    }
    r.switch_to_tab(n);
    r.touch_mru(n);
    after_tab_change(r);
}

pub fn handle_tab_select_1(r: &mut AppRenderer) {
    handle_tab_select_n(r, 0);
}
pub fn handle_tab_select_2(r: &mut AppRenderer) {
    handle_tab_select_n(r, 1);
}
pub fn handle_tab_select_3(r: &mut AppRenderer) {
    handle_tab_select_n(r, 2);
}
pub fn handle_tab_select_4(r: &mut AppRenderer) {
    handle_tab_select_n(r, 3);
}
pub fn handle_tab_select_5(r: &mut AppRenderer) {
    handle_tab_select_n(r, 4);
}
pub fn handle_tab_select_6(r: &mut AppRenderer) {
    handle_tab_select_n(r, 5);
}
pub fn handle_tab_select_7(r: &mut AppRenderer) {
    handle_tab_select_n(r, 6);
}
pub fn handle_tab_select_8(r: &mut AppRenderer) {
    handle_tab_select_n(r, 7);
}
pub fn handle_tab_select_9(r: &mut AppRenderer) {
    handle_tab_select_n(r, 8);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::AppRenderer;
    use crate::scroll_fill::{SCROLL_PREFETCH_MAX_DEPTH, SCROLL_PREFETCH_MAX_ELEMENTS};
    use sicompass_sdk::ffon::{FfonElement, IdArray};

    // ---- where Enter on a Ctrl+F result goes ----------------------------------

    /// A path in the app splits on `/` only: a `\` there is part of a name.
    #[test]
    fn a_nav_path_splits_at_its_last_slash() {
        assert_eq!(split_nav_path("/a/b/c.txt"), ("/a/b", "c.txt"));
        assert_eq!(split_nav_path("/c.txt"), ("/", "c.txt"));
        assert_eq!(split_nav_path("/notes/a\\b"), ("/notes", "a\\b"));
        assert_eq!(split_nav_path("c.txt"), ("", "c.txt"));
    }

    /// The file browser's results on Windows are native paths, which
    /// `navigate_to_path` jumps to: split at the last `\` or `/`, and keep a
    /// drive's own `\`.
    #[cfg(windows)]
    #[test]
    fn a_windows_path_splits_at_its_last_separator() {
        assert_eq!(
            split_nav_path(r"C:\Users\x\deep.txt"),
            (r"C:\Users\x", "deep.txt")
        );
        assert_eq!(
            split_nav_path("C:/Users/x/deep.txt"),
            ("C:/Users/x", "deep.txt")
        );
        assert_eq!(split_nav_path(r"C:\x.txt"), (r"C:\", "x.txt"));
        assert_eq!(
            split_nav_path(r"\\server\share\x.txt"),
            (r"\\server\share", "x.txt")
        );
    }

    // ---- asset links and asset images ---------------------------------------
    //
    // The registry is process-global, so each test registers under its own
    // provider id.

    #[test]
    fn an_asset_link_resolves_json_to_elements() {
        sicompass_sdk::assets::register_bytes(
            "__link_json",
            "doc.json",
            br#"[{"section": ["leaf"]}]"#,
        );
        let elems = resolve_link_to_elements("asset:__link_json/doc.json");
        assert_eq!(elems.len(), 1);
        assert_eq!(elems[0].as_obj().map(|o| o.key.as_str()), Some("section"));
    }

    #[test]
    fn an_asset_link_resolves_a_binary_ffon_blob() {
        // A `.ffon` name selects the binary codec, matching the on-disk branch.
        let blob = sicompass_sdk::ffon::serialize_binary(&[FfonElement::new_str("from blob")]);
        let leaked: &'static [u8] = Box::leak(blob.into_boxed_slice());
        sicompass_sdk::assets::register_bytes("__link_blob", "doc.ffon", leaked);
        let elems = resolve_link_to_elements("asset:__link_blob/doc.ffon");
        assert_eq!(elems, vec![FfonElement::new_str("from blob")]);
    }

    #[test]
    fn an_unresolvable_asset_link_is_empty_not_a_panic() {
        // Same outcome as a missing file: `handle_right` sees no children and stays
        // where it is.
        assert!(resolve_link_to_elements("asset:__link_missing/nope.json").is_empty());
    }

    /// A page a browser plugin rendered lands under the link still waiting
    /// for it, and the cursor standing on "Loading…" lands on its first row.
    /// A link that is no longer waiting keeps what it has. One test, because
    /// the rendered-page queue is global.
    #[test]
    fn a_rendered_page_replaces_the_loading_row_under_its_link() {
        let url = "https://render.example/page";
        let waiting = |key: &str| {
            let mut o = FfonElement::new_obj(key);
            o.as_obj_mut()
                .unwrap()
                .push(FfonElement::new_str(LINK_LOADING.to_owned()));
            o
        };
        let mut root = FfonElement::new_obj("notes");
        root.as_obj_mut()
            .unwrap()
            .push(waiting(&format!("<link>{url}</link>the page")));
        let mut done = FfonElement::new_obj(format!("<link>{url}</link>read already"));
        done.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("old text".to_owned()));
        root.as_obj_mut().unwrap().push(done);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id.push(0);
            id
        };

        sicompass_sdk::url_fetcher::deliver_render(
            url,
            vec![
                FfonElement::new_str("Heading".to_owned()),
                FfonElement::new_str("Body".to_owned()),
            ],
        );
        assert!(apply_rendered_pages(&mut r), "the cursor's level changed");

        let children = |i: usize| -> Vec<String> {
            r.ffon[0].as_obj().unwrap().children[i]
                .as_obj()
                .unwrap()
                .children
                .iter()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        };
        assert_eq!(children(0), ["Heading", "Body"]);
        assert_eq!(children(1), ["old text"], "not waiting, not touched");
        assert_eq!(r.current_id.last(), Some(0));
        assert!(!apply_rendered_pages(&mut r), "nothing more arrived");
    }

    #[test]
    fn an_asset_link_that_is_not_utf8_is_empty() {
        sicompass_sdk::assets::register_bytes("__link_binary", "doc.json", &[0xff, 0xfe]);
        assert!(resolve_link_to_elements("asset:__link_binary/doc.json").is_empty());
    }

    #[test]
    fn load_clipboard_image_reads_a_registered_asset() {
        let img = ::image::DynamicImage::new_rgba8(1, 1);
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, ::image::ImageFormat::Png).unwrap();
        let leaked: &'static [u8] = Box::leak(png.into_inner().into_boxed_slice());
        sicompass_sdk::assets::register_bytes("__clip_image", "tiny.png", leaked);

        let decoded = load_clipboard_image("asset:__clip_image/tiny.png").expect("should decode");
        assert_eq!((decoded.width(), decoded.height()), (1, 1));
        assert!(load_clipboard_image("asset:__clip_image/missing.png").is_err());
    }

    fn make_renderer() -> AppRenderer {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item 0"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item 1"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item 2"));

        let mut section = FfonElement::new_obj("section");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("child 0"));
        root.as_obj_mut().unwrap().push(section);

        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn up_moves_index() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 1;
        r.sync_current_id_from_list();
        handle_up(&mut r);
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn up_clamps_at_zero() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_up(&mut r);
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn down_moves_index() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_down(&mut r);
        assert_eq!(r.list_index, 1);
    }

    #[test]
    fn down_clamps_at_end() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        let last = r.active_list_len() - 1;
        r.list_index = last;
        handle_down(&mut r);
        assert_eq!(r.list_index, last);
    }

    #[test]
    fn right_navigates_into_section() {
        let mut r = make_renderer();
        // Select "section" (index 3)
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        assert_eq!(r.current_id.depth(), 3);
        assert_eq!(r.total_list.len(), 1); // "child 0"
    }

    /// The parent line is not in the accessibility tree, so entering a list has
    /// to say what it belongs to.
    #[test]
    fn entering_a_list_speaks_the_back_arrow() {
        let mut r = make_renderer();
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("la, section"));
    }

    #[test]
    fn leaving_a_list_speaks_the_back_arrow_of_the_one_it_lands_in() {
        let mut r = make_renderer();
        let root_name = match &r.ffon[0] {
            FfonElement::Obj(o) => sicompass_sdk::tags::strip_display(&o.key),
            FfonElement::Str(_) => unreachable!(),
        };
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        handle_left(&mut r);
        assert_eq!(announced_text(&r), Some(format!("la, {root_name}")));
    }

    /// At the top level there is nothing to go back to, so no arrow and no word.
    #[test]
    fn the_top_level_has_no_back_arrow() {
        let mut r = make_renderer();
        assert!(left_leaves_this_list(&r), "inside a provider");
        r.current_id.pop();
        assert!(!left_leaves_this_list(&r), "at the root");
    }

    /// A launcher's Left stops at its one provider, so the arrow must not promise
    /// more.
    #[test]
    fn a_launcher_shows_no_back_arrow_at_its_floor() {
        let mut r = make_renderer();
        r.launcher_mode = true;
        assert!(!left_leaves_this_list(&r));
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        assert!(left_leaves_this_list(&r));
    }

    #[test]
    fn right_on_leaf_does_nothing() {
        let mut r = make_renderer();
        r.list_index = 0; // "item 0" — a leaf
        r.sync_current_id_from_list();
        let old_depth = r.current_id.depth();
        handle_right(&mut r);
        assert_eq!(r.current_id.depth(), old_depth);
    }

    #[test]
    fn left_goes_back() {
        let mut r = make_renderer();
        // Navigate into section
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        assert_eq!(r.current_id.depth(), 3);
        handle_left(&mut r);
        assert_eq!(r.current_id.depth(), 2);
    }

    #[test]
    fn left_at_depth1_does_nothing() {
        let mut r = AppRenderer::new();
        r.ffon = vec![FfonElement::new_obj("p")];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        handle_left(&mut r);
        assert_eq!(r.current_id.depth(), 1);
    }

    #[test]
    fn left_resets_scroll_offset() {
        // Stale scroll_offset from a deeper level must be cleared on Left so
        // the parent list renders from the top rather than a truncated slice.
        let mut r = make_renderer();
        r.list_index = 3; // "section"
        r.sync_current_id_from_list();
        handle_right(&mut r); // enter "section" → depth 3
        r.scroll_offset = 99; // simulate stale scroll from deep navigation
        handle_left(&mut r); // go back → depth 2
        assert_eq!(r.scroll_offset, 0, "scroll_offset must be reset on Left");
    }

    #[test]
    fn escape_from_search_clears_and_returns() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "query".to_owned();
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.search_string.is_empty());
    }

    #[test]
    fn handle_input_in_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        handle_input(&mut r, "item");
        assert_eq!(r.search_string, "item");
    }

    #[test]
    fn handle_input_basic_insert() {
        let mut r = make_input_renderer("");
        r.cursor_position = 0;
        handle_input(&mut r, "abc");
        assert_eq!(r.input_buffer, "abc");
        assert_eq!(r.cursor_position, 3);
    }

    #[test]
    fn handle_input_insert_at_cursor() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 2;
        handle_input(&mut r, "X");
        assert_eq!(r.input_buffer, "heXllo");
        assert_eq!(r.cursor_position, 3);
    }

    #[test]
    fn handle_input_ignores_colon_in_empty_command_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Command;
        r.input_buffer.clear();
        r.cursor_position = 0;
        handle_input(&mut r, ":");
        assert_eq!(r.input_buffer, "");
    }

    #[test]
    fn handle_input_allows_colon_in_non_empty_command() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Command;
        handle_input(&mut r, "a");
        handle_input(&mut r, ":");
        assert_eq!(r.input_buffer, "a:");
    }

    #[test]
    fn handle_input_sets_needs_redraw() {
        let mut r = make_input_renderer("");
        r.cursor_position = 0;
        handle_input(&mut r, "x");
        assert!(r.needs_redraw);
    }

    #[test]
    fn handle_input_resets_caret() {
        let mut r = make_input_renderer("");
        r.cursor_position = 0;
        r.caret.visible = false;
        handle_input(&mut r, "x");
        assert!(r.caret.visible);
    }

    #[test]
    fn handle_input_noop_in_general() {
        let mut r = make_renderer();
        // General is not a text-edit mode — input is ignored
        handle_input(&mut r, "abc");
        assert_eq!(r.input_buffer, "");
    }

    #[test]
    fn handle_backspace_in_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "abc".to_owned();
        r.cursor_position = 3; // cursor at end, as set by handle_input
        handle_backspace(&mut r);
        assert_eq!(r.search_string, "ab");
        assert_eq!(r.cursor_position, 2);
    }

    // -----------------------------------------------------------------------
    // Input buffer helpers
    // -----------------------------------------------------------------------

    fn make_input_renderer(text: &str) -> AppRenderer {
        let mut r = AppRenderer::new();
        r.input_buffer = text.to_string();
        r.cursor_position = 0;
        r.selection_anchor = None;
        r.coordinate = Coordinate::Insert;
        r
    }

    // has_selection
    #[test]
    fn has_selection_no_anchor() {
        let r = make_input_renderer("hello");
        assert!(!has_selection(&r));
    }

    #[test]
    fn has_selection_anchor_equals_cursor() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        r.selection_anchor = Some(3);
        assert!(!has_selection(&r));
    }

    #[test]
    fn has_selection_forward() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(1);
        r.cursor_position = 4;
        assert!(has_selection(&r));
    }

    #[test]
    fn has_selection_reverse() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(4);
        r.cursor_position = 1;
        assert!(has_selection(&r));
    }

    // clear_selection
    #[test]
    fn clear_selection_resets_anchor() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(3);
        clear_selection(&mut r);
        assert_eq!(r.selection_anchor, None);
    }

    // Up/Down in insert mode

    /// A renderer whose field the view has drawn wrapped as `"one two"` /
    /// `"three"`, with the first line pushed right by a 4-column prefix.
    fn make_wrapped_renderer() -> AppRenderer {
        use sicompass_sdk::input::InputLine;
        let mut r = make_input_renderer("one two three");
        r.insert_lines = vec![
            InputLine {
                start: 0,
                end: 7,
                indent_cols: 4,
            },
            InputLine {
                start: 8,
                end: 13,
                indent_cols: 0,
            },
        ];
        r.insert_lines_text = r.input_buffer.clone();
        r
    }

    #[test]
    fn down_follows_the_wrapped_lines_the_view_drew() {
        let mut r = make_wrapped_renderer();
        // "one t|wo" is column 4 + 5 = 9, past the end of "three".
        r.cursor_position = 5;
        handle_down_insert(&mut r);
        assert_eq!(r.cursor_position, 13);
        r.cursor_position = 0; // column 4 lands at "thre|e"
        handle_down_insert(&mut r);
        assert_eq!(r.cursor_position, 12);
    }

    #[test]
    fn home_and_end_go_to_the_sides_of_the_wrapped_line() {
        let mut r = make_wrapped_renderer(); // "one two" / "three"
        r.cursor_position = 10;
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 8);
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 8, "and stay there");
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 13);
        r.cursor_position = 3;
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 7);
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 7);
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 0);
        handle_ctrl_end(&mut r);
        assert_eq!(r.cursor_position, 13, "Ctrl+End is the whole text");
    }

    #[test]
    fn shift_home_and_end_select_to_the_sides_of_the_wrapped_line() {
        let mut r = make_wrapped_renderer();
        r.cursor_position = 10;
        handle_shift_home(&mut r);
        assert_eq!(selection_range(&r), Some((8, 10)));
        clear_selection(&mut r);
        r.cursor_position = 3;
        handle_shift_end(&mut r);
        assert_eq!(selection_range(&r), Some((3, 7)));
    }

    /// A word longer than the line goes on right where the line stops: the place after
    /// its last letter there is on the next line, so End stops before it.
    #[test]
    fn end_stays_on_the_line_of_a_word_that_is_broken_over_two() {
        use sicompass_sdk::input::InputLine;
        let mut r = make_input_renderer("abécdefg");
        let line = |start, end| InputLine {
            start,
            end,
            indent_cols: 0,
        };
        r.insert_lines = vec![line(0, 4), line(4, 9)]; // "abé" / "cdefg"
        r.insert_lines_text = r.input_buffer.clone();
        r.cursor_position = 1;
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 2);
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 2, "and does not walk down");
        r.cursor_position = 6;
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 4);
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 9);
    }

    #[test]
    fn home_and_end_fall_back_to_newlines_on_a_stale_layout() {
        let mut r = make_wrapped_renderer();
        r.input_buffer.push_str("\nfour");
        r.cursor_position = 10;
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 0);
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 13);
    }

    #[test]
    fn up_keeps_its_column_across_a_run_of_presses() {
        let mut r = make_input_renderer("abcdef\nx\nabcdef");
        r.cursor_position = 9 + 4;
        handle_up_insert(&mut r);
        assert_eq!(r.cursor_position, 8, "end of the short line");
        handle_up_insert(&mut r);
        assert_eq!(r.cursor_position, 4, "back at the column it started from");
    }

    #[test]
    fn up_on_the_first_line_goes_to_the_start_and_down_on_the_last_to_the_end() {
        let mut r = make_wrapped_renderer();
        r.cursor_position = 3;
        handle_up_insert(&mut r);
        assert_eq!(r.cursor_position, 0);
        r.cursor_position = 10;
        handle_down_insert(&mut r);
        assert_eq!(r.cursor_position, 13);
    }

    #[test]
    fn a_stale_layout_falls_back_to_newlines() {
        let mut r = make_wrapped_renderer();
        // Typed since the last frame: the cached wrap no longer describes it.
        r.input_buffer.push_str("\nfour");
        r.cursor_position = r.input_buffer.len();
        handle_up_insert(&mut r);
        assert_eq!(r.cursor_position, 4, "column 4 of the one hard line above");
    }

    #[test]
    fn shift_down_extends_the_selection_along_wrapped_lines() {
        let mut r = make_wrapped_renderer();
        r.cursor_position = 0;
        handle_shift_down_insert(&mut r);
        assert_eq!(selection_range(&r), Some((0, 12)));
        handle_shift_down_insert(&mut r);
        assert_eq!(selection_range(&r), Some((0, 13)));
        handle_down_insert(&mut r);
        assert!(!has_selection(&r), "a plain Down drops the selection");
    }

    // selection_range
    #[test]
    fn selection_range_forward() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(1);
        r.cursor_position = 4;
        assert_eq!(selection_range(&r), Some((1, 4)));
    }

    #[test]
    fn selection_range_backward() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(4);
        r.cursor_position = 1;
        assert_eq!(selection_range(&r), Some((1, 4)));
    }

    // delete_selection
    #[test]
    fn delete_selection_no_selection() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        delete_selection(&mut r);
        assert_eq!(r.input_buffer, "hello");
        assert_eq!(r.cursor_position, 3);
    }

    #[test]
    fn delete_selection_middle() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(1);
        r.cursor_position = 4;
        delete_selection(&mut r);
        assert_eq!(r.input_buffer, "ho");
        assert_eq!(r.cursor_position, 1);
        assert_eq!(r.selection_anchor, None);
    }

    #[test]
    fn delete_selection_reverse() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(4);
        r.cursor_position = 1;
        delete_selection(&mut r);
        assert_eq!(r.input_buffer, "ho");
        assert_eq!(r.cursor_position, 1);
    }

    #[test]
    fn delete_selection_entire_string() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(0);
        r.cursor_position = 5;
        delete_selection(&mut r);
        assert_eq!(r.input_buffer, "");
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn delete_selection_single_char() {
        let mut r = make_input_renderer("hello");
        r.selection_anchor = Some(2);
        r.cursor_position = 3;
        delete_selection(&mut r);
        assert_eq!(r.input_buffer, "helo");
        assert_eq!(r.input_buffer.len(), 4);
    }

    #[test]
    fn delete_selection_in_simple_search_modifies_search_string_not_input_buffer() {
        // In SimpleSearch, delete_selection must mutate search_string, not input_buffer.
        // This was the root cause of the Ctrl+X/C panic and paste-target bug.
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "hello".to_string();
        r.input_buffer = "unrelated".to_string();
        r.selection_anchor = Some(1);
        r.cursor_position = 4;
        delete_selection(&mut r);
        assert_eq!(
            r.search_string, "ho",
            "search_string should have selection removed"
        );
        assert_eq!(
            r.input_buffer, "unrelated",
            "input_buffer must not be modified"
        );
        assert_eq!(r.cursor_position, 1);
        assert_eq!(r.selection_anchor, None);
    }

    #[test]
    fn active_text_buf_returns_search_string_in_simple_search() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "query".to_string();
        r.input_buffer = "other".to_string();
        // shift_left must move within search_string, not panic on input_buffer
        r.cursor_position = 3;
        handle_shift_left(&mut r);
        assert_eq!(r.cursor_position, 2);
        assert_eq!(r.selection_anchor, Some(3));
    }

    // -----------------------------------------------------------------------
    // Shift selection handlers
    // -----------------------------------------------------------------------

    #[test]
    fn shift_left_starts_selection() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        handle_shift_left(&mut r);
        assert_eq!(r.selection_anchor, Some(3));
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn shift_left_extends_selection() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        handle_shift_left(&mut r);
        handle_shift_left(&mut r);
        assert_eq!(r.selection_anchor, Some(3));
        assert_eq!(r.cursor_position, 1);
    }

    #[test]
    fn shift_left_at_start_noop() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 0;
        handle_shift_left(&mut r);
        assert_eq!(r.selection_anchor, None);
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn shift_left_utf8() {
        // "Aé" = A(1) + é(2) = 3 bytes
        let mut r = make_input_renderer("A\u{00E9}"); // é is 2 UTF-8 bytes
        r.cursor_position = 3; // end
        handle_shift_left(&mut r);
        assert_eq!(r.selection_anchor, Some(3));
        assert_eq!(r.cursor_position, 1); // start of é
    }

    #[test]
    fn shift_right_starts_selection() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 1;
        handle_shift_right(&mut r);
        assert_eq!(r.selection_anchor, Some(1));
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn shift_right_at_end_noop() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 5;
        handle_shift_right(&mut r);
        assert_eq!(r.selection_anchor, None);
        assert_eq!(r.cursor_position, 5);
    }

    #[test]
    fn shift_right_utf8() {
        // "éB" = é(2) + B(1) = 3 bytes
        let mut r = make_input_renderer("\u{00E9}B"); // é is 2 UTF-8 bytes
        r.cursor_position = 0;
        handle_shift_right(&mut r);
        assert_eq!(r.selection_anchor, Some(0));
        assert_eq!(r.cursor_position, 2); // past é
    }

    #[test]
    fn shift_home_from_middle() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        handle_shift_home(&mut r);
        assert_eq!(r.selection_anchor, Some(3));
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn shift_home_preserves_existing_anchor() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        r.selection_anchor = Some(4);
        handle_shift_home(&mut r);
        assert_eq!(r.selection_anchor, Some(4));
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn shift_end_from_middle() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 2;
        handle_shift_end(&mut r);
        assert_eq!(r.selection_anchor, Some(2));
        assert_eq!(r.cursor_position, 5);
    }

    #[test]
    fn select_all_selects_everything() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 2;
        handle_select_all(&mut r);
        assert_eq!(r.selection_anchor, Some(0));
        assert_eq!(r.cursor_position, 5);
    }

    #[test]
    fn select_all_empty_buffer_noop() {
        let mut r = make_input_renderer("");
        handle_select_all(&mut r);
        assert_eq!(r.selection_anchor, None);
        assert_eq!(r.cursor_position, 0);
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_home / handle_ctrl_end
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_home_jumps_to_first() {
        let mut r = make_renderer();
        r.list_index = 3;
        handle_ctrl_home(&mut r);
        assert_eq!(r.list_index, 0);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_end_jumps_to_last() {
        let mut r = make_renderer();
        r.list_index = 0;
        handle_ctrl_end(&mut r);
        let last = r.active_list_len() - 1;
        assert_eq!(r.list_index, last);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_end_empty_list_no_change() {
        let mut r = AppRenderer::new();
        r.ffon = vec![FfonElement::new_obj("p")];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        // Empty: no children pushed
        r.list_index = 0;
        handle_ctrl_end(&mut r);
        // Empty list — list_index stays at 0
        assert_eq!(r.list_index, 0);
    }

    // -----------------------------------------------------------------------
    // handle_delete
    // -----------------------------------------------------------------------

    #[test]
    fn delete_sets_needs_redraw() {
        let mut r = make_renderer();
        r.needs_redraw = false;
        handle_delete(&mut r, History::None);
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_colon
    // -----------------------------------------------------------------------

    #[test]
    fn colon_enters_command_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::Command);
        assert_eq!(r.previous_coordinate, Coordinate::General);
    }

    #[test]
    fn colon_clears_input_buffer() {
        let mut r = make_renderer();
        r.input_buffer = "hello".to_string();
        r.cursor_position = 3;
        handle_colon(&mut r);
        assert!(r.input_buffer.is_empty());
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn colon_resets_command_phase_to_none() {
        let mut r = make_renderer();
        r.current_command = CommandPhase::Provider;
        handle_colon(&mut r);
        assert_eq!(r.current_command, CommandPhase::None);
    }

    // -----------------------------------------------------------------------
    // Terminal `:` / Escape view swap
    // -----------------------------------------------------------------------

    /// Stands in for the terminal provider: two views, and `commands()` offers
    /// exactly the transition that is available — the contract the app reads to
    /// decide which way `:` should go. Kept local so these tests exercise the
    /// app-side routing without spawning a PTY (and without the app crate
    /// depending on `lib_terminal`, which the SDK boundary rule forbids).
    struct TermProvider {
        in_shell: bool,
    }
    impl sicompass_sdk::provider::Provider for TermProvider {
        fn name(&self) -> &str {
            "terminal"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            if self.in_shell {
                vec![FfonElement::new_obj("host:/tmp$ <input></input>")]
            } else {
                vec![
                    FfonElement::new_obj("workspace"),
                    FfonElement::new_obj("docs"),
                ]
            }
        }
        fn commands(&self) -> Vec<String> {
            vec![if self.in_shell {
                "browse".to_owned()
            } else {
                "shell".to_owned()
            }]
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            match cmd {
                "shell" => self.in_shell = true,
                "browse" => self.in_shell = false,
                _ => {}
            }
            None
        }
    }

    /// Stands in for claude: the same two-view contract as [`TermProvider`], but
    /// its *enter* command is `session`, not `shell`. That difference is the
    /// point — the app must fire whatever transition `commands()` advertises
    /// rather than a hardcoded id.
    struct ClaudeStub {
        in_session: bool,
    }
    impl sicompass_sdk::provider::Provider for ClaudeStub {
        fn name(&self) -> &str {
            "claude"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            if self.in_session {
                vec![FfonElement::new_obj("send to claude: <input></input>")]
            } else {
                vec![
                    FfonElement::new_obj("workspace"),
                    FfonElement::new_obj("docs"),
                ]
            }
        }
        fn commands(&self) -> Vec<String> {
            vec![if self.in_session {
                "browse".to_owned()
            } else {
                "session".to_owned()
            }]
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            match cmd {
                "session" => self.in_session = true,
                "browse" => self.in_session = false,
                _ => {}
            }
            None
        }
    }

    /// Stands in for the git client: browse a folder tree, then `open
    /// repository` swaps in a view with a palette of its own. The palette is
    /// what separates it from the two stubs above, and it is what
    /// `restorable_nav` has to look past — the repository is no more restorable
    /// than a shell is.
    struct RepoStub {
        open: bool,
    }
    impl sicompass_sdk::provider::Provider for RepoStub {
        fn name(&self) -> &str {
            "gitclient"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            if self.open {
                vec![
                    FfonElement::new_obj("changes"),
                    FfonElement::new_obj("graph"),
                ]
            } else {
                vec![FfonElement::new_obj("project")]
            }
        }
        fn commands(&self) -> Vec<String> {
            if self.open {
                vec!["refresh".to_owned(), "fetch".to_owned()]
            } else {
                vec![VIEW_CMD_OPEN.to_owned()]
            }
        }
        fn path_is_filesystem(&self) -> bool {
            true
        }
    }

    fn make_renderer_with_gitclient(open: bool) -> AppRenderer {
        use sicompass_sdk::provider::Provider as _;
        let mut r = AppRenderer::new();
        let mut prov = RepoStub { open };
        let mut root = FfonElement::new_obj("gitclient");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r
    }

    fn make_renderer_with_claude() -> AppRenderer {
        use sicompass_sdk::provider::Provider as _;
        let mut r = AppRenderer::new();
        let mut prov = ClaudeStub { in_session: false };
        let mut root = FfonElement::new_obj("claude");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn colon_in_claude_swaps_to_the_session_instead_of_the_palette() {
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "`:` must not open the command palette, it enters the session — \
             which then names itself rather than staying `general mode`"
        );
        assert!(in_session_view(&r));
    }

    #[test]
    fn open_session_view_fires_whatever_transition_the_provider_offers() {
        // The app knows neither `shell` nor `session` — it fires the one command
        // the provider is currently advertising. This stub proves it by naming
        // its enter-command differently from the terminal's.
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        open_session_view(&mut r);
        assert!(
            in_session_view(&r),
            "a provider whose enter-command is `session` must still be entered"
        );
    }

    #[test]
    fn escape_in_the_claude_session_returns_to_the_folder_listing() {
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert!(in_session_view(&r));
        handle_escape(&mut r);
        assert!(!in_session_view(&r), "Escape backs out to the folders");
    }

    #[test]
    fn colon_inside_the_claude_session_does_nothing() {
        // Escape is the one way out, so `:` cannot lose the session by reflex.
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert!(in_session_view(&r));
        handle_colon(&mut r);
        assert!(in_session_view(&r), "still in the session");
        assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);
        assert!(
            r.error_message.contains("Escape"),
            "the refusal explains itself, got {:?}",
            r.error_message
        );
    }

    #[test]
    fn left_inside_the_claude_session_does_nothing() {
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        let before = r.current_id.clone();
        handle_left(&mut r);
        assert!(in_session_view(&r), "Left must not leave the session");
        assert_eq!(r.current_id, before);
        assert!(
            r.error_message.contains("Escape"),
            "the refusal explains itself, got {:?}",
            r.error_message
        );
    }

    /// Double-tap Home in a colon command layer: must return (it used to spin
    /// forever), stay put, and tell the user to press Escape first.
    fn assert_double_home_refused(r: &mut AppRenderer) {
        assert!(in_escape_only_layer(r), "precondition: {:?}", r.coordinate);
        let before = r.current_id.clone();
        let coordinate = r.coordinate;
        r.last_keypress_time = sdl_ticks();
        handle_home(r);
        assert_eq!(r.current_id, before, "Home Home must not leave the layer");
        assert_eq!(r.coordinate, coordinate);
        assert!(
            r.error_message.contains("Escape"),
            "got {:?}",
            r.error_message
        );
    }

    #[test]
    fn double_home_in_the_claude_session_refuses_with_an_escape_hint() {
        let mut r = make_renderer_with_claude();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert_double_home_refused(&mut r);
        assert!(in_session_view(&r));
    }

    #[test]
    fn double_home_in_the_terminal_shell_refuses_with_an_escape_hint() {
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert_double_home_refused(&mut r);
        assert!(in_session_view(&r));
    }

    #[test]
    fn double_home_in_an_open_repository_refuses_with_an_escape_hint() {
        let mut r = make_renderer_with_gitclient(true);
        assert_double_home_refused(&mut r);
        assert!(browse_then_view_is_open(&r), "the repository stays open");
    }

    // ---- Second command mode: writing a line for a prompt -------------------

    /// A provider with a prompt that lists `COMPOSE_COMMAND`. Named like a
    /// plugin on purpose: the app must key off the command, not off a known
    /// provider name. Records what it is told the prompt now holds.
    struct PluginWithCompose {
        filled: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }
    impl sicompass_sdk::provider::Provider for PluginWithCompose {
        fn name(&self) -> &str {
            "someplugin"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            let mut earlier = FfonElement::new_obj("an earlier answer");
            earlier
                .as_obj_mut()
                .unwrap()
                .push(FfonElement::new_str("its first line"));
            vec![
                FfonElement::new_str("a past line"),
                earlier,
                FfonElement::new_str("prompt<input></input>"),
            ]
        }
        fn commands(&self) -> Vec<String> {
            vec![
                "browse".to_owned(),
                sicompass_sdk::plugin_abi::COMPOSE_COMMAND.to_owned(),
            ]
        }
        fn completions(&mut self) -> sicompass_sdk::provider::Completions {
            let item = |label: &str, data: &str| sicompass_sdk::provider::ListItem {
                label: label.to_owned(),
                data: data.to_owned(),
            };
            sicompass_sdk::provider::Completions {
                words: vec![item("git", "git"), item("grep", "grep")],
                lines: vec![item("git status", "git status"), item("ls -la", "ls -la")],
            }
        }
        fn set_input_value(&mut self, value: &str) {
            self.filled.lock().unwrap().push(value.to_owned());
        }
    }

    /// Cursor on the first row of a compose-capable provider's level, with what
    /// the provider was told about its prompt.
    fn make_renderer_with_compose() -> (AppRenderer, std::sync::Arc<std::sync::Mutex<Vec<String>>>)
    {
        use sicompass_sdk::provider::Provider as _;
        let filled = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut r = AppRenderer::new();
        let mut prov = PluginWithCompose {
            filled: filled.clone(),
        };
        let mut root = FfonElement::new_obj("someplugin");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r.coordinate = Coordinate::General;
        (r, filled)
    }

    fn prompt_key(r: &AppRenderer) -> String {
        get_ffon_at_id(&r.ffon, &{
            let mut id = IdArray::new();
            id.push(0);
            id.push(2);
            id
        })
        .and_then(|a| a.get(2))
        .map(|e| match e {
            FfonElement::Obj(o) => o.key.clone(),
            FfonElement::Str(s) => s.clone(),
        })
        .unwrap_or_default()
    }

    fn shown_rows(r: &AppRenderer) -> Vec<String> {
        if r.search_found_nothing() {
            return Vec::new();
        }
        if r.filtered_list_indices.is_empty() {
            return r.total_list.iter().map(|i| i.label.clone()).collect();
        }
        r.filtered_list_indices
            .iter()
            .map(|&i| r.total_list[i].label.clone())
            .collect()
    }

    #[test]
    fn colon_opens_second_command_mode_for_a_provider_listing_compose() {
        let (mut r, _) = make_renderer_with_compose();
        assert!(compose_available(&r), "by the command, not by the name");
        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::SecondCommand);
        assert_eq!(r.current_command, CommandPhase::Compose);
        assert!(in_compose(&r));
        assert_eq!(
            shown_rows(&r),
            ["git", "grep", "git status", "ls -la"],
            "the words first, then the lines"
        );
        let label = Coordinate::SecondCommand.display_label();
        assert!(r.header_text().starts_with(&label), "{}", r.header_text());
    }

    #[test]
    fn a_provider_not_listing_compose_gets_no_second_command_mode() {
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert!(in_session_view(&r));
        assert!(
            !compose_available(&r),
            "an older terminal lists only browse"
        );
    }

    #[test]
    fn colon_while_typing_is_a_typed_colon_and_ctrl_colon_opens_the_field_list() {
        let (mut r, _) = make_renderer_with_compose();
        r.current_id.set_last(2);
        handle_a(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert!(!compose_available(&r));
        let typed = r.input_buffer.clone();
        crate::events::dispatch_key(
            &mut r,
            Some(sdl3::keyboard::Keycode::Semicolon),
            sdl3::keyboard::Mod::LSHIFTMOD,
        );
        assert_eq!(r.coordinate, Coordinate::Insert, "`:` is typed");
        for (key, keymod) in [
            (
                sdl3::keyboard::Keycode::Semicolon,
                sdl3::keyboard::Mod::LSHIFTMOD | sdl3::keyboard::Mod::LCTRLMOD,
            ),
            (
                sdl3::keyboard::Keycode::Colon,
                sdl3::keyboard::Mod::LCTRLMOD,
            ),
        ] {
            crate::events::dispatch_key(&mut r, Some(key), keymod);
            assert_eq!(r.coordinate, Coordinate::Command, "{key:?} {keymod:?}");
            assert_eq!(r.current_command, CommandPhase::Field);
            handle_escape(&mut r);
            assert_eq!(r.coordinate, Coordinate::Insert, "{key:?} {keymod:?}");
            assert_eq!(
                r.input_buffer, typed,
                "Escape gives the field back as it was"
            );
        }
    }

    #[test]
    fn the_word_at_the_caret() {
        use crate::list::word_span_at;
        assert_eq!(word_span_at("", 0), 0..0);
        assert_eq!(word_span_at("git", 3), 0..3);
        assert_eq!(word_span_at("git", 1), 0..3);
        assert_eq!(word_span_at("git st", 6), 4..6);
        assert_eq!(word_span_at("git ", 4), 4..4, "after a space there is none");
        assert_eq!(word_span_at("git  status", 4), 4..4, "between two spaces");
        assert_eq!(word_span_at("git status", 3), 0..3, "at the end of a word");
        assert_eq!(word_span_at("échelle à", 7), 0..8, "bytes, not chars");
        assert_eq!(word_span_at("échelle à", 9), 9..11);
        assert_eq!(word_span_at("é", 1), 0..2, "inside a character");
    }

    #[test]
    fn words_filter_on_the_word_at_the_caret_and_lines_on_the_whole_line() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "gi");
        assert_eq!(shown_rows(&r), ["git", "git status"]);

        handle_input(&mut r, "t ");
        assert_eq!(
            shown_rows(&r),
            ["git status"],
            "no word at the caret after a space, so only the lines"
        );

        handle_input(&mut r, "zzz");
        assert!(
            r.search_found_nothing(),
            "nothing matching reads as no matches"
        );
        assert!(r.current_list_item().is_none());
    }

    #[test]
    fn moving_the_caret_refilters_the_words() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "gr ls");
        assert!(!shown_rows(&r).contains(&"grep".to_owned()));
        for _ in 0..3 {
            crate::events::dispatch_key(
                &mut r,
                Some(sdl3::keyboard::Keycode::Left),
                sdl3::keyboard::Mod::NOMOD,
            );
        }
        assert_eq!(r.cursor_position, 2);
        assert_eq!(shown_rows(&r)[0], "grep", "the word at the caret is gr");
    }

    #[test]
    fn tab_puts_a_word_in_place_of_the_word_at_the_caret() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "gr");
        handle_tab_compose(&mut r);
        assert_eq!(r.input_buffer, "grep ");
        assert_eq!(r.cursor_position, 5);
        assert!(in_compose(&r), "Tab does not leave");
        assert!(
            r.pending_announcement
                .as_deref()
                .is_some_and(|a| a.starts_with("grep")),
            "the line is said: {:?}",
            r.pending_announcement
        );
    }

    #[test]
    fn tab_inside_a_line_never_adds_a_second_space() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "gi status");
        r.cursor_position = 2;
        list::filter_compose(&mut r);
        handle_tab_compose(&mut r);
        assert_eq!(r.input_buffer, "git status");
        assert_eq!(r.cursor_position, 4, "past the space that was there");
    }

    #[test]
    fn tab_on_a_line_replaces_everything_written() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "la");
        assert_eq!(shown_rows(&r), ["ls -la"]);
        handle_tab_compose(&mut r);
        assert_eq!(r.input_buffer, "ls -la");
        assert_eq!(r.cursor_position, 6);
    }

    #[test]
    fn tab_with_nothing_matching_changes_nothing() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "zzz");
        handle_tab_compose(&mut r);
        assert_eq!(r.input_buffer, "zzz");
    }

    #[test]
    fn enter_puts_the_line_in_the_prompt_and_edits_it_there() {
        let (mut r, filled) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "echo <b>");
        handle_enter_compose(&mut r);

        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.current_command, CommandPhase::None);
        assert_eq!(r.current_id.last(), Some(2), "on the prompt");
        assert_eq!(r.input_buffer, "echo <b>", "as written");
        assert_eq!(r.cursor_position, r.input_buffer.len(), "caret at the end");
        let typed = typed_for_row(&r, "echo <b>");
        assert!(
            prompt_key(&r).contains(&sicompass_sdk::tags::format_input(&typed)),
            "the row holds it: {:?}",
            prompt_key(&r)
        );
        assert_eq!(*filled.lock().unwrap(), [typed], "and so does the provider");
        assert!(r.compose.words.is_empty() && r.compose.lines.is_empty());
    }

    #[test]
    fn enter_with_nothing_written_takes_the_highlighted_row() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_down(&mut r);
        handle_down(&mut r);
        handle_enter_compose(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.input_buffer, "git status");
    }

    #[test]
    fn enter_takes_the_highlighted_row() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "gi");
        handle_enter_compose(&mut r);
        assert_eq!(r.input_buffer, "git ", "a word, completed");

        // The reported case: after a Tab the focus is on a past line, and Enter
        // takes it.
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "git ");
        assert_eq!(
            r.current_list_item().map(|i| i.label.as_str()),
            Some("git status")
        );
        handle_enter_compose(&mut r);
        assert_eq!(r.input_buffer, "git status", "a line, whole");
    }

    #[test]
    fn enter_takes_the_line_as_written_when_no_row_matches() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "echo zq9");
        assert!(r.search_found_nothing());
        handle_enter_compose(&mut r);
        assert_eq!(r.input_buffer, "echo zq9");
    }

    #[test]
    fn a_word_is_completed_only_from_what_it_starts_with() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "echo rp");
        assert!(
            !shown_rows(&r).contains(&"grep".to_owned()),
            "`rp` is in grep, but grep does not start with it: {:?}",
            shown_rows(&r)
        );
    }

    #[test]
    fn enter_from_inside_a_row_finds_the_prompt_above() {
        let (mut r, _) = make_renderer_with_compose();
        r.current_id.set_last(1);
        r.current_id.push(0); // inside "an earlier answer"
        list::create_list_current_layer(&mut r);
        handle_colon(&mut r);
        assert!(in_compose(&r));
        handle_input(&mut r, "zq9");
        handle_enter_compose(&mut r);
        assert_eq!(r.current_id.depth(), 2);
        assert_eq!(r.current_id.last(), Some(2));
        assert_eq!(r.input_buffer, "zq9");
    }

    #[test]
    fn escape_leaves_the_prompt_as_it_was() {
        let (mut r, filled) = make_renderer_with_compose();
        let before = prompt_key(&r);
        handle_colon(&mut r);
        handle_input(&mut r, "rm -rf");
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.current_command, CommandPhase::None);
        assert!(r.input_buffer.is_empty());
        assert_eq!(prompt_key(&r), before);
        assert!(filled.lock().unwrap().is_empty());
        assert_eq!(r.current_id.last(), Some(0), "the cursor did not move");
    }

    #[test]
    fn right_at_the_end_of_the_line_stays_in_the_line() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        handle_input(&mut r, "ab");
        let id = r.current_id.clone();
        handle_command_right(&mut r);
        assert!(in_compose(&r));
        assert_eq!(r.current_id, id);
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn second_command_mode_advertises_exactly_one_enter_and_its_tab() {
        let (mut r, _) = make_renderer_with_compose();
        handle_colon(&mut r);
        let hints = crate::shortcuts::hints_for(&r);
        let enters: Vec<_> = hints.iter().filter(|h| h.starts_with("Enter")).collect();
        assert_eq!(enters.len(), 1, "hints: {hints:?}");
        assert!(
            hints.iter().any(|h| h.starts_with("Tab")),
            "hints: {hints:?}"
        );
    }

    #[test]
    fn the_general_hints_offer_compose_and_not_the_command_palette() {
        let (r, _) = make_renderer_with_compose();
        let hints = crate::shortcuts::hints_for(&r);
        let colons: Vec<_> = hints.iter().filter(|h| h.starts_with(':')).collect();
        assert_eq!(colons.len(), 1, "hints: {hints:?}");
    }

    /// The git client's opened repository: a palette as the second colon layer,
    /// with a confirmation as its second phase.
    #[derive(Default)]
    struct ConfirmingRepoStub {
        ran: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }
    impl sicompass_sdk::provider::Provider for ConfirmingRepoStub {
        fn name(&self) -> &str {
            "gitclient"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            vec![FfonElement::new_str("modified: a.txt")]
        }
        fn commands(&self) -> Vec<String> {
            vec!["discard".to_owned()]
        }
        fn command_list_items(&self, cmd: &str) -> Vec<sicompass_sdk::provider::ListItem> {
            if cmd != "discard" {
                return Vec::new();
            }
            ["yes", "no"]
                .into_iter()
                .map(|s| sicompass_sdk::provider::ListItem {
                    label: s.to_owned(),
                    data: s.to_owned(),
                })
                .collect()
        }
        fn execute_command(&mut self, cmd: &str, selection: &str) -> bool {
            self.ran
                .lock()
                .unwrap()
                .push((cmd.to_owned(), selection.to_owned()));
            true
        }
    }

    #[test]
    fn enter_on_the_git_clients_confirmation_runs_the_command() {
        use sicompass_sdk::provider::Provider as _;
        let ran = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut prov = ConfirmingRepoStub { ran: ran.clone() };
        let mut r = AppRenderer::new();
        let mut root = FfonElement::new_obj("gitclient");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);

        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::SecondCommand);
        let enter = |r: &mut AppRenderer| {
            crate::shortcuts::dispatch_key(
                r,
                Some(sdl3::keyboard::Keycode::Return),
                sdl3::keyboard::Mod::NOMOD,
            )
        };
        enter(&mut r);
        assert_eq!(
            r.current_command,
            CommandPhase::Provider,
            "the confirmation"
        );
        enter(&mut r);
        assert_eq!(
            *ran.lock().unwrap(),
            [("discard".to_owned(), "yes".to_owned())],
            "Enter on yes runs it"
        );
    }

    fn make_renderer_with_terminal() -> AppRenderer {
        use sicompass_sdk::provider::Provider as _;
        let mut r = AppRenderer::new();
        let mut prov = TermProvider { in_shell: false };
        let mut root = FfonElement::new_obj("terminal");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn colon_in_terminal_swaps_to_the_shell_instead_of_the_palette() {
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;

        handle_colon(&mut r);

        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "no command palette here, the shell comes up and names itself"
        );
        assert_eq!(r.current_command, CommandPhase::None);
        assert!(in_session_view(&r));
        // The list swapped in place, and the cursor landed on the input slot.
        assert_eq!(r.total_list.len(), 1);
        assert!(
            r.total_list[0].label.starts_with("+i "),
            "got {:?}",
            r.total_list[0].label
        );
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn colon_in_the_terminal_swaps_the_level_it_stands_on() {
        // The shell runs in the folder being listed, so it replaces that
        // listing where it is. Descending first would run it one folder deeper
        // than the user ever asked for.
        let mut r = make_renderer_with_terminal();
        let before = r.current_id.clone();

        handle_colon(&mut r);

        assert_eq!(
            r.current_id.depth(),
            before.depth(),
            "`:` must not walk the cursor deeper into the tree"
        );
        assert_eq!(r.current_id.as_slice()[..1], before.as_slice()[..1]);
    }

    #[test]
    fn escape_in_the_terminal_shell_restores_the_row_colon_was_pressed_on() {
        // Coming back to the top of a listing the user had already walked into
        // costs them their place, and the row cannot be recovered from the
        // cursor: while the shell is up it indexes the scrollback.
        let mut r = make_renderer_with_terminal();
        r.current_id.set_last(1); // on `docs`, the second folder
        r.list_index = 1;

        handle_colon(&mut r);
        handle_escape(&mut r);

        assert!(!in_session_view(&r));
        assert_eq!(r.current_id.last(), Some(1), "back on the row `:` was on");
        assert_eq!(r.list_index, 1);
        assert!(
            r.total_list[1].label.contains("docs"),
            "got {:?}",
            r.total_list[1].label
        );
    }

    #[test]
    fn colon_inside_the_terminal_shell_does_nothing() {
        // Escape is the only way out, so `:` cannot drop the user's shell by
        // reflex — and pressing it twice is not a toggle.
        let mut r = make_renderer_with_terminal();
        handle_colon(&mut r);
        assert!(in_session_view(&r));
        let before = r
            .total_list
            .iter()
            .map(|i| i.label.clone())
            .collect::<Vec<_>>();

        handle_colon(&mut r);

        assert!(in_session_view(&r), "still in the shell");
        assert_eq!(
            r.total_list
                .iter()
                .map(|i| i.label.clone())
                .collect::<Vec<_>>(),
            before,
        );
    }

    #[test]
    fn restorable_nav_asks_to_land_inside_the_shells_folder() {
        // The saved path is whatever `current_path()` reports, which follows a
        // typed `cd` — so it is saved verbatim and the restore rebuilds *into*
        // it, which is where `:` runs a shell.
        let mut r = make_renderer_with_terminal();
        handle_colon(&mut r);

        let nav = restorable_nav(&r.providers, &r.current_id, "/var/log");

        assert!(
            nav.on_path,
            "restore must locate the folder from the root and land inside it"
        );
        assert_eq!(nav.path, "/var/log", "saved verbatim, wherever the cd went");
        assert_eq!(nav.current_id, r.current_id);
    }

    #[test]
    fn restorable_nav_passes_the_browse_view_through_untouched() {
        let r = make_renderer_with_terminal();
        let nav = restorable_nav(&r.providers, &r.current_id, "/home/nico");
        assert!(!nav.on_path, "browsing restores the ordinary way");
        assert_eq!(nav.current_id, r.current_id);
        assert_eq!(nav.path, "/home/nico");
    }

    #[test]
    fn restorable_nav_asks_to_land_inside_the_repositorys_folder() {
        // The repository view is not restored either (see the git client's
        // `set_current_path`), so the tab comes back on the folder listing —
        // and it has to be the listing *of* that folder, because `:` opens the
        // repository of the folder being listed.
        let r = make_renderer_with_gitclient(true);

        let nav = restorable_nav(&r.providers, &r.current_id, "/home/nico/project");

        assert!(
            nav.on_path,
            "restore must locate the folder from the root and land inside it"
        );
        assert_eq!(nav.path, "/home/nico/project");
        assert_eq!(nav.current_id, r.current_id);
    }

    #[test]
    fn restorable_nav_passes_the_repository_browse_view_through_untouched() {
        let r = make_renderer_with_gitclient(false);
        let nav = restorable_nav(&r.providers, &r.current_id, "/home/nico");
        assert!(!nav.on_path, "browsing restores the ordinary way");
        assert_eq!(nav.path, "/home/nico");
    }

    #[test]
    fn restorable_nav_leaves_other_providers_alone() {
        let r = make_renderer_with_cmd_provider(&[], None, vec![]);
        let nav = restorable_nav(&r.providers, &r.current_id, "/whatever");
        assert!(!nav.on_path);
        assert_eq!(nav.path, "/whatever");
    }

    #[test]
    fn left_inside_the_terminal_shell_does_nothing() {
        let mut r = make_renderer_with_terminal();
        handle_colon(&mut r);
        let id = r.current_id.clone();

        handle_left(&mut r);

        assert!(in_session_view(&r), "Left must not leave the shell");
        assert_eq!(r.current_id, id, "and must not move the cursor");
    }

    #[test]
    fn escape_in_terminal_shell_returns_to_the_folder_listing() {
        let mut r = make_renderer_with_terminal();
        handle_colon(&mut r);
        assert!(in_session_view(&r));

        handle_escape(&mut r);

        assert!(!in_session_view(&r));
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.total_list.len(), 2);
    }

    #[test]
    fn escape_while_browsing_the_terminal_is_the_ordinary_escape() {
        // Only the shell view claims Escape; browsing must fall through to the
        // normal handler so nothing else in the app changes behaviour.
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::SimpleSearch;
        r.previous_coordinate = Coordinate::General;

        handle_escape(&mut r);

        assert_eq!(r.coordinate, Coordinate::General);
        assert!(!in_session_view(&r));
    }

    #[test]
    fn colon_at_root_is_still_a_no_op_in_the_terminal() {
        let mut r = make_renderer_with_terminal();
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        handle_colon(&mut r);
        assert!(!in_session_view(&r), "`:` needs a provider to act on");
    }

    // -----------------------------------------------------------------------
    // handle_enter_command
    // -----------------------------------------------------------------------

    /// A provider that exposes one command ("open") and executes it immediately.
    struct CmdProvider {
        cmds: Vec<String>,
        execute_ok: bool,
        handle_result: Option<FfonElement>,
        secondary_items: Vec<sicompass_sdk::provider::ListItem>,
    }
    impl sicompass_sdk::provider::Provider for CmdProvider {
        fn name(&self) -> &str {
            "cmdprov"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            vec![]
        }
        fn commands(&self) -> Vec<String> {
            self.cmds.clone()
        }
        fn execute_command(&mut self, _cmd: &str, _sel: &str) -> bool {
            self.execute_ok
        }
        fn handle_command(
            &mut self,
            _cmd: &str,
            _key: &str,
            _ty: i32,
            _err: &mut String,
        ) -> Option<FfonElement> {
            self.handle_result.clone()
        }
        fn command_list_items(&self, _cmd: &str) -> Vec<sicompass_sdk::provider::ListItem> {
            self.secondary_items.clone()
        }
    }

    fn make_renderer_with_cmd_provider(
        commands: &[&str],
        handle_result: Option<FfonElement>,
        secondary_items: Vec<sicompass_sdk::provider::ListItem>,
    ) -> AppRenderer {
        let mut root = FfonElement::new_obj("cmdprov");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("- item0"));

        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(CmdProvider {
            cmds: commands.iter().map(|s| s.to_string()).collect(),
            execute_ok: true,
            handle_result,
            secondary_items,
        }));
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn enter_command_no_list_item_escapes() {
        let mut r = make_renderer_with_cmd_provider(&[], None, vec![]);
        r.coordinate = Coordinate::Command;
        r.total_list.clear(); // no items
        handle_enter_command(&mut r);
        // should escape back to previous coordinate
        assert_ne!(r.coordinate, Coordinate::Command);
    }

    #[test]
    fn enter_command_phase_none_with_secondary_list_stays_in_command() {
        // Provider returns None + no error + has secondary items
        let items = vec![sicompass_sdk::provider::ListItem {
            label: "App A".to_string(),
            data: "/usr/bin/a".to_string(),
        }];
        let mut r = make_renderer_with_cmd_provider(&["open"], None, items);
        r.coordinate = Coordinate::Command;
        r.previous_coordinate = Coordinate::General;
        // Manually populate command list
        list::create_list_current_layer(&mut r);
        // Should show 1 command: "open"
        assert_eq!(r.total_list.len(), 1);
        r.list_index = 0;

        // The command renders as a button: `-b ` prefix in the display label,
        // bare name carried in `nav_path` for dispatch.
        assert!(
            r.total_list[0].label.starts_with("-b "),
            "label = {:?}",
            r.total_list[0].label
        );
        assert_eq!(r.total_list[0].nav_path.as_deref(), Some("open"));

        handle_enter_command(&mut r);

        // Now in Phase 2: CommandPhase::Provider, secondary list visible
        assert_eq!(r.current_command, CommandPhase::Provider);
        assert_eq!(r.coordinate, Coordinate::Command);
        assert_eq!(r.total_list[0].label, "App A");
        // Dispatch used the bare command name (from nav_path), not the `-b ` label.
        assert_eq!(r.provider_command_name, "open");
    }

    #[test]
    fn command_list_items_render_as_buttons() {
        let mut r = make_renderer_with_cmd_provider(&["open", "rename"], None, vec![]);
        r.coordinate = Coordinate::Command;
        r.current_command = CommandPhase::None;
        list::create_list_current_layer(&mut r);

        assert_eq!(r.total_list.len(), 2);
        for (item, name) in r.total_list.iter().zip(["open", "rename"]) {
            assert!(item.label.starts_with("-b "), "label = {:?}", item.label);
            assert!(item.label.contains(name));
            // Bare command name is the dispatch key, kept out of the display label.
            assert_eq!(item.nav_path.as_deref(), Some(name));
        }
    }

    #[test]
    fn enter_command_phase_provider_executes_and_returns() {
        let mut r = make_renderer_with_cmd_provider(&["open"], None, vec![]);
        r.coordinate = Coordinate::Command;
        r.previous_coordinate = Coordinate::General;
        r.current_command = CommandPhase::Provider;
        r.provider_command_name = "open".to_string();
        // Build a secondary list manually
        r.total_list = vec![crate::app_state::RenderListItem {
            id: {
                let mut id = IdArray::new();
                id.push(0);
                id
            },
            label: "App A".to_string(),
            data: Some("/usr/bin/a".to_string()),
            nav_path: None,
            ext_prefix: None,
        }];
        r.list_index = 0;

        handle_enter_command(&mut r);

        // Should return to previous coordinate and reset phase
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.current_command, CommandPhase::None);
    }

    // -----------------------------------------------------------------------
    // handle_tab
    // -----------------------------------------------------------------------

    #[test]
    fn tab_does_nothing_in_scroll_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        assert!(!r.scroll_search_needs_position);
    }

    #[test]
    fn tab_from_general_enters_simple_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
        assert_eq!(r.previous_coordinate, Coordinate::General);
        assert!(r.search_string.is_empty());
        // handle_tab passes the current item label as context ("item 0"
        // because make_renderer starts at list index 0 with label "- item 0").
        assert_eq!(announced_text(&r).as_deref(), Some("search mode - item 0"));
    }

    #[test]
    fn tab_from_simple_search_is_noop() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
    }

    // -----------------------------------------------------------------------
    // handle_escape (advanced)
    // -----------------------------------------------------------------------

    #[test]
    fn escape_from_command_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Command;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_from_extended_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ExtendedSearch;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_from_scroll_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
    }

    #[test]
    fn escape_from_scroll_search_discards_the_query() {
        // Regression: the query used to survive into Scroll mode and reappear
        // on the next Ctrl+F.
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.input_buffer = "item".to_string();
        r.cursor_position = 4;
        r.selection_anchor = Some(0);
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        assert_eq!(r.input_buffer, "");
        assert_eq!(r.cursor_position, 0);
        assert_eq!(r.selection_anchor, None);
    }

    #[test]
    fn scroll_search_reentry_after_escape_starts_empty() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_s(&mut r);
        handle_ctrl_f(&mut r);
        for ch in "item".chars() {
            handle_input(&mut r, &ch.to_string());
        }
        assert_eq!(r.input_buffer, "item");
        handle_escape(&mut r);
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ScrollSearch);
        assert_eq!(r.input_buffer, "");
        assert_eq!(r.scroll_search_match_count, 0);
    }

    #[test]
    fn escape_from_scroll_returns_to_previous() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_clears_selection_anchor() {
        let mut r = make_input_renderer("hello");
        r.coordinate = Coordinate::Insert;
        r.selection_anchor = Some(5);
        handle_escape(&mut r);
        assert_eq!(r.selection_anchor, None);
    }

    #[test]
    fn escape_from_insert_goes_to_general() {
        // C spec: Insert → updateState(Input) → General
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    // -----------------------------------------------------------------------
    // handle_s
    // -----------------------------------------------------------------------

    #[test]
    fn s_from_general_enters_scroll() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_s(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        assert_eq!(r.previous_coordinate, Coordinate::General);
        assert_eq!(r.text_scroll_offset, -1); // sentinel: renderer computes initial offset
        assert_eq!(r.text_scroll_total_height, 0);
    }

    /// A provider that hands every level over as `Obj`s with no children, the
    /// way the file browser does, and logs each path it is asked to fetch.
    struct LazyTree {
        path: String,
        levels: fn(&str) -> Vec<FfonElement>,
        allows: bool,
        fetched: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl sicompass_sdk::provider::Provider for LazyTree {
        fn name(&self) -> &str {
            "lazy"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            self.fetched.lock().unwrap().push(self.path.clone());
            (self.levels)(&self.path)
        }
        fn push_path(&mut self, segment: &str) {
            if self.path != "/" {
                self.path.push('/');
            } else {
                self.path.clear();
                self.path.push('/');
            }
            self.path.push_str(segment);
        }
        fn pop_path(&mut self) {
            match self.path.rfind('/') {
                Some(0) | None => self.path = "/".to_owned(),
                Some(i) => self.path.truncate(i),
            }
        }
        fn current_path(&self) -> &str {
            &self.path
        }
        fn set_current_path(&mut self, path: &str) {
            self.path = path.to_owned();
        }
        fn allows_scroll_prefetch(&self) -> bool {
            self.allows
        }
    }

    /// A renderer on the root of a `LazyTree`, and the log of its fetches.
    fn lazy_renderer(
        levels: fn(&str) -> Vec<FfonElement>,
        allows: bool,
    ) -> (AppRenderer, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let fetched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut root = FfonElement::new_obj("lazy");
        root.as_obj_mut().unwrap().children = levels("/");
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers.push(Box::new(LazyTree {
            path: "/".to_owned(),
            levels,
            allows,
            fetched: fetched.clone(),
        }));
        r.current_id = IdArray::new();
        r.current_id.push(0);
        r.current_id.push(0);
        list::create_list_current_layer(&mut r);
        r.coordinate = Coordinate::General;
        (r, fetched)
    }

    fn folders(path: &str) -> Vec<FfonElement> {
        match path {
            "/" => vec![
                FfonElement::new_str("top file"),
                FfonElement::new_obj("docs"),
                FfonElement::new_obj("empty"),
                FfonElement::new_obj("<link>https://example.com</link>site"),
            ],
            "/docs" => vec![
                FfonElement::new_obj("drafts"),
                FfonElement::new_str("readme"),
            ],
            "/docs/drafts" => vec![FfonElement::new_str("draft one")],
            _ => Vec::new(),
        }
    }

    fn labels(r: &AppRenderer) -> Vec<String> {
        r.total_list.iter().map(|it| it.label.clone()).collect()
    }

    #[test]
    fn s_loads_levels_the_user_has_not_opened() {
        let (mut r, fetched) = lazy_renderer(folders, true);
        handle_s(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        let shown = labels(&r);
        for want in ["top file", "docs", "drafts", "draft one", "readme"] {
            assert!(
                shown.iter().any(|l| l.contains(want)),
                "{want} missing from {shown:?}"
            );
        }
        // Breadth first, and never the link: following one is a web fetch.
        assert_eq!(
            *fetched.lock().unwrap(),
            ["/docs", "/empty", "/docs/drafts"]
        );
        // The provider is back where the user is.
        assert_eq!(crate::provider::current_path(&r), "/");
    }

    #[test]
    fn a_level_that_comes_back_empty_stays_empty() {
        // Right seeds an `i` placeholder there; scroll mode must not list one.
        let (mut r, _) = lazy_renderer(folders, true);
        handle_s(&mut r);
        let empty = r
            .total_list
            .iter()
            .position(|it| it.label.contains("empty"))
            .unwrap();
        assert!(!r.total_list[empty + 1].label.contains("draft"));
        assert!(
            !labels(&r)
                .iter()
                .any(|l| l.trim_start_matches('-').trim() == "i")
        );
    }

    #[test]
    fn s_loads_below_a_level_the_user_already_opened() {
        let (mut r, fetched) = lazy_renderer(folders, true);
        // Open "docs" (Right) and come back (Left): "drafts" is still unopened.
        r.list_index = 1;
        r.sync_current_id_from_list();
        handle_right(&mut r);
        handle_left(&mut r);
        assert_eq!(*fetched.lock().unwrap(), ["/docs"]);
        fetched.lock().unwrap().clear();
        handle_s(&mut r);
        assert_eq!(*fetched.lock().unwrap(), ["/empty", "/docs/drafts"]);
        assert!(labels(&r).iter().any(|l| l.contains("draft one")));
        assert_eq!(crate::provider::current_path(&r), "/");
    }

    #[test]
    fn s_fetches_nothing_for_a_provider_that_opts_out() {
        let (mut r, fetched) = lazy_renderer(folders, false);
        handle_s(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        assert!(fetched.lock().unwrap().is_empty());
        assert_eq!(r.total_list.len(), 4, "only the level already open");
    }

    #[test]
    fn s_prefetch_stops_at_the_depth_cap() {
        // Every level holds one more folder, forever.
        fn endless(_: &str) -> Vec<FfonElement> {
            vec![FfonElement::new_obj("deeper")]
        }
        let (mut r, fetched) = lazy_renderer(endless, true);
        handle_s(&mut r);
        assert_eq!(fetched.lock().unwrap().len(), SCROLL_PREFETCH_MAX_DEPTH);
        assert_eq!(crate::provider::current_path(&r), "/");
    }

    #[test]
    fn s_prefetch_stops_at_the_element_cap() {
        // Wide levels: the root is just under the cap, and the first fetch
        // passes it.
        fn wide(_: &str) -> Vec<FfonElement> {
            (0..SCROLL_PREFETCH_MAX_ELEMENTS - 1)
                .map(|i| FfonElement::new_obj(format!("folder {i}")))
                .collect()
        }
        let (mut r, fetched) = lazy_renderer(wide, true);
        handle_s(&mut r);
        assert_eq!(fetched.lock().unwrap().len(), 1);
        assert_eq!(crate::provider::current_path(&r), "/");
    }

    /// With no more room in the first frame than one fetch, the page opens with that, and
    /// the frames after it load the rest: the same page, and the same fetches.
    #[test]
    fn scroll_mode_loads_the_levels_below_over_several_frames() {
        let (mut r, fetched) = lazy_renderer(folders, true);
        let (mut whole, all) = lazy_renderer(folders, true);
        handle_s(&mut whole);

        crate::scroll_fill::start_for(&mut r, std::time::Duration::ZERO);
        r.coordinate = Coordinate::Scroll;
        list::create_list_current_layer(&mut r);
        crate::scroll_fill::shown(&mut r);
        assert_eq!(*fetched.lock().unwrap(), ["/docs"]);
        assert!(labels(&r).iter().any(|l| l.contains("readme")));
        assert!(!labels(&r).iter().any(|l| l.contains("draft one")));

        r.error_message = "shown".to_owned();
        let mut frames = 0;
        while r.scroll_fill.is_some() {
            crate::scroll_fill::drain_for(&mut r, std::time::Duration::ZERO);
            assert_eq!(crate::provider::current_path(&r), "/");
            frames += 1;
            assert!(frames < 10, "the walk ends");
        }
        assert!(frames > 1);
        assert_eq!(*fetched.lock().unwrap(), *all.lock().unwrap());
        assert_eq!(labels(&r), labels(&whole));
        assert_eq!(r.error_message, "shown", "loading takes no message away");
    }

    /// Leaving scroll mode, or another list under it, ends the loading.
    #[test]
    fn scroll_mode_stops_loading_when_it_is_left() {
        for refresh in [false, true] {
            let (mut r, fetched) = lazy_renderer(folders, true);
            crate::scroll_fill::start_for(&mut r, std::time::Duration::ZERO);
            r.previous_coordinate = Coordinate::General;
            r.coordinate = Coordinate::Scroll;
            list::create_list_current_layer(&mut r);
            crate::scroll_fill::shown(&mut r);
            if refresh {
                list::create_list_current_layer(&mut r);
            } else {
                handle_escape(&mut r);
            }
            crate::scroll_fill::drain_for(&mut r, std::time::Duration::ZERO);
            assert!(r.scroll_fill.is_none());
            assert_eq!(fetched.lock().unwrap().len(), 1);
        }
    }

    /// Escape shows the rows scroll mode was opened on without building them again, unless
    /// loading a folder changed what its row says.
    #[test]
    fn leaving_scroll_mode_brings_the_list_back() {
        let (mut r, _) = lazy_renderer(folders, false);
        let (before, built) = (labels(&r), r.list_revision);
        handle_down(&mut r);
        handle_s(&mut r);
        assert_ne!(r.list_revision, built);
        handle_escape(&mut r);
        assert_eq!((labels(&r), r.list_revision), (before.clone(), built));
        assert_eq!(r.list_index, 1);
        handle_s(&mut r);
        assert!(
            r.list_revision > built + 1,
            "no list has the number of another"
        );
        handle_escape(&mut r);

        handle_s(&mut r);
        let rows = &mut r.ffon[0].as_obj_mut().unwrap().children;
        rows[1] = FfonElement::new_obj("renamed");
        handle_escape(&mut r);
        assert_eq!(labels(&r)[1], "+ renamed");
        assert_eq!(labels(&r)[2..], before[2..]);
        assert!(r.list_revision > built);
    }

    // -----------------------------------------------------------------------
    // Ctrl+F below what the user has opened
    // -----------------------------------------------------------------------

    /// Ctrl+F in a provider with no walk of its own loads the levels below
    /// first, the way scroll mode does, and finds what is in them.
    #[test]
    fn ctrl_f_loads_levels_the_user_has_not_opened() {
        let (mut r, fetched) = lazy_renderer(folders, true);
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        let shown = labels(&r);
        assert!(shown.iter().any(|l| l.contains("draft one")), "{shown:?}");
        assert_eq!(
            *fetched.lock().unwrap(),
            ["/docs", "/empty", "/docs/drafts"]
        );
        assert_eq!(crate::provider::current_path(&r), "/");
        assert!(r.live_search.is_none());
    }

    /// A provider whose fetch does more than read is not fetched ahead for
    /// Ctrl+F either: it searches what the user has opened.
    #[test]
    fn ctrl_f_fetches_nothing_for_a_provider_that_opts_out() {
        let (mut r, fetched) = lazy_renderer(folders, false);
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert!(fetched.lock().unwrap().is_empty());
        assert_eq!(r.total_list.len(), 4, "only the level already open");
    }

    /// The cursor is in the first of two programs, and nobody went into the second yet:
    /// its row is empty. The logs are of what each was asked to fetch.
    #[allow(clippy::type_complexity)]
    fn two_programs() -> (
        AppRenderer,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        fn unopened(path: &str) -> Vec<FfonElement> {
            match path {
                "/" => vec![FfonElement::new_str("row of the unopened")],
                _ => Vec::new(),
            }
        }
        let (mut r, opened) = lazy_renderer(folders, false);
        let fetched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        r.ffon.push(FfonElement::new_obj("second"));
        r.providers.push(Box::new(LazyTree {
            path: "/".to_owned(),
            levels: unopened,
            allows: true,
            fetched: fetched.clone(),
        }));
        (r, opened, fetched)
    }

    fn finds_the_unopened_row(r: &AppRenderer) -> bool {
        labels(r).iter().any(|l| l.contains("row of the unopened"))
    }

    #[test]
    fn ctrl_f_on_the_list_of_programs_looks_in_the_ones_not_opened_yet() {
        let (mut r, opened, fetched) = two_programs();
        r.current_id.pop();
        list::create_list_current_layer(&mut r);
        handle_ctrl_f(&mut r);
        assert!(finds_the_unopened_row(&r), "{:?}", labels(&r));
        assert_eq!(*fetched.lock().unwrap(), ["/"]);
        assert!(opened.lock().unwrap().is_empty(), "its rows were there");

        // Its rows are there from now on.
        handle_escape(&mut r);
        handle_ctrl_f(&mut r);
        assert!(finds_the_unopened_row(&r));
        assert_eq!(fetched.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_search_in_one_program_leaves_the_others_alone_until_it_gets_to_the_list() {
        // With Left, out of the program.
        let (mut r, _, fetched) = two_programs();
        handle_ctrl_f(&mut r);
        assert!(!finds_the_unopened_row(&r));
        assert!(fetched.lock().unwrap().is_empty());
        handle_search_left(&mut r);
        assert_eq!(r.current_id.depth(), 1);
        assert!(finds_the_unopened_row(&r), "{:?}", labels(&r));

        // With Ctrl+F twice.
        let (mut r, _, fetched) = two_programs();
        handle_ctrl_f(&mut r);
        handle_ctrl_f(&mut r);
        assert_eq!(r.current_id.depth(), 1);
        assert!(finds_the_unopened_row(&r), "{:?}", labels(&r));
        assert_eq!(*fetched.lock().unwrap(), ["/"]);
    }

    #[test]
    fn simple_search_on_the_list_of_programs_opens_none() {
        let (mut r, _, fetched) = two_programs();
        r.current_id.pop();
        list::create_list_current_layer(&mut r);
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
        handle_escape(&mut r);
        assert!(fetched.lock().unwrap().is_empty());
    }

    /// What a provider's walk is told and asked, for the tests below.
    #[derive(Default)]
    struct WalkLog {
        fetched: Vec<String>,
        starts: Vec<String>,
        stops: usize,
        /// Batches still to hand over, the first one next.
        batches: std::collections::VecDeque<Vec<sicompass_sdk::SearchResultItem>>,
        /// The walk's budget stopped it before it saw everything.
        cut_short: bool,
    }

    /// A `LazyTree` whose path is a filesystem path, with a walk of its own
    /// when `walks`.
    struct WalkTree {
        path: String,
        walks: bool,
        log: std::sync::Arc<std::sync::Mutex<WalkLog>>,
    }

    impl sicompass_sdk::provider::Provider for WalkTree {
        fn name(&self) -> &str {
            "walker"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            self.log.lock().unwrap().fetched.push(self.path.clone());
            folders(&self.path)
        }
        fn push_path(&mut self, segment: &str) {
            if !self.path.ends_with('/') {
                self.path.push('/');
            }
            self.path.push_str(segment);
        }
        fn pop_path(&mut self) {
            match self.path.rfind('/') {
                Some(0) | None => self.path = "/".to_owned(),
                Some(i) => self.path.truncate(i),
            }
        }
        fn current_path(&self) -> &str {
            &self.path
        }
        fn set_current_path(&mut self, path: &str) {
            self.path = path.to_owned();
        }
        fn path_is_filesystem(&self) -> bool {
            true
        }
        fn start_extended_search(&mut self) -> bool {
            if self.walks {
                self.log.lock().unwrap().starts.push(self.path.clone());
            }
            self.walks
        }
        fn take_extended_search_items(&mut self) -> sicompass_sdk::ExtendedSearchProgress {
            let mut log = self.log.lock().unwrap();
            let items = log.batches.pop_front().unwrap_or_default();
            let done = log.batches.is_empty();
            sicompass_sdk::ExtendedSearchProgress {
                items,
                done,
                cut_short: done && log.cut_short,
            }
        }
        fn stop_extended_search(&mut self) {
            self.log.lock().unwrap().stops += 1;
        }
    }

    fn found(label: &str, breadcrumb: &str, nav_path: &str) -> sicompass_sdk::SearchResultItem {
        sicompass_sdk::SearchResultItem {
            label: label.into(),
            breadcrumb: breadcrumb.into(),
            nav_path: nav_path.into(),
        }
    }

    /// A renderer on the root of a `WalkTree`, the cursor on "docs".
    fn walk_renderer(walks: bool) -> (AppRenderer, std::sync::Arc<std::sync::Mutex<WalkLog>>) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(WalkLog::default()));
        let mut root = FfonElement::new_obj("walker");
        root.as_obj_mut().unwrap().children = folders("/");
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers.push(Box::new(WalkTree {
            path: "/".to_owned(),
            walks,
            log: log.clone(),
        }));
        r.current_id = IdArray::new();
        r.current_id.push(0);
        r.current_id.push(1);
        list::create_list_current_layer(&mut r);
        r.coordinate = Coordinate::General;
        (r, log)
    }

    /// The walk's first two batches: what the tree already shows ("docs") is
    /// left out, the rest is added with its breadcrumb.
    fn two_batches() -> std::collections::VecDeque<Vec<sicompass_sdk::SearchResultItem>> {
        std::collections::VecDeque::from([
            vec![
                found("+ docs", "", "/docs"),
                found("- readme", "docs > ", "/docs/readme"),
            ],
            vec![found(
                "- draft one",
                "docs > drafts > ",
                "/docs/drafts/draft one",
            )],
        ])
    }

    /// Ctrl+F starts the provider's walk from where the user is, fetches
    /// nothing itself, and opens on the focused row as before.
    #[test]
    fn ctrl_f_starts_the_providers_walk_instead_of_fetching() {
        let (mut r, log) = walk_renderer(true);
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert_eq!(log.lock().unwrap().starts, ["/"]);
        assert!(log.lock().unwrap().fetched.is_empty());
        assert!(r.live_search.is_some());
        assert_eq!(r.current_list_item().unwrap().label, "+ docs");
    }

    /// What the walk finds is added as it arrives, under its folder.
    #[test]
    fn the_walks_rows_arrive_frame_by_frame() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        let tree_rows = r.total_list.len();
        crate::live_search::drain(&mut r);
        assert_eq!(r.total_list.len(), tree_rows + 1, "{:?}", labels(&r));
        assert_eq!(r.total_list[1].label, "+ docs");
        let readme = &r.total_list[2];
        assert_eq!(readme.label, "- readme");
        assert_eq!(readme.data.as_deref(), Some("docs > "));
        assert_eq!(readme.nav_path.as_deref(), Some("/docs/readme"));
        assert!(crate::live_search::is_walk_row(readme));

        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(r.total_list.last().unwrap().label, "- draft one");
        // Typing rebuilds the list from the tree, and keeps what was found.
        handle_input(&mut r, "draft");
        assert!(
            r.filtered_list_indices
                .iter()
                .any(|&i| r.total_list[i].label == "- draft one")
        );
    }

    /// The rows as the search shows them, breadcrumb first.
    fn shown(r: &AppRenderer) -> Vec<String> {
        r.total_list
            .iter()
            .map(|it| {
                let name = sicompass_sdk::tags::strip_display(&it.label);
                format!("{}{name}", it.data.as_deref().unwrap_or_default())
            })
            .collect()
    }

    /// A walk that goes level by level still reads depth first: what is in a
    /// folder comes under it, before the folder's next sibling.
    #[test]
    fn the_walks_rows_come_under_their_folder() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = std::collections::VecDeque::from([
            vec![
                found("+ docs", "", "/docs"),
                found("+ empty", "", "/empty"),
                found("+ drafts", "docs > ", "/docs/drafts"),
                found("- readme", "docs > ", "/docs/readme"),
                found("- new", "empty > ", "/empty/new"),
            ],
            vec![found(
                "- draft one",
                "docs > drafts > ",
                "/docs/drafts/draft one",
            )],
        ]);
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        let want = [
            "- top file",
            "+ docs",
            "docs > + drafts",
            "docs > drafts > - draft one",
            "docs > - readme",
            "+ empty",
            "empty > - new",
        ];
        assert_eq!(shown(&r)[..want.len()], want);
        assert_eq!(r.total_list.len(), want.len() + 1, "and the link");
        // The same after a rebuild from the tree.
        list::create_list_extended_search(&mut r);
        assert_eq!(shown(&r)[..want.len()], want);
    }

    /// In a folder the user opened before, what the walk found below it comes
    /// under the rows the tree has.
    #[test]
    fn the_walks_rows_come_under_folders_the_tree_already_shows() {
        let (mut r, log) = walk_renderer(true);
        let docs = &mut r.ffon[0].as_obj_mut().unwrap().children[1];
        docs.as_obj_mut().unwrap().children = folders("/docs");
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(
            shown(&r)[1..5],
            [
                "+ docs",
                "docs > + drafts",
                "docs > drafts > - draft one",
                "docs > - readme",
            ]
        );
    }

    /// Left inside the search lands on the folder it came out of, also when a folder above
    /// that one was opened before, whose rows come in between.
    #[test]
    fn left_inside_the_search_lands_on_the_folder_it_left() {
        for walks in [true, false] {
            let (mut r, _) = walk_renderer(walks);
            let docs = &mut r.ffon[0].as_obj_mut().unwrap().children[1];
            docs.as_obj_mut().unwrap().children = folders("/docs");
            r.current_id.set_last(2);
            list::create_list_current_layer(&mut r);
            assert!(navigate_right_raw(&mut r), "into empty");
            list::create_list_current_layer(&mut r);
            handle_ctrl_f(&mut r);
            handle_search_left(&mut r);
            assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
            assert_eq!(r.current_list_item().unwrap().label, "+ empty");
        }
    }

    /// Up and Down leave the list as it is, and are where a rebuild would put them. After
    /// a change the list does not show yet, it is built again.
    #[test]
    fn arrows_do_not_build_the_list_again() {
        let (mut r, _) = walk_renderer(true);
        let built = r.list_revision;
        r.error_message = "old".to_owned();
        for (down, want) in [(true, 2), (true, 3), (true, 3), (false, 2)] {
            if down {
                handle_down(&mut r);
            } else {
                handle_up(&mut r);
            }
            assert_eq!((r.list_index, r.current_id.last()), (want, Some(want)));
        }
        handle_end(&mut r);
        assert_eq!((r.list_index, r.current_id.last()), (3, Some(3)));
        handle_page_up(&mut r);
        handle_home(&mut r);
        assert_eq!((r.list_index, r.current_id.last()), (0, Some(0)));
        handle_down(&mut r);
        handle_down(&mut r);
        assert_eq!(r.list_revision, built, "nothing in the list changed");
        assert!(r.error_message.is_empty());

        let rows = &mut r.ffon[0].as_obj_mut().unwrap().children;
        rows[1] = FfonElement::new_str("renamed");
        handle_up(&mut r);
        assert!(r.list_revision > built);
        assert_eq!(r.current_list_item().unwrap().label, "- renamed");
    }

    /// `f`, what is typed in it and Escape only filter the rows that are there: building
    /// them again is slow in a long list. A tree that changed is still read again.
    #[test]
    fn a_simple_search_does_not_build_the_list_again() {
        let (mut r, _) = walk_renderer(true);
        let built = r.list_revision;
        let at = r.current_id.clone();
        let all = r.total_list.len();
        r.error_message = "old".to_owned();
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
        assert!(r.error_message.is_empty());
        assert_eq!(
            (r.active_list_len(), r.list_index),
            (all, at.last().unwrap())
        );
        let last = r.total_list.last().unwrap().label.clone();
        let letters: Vec<String> = last.chars().skip(2).map(String::from).collect();
        for letter in &letters {
            handle_input(&mut r, letter);
        }
        assert!(r.active_list_len() < all);
        assert_eq!(r.current_list_item().unwrap().label, last);
        handle_backspace(&mut r);
        assert_eq!(r.current_list_item().unwrap().label, last);
        handle_escape(&mut r);
        assert_eq!(r.current_id, at);
        assert_eq!(
            (r.active_list_len(), r.list_index),
            (all, at.last().unwrap())
        );
        assert!(r.fuzzy_match_positions.is_empty());

        handle_tab(&mut r);
        for letter in &letters {
            handle_input(&mut r, letter);
        }
        handle_enter_search(&mut r);
        assert_eq!(r.current_list_item().unwrap().label, last);
        assert_eq!((r.active_list_len(), r.list_index), (all, all - 1));
        assert_eq!(r.list_revision, built, "the rows stayed the same");

        let rows = &mut r.ffon[0].as_obj_mut().unwrap().children;
        *rows.last_mut().unwrap() = FfonElement::new_str("renamed");
        handle_tab(&mut r);
        assert!(r.list_revision > built);
        assert_eq!(r.current_list_item().unwrap().label, "- renamed");
    }

    /// What a search found is only highlighted while it filters the list: not in the list
    /// it is left for, by Escape or by Enter, from Ctrl+F or from `f`.
    #[test]
    fn leaving_a_search_takes_its_highlights_away() {
        let highlighted = |r: &AppRenderer| {
            (0..r.active_list_len()).any(|i| !list::match_positions(r, i).is_empty())
        };
        for extended in [true, false] {
            for enter in [true, false] {
                let (mut r, _) = lazy_renderer(folders, true);
                if extended {
                    handle_ctrl_f(&mut r);
                } else {
                    handle_tab(&mut r);
                }
                handle_input(&mut r, "o");
                assert!(highlighted(&r));
                if enter {
                    handle_enter_search(&mut r);
                } else {
                    handle_escape(&mut r);
                }
                assert_eq!(r.coordinate, Coordinate::General);
                assert!(!highlighted(&r), "extended {extended}, enter {enter}");
            }
        }
    }

    /// A row found before its folder goes under it once that is found too, and
    /// one whose folder never is comes last.
    #[test]
    fn a_row_found_before_its_folder_still_goes_under_it() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = std::collections::VecDeque::from([
            vec![
                found("- lost", "gone > ", "/gone/lost"),
                found("- draft one", "docs > drafts > ", "/docs/drafts/draft one"),
            ],
            vec![found("+ drafts", "docs > ", "/docs/drafts")],
        ]);
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(
            shown(&r)[1..4],
            ["+ docs", "docs > + drafts", "docs > drafts > - draft one"]
        );
        assert_eq!(shown(&r).last().unwrap(), "gone > - lost");
    }

    /// Rows that come in above the cursor leave it on its row, and that row
    /// where it is on the screen.
    #[test]
    fn rows_placed_above_the_cursor_do_not_move_it() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        r.current_id.set_last(2);
        r.list_index = 2;
        handle_ctrl_f(&mut r);
        assert_eq!(r.current_list_item().unwrap().label, "+ empty");
        let above = r.list_index as i32 - r.scroll_offset;
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(r.current_list_item().unwrap().label, "+ empty");
        assert_eq!(r.list_index, 3, "readme came in above it");
        assert_eq!(r.list_index as i32 - r.scroll_offset, above);
    }

    /// Rows arriving while the user has typed a query are filtered too, and the
    /// cursor stays on the row it was on.
    #[test]
    fn new_rows_keep_the_cursor_on_its_row() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = std::collections::VecDeque::from([
            vec![found("- readme", "docs > ", "/docs/readme")],
            vec![found("- read", "docs > ", "/docs/read")],
        ]);
        handle_ctrl_f(&mut r);
        handle_input(&mut r, "read");
        crate::live_search::drain(&mut r);
        let on = r.current_list_item().unwrap().label.clone();
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert!(
            r.filtered_list_indices
                .iter()
                .any(|&i| r.total_list[i].label == "- read")
        );
        assert_eq!(r.current_list_item().unwrap().label, on);
    }

    /// Escape ends the search, and the walk with it.
    #[test]
    fn escape_stops_the_walk() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        handle_escape(&mut r);
        assert_eq!(log.lock().unwrap().stops, 1);
        assert!(r.live_search.is_none());
    }

    /// Leaving the search any other way stops it at the next frame.
    #[test]
    fn leaving_the_search_otherwise_stops_the_walk() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        r.coordinate = Coordinate::General;
        crate::live_search::drain(&mut r);
        assert_eq!(log.lock().unwrap().stops, 1);
        assert!(r.live_search.is_none());
    }

    /// The cursor id never takes a walk row's id, which names no element.
    #[test]
    fn a_walk_row_never_becomes_the_cursor_id() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        r.list_index = r.total_list.len() - 1;
        r.sync_current_id_from_list();
        assert_ne!(r.current_id.last(), Some(crate::live_search::NOT_IN_TREE));
    }

    /// Enter on a walk row goes to it the way the user would have, folder by
    /// folder, and leaves the provider's path there.
    #[test]
    fn enter_on_a_walk_row_goes_there() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        r.list_index = r
            .total_list
            .iter()
            .position(|it| it.label == "- draft one")
            .unwrap();
        handle_enter_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(crate::provider::current_path(&r), "/docs/drafts");
        assert!(r.current_list_item().unwrap().label.contains("draft one"));
        assert!(r.live_search.is_none());
    }

    /// Enter on a row that was loaded but never opened brings a filesystem
    /// provider's path down to it, so the next Right fetches the right folder.
    #[test]
    fn enter_on_a_deep_loaded_row_moves_a_filesystem_path_there() {
        let (mut r, _) = walk_renderer(false);
        handle_ctrl_f(&mut r);
        r.list_index = r
            .total_list
            .iter()
            .position(|it| it.label.contains("draft one"))
            .unwrap();
        handle_enter_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(crate::provider::current_path(&r), "/docs/drafts");
        assert_eq!(r.current_id.depth(), 4);
    }

    /// The header's count says the walk is still looking, and says nothing
    /// more once it is done.
    #[test]
    fn the_count_says_searching_until_the_walk_is_done() {
        let searching = sicompass_sdk::localize::t("search-searching");
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(
            crate::live_search::header_suffix(&r),
            format!(", {searching}")
        );
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(crate::live_search::header_suffix(&r), "");
    }

    /// A walk its budget stopped leaves the count saying so: the results are
    /// incomplete.
    #[test]
    fn the_count_says_when_the_walk_stopped_at_its_limit() {
        let (mut r, log) = walk_renderer(true);
        {
            let mut log = log.lock().unwrap();
            log.batches = two_batches();
            log.cut_short = true;
        }
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(
            crate::live_search::header_suffix(&r),
            format!(
                ", {}",
                sicompass_sdk::localize::t("search-stopped-at-limit")
            )
        );
    }

    /// The end of a long walk is spoken once, with how many rows there are,
    /// and that it stopped at its limit when it did.
    #[test]
    fn the_end_of_a_long_walk_is_announced() {
        for cut_short in [false, true] {
            let (mut r, log) = walk_renderer(true);
            {
                let mut log = log.lock().unwrap();
                log.batches = two_batches();
                log.cut_short = cut_short;
            }
            handle_ctrl_f(&mut r);
            crate::live_search::drain(&mut r);
            r.pending_announcement = None;
            crate::live_search::started_long_ago(&mut r);
            crate::live_search::take_next_frame(&mut r);
            crate::live_search::drain(&mut r);
            let key = if cut_short {
                "search-finished-at-limit"
            } else {
                "search-finished"
            };
            let mut args = sicompass_sdk::localize::Args::new();
            args.set("count", r.active_list_len() as i64);
            let want = sicompass_sdk::localize::t_args(key, &args);
            let said = r.pending_announcement.take().expect("announced");
            assert_eq!(said.trim_end_matches('\u{200B}'), want);
            // Once: the next frames have nothing to add.
            crate::live_search::take_next_frame(&mut r);
            crate::live_search::drain(&mut r);
            assert_eq!(r.pending_announcement, None);
        }
    }

    /// A walk over before the mode's name was even spoken is not announced:
    /// the count already shows it.
    #[test]
    fn a_quick_walk_is_not_announced() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        crate::live_search::drain(&mut r);
        r.pending_announcement = None;
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        assert_eq!(
            crate::live_search::status(&r),
            Some(crate::live_search::WalkStatus::Finished)
        );
        assert_eq!(r.pending_announcement, None);
    }

    /// While the walk is still looking, a query with no match yet says so,
    /// rather than that there is none.
    #[test]
    fn no_match_while_the_walk_looks_is_no_match_yet() {
        let (mut r, log) = walk_renderer(true);
        log.lock().unwrap().batches = two_batches();
        handle_ctrl_f(&mut r);
        handle_input(&mut r, "zzz");
        assert!(r.search_found_nothing());
        let (spoken, _) = crate::accesskit_sdl::current_element(&r);
        assert!(
            spoken.ends_with(&sicompass_sdk::localize::t("search-no-matches-yet")),
            "{spoken}"
        );
        crate::live_search::drain(&mut r);
        crate::live_search::take_next_frame(&mut r);
        crate::live_search::drain(&mut r);
        let (spoken, _) = crate::accesskit_sdl::current_element(&r);
        assert!(
            spoken.ends_with(&sicompass_sdk::localize::t("search-no-matches")),
            "{spoken}"
        );
    }

    /// A step right inside the search starts the walk again from there.
    #[test]
    fn right_inside_the_search_walks_from_the_new_folder() {
        let (mut r, log) = walk_renderer(true);
        handle_ctrl_f(&mut r);
        handle_search_right(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert_eq!(crate::provider::current_path(&r), "/docs");
        let log = log.lock().unwrap();
        assert_eq!(log.starts, ["/", "/docs"]);
        assert_eq!(log.stops, 1, "the walk from / was stopped");
    }

    #[test]
    fn s_noop_outside_general() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        handle_s(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
    }

    #[test]
    fn s_flattens_current_list_and_sublists() {
        // make_renderer: provider > [item 0, item 1, item 2, section > [child 0]]
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_s(&mut r);
        // Flattened: item 0, item 1, item 2, section, child 0.
        assert_eq!(r.total_list.len(), 5);
        assert!(r.total_list[4].label.contains("child 0"));
    }

    #[test]
    fn enter_in_scroll_navigates_to_general() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_s(&mut r);
        // Highlight the nested "child 0" element (index 4 in the flattened list).
        let target_id = r.total_list[4].id.clone();
        r.list_index = 4;
        handle_enter_scroll(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.current_id, target_id);
        // Landed inside Section, with child 0 as the only (selected) element.
        assert_eq!(r.total_list.len(), 1);
        assert!(r.total_list[0].label.contains("child 0"));
    }

    #[test]
    fn enter_in_scroll_search_navigates_to_element() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_s(&mut r);
        r.coordinate = Coordinate::ScrollSearch;
        // The renderer keeps list_index on the current match.
        let target_id = r.total_list[3].id.clone(); // the "section" object
        r.list_index = 3;
        handle_enter_scroll(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.current_id, target_id);
    }

    #[test]
    fn up_down_in_scroll_search_step_matches() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 3;
        r.scroll_search_current_match = 0;
        handle_down(&mut r);
        assert_eq!(r.scroll_search_current_match, 1);
        handle_up(&mut r);
        assert_eq!(r.scroll_search_current_match, 0);
    }

    #[test]
    fn scroll_search_nav_requests_snap_and_takes_position_control() {
        // The renderer announces the new match only when `snap` is set, and
        // picks the clamped match (not a viewport-relative one) once
        // `needs_position` is cleared. Both flags are this contract.
        {
            let mode = Coordinate::ScrollSearch;
            for nav in [handle_down as fn(&mut AppRenderer), handle_up] {
                let mut r = make_renderer();
                r.coordinate = mode;
                r.scroll_search_match_count = 3;
                r.scroll_search_current_match = 1;
                r.scroll_search_needs_position = true;
                r.scroll_search_snap = false;
                nav(&mut r);
                assert!(r.scroll_search_snap, "{mode:?} should request a snap");
                assert!(
                    !r.scroll_search_needs_position,
                    "{mode:?} nav takes control"
                );
            }
        }
    }

    #[test]
    fn scroll_search_nav_is_inert_without_matches() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 0;
        r.scroll_search_needs_position = true;
        handle_down(&mut r);
        assert_eq!(r.scroll_search_current_match, 0);
        assert!(!r.scroll_search_snap, "no matches — nothing to snap to");
        assert!(r.scroll_search_needs_position);
    }

    #[test]
    fn scroll_search_query_supports_caret_and_selection() {
        {
            let mode = Coordinate::ScrollSearch;
            let mut r = make_renderer();
            r.coordinate = mode;
            r.input_buffer = "abc".to_string();
            r.cursor_position = 3;
            // Caret moves left within the query.
            handle_text_cursor_left(&mut r);
            handle_text_cursor_left(&mut r);
            assert_eq!(r.cursor_position, 1);
            handle_text_cursor_right(&mut r);
            assert_eq!(r.cursor_position, 2);
            // Shift+arrow extends a selection.
            r.selection_anchor = None;
            handle_shift_right(&mut r);
            assert_eq!(r.selection_anchor, Some(2));
            assert!(has_selection(&r));
            // Typing replaces the selection.
            r.selection_anchor = Some(1);
            r.cursor_position = 3;
            handle_input(&mut r, "X");
            assert_eq!(r.input_buffer, "aX");
            assert_eq!(r.selection_anchor, None);
            // Ctrl+X / Ctrl+C / Ctrl+V are enabled as text-edit operations.
            assert!(is_text_edit_mode(&r));
        }
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_f
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_f_from_scroll_enters_scroll_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ScrollSearch);
    }

    #[test]
    fn ctrl_f_noop_in_scroll_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ScrollSearch);
    }

    #[test]
    fn ctrl_f_from_general_enters_extended_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert_eq!(r.previous_coordinate, Coordinate::General);
    }

    #[test]
    fn ctrl_f_from_insert_enters_input_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::InputSearch);
        assert_eq!(r.previous_coordinate, Coordinate::Insert);
    }

    // -----------------------------------------------------------------------
    // InputSearch — Ctrl+F within the element being edited
    // -----------------------------------------------------------------------

    /// Insert mode editing "the errno error handler", caret parked at 0.
    fn make_input_search_renderer() -> AppRenderer {
        let mut r = make_input_renderer("the errno error handler");
        r.coordinate = Coordinate::Insert;
        r.cursor_position = 4;
        r
    }

    /// Enter InputSearch and type `query`.
    fn enter_input_search(r: &mut AppRenderer, query: &str) {
        handle_ctrl_f(r);
        for ch in query.chars() {
            handle_input(r, &ch.to_string());
        }
    }

    #[test]
    fn ctrl_f_from_insert_preserves_edit_buffer() {
        // Regression: Ctrl+F used to clear `input_buffer`, silently discarding
        // the text being edited.
        let mut r = make_input_search_renderer();
        handle_ctrl_f(&mut r);
        assert_eq!(r.input_buffer, "the errno error handler");
        assert_eq!(r.input_search_origin_cursor, 4);
        assert_eq!(r.search_string, "");
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn ctrl_f_noop_on_password_field() {
        // A masked field must never be searched: the query and its highlights
        // would leak the secret.
        let mut r = make_input_search_renderer();
        r.input_is_password = true;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
    }

    #[test]
    fn input_search_typing_builds_query_not_edit() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        assert_eq!(r.search_string, "err");
        assert_eq!(r.input_buffer, "the errno error handler");
        assert_eq!(r.input_search_match_count, 2); // "errno", "error"
    }

    #[test]
    fn input_search_matching_is_case_insensitive() {
        let mut r = make_input_renderer("Err err ERR");
        r.coordinate = Coordinate::Insert;
        enter_input_search(&mut r, "err");
        assert_eq!(r.input_search_match_count, 3);
    }

    #[test]
    fn input_search_starts_at_first_match_after_origin_cursor() {
        // Mirrors scroll search picking the first match in/after the viewport:
        // the caret was at byte 4, so "error" (byte 10) is not the first hit —
        // "errno" (byte 4) is, since it starts exactly at the origin.
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        assert_eq!(r.input_search_current_match, 0);

        let mut r = make_input_search_renderer();
        r.cursor_position = 8; // past "errno"
        enter_input_search(&mut r, "err");
        assert_eq!(r.input_search_current_match, 1);
    }

    #[test]
    fn input_search_backspace_shrinks_query() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "errn");
        assert_eq!(r.input_search_match_count, 1);
        handle_backspace(&mut r);
        assert_eq!(r.search_string, "err");
        assert_eq!(r.input_search_match_count, 2);
        assert_eq!(r.input_buffer, "the errno error handler");
    }

    #[test]
    fn input_search_down_cycles_matches_with_wraparound() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        assert_eq!(r.input_search_current_match, 0);
        handle_input_search_down(&mut r);
        assert_eq!(r.input_search_current_match, 1);
        handle_input_search_down(&mut r); // wraps
        assert_eq!(r.input_search_current_match, 0);
    }

    #[test]
    fn input_search_up_cycles_matches_with_wraparound() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        handle_input_search_up(&mut r); // wraps backwards from 0
        assert_eq!(r.input_search_current_match, 1);
        handle_input_search_up(&mut r);
        assert_eq!(r.input_search_current_match, 0);
    }

    #[test]
    fn input_search_nav_inert_with_no_matches() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "zzz");
        assert_eq!(r.input_search_match_count, 0);
        handle_input_search_down(&mut r);
        handle_input_search_up(&mut r);
        assert_eq!(r.input_search_current_match, 0);
    }

    #[test]
    fn input_search_announces_the_matched_line() {
        let mut r = make_input_renderer("alpha err\nbeta err\ngamma");
        r.coordinate = Coordinate::Insert;
        enter_input_search(&mut r, "err");
        handle_input_search_down(&mut r);
        let spoken = r.pending_announcement.clone().unwrap();
        assert!(spoken.starts_with("beta err"), "got {spoken:?}");
    }

    #[test]
    fn enter_in_input_search_places_caret_at_match() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        handle_input_search_down(&mut r); // second hit: "error" at byte 10
        handle_enter_input_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.cursor_position, 10);
        assert_eq!(r.search_string, "");
        assert_eq!(r.input_search_match_count, 0);
        assert_eq!(r.input_buffer, "the errno error handler");
    }

    #[test]
    fn enter_in_input_search_without_matches_restores_origin_cursor() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "zzz");
        handle_enter_input_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.cursor_position, 4);
    }

    #[test]
    fn escape_from_input_search_restores_insert_and_cursor() {
        // Regression: Escape used to fall through to the `_` arm and land in
        // General, abandoning the edit.
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        handle_input_search_down(&mut r);
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.cursor_position, 4);
        assert_eq!(r.search_string, "");
        assert_eq!(r.input_search_match_count, 0);
        assert_eq!(r.input_buffer, "the errno error handler");
    }

    #[test]
    fn input_search_home_end_move_within_the_query() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 0);
        handle_end(&mut r);
        assert_eq!(r.cursor_position, 3); // end of "err", not of the element
        assert_eq!(r.input_buffer, "the errno error handler");
    }

    #[test]
    fn input_search_delete_forward_edits_the_query() {
        let mut r = make_input_search_renderer();
        enter_input_search(&mut r, "err");
        r.cursor_position = 0;
        handle_delete_forward(&mut r);
        assert_eq!(r.search_string, "rr");
        assert_eq!(r.input_buffer, "the errno error handler");
    }

    // -----------------------------------------------------------------------
    // find_matches_ci (moved here from view.rs — shared with scroll search)
    // -----------------------------------------------------------------------

    #[test]
    fn find_matches_ci_basic_and_case_insensitive() {
        assert_eq!(
            find_matches_ci("Hello hello", "hello"),
            vec![(0, 5), (6, 5)]
        );
        assert_eq!(find_matches_ci("abc", "xyz"), vec![]);
        assert_eq!(find_matches_ci("abc", ""), vec![]);
    }

    /// Plain text is searched a quicker way than text with other letters in it.
    #[test]
    fn find_matches_ci_is_the_same_for_plain_text() {
        for text in ["aAaa b", "The other THE", "", "-", "kK"] {
            for query in ["a", "aa", "the", "E", "é", "\u{212a}", "x", " "] {
                assert_eq!(
                    find_matches_ci(text, query),
                    find_matches_ci(&format!("{text}é"), query)
                        .into_iter()
                        .filter(|(at, len)| at + len <= text.len())
                        .collect::<Vec<_>>(),
                    "{query:?} in {text:?}"
                );
            }
        }
    }

    #[test]
    fn find_matches_ci_handles_multibyte_chars() {
        // Regression: matching must not slice inside a multi-byte char (`—`).
        let text = "open the view — a read-only list";
        let m = find_matches_ci(text, "read");
        let idx = text.find("read").unwrap();
        assert_eq!(m, vec![(idx, 4)]);
        // A query that scans past the em-dash must not panic.
        assert!(find_matches_ci(text, "zzz").is_empty());
    }

    // -----------------------------------------------------------------------
    // handle_up / handle_down (advanced — with actual list)
    // -----------------------------------------------------------------------

    #[test]
    fn up_in_simple_search_decrements_list_index() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 3;
        r.sync_current_id_from_list();
        handle_up(&mut r);
        assert_eq!(r.list_index, 2);
    }

    #[test]
    fn up_at_zero_stays_in_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_up(&mut r);
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn down_in_simple_search_increments_list_index() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_down(&mut r);
        assert_eq!(r.list_index, 1);
    }

    #[test]
    fn down_at_max_stays_in_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        let last = r.active_list_len() - 1;
        r.list_index = last;
        handle_down(&mut r);
        assert_eq!(r.list_index, last);
    }

    // -----------------------------------------------------------------------
    // search_origin_id — first-match jump and Escape restore
    // -----------------------------------------------------------------------

    #[test]
    fn simple_search_typing_resets_to_top_match() {
        let mut r = make_renderer();
        // Start at item 2 (index 2)
        r.list_index = 2;
        r.sync_current_id_from_list();
        handle_tab(&mut r); // enters SimpleSearch, saves search_origin_id
        // Type "2" — only "item 2" matches, becomes the sole filtered item
        handle_input(&mut r, "2");
        assert_eq!(r.list_index, 0, "list_index should snap to 0 (top match)");
    }

    #[test]
    fn simple_search_backspace_resets_to_top_match() {
        let mut r = make_renderer();
        handle_tab(&mut r);
        handle_input(&mut r, "12"); // "item 1" and "item 2" match; top is 0
        r.list_index = 1; // manually move down
        handle_backspace(&mut r); // back to "1"; re-filters
        assert_eq!(
            r.list_index, 0,
            "list_index should snap to 0 after backspace"
        );
    }

    #[test]
    fn escape_from_simple_search_restores_origin_id() {
        let mut r = make_renderer();
        // Start at list index 2 (item 2)
        r.list_index = 2;
        r.sync_current_id_from_list();
        let origin_last = r.current_id.last().unwrap_or(0);
        handle_tab(&mut r); // saves search_origin_id = current_id at item 2
        // Navigate within search — moves list_index (and current_id.last) to 0
        handle_input(&mut r, "0");
        assert_eq!(r.list_index, 0);
        // Escape should restore current_id to the pre-search position
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(
            r.current_id.last().unwrap_or(99),
            origin_last,
            "current_id.last() should be restored to item index before search"
        );
    }

    #[test]
    fn escape_from_extended_search_restores_origin_id() {
        let mut r = make_renderer();
        r.list_index = 2;
        r.sync_current_id_from_list();
        let origin_last = r.current_id.last().unwrap_or(0);
        // Enter ExtendedSearch from General — saves search_origin_id
        r.coordinate = Coordinate::General;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        // Type something so list_index moves to 0
        handle_input(&mut r, "0");
        // Escape restores origin
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(
            r.current_id.last().unwrap_or(99),
            origin_last,
            "current_id.last() should be restored to item index before search"
        );
    }

    #[test]
    fn tab_saves_search_origin_id() {
        let mut r = make_renderer();
        r.list_index = 1;
        r.sync_current_id_from_list();
        let expected = r.current_id.clone();
        handle_tab(&mut r);
        assert_eq!(r.search_origin_id, expected);
    }

    #[test]
    fn ctrl_f_from_general_saves_search_origin_id() {
        let mut r = make_renderer();
        r.list_index = 1;
        r.sync_current_id_from_list();
        let expected = r.current_id.clone();
        r.coordinate = Coordinate::General;
        handle_ctrl_f(&mut r);
        assert_eq!(r.search_origin_id, expected);
    }

    #[test]
    fn ctrl_f_selects_focused_element_in_flattened_list() {
        // provider > [ section > [child 0], item A ]. An earlier sibling
        // (section) carries a child, so the flattened extended-search list is
        // [section, child 0, item A] — "item A" sits at flattened index 2 even
        // though its layer index (current_id.last()) is 1.
        let mut root = FfonElement::new_obj("provider");
        let mut section = FfonElement::new_obj("section");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("child 0"));
        root.as_obj_mut().unwrap().push(section);
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("item A"));

        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        // Focus "item A" — layer index 1.
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(1);
            id
        };
        list::create_list_current_layer(&mut r);
        r.coordinate = Coordinate::General;

        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert_eq!(
            r.list_index, 2,
            "extended search should open on the focused element's flattened index"
        );
        let item = r.current_list_item().expect("a list item is selected");
        assert_eq!(
            item.label, "- item A",
            "extended search should open on the focused element, not an earlier row"
        );
    }

    #[test]
    fn ctrl_f_from_simple_search_preserves_search_origin_id() {
        let mut r = make_renderer();
        r.list_index = 2;
        r.sync_current_id_from_list();
        handle_tab(&mut r); // saves origin at index 2
        let saved = r.search_origin_id.clone();
        // Navigate within search (moves current_id)
        handle_down(&mut r);
        // Now enter ExtendedSearch via Ctrl+F from SimpleSearch
        handle_ctrl_f(&mut r);
        assert_eq!(
            r.search_origin_id, saved,
            "search_origin_id must not be overwritten when chaining Simple→Extended search"
        );
    }

    // -----------------------------------------------------------------------
    // Clipboard — Ctrl+C / Ctrl+X / Ctrl+V
    // -----------------------------------------------------------------------

    /// Set up an General renderer whose list shows `items` as string children
    /// of provider 0. `list_index` is left at 0 (first child).
    fn make_editor_with_items(items: &[&str]) -> AppRenderer {
        use sicompass_sdk::ffon::IdArray;
        let mut root = FfonElement::new_obj("test");
        for &item in items {
            root.as_obj_mut().unwrap().push(FfonElement::new_str(item));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.coordinate = Coordinate::General;
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;
        crate::list::create_list_current_layer(&mut r);
        r.list_index = 0;
        r
    }

    // --- Ctrl+C element mode ---

    #[test]
    fn ctrl_c_copies_first_element_to_clipboard() {
        let mut r = make_editor_with_items(&["hello", "world"]);
        handle_ctrl_c(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("hello".to_string())));
        // ffon unchanged
        assert_eq!(r.ffon[0].as_obj().unwrap().children.len(), 2);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_c_copies_second_element() {
        let mut r = make_editor_with_items(&["first", "second"]);
        r.list_index = 1;
        handle_ctrl_c(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("second".to_string())));
    }

    #[test]
    fn ctrl_c_copies_object_element() {
        use sicompass_sdk::ffon::IdArray;
        let mut root = FfonElement::new_obj("test");
        let mut section = FfonElement::new_obj("mykey");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("child"));
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("first"));
        root.as_obj_mut().unwrap().push(section);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.coordinate = Coordinate::General;
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;
        crate::list::create_list_current_layer(&mut r);
        r.list_index = 1; // second child = "mykey" object
        handle_ctrl_c(&mut r);
        let clip = r.clipboard.as_ref().unwrap();
        assert!(clip.is_obj());
        assert_eq!(clip.as_obj().unwrap().key, "mykey");
        assert_eq!(clip.as_obj().unwrap().children.len(), 1);
    }

    #[test]
    fn ctrl_c_replaces_previous_clipboard() {
        let mut r = make_editor_with_items(&["first", "second"]);
        r.list_index = 0;
        handle_ctrl_c(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("first".to_string())));
        r.list_index = 1;
        handle_ctrl_c(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("second".to_string())));
    }

    // --- Ctrl+C text mode (selection) ---

    #[test]
    fn ctrl_c_text_no_selection_does_nothing() {
        let mut r = make_input_renderer("hello");
        r.needs_redraw = false;
        handle_ctrl_c(&mut r);
        // no selection → nothing happens
        assert_eq!(r.input_buffer, "hello");
        assert!(!r.needs_redraw);
    }

    #[test]
    fn ctrl_c_text_with_selection_sets_needs_redraw() {
        let mut r = make_input_renderer("hello world");
        r.selection_anchor = Some(0);
        r.cursor_position = 5;
        handle_ctrl_c(&mut r);
        // buffer unchanged (copy, not cut)
        assert_eq!(r.input_buffer, "hello world");
        assert!(r.needs_redraw);
    }

    // --- Ctrl+X element mode ---

    #[test]
    fn ctrl_x_sets_clipboard_in_general() {
        let mut r = make_editor_with_items(&["first", "second", "third"]);
        r.list_index = 1;
        handle_ctrl_x(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("second".to_string())));
        assert!(r.needs_redraw);
    }

    // --- Ctrl+X text mode ---

    #[test]
    fn ctrl_x_text_cuts_selection() {
        let mut r = make_input_renderer("hello world");
        r.selection_anchor = Some(6);
        r.cursor_position = 11;
        handle_ctrl_x(&mut r);
        assert_eq!(r.input_buffer, "hello ");
        assert_eq!(r.cursor_position, 6);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_x_text_no_selection_does_nothing() {
        let mut r = make_input_renderer("hello");
        r.needs_redraw = false;
        handle_ctrl_x(&mut r);
        assert_eq!(r.input_buffer, "hello");
        assert!(!r.needs_redraw);
    }

    #[test]
    fn ctrl_x_text_cuts_middle_selection() {
        let mut r = make_input_renderer("abcdefgh");
        r.selection_anchor = Some(2);
        r.cursor_position = 5;
        handle_ctrl_x(&mut r);
        assert_eq!(r.input_buffer, "abfgh");
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn ctrl_x_text_reverse_selection_cuts_correctly() {
        // anchor > cursor (reverse selection)
        let mut r = make_input_renderer("hello world");
        r.selection_anchor = Some(11);
        r.cursor_position = 6;
        handle_ctrl_x(&mut r);
        assert_eq!(r.input_buffer, "hello ");
        assert_eq!(r.cursor_position, 6);
    }

    // --- Ctrl+V element mode ---

    #[test]
    fn ctrl_v_element_mode_sets_needs_redraw() {
        let mut r = make_editor_with_items(&["original"]);
        r.clipboard = Some(FfonElement::Str("pasted".to_string()));
        handle_ctrl_v(&mut r);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_v_element_mode_no_clipboard_still_redraws() {
        // In Rust, handle_ctrl_v in General always calls update_state(Paste)
        // and sets needs_redraw regardless of whether clipboard is set.
        let mut r = make_editor_with_items(&["original"]);
        r.clipboard = None;
        handle_ctrl_v(&mut r);
        assert!(r.needs_redraw);
    }

    // --- Ctrl+V text mode (no clipboard path) ---

    #[test]
    fn ctrl_v_text_no_clipboard_does_nothing() {
        // Without a real SDL clipboard, handle_ctrl_v returns early.
        // Verify no crash and no buffer modification.
        let mut r = make_input_renderer("hello");
        r.cursor_position = 5;
        let before = r.input_buffer.clone();
        handle_ctrl_v(&mut r);
        // Buffer unchanged (no SDL clipboard available in tests)
        assert_eq!(r.input_buffer, before);
    }

    // --- Ctrl+X actually removes element from FFON ---

    #[test]
    fn ctrl_x_removes_element_from_ffon() {
        let mut r = make_editor_with_items(&["first", "second", "third"]);
        r.list_index = 1;
        r.sync_current_id_from_list();
        let before_len = r.ffon[0].as_obj().unwrap().children.len();
        handle_ctrl_x(&mut r);
        let after_len = r.ffon[0].as_obj().unwrap().children.len();
        assert_eq!(after_len, before_len - 1);
    }

    #[test]
    fn ctrl_x_cut_first_element_cursor_stays_at_zero() {
        let mut r = make_editor_with_items(&["a", "b", "c"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        handle_ctrl_x(&mut r);
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn ctrl_x_cut_last_element_cursor_adjusts() {
        let mut r = make_editor_with_items(&["a", "b", "c"]);
        r.list_index = 2;
        r.sync_current_id_from_list();
        handle_ctrl_x(&mut r);
        let new_len = r.ffon[0].as_obj().unwrap().children.len();
        assert!(r.list_index < new_len.max(1));
    }

    // --- Ctrl+V actually replaces element ---

    #[test]
    fn ctrl_v_paste_replaces_current_element() {
        let mut r = make_editor_with_items(&["original"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        r.clipboard = Some(FfonElement::Str("pasted".to_string()));
        handle_ctrl_v(&mut r);
        let elem = &r.ffon[0].as_obj().unwrap().children[0];
        assert_eq!(elem.as_str(), Some("pasted"));
    }

    // --- Integration: copy then paste ---

    #[test]
    fn clipboard_integration_copy_then_paste() {
        let mut r = make_editor_with_items(&["alpha", "beta"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        handle_ctrl_c(&mut r);
        r.list_index = 1;
        r.sync_current_id_from_list();
        handle_ctrl_v(&mut r);
        let elem = &r.ffon[0].as_obj().unwrap().children[1];
        assert_eq!(elem.as_str(), Some("alpha"));
    }

    #[test]
    fn clipboard_integration_cut_then_paste() {
        let mut r = make_editor_with_items(&["alpha", "beta"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        handle_ctrl_x(&mut r);
        assert_eq!(r.clipboard, Some(FfonElement::Str("alpha".to_string())));
        // After cut, "beta" is at index 0
        crate::list::create_list_current_layer(&mut r);
        r.list_index = 0;
        r.sync_current_id_from_list();
        handle_ctrl_v(&mut r);
        let elem = &r.ffon[0].as_obj().unwrap().children[0];
        assert_eq!(elem.as_str(), Some("alpha"));
    }

    #[test]
    fn clipboard_integration_multiple_pastes() {
        let mut r = make_editor_with_items(&["src", "dst1", "dst2"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        handle_ctrl_c(&mut r);
        r.list_index = 1;
        r.sync_current_id_from_list();
        handle_ctrl_v(&mut r);
        crate::list::create_list_current_layer(&mut r);
        r.list_index = 2;
        r.sync_current_id_from_list();
        handle_ctrl_v(&mut r);
        let children = &r.ffon[0].as_obj().unwrap().children;
        assert_eq!(children[1].as_str(), Some("src"));
        assert_eq!(children[2].as_str(), Some("src"));
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_home / handle_ctrl_end (filtered list variants)
    // -----------------------------------------------------------------------

    fn make_renderer_with_items(items: &[&str]) -> AppRenderer {
        let mut root = FfonElement::new_obj("provider");
        for item in items {
            root.as_obj_mut().unwrap().push(FfonElement::new_str(*item));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn ctrl_home_filtered_list_jumps_to_first() {
        let mut r = make_renderer_with_items(&["a", "b", "c", "d", "e"]);
        // Simulate a filtered list with 3 matches
        r.filtered_list_indices = vec![1, 2, 3];
        r.list_index = 2;
        handle_ctrl_home(&mut r);
        assert_eq!(r.list_index, 0);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_home_empty_list_no_change() {
        let mut r = AppRenderer::new();
        r.ffon = vec![FfonElement::new_obj("empty")];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.list_index = 0;
        handle_ctrl_home(&mut r);
        assert_eq!(r.list_index, 0);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_end_filtered_list_jumps_to_last_filtered() {
        let mut r = make_renderer_with_items(&["a", "b", "c", "d", "e"]);
        // Simulate a filtered list with 3 matches (indices 1,2,3 → display index 0,1,2)
        r.filtered_list_indices = vec![1, 2, 3];
        r.list_index = 0;
        handle_ctrl_end(&mut r);
        assert_eq!(r.list_index, 2); // filteredListCount - 1
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_delete (no-history variant)
    // -----------------------------------------------------------------------

    #[test]
    fn delete_no_history_passes_none() {
        let mut r = make_renderer_with_items(&["item"]);
        r.list_index = 0;
        r.sync_current_id_from_list();
        // Should not panic; just verify it sets needs_redraw
        handle_delete(&mut r, History::None);
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_tab (new variants)
    // -----------------------------------------------------------------------

    #[test]
    fn tab_noop_in_scroll_search_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::ScrollSearch);
    }

    #[test]
    fn tab_from_editor_enters_simple_search() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_tab(&mut r);
        assert_eq!(r.coordinate, Coordinate::SimpleSearch);
        assert_eq!(r.previous_coordinate, Coordinate::General);
        // handle_tab passes the current item label as context.
        assert_eq!(announced_text(&r).as_deref(), Some("search mode - item 0"));
    }

    // -----------------------------------------------------------------------
    // handle_escape (new variants)
    // -----------------------------------------------------------------------

    #[test]
    fn escape_from_insert_with_default_previous_goes_to_general() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_from_simple_search_returns_to_previous() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.previous_coordinate = Coordinate::General;
        // Simulate the origin id saved when search was entered (item at index 3)
        r.search_origin_id = {
            let mut id = r.current_id.clone();
            id.set_last(3);
            id
        };
        // Simulate search having moved current_id to a different position
        r.current_id.set_last(1);
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        // list_index should be restored to the origin id, not the mid-search position
        assert_eq!(r.list_index, 3);
    }

    #[test]
    fn escape_from_unknown_with_general_previous() {
        // General + previousCoordinate=General → General
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_from_unknown_defaults_to_editor() {
        // General + previousCoordinate=General → General
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
    }

    #[test]
    fn escape_from_dashboard_returns_to_previous() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Dashboard;
        r.previous_coordinate = Coordinate::General;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.needs_redraw);
    }

    // Stub provider whose `dashboard_kind` is configurable and which counts
    // `leave_dashboard` invocations. Used by the two tests below to verify
    // that the merged escape arm only calls `leave_dashboard` for the
    // interactive flavor.
    struct DashboardProv {
        kind: sicompass_sdk::DashboardKind,
        leave_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl sicompass_sdk::provider::Provider for DashboardProv {
        fn name(&self) -> &str {
            "dashboardprov"
        }
        fn display_name(&self) -> String {
            "dashboardprov".to_owned()
        }
        fn fetch(&mut self) -> Vec<sicompass_sdk::ffon::FfonElement> {
            vec![]
        }
        fn dashboard_kind(&self) -> sicompass_sdk::DashboardKind {
            self.kind
        }
        fn leave_dashboard(&mut self) {
            self.leave_count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn escape_from_dashboard_calls_leave_when_interactive() {
        use sicompass_sdk::ffon::IdArray;
        let leave_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut r = AppRenderer::new();
        r.providers.push(Box::new(DashboardProv {
            kind: sicompass_sdk::DashboardKind::Interactive,
            leave_count: std::sync::Arc::clone(&leave_count),
        }));
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r.coordinate = Coordinate::Dashboard;
        r.previous_coordinate = Coordinate::General;
        r.dashboard_cell_size = (80, 24);

        handle_escape(&mut r);

        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(
            leave_count.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "leave_dashboard should be called exactly once for interactive providers"
        );
        assert_eq!(
            r.dashboard_cell_size,
            (0, 0),
            "dashboard_cell_size should be reset on interactive leave"
        );
    }

    #[test]
    fn escape_from_dashboard_skips_leave_when_image() {
        use sicompass_sdk::ffon::IdArray;
        let leave_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut r = AppRenderer::new();
        r.providers.push(Box::new(DashboardProv {
            kind: sicompass_sdk::DashboardKind::Image,
            leave_count: std::sync::Arc::clone(&leave_count),
        }));
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r.coordinate = Coordinate::Dashboard;
        r.previous_coordinate = Coordinate::General;

        handle_escape(&mut r);

        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(
            leave_count.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "leave_dashboard should NOT be called for image providers"
        );
    }

    #[test]
    fn escape_from_scroll_search_resets_match_counts() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 2;
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::Scroll);
        assert_eq!(r.scroll_search_match_count, 0);
        assert_eq!(r.scroll_search_current_match, 0);
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_f (new variants)
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_f_noop_in_command_mode() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Command;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::Command);
    }

    #[test]
    fn ctrl_f_from_simple_search_preserves_previous() {
        // C: when coming from SimpleSearch, don't overwrite previousCoordinate
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.previous_coordinate = Coordinate::General;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ExtendedSearch);
        assert_eq!(r.previous_coordinate, Coordinate::General); // not overwritten
    }

    #[test]
    fn ctrl_f_from_scroll_resets_search_state() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 3;
        handle_ctrl_f(&mut r);
        assert_eq!(r.coordinate, Coordinate::ScrollSearch);
        assert_eq!(r.scroll_search_match_count, 0);
        assert_eq!(r.scroll_search_current_match, 0);
    }

    // -----------------------------------------------------------------------
    // handle_up (new variants: scroll search, scroll, command mode)
    // -----------------------------------------------------------------------

    #[test]
    fn up_in_scroll_search_wraps_to_last() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 0;
        handle_up(&mut r);
        assert_eq!(r.scroll_search_current_match, 4); // wraps to last
    }

    #[test]
    fn up_in_scroll_search_decrements() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 3;
        handle_up(&mut r);
        assert_eq!(r.scroll_search_current_match, 2);
    }

    #[test]
    fn up_in_scroll_mode_decrements_offset() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        // step = cached_line_height (20); start above step so clamp doesn't apply
        r.text_scroll_offset = 50;
        handle_up(&mut r);
        assert_eq!(r.text_scroll_offset, 30); // 50 - 20
    }

    #[test]
    fn up_in_scroll_mode_clamps_at_zero() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Scroll;
        r.text_scroll_offset = 0;
        handle_up(&mut r);
        assert_eq!(r.text_scroll_offset, 0);
    }

    #[test]
    fn up_in_search_clears_error_message() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.error_message = "some error".to_owned();
        r.list_index = 2;
        handle_up(&mut r);
        assert!(r.error_message.is_empty());
    }

    #[test]
    fn up_in_command_mode_no_id_copy() {
        // In command mode, listIndex decrements but currentId is NOT updated
        let mut r = make_renderer_with_items(&["a", "b", "c", "d", "e"]);
        r.coordinate = Coordinate::Command;
        r.list_index = 2;
        let saved_id = r.current_id.clone();
        handle_up(&mut r);
        assert_eq!(r.list_index, 1);
        assert_eq!(r.current_id, saved_id); // currentId unchanged
    }

    #[test]
    fn up_in_general_sets_needs_redraw() {
        // General calls updateState(ArrowUp); just verify no crash + needsRedraw
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_up(&mut r);
        assert!(r.needs_redraw);
    }

    #[test]
    fn up_noop_in_insert_mode_but_redraws() {
        // C: insert modes set needsRedraw but don't call updateState
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        handle_up(&mut r);
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_down (new variants)
    // -----------------------------------------------------------------------

    #[test]
    fn down_in_scroll_search_wraps_to_first() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 4;
        handle_down(&mut r);
        assert_eq!(r.scroll_search_current_match, 0); // wraps to first
    }

    #[test]
    fn down_in_scroll_search_increments() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::ScrollSearch;
        r.scroll_search_match_count = 5;
        r.scroll_search_current_match = 2;
        handle_down(&mut r);
        assert_eq!(r.scroll_search_current_match, 3);
    }

    #[test]
    fn down_in_command_mode_no_id_copy() {
        let mut r = make_renderer_with_items(&["a", "b", "c", "d", "e"]);
        r.coordinate = Coordinate::Command;
        r.list_index = 1;
        let saved_id = r.current_id.clone();
        handle_down(&mut r);
        assert_eq!(r.list_index, 2);
        assert_eq!(r.current_id, saved_id); // currentId unchanged
    }

    #[test]
    fn down_in_general_sets_needs_redraw() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::General;
        handle_down(&mut r);
        assert!(r.needs_redraw);
    }

    #[test]
    fn down_noop_in_insert() {
        // Insert: down does nothing (no updateState, no listIndex change)
        let mut r = make_renderer_with_items(&["a", "b", "c"]);
        r.coordinate = Coordinate::Insert;
        r.list_index = 1;
        handle_down(&mut r);
        assert_eq!(r.list_index, 1); // unchanged
    }

    #[test]
    fn down_uses_filtered_count_as_max() {
        // ExtendedSearch with filtered list: can't go past filteredListCount - 1
        let mut r = make_renderer_with_items(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
        r.coordinate = Coordinate::ExtendedSearch;
        // Simulate 3 filtered matches (display indices 0, 1, 2)
        r.filtered_list_indices = vec![0, 1, 2];
        r.list_index = 2; // already at max filtered index
        handle_down(&mut r);
        assert_eq!(r.list_index, 2); // can't go further
    }

    // ---- UTF-8 cursor movement (mirrors C test_handlers.c utf8_* tests) ----

    // Rust doesn't have standalone utf8_char_length/utf8_move_forward/backward
    // functions — the behavior is tested through cursor operations.

    #[test]
    fn utf8_char_length_ascii() {
        // ASCII char is 1 byte
        let s = "A";
        let len = s.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        assert_eq!(len, 1);
    }

    #[test]
    fn utf8_char_length_two_byte() {
        // "é" (U+00E9) is 2 bytes
        let s = "\u{00E9}";
        let len = s.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        assert_eq!(len, 2);
    }

    #[test]
    fn utf8_char_length_three_byte() {
        // "€" (U+20AC) is 3 bytes
        let s = "\u{20AC}";
        let len = s.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        assert_eq!(len, 3);
    }

    #[test]
    fn utf8_char_length_four_byte() {
        // "𝄞" (U+1D11E) is 4 bytes
        let s = "\u{1D11E}";
        let len = s.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        assert_eq!(len, 4);
    }

    #[test]
    fn utf8_char_length_at_offset() {
        // "Aé" — char at byte offset 1 is "é" (2 bytes)
        let s = "A\u{00E9}";
        let len = s[1..].chars().next().map(|c| c.len_utf8()).unwrap_or(0);
        assert_eq!(len, 2);
    }

    #[test]
    fn utf8_move_backward_at_start() {
        // At position 0, backspace is a no-op
        let mut r = make_input_renderer("hello");
        r.cursor_position = 0;
        handle_backspace(&mut r);
        assert_eq!(r.cursor_position, 0);
        assert_eq!(r.input_buffer, "hello");
    }

    #[test]
    fn utf8_move_backward_ascii() {
        // From byte 3 in "hello", backspace moves to byte 2
        let mut r = make_input_renderer("hello");
        r.cursor_position = 3;
        handle_backspace(&mut r);
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn utf8_move_backward_two_byte_char() {
        // "Aé": backspace from end (byte 3) removes "é", cursor at byte 1
        let mut r = make_input_renderer("A\u{00E9}");
        r.cursor_position = 3;
        handle_backspace(&mut r);
        assert_eq!(r.cursor_position, 1);
        assert_eq!(r.input_buffer, "A");
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_i
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_i_single_tap_performs_insert() {
        let mut r = AppRenderer::new();
        r.last_keypress_time = 0; // ensure no double-tap
        r.coordinate = Coordinate::General;
        handle_ctrl_i(&mut r, History::None);
        assert!(r.needs_redraw);
        assert!(r.last_keypress_time > 0);
    }

    #[test]
    fn ctrl_i_double_tap_updates_timer() {
        let mut r = AppRenderer::new();
        // Simulate first tap just happened (set time far in the past so next call is a "second tap"
        // within DELTA_MS by setting it to now so the delta is near zero)
        let before = sdl_ticks();
        r.last_keypress_time = before; // within DELTA_MS of the upcoming call
        handle_ctrl_i(&mut r, History::None);
        // After double-tap the timer should be updated to "now" (>= before)
        assert!(r.last_keypress_time >= before);
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // navigate_to_path (provider.rs) — tested via handler indirectly
    // handle_save_as_provider_config
    // -----------------------------------------------------------------------

    #[test]
    fn save_as_sets_pending_when_filebrowser_present() {
        use sicompass_sdk::ffon::{FfonElement, FfonObject};
        use sicompass_sdk::provider::Provider;
        struct FbProv;
        impl Provider for FbProv {
            fn name(&self) -> &str {
                "filebrowser"
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                vec![]
            }
            fn current_path(&self) -> &str {
                "/"
            }
            fn set_current_path(&mut self, _: &str) {}
        }

        let fb_root = FfonElement::Obj(FfonObject {
            key: "file browser".to_string(),
            children: vec![],
        });
        let src_root = FfonElement::Obj(FfonObject {
            key: "myprov".to_string(),
            children: vec![],
        });
        let mut r = AppRenderer::new();
        r.ffon = vec![fb_root, src_root];
        r.providers.push(Box::new(FbProv));
        // Navigate to provider 1 (source)
        r.current_id = {
            let mut id = IdArray::new();
            id.push(1);
            id.push(0);
            id
        };
        // Set save_folder_path to the platform temp dir (guaranteed to exist)
        r.save_folder_path = std::env::temp_dir().to_string_lossy().into_owned();

        handle_save_as_provider_config(&mut r);

        assert!(r.pending_file_browser_save_as, "save-as flag should be set");
        assert_eq!(r.save_as_source_root_idx, 1);
    }

    #[test]
    fn save_as_no_filebrowser_sets_error() {
        let mut r = AppRenderer::new();
        handle_save_as_provider_config(&mut r);
        assert!(!r.error_message.is_empty());
        assert!(!r.pending_file_browser_save_as);
        // It says where the file browser comes from now.
        assert_eq!(r.error_message, NO_FILE_BROWSER);
        assert!(NO_FILE_BROWSER.contains("store"));
    }

    // -----------------------------------------------------------------------
    // resolve_save_folder
    // -----------------------------------------------------------------------

    #[test]
    fn resolve_save_folder_absolute_path_unchanged() {
        let abs = std::env::temp_dir().join("custom_save_dir");
        let abs_str = abs.to_string_lossy().into_owned();
        let mut r = AppRenderer::new();
        r.save_folder_path = abs_str.clone();
        let result = resolve_save_folder(&r);
        assert_eq!(result, abs_str);
    }

    #[test]
    fn resolve_save_folder_relative_appends_home() {
        let mut r = AppRenderer::new();
        r.save_folder_path = "Documents".to_owned();
        let result = resolve_save_folder(&r);
        // Should contain "Documents" as the final path component
        let ends_with = result.ends_with("/Documents") || result.ends_with("\\Documents");
        assert!(ends_with, "got: {result}");
    }

    #[test]
    fn resolve_save_folder_empty_returns_downloads() {
        let r = AppRenderer::new(); // save_folder_path is empty
        let result = resolve_save_folder(&r);
        // Should be some real path (Downloads or /tmp fallback)
        assert!(!result.is_empty());
    }

    #[test]
    fn utf8_move_backward_three_byte_char() {
        // "A€": backspace from end (byte 4) removes "€", cursor at byte 1
        let mut r = make_input_renderer("A\u{20AC}");
        r.cursor_position = 4;
        handle_backspace(&mut r);
        assert_eq!(r.cursor_position, 1);
        assert_eq!(r.input_buffer, "A");
    }

    #[test]
    fn utf8_move_forward_ascii() {
        // Shift+Right on ASCII "hello" from pos 0 moves to pos 1
        let mut r = make_input_renderer("hello");
        r.cursor_position = 0;
        handle_shift_right(&mut r);
        assert_eq!(r.cursor_position, 1);
    }

    #[test]
    fn utf8_move_forward_at_end() {
        // Shift+Right at end is a no-op
        let mut r = make_input_renderer("hello");
        r.cursor_position = 5;
        handle_shift_right(&mut r);
        assert_eq!(r.cursor_position, 5);
    }

    // -----------------------------------------------------------------------
    // announce_char / per-character announcements

    /// Strip the parity sentinel (U+200B) that `announce_char` and
    /// `speak_mode_change` append to force a tree diff on consecutive identical
    /// announcements. Tests use this so they can assert the logical text without
    /// caring about which parity cycle they're on.
    fn announced_text(r: &AppRenderer) -> Option<String> {
        r.pending_announcement
            .as_deref()
            .map(|s| s.trim_end_matches('\u{200B}').to_string())
    }

    #[test]
    fn shift_right_announces_stepped_char() {
        let mut r = make_input_renderer("abc");
        r.cursor_position = 0;
        handle_shift_right(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("a"));
        assert_eq!(r.cursor_position, 1);
    }

    #[test]
    fn shift_left_announces_stepped_char() {
        let mut r = make_input_renderer("abc");
        r.cursor_position = 3;
        handle_shift_left(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("c"));
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn shift_right_announces_multibyte_char() {
        // "ñ" is U+00F1, two bytes in UTF-8
        let mut r = make_input_renderer("ñabc");
        r.cursor_position = 0;
        handle_shift_right(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("ñ"));
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn shift_left_at_zero_no_announcement() {
        let mut r = make_input_renderer("abc");
        r.cursor_position = 0;
        handle_shift_left(&mut r);
        assert_eq!(r.pending_announcement, None);
        assert_eq!(r.cursor_position, 0);
    }

    #[test]
    fn shift_right_at_end_no_announcement() {
        let mut r = make_input_renderer("abc");
        r.cursor_position = 3;
        handle_shift_right(&mut r);
        assert_eq!(r.pending_announcement, None);
        assert_eq!(r.cursor_position, 3);
    }

    #[test]
    fn insert_typing_echoes_the_typed_character() {
        // Regression: Insert mode (web URL bar, form fields, text editor, chat,
        // email compose) used to insert silently — no key echo for the screen
        // reader. Each typed character must now be announced.
        let mut r = make_input_renderer("");
        handle_input(&mut r, "h");
        assert_eq!(announced_text(&r).as_deref(), Some("h"));
        handle_input(&mut r, "i");
        assert_eq!(announced_text(&r).as_deref(), Some("i"));
        assert_eq!(r.input_buffer, "hi");
    }

    /// Where Orca hears the keyboard it says the key, and the app saying it too was every
    /// key twice.
    #[test]
    fn a_typed_key_is_left_to_a_screen_reader_that_hears_the_keyboard() {
        let mut r = make_input_renderer("");
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        handle_input(&mut r, "h");
        assert_eq!(announced_text(&r), None);
        assert_eq!(r.input_buffer, "h", "it is still typed");
    }

    /// Orca with its key echo off says no key, and it must be heard all the same.
    #[test]
    fn a_key_the_screen_reader_leaves_out_is_said_by_the_app() {
        use crate::typing_echo::{Ask, Said};
        let mut r = make_input_renderer("");
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        r.typing_echo.set(Said::NOTHING, false);
        handle_input(&mut r, "h");
        assert_eq!(announced_text(&r).as_deref(), Some("h"));

        // Where it takes speech alone, it gets that, and braille keeps the field.
        r.pending_announcement = None;
        let asked = r.typing_echo.listen();
        r.typing_echo.set(Said::NOTHING, true);
        handle_input(&mut r, "i");
        assert_eq!(asked.try_recv(), Ok(Ask::Speak("i".to_owned())));
        assert_eq!(announced_text(&r), None);
        assert_eq!(r.input_buffer, "hi");

        // A search is no text field to it, so its key is announced, in braille too.
        r.coordinate = Coordinate::ScrollSearch;
        handle_input(&mut r, "j");
        assert_eq!(announced_text(&r).as_deref(), Some("j"));
        assert!(asked.try_recv().is_err());
    }

    /// NVDA with "speak typed characters" off: the user wants no key said, so the app says
    /// none either, in a field, in a search and in a password. A paste is still said.
    #[test]
    fn no_key_is_said_when_nvda_echo_is_off() {
        let mut r = make_input_renderer("");
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        r.typing_echo.set(crate::typing_echo::Said::NOTHING, false);
        r.typing_echo.set_quiet(true);
        handle_input(&mut r, "h");
        assert_eq!(announced_text(&r), None);
        assert_eq!(r.input_buffer, "h", "it is still typed");

        r.input_is_password = true;
        handle_input(&mut r, "i");
        assert_eq!(announced_text(&r), None);
        r.input_is_password = false;

        insert_pasted_text(&mut r, "XY");
        assert_eq!(announced_text(&r).as_deref(), Some("XY"));
        r.pending_announcement = None;

        r.coordinate = Coordinate::ScrollSearch;
        handle_input(&mut r, "j");
        assert_eq!(announced_text(&r), None);
    }

    /// A paste is no key, so nothing else says it. Even one character.
    #[test]
    fn pasted_text_is_said_and_inserted_at_the_caret() {
        let mut r = make_input_renderer("ab");
        r.cursor_position = 1;
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        insert_pasted_text(&mut r, "XY");
        assert_eq!(r.input_buffer, "aXYb");
        assert_eq!(r.cursor_position, 3);
        assert_eq!(announced_text(&r).as_deref(), Some("XY"));
        insert_pasted_text(&mut r, "Z");
        assert_eq!(announced_text(&r).as_deref(), Some("Z"));
    }

    #[test]
    fn a_pasted_password_is_masked() {
        let mut r = make_input_renderer("");
        r.input_is_password = true;
        insert_pasted_text(&mut r, "secret");
        assert_eq!(r.input_buffer, "secret");
        assert_eq!(announced_text(&r).as_deref(), Some("******"));
    }

    /// Orca does not say what it cannot hear as one key.
    #[test]
    fn a_paste_is_still_said_where_the_keyboard_is_heard() {
        let mut r = make_input_renderer("");
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        handle_input(&mut r, "hello");
        assert_eq!(announced_text(&r).as_deref(), Some("hello"));
    }

    /// Orca stays silent in a password field, so the `*` is the only feedback there is.
    #[test]
    fn a_password_key_is_still_said_where_the_keyboard_is_heard() {
        let mut r = make_input_renderer("");
        r.input_is_password = true;
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        handle_input(&mut r, "s");
        assert_eq!(announced_text(&r).as_deref(), Some("*"));
    }

    #[test]
    fn insert_typing_masks_password_characters() {
        let mut r = make_input_renderer("");
        r.input_is_password = true;
        handle_input(&mut r, "s");
        assert_eq!(announced_text(&r).as_deref(), Some("*"));
    }

    /// The greeter's "show password" box: what is typed is echoed, but the
    /// field is still a password, so the buffer is still zeroized and the
    /// element still carries `<password>`.
    #[test]
    fn a_revealed_password_is_echoed_but_stays_a_password() {
        use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};

        let mut root = FfonElement::new_obj("login".to_owned());
        root.as_obj_mut().unwrap().push(FfonElement::Str(format!(
            "Password: {}",
            tags::format_password("")
        )));
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = IdArray::new();
        r.current_id.push(0);
        r.current_id.push(0);
        r.password_revealed = true;
        populate_input_buffer(&mut r);
        begin_insert_session(&mut r);
        r.coordinate = Coordinate::Insert;

        assert!(r.input_is_password, "still a password field");
        assert!(!r.masks_input());
        handle_input(&mut r, "s");
        assert_eq!(announced_text(&r).as_deref(), Some("s"));
        handle_input(&mut r, "ab");
        assert_eq!(announced_text(&r).as_deref(), Some("ab"));
        let live = get_ffon_at_id(&r.ffon, &r.current_id).unwrap()[0]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(live, "Password: <password>sab</password>");

        r.password_revealed = false;
        handle_input(&mut r, "x");
        assert_eq!(announced_text(&r).as_deref(), Some("*"), "masked again");
    }

    #[test]
    fn insert_paste_announces_the_whole_run() {
        let mut r = make_input_renderer("");
        handle_input(&mut r, "abc"); // multi-char (paste / IME commit)
        assert_eq!(announced_text(&r).as_deref(), Some("abc"));
        assert_eq!(r.input_buffer, "abc");
    }

    #[test]
    fn insert_backspace_announces_deleted_character() {
        let mut r = make_input_renderer("hi");
        r.cursor_position = 2;
        handle_backspace(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("i"));
        assert_eq!(r.input_buffer, "h");
    }

    /// A screen reader that reads the field says these itself.
    #[test]
    fn in_a_field_the_screen_reader_reads_the_app_says_no_move_or_delete() {
        let keys: [fn(&mut AppRenderer); 12] = [
            handle_text_cursor_left,
            handle_text_cursor_right,
            handle_up_insert,
            handle_down_insert,
            handle_shift_up_insert,
            handle_shift_down_insert,
            handle_shift_home,
            handle_home,
            handle_word_right,
            handle_delete_forward,
            handle_backspace,
            handle_delete_word_back,
        ];
        for (i, key) in keys.into_iter().enumerate() {
            let mut r = make_input_renderer("one two\nthree");
            r.keys_heard_by_screen_reader
                .store(true, std::sync::atomic::Ordering::Relaxed);
            r.cursor_position = 5;
            key(&mut r);
            assert_eq!(announced_text(&r), None, "key {i}");
        }
    }

    #[test]
    fn a_paste_is_still_said_in_a_field_the_screen_reader_reads() {
        let mut r = make_input_renderer("");
        r.keys_heard_by_screen_reader
            .store(true, std::sync::atomic::Ordering::Relaxed);
        insert_pasted_text(&mut r, "XY");
        assert_eq!(announced_text(&r).as_deref(), Some("XY"));
    }

    /// The row is what a provider that owns its tree is handed on Enter (notes), so an
    /// edit that left it behind was an edit lost: a note that was only pasted was not
    /// saved, until one more character was typed after it.
    #[test]
    fn every_edit_of_the_text_reaches_the_row() {
        use sicompass_sdk::ffon::get_ffon_at_id;

        type Edit = fn(&mut AppRenderer);
        let edits: [(&str, Edit, &str); 4] = [
            ("paste", |r| insert_pasted_text(r, "a\nb"), "a\nbone two"),
            ("delete", handle_delete_forward, "ne two"),
            ("delete word", handle_delete_word_forward, " two"),
            (
                "cut",
                |r| {
                    r.selection_anchor = Some(4);
                    handle_ctrl_x(r);
                },
                "two",
            ),
        ];
        for (what, edit, want) in edits {
            let mut root = FfonElement::new_obj("notes".to_owned());
            root.as_obj_mut()
                .unwrap()
                .push(FfonElement::Str(tags::format_input("one two")));
            let mut r = AppRenderer::new();
            r.ffon = vec![root];
            r.current_id = IdArray::new();
            r.current_id.push(0);
            r.current_id.push(0);
            populate_input_buffer(&mut r);
            begin_insert_session(&mut r);
            r.coordinate = Coordinate::Insert;
            r.cursor_position = 0;

            edit(&mut r);

            let row = |r: &AppRenderer| {
                get_ffon_at_id(&r.ffon, &r.current_id).unwrap()[0]
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            assert_eq!(row(&r), tags::format_input(&r.input_buffer), "{what}");
            assert_eq!(row(&r), tags::format_input(want), "{what}");
            assert_eq!(r.active_timeline().entries.len(), 1, "{what}: undoable");
        }
    }

    /// Neither the word "blank" nor a short count tells where a password has spaces.
    #[test]
    fn the_spaces_in_a_password_are_stars_too() {
        let say = |text: &str, key: fn(&mut AppRenderer)| {
            let mut r = make_input_renderer(text);
            r.input_is_password = true;
            r.cursor_position = text.len();
            key(&mut r);
            announced_text(&r)
        };
        assert_eq!(say("    ", handle_up_insert).as_deref(), Some("****"));
        assert_eq!(say("    ", handle_home).as_deref(), Some("****"));
        assert_eq!(say(" abc ", handle_shift_home).as_deref(), Some("*****"));
        assert_eq!(
            say(" abc ", handle_delete_word_back).as_deref(),
            Some("*****")
        );
    }

    #[test]
    fn delete_says_the_character_it_took() {
        let mut r = make_input_renderer("ñi");
        handle_delete_forward(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("ñ"));
        assert_eq!(r.input_buffer, "i");
        // Nothing after the caret, so nothing went and nothing new is said.
        r.pending_announcement = None;
        r.cursor_position = 1;
        handle_delete_forward(&mut r);
        assert_eq!(announced_text(&r), None);
    }

    /// Two of the same in a row have to differ, or the second is not spoken.
    #[test]
    fn deleting_the_same_character_twice_is_said_twice() {
        let mut r = make_input_renderer("aa");
        handle_delete_forward(&mut r);
        let first = r.pending_announcement.clone();
        handle_delete_forward(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("a"));
        assert_ne!(r.pending_announcement, first);
    }

    #[test]
    fn deleting_a_selection_says_what_went() {
        for delete in [handle_delete_forward, handle_backspace] {
            let mut r = make_input_renderer("one two three");
            r.selection_anchor = Some(3);
            r.cursor_position = 7;
            delete(&mut r);
            assert_eq!(announced_text(&r).as_deref(), Some("two"));
            assert_eq!(r.input_buffer, "one three");
        }
    }

    #[test]
    fn up_and_down_say_the_line_they_land_on() {
        let mut r = make_input_renderer("first\n\nlast");
        r.cursor_position = 0;
        handle_down_insert(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("blank"));
        handle_down_insert(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("last"));
        handle_up_insert(&mut r);
        handle_up_insert(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("first"));
    }

    /// The line on screen, not the whole paragraph it is a part of.
    #[test]
    fn down_says_the_wrapped_line() {
        let mut r = make_wrapped_renderer();
        r.cursor_position = 0;
        handle_down_insert(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("three"));
    }

    #[test]
    fn growing_the_selection_by_line_says_what_it_passed() {
        let mut r = make_input_renderer("ab cd\n\nef");
        r.cursor_position = 3;
        handle_shift_home(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("ab"));
        handle_shift_end(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("ab cd"));
        handle_shift_down_insert(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("blank"));
        // Already at the start of this empty line: nothing was passed.
        r.pending_announcement = None;
        handle_shift_home(&mut r);
        assert_eq!(announced_text(&r), None);
    }

    #[test]
    fn the_line_keys_and_delete_never_say_a_password() {
        let keys: [fn(&mut AppRenderer); 6] = [
            handle_up_insert,
            handle_down_insert,
            handle_shift_up_insert,
            handle_shift_down_insert,
            handle_shift_home,
            handle_shift_end,
        ];
        for key in keys {
            let mut r = make_input_renderer("s3cret");
            r.input_is_password = true;
            r.cursor_position = 3;
            key(&mut r);
            let said = announced_text(&r).unwrap();
            assert!(!said.is_empty() && said.chars().all(|c| c == '*'), "{said}");
        }
        let mut r = make_input_renderer("s3cret");
        r.input_is_password = true;
        handle_delete_forward(&mut r);
        assert_eq!(announced_text(&r).as_deref(), Some("*"));
    }

    // -----------------------------------------------------------------------
    // handle_file_copy
    // -----------------------------------------------------------------------

    fn make_renderer_with_file_elem(dir: &str, filename: &str) -> AppRenderer {
        use sicompass_sdk::ffon::{FfonElement, FfonObject};
        use sicompass_sdk::provider::Provider;
        struct FbProv {
            path: String,
        }
        impl Provider for FbProv {
            fn name(&self) -> &str {
                "filebrowser"
            }
            fn fetch(&mut self) -> Vec<FfonElement> {
                vec![]
            }
            fn current_path(&self) -> &str {
                &self.path
            }
        }
        let entry = FfonElement::new_str(filename);
        let root_obj = FfonObject {
            key: "file browser".to_string(),
            children: vec![entry],
        };
        let root = FfonElement::Obj(root_obj);
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(FbProv {
            path: dir.to_owned(),
        }));
        r
    }

    #[test]
    fn file_copy_sets_clipboard_path() {
        let mut r = make_renderer_with_file_elem("/home/user/docs", "report.pdf");
        handle_file_copy(&mut r);
        assert_eq!(r.file_clipboard_path, "/home/user/docs/report.pdf");
        assert!(!r.file_clipboard_is_cut);
    }

    #[test]
    fn file_copy_empty_name_is_noop() {
        // An element with an empty (display-stripped) name should not change clipboard
        let mut r = make_renderer_with_file_elem("/home/user", "");
        let before = r.file_clipboard_path.clone();
        handle_file_copy(&mut r);
        assert_eq!(r.file_clipboard_path, before);
    }

    #[test]
    fn file_copy_marks_not_cut() {
        let mut r = make_renderer_with_file_elem("/tmp", "notes.txt");
        r.file_clipboard_is_cut = true; // ensure it's overwritten
        handle_file_copy(&mut r);
        assert!(!r.file_clipboard_is_cut);
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_enter
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_enter_inserts_newline_in_insert() {
        let mut r = make_input_renderer("hello");
        r.cursor_position = 5;
        r.coordinate = Coordinate::Insert;
        handle_ctrl_enter(&mut r);
        assert!(r.input_buffer.contains('\n'));
    }

    #[test]
    fn ctrl_enter_noop_in_general() {
        let mut r = make_input_renderer("abc");
        r.coordinate = Coordinate::General;
        handle_ctrl_enter(&mut r);
        assert_eq!(r.input_buffer, "abc"); // unchanged
    }

    // -----------------------------------------------------------------------
    // handle_save_provider_config
    // -----------------------------------------------------------------------

    #[test]
    fn save_config_no_path_launches_save_as() {
        // When no path is set, save_provider_config launches save-as.
        // With no filebrowser registered it should set an error about filebrowser unavailability.
        let mut r = AppRenderer::new();
        r.current_save_path = String::new();
        handle_save_provider_config(&mut r);
        // Either the save-as dialog started (pending_file_browser_save_as set) or
        // an error was shown (no filebrowser available in test renderer).
        assert!(r.pending_file_browser_save_as || !r.error_message.is_empty());
        assert!(r.needs_redraw);
    }

    #[test]
    fn save_config_with_path_writes_file() {
        use sicompass_sdk::ffon::{FfonElement, FfonObject};
        use tempfile::NamedTempFile;
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();

        let root = FfonElement::Obj(FfonObject {
            key: "myprov".to_string(),
            children: vec![],
        });
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        r.current_save_path = path.clone();

        handle_save_provider_config(&mut r);

        assert!(
            r.error_message.contains(&path),
            "expected path in message, got: {}",
            r.error_message
        );
        assert!(tmp.path().exists());
    }

    // -----------------------------------------------------------------------
    // handle_load_provider_config
    // -----------------------------------------------------------------------

    #[test]
    fn load_config_empty_path_is_noop() {
        let mut r = AppRenderer::new();
        r.error_message = String::new();
        handle_load_provider_config(&mut r, "");
        assert!(r.error_message.is_empty());
    }

    #[test]
    fn load_config_sets_save_path_and_clears_undo() {
        use std::io::Write;
        use tempfile::NamedTempFile;
        let mut tmp = NamedTempFile::new().unwrap();
        tmp.write_all(b"[\"- item1\", \"- item2\"]\n").unwrap();
        let path = tmp.path().to_str().unwrap().to_owned();

        use sicompass_sdk::ffon::{FfonElement, FfonObject};
        let root = FfonElement::Obj(FfonObject {
            key: "myprov".to_string(),
            children: vec![],
        });
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id
        };
        // Pretend the user has done some work — undo cursor is mid-history.
        r.active_timeline_mut().position = 3;

        handle_load_provider_config(&mut r, &path);

        assert_eq!(r.current_save_path, path);
        // Loading a config clears the per-tab timelines.
        assert_eq!(r.active_timeline().position, 0);
        assert_eq!(r.active_timeline().entries.len(), 0);
        assert!(r.error_message.contains(&path));
    }

    #[test]
    fn load_config_missing_file_sets_error() {
        let mut r = AppRenderer::new();
        handle_load_provider_config(&mut r, "/nonexistent/path/file.json");
        assert!(!r.error_message.is_empty());
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_page_up / handle_page_down
    // -----------------------------------------------------------------------

    // Helper: renderer with window_height=40, cached_line_height=10 → page_size=1
    fn make_renderer_paged() -> AppRenderer {
        let mut r = make_renderer();
        r.window_height = 40;
        r.cached_line_height = 10;
        // Scroll content viewport = window minus the tabs band + header.
        r.text_scroll_viewport_h = r.window_height - 2 * r.cached_line_height;
        r
    }

    #[test]
    fn page_up_noop_in_insert() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::Insert;
        r.list_index = 2;
        handle_page_up(&mut r);
        assert_eq!(r.list_index, 2); // unchanged
    }

    #[test]
    fn page_down_noop_in_insert() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::Insert;
        r.list_index = 0;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 0); // unchanged
    }

    #[test]
    fn page_up_simple_search_moves_index() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 3;
        r.error_message = "err".to_owned();
        handle_page_up(&mut r);
        assert_eq!(r.list_index, 2); // decremented by page_size=1
        assert!(r.error_message.is_empty());
        assert!(r.needs_redraw);
    }

    #[test]
    fn page_up_simple_search_clamps_at_zero() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_page_up(&mut r);
        assert_eq!(r.list_index, 0);
    }

    #[test]
    fn page_down_simple_search_moves_index() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 1); // incremented by page_size=1
        assert!(r.needs_redraw);
    }

    #[test]
    fn page_down_simple_search_clamps_at_end() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::SimpleSearch;
        let last = r.active_list_len() - 1;
        r.list_index = last;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, last);
    }

    #[test]
    fn page_down_simple_search_uses_visual_lines_for_image() {
        // counts=[1,1,1,1,8,1,1,1,1,1,1,1], page_size=10, start at 0 → land at 4 (image), not 10
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        let mut r = make_renderer_general_with_counts(counts);
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 4, "should stop at image, not jump past it");
    }

    #[test]
    fn page_up_simple_search_uses_visual_lines_for_image() {
        // counts=[1,1,1,1,8,1,1,1,1,1,1,1], a 10-line screen. From 11 the view
        // starts at 5, the cursor 6 lines down. A screen up starts it at 2, and 6
        // lines down from there is the image (4), not row 1.
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        let mut r = make_renderer_general_with_counts(counts);
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 11;
        handle_page_up(&mut r);
        assert_eq!(
            r.list_index, 4,
            "should land on the image, not skip past it"
        );
    }

    #[test]
    fn page_up_scroll_decreases_offset() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::Scroll;
        // viewport_h = window_height(40) - 2*line_height(10) = 20; start above that
        r.text_scroll_offset = 50;
        handle_page_up(&mut r);
        assert_eq!(r.text_scroll_offset, 30); // 50 - 20
        assert!(r.needs_redraw);
    }

    #[test]
    fn page_up_scroll_clamps_at_zero() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::Scroll;
        r.text_scroll_offset = 0;
        handle_page_up(&mut r);
        assert_eq!(r.text_scroll_offset, 0);
    }

    #[test]
    fn page_down_scroll_increases_offset() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::Scroll;
        r.text_scroll_offset = 0;
        r.text_scroll_total_height = 100;
        handle_page_down(&mut r);
        assert!(r.text_scroll_offset > 0);
        assert!(r.needs_redraw);
    }

    #[test]
    fn end_in_scroll_reaches_content_bottom() {
        // The bottom offset must use the cached content viewport (window minus
        // tabs band + header) so the last line/image is fully reachable.
        let mut r = make_renderer_paged(); // viewport_h = 40 - 2*10 = 20
        r.coordinate = Coordinate::Scroll;
        r.text_scroll_total_height = 100;
        handle_end(&mut r);
        assert_eq!(r.text_scroll_offset, 80); // total(100) - viewport(20)
    }

    // PageUp/PageDown are no longer bound in InputSearch: there is nothing to
    // page in a single element's buffer, and `input_search_scroll_offset` (which
    // the removed tests here covered) was never read by any renderer. Match
    // navigation lives on Up/Down — see the InputSearch tests above.

    // -----------------------------------------------------------------------
    // step_back_by_lines / step_forward_by_lines + General page nav
    // -----------------------------------------------------------------------

    fn make_renderer_paged_large() -> AppRenderer {
        // window_height=130, line_height=10 → page_size = (130/10) - 3 = 10
        let mut r = make_renderer();
        r.window_height = 130;
        r.cached_line_height = 10;
        r.text_scroll_viewport_h = r.window_height - 2 * r.cached_line_height;
        r
    }

    /// What the screen reader was last told, without the repeat marker.
    fn said(r: &AppRenderer) -> Option<String> {
        r.pending_announcement
            .as_deref()
            .map(|s| s.trim_end_matches('\u{200B}').to_owned())
    }

    /// A renderer whose list was drawn: ten one-line rows, a three-row screen.
    fn drawn_ten(coordinate: Coordinate) -> AppRenderer {
        let mut r = make_renderer_general_with_counts(vec![1; 10]);
        r.coordinate = coordinate;
        r.cached_row_heights = vec![10.0; 10];
        r.cached_list_viewport_h = 30.0;
        r.scroll_offset = 0;
        r
    }

    #[test]
    fn page_down_keeps_the_cursor_at_its_height_in_a_drawn_list() {
        let mut r = drawn_ten(Coordinate::SimpleSearch);
        r.list_index = 1;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 4);
        assert_eq!(r.scroll_offset, 3, "the view moved a screen");
        assert!(r.scroll_offset_exact);
        handle_page_up(&mut r);
        assert_eq!(r.list_index, 1);
        assert_eq!(r.scroll_offset, 0);
    }

    #[test]
    fn page_down_on_the_last_screen_goes_to_the_last_row_and_speaks() {
        // The last screen shows rows 7 to 9, the cursor on 8.
        let mut r = drawn_ten(Coordinate::SimpleSearch);
        r.scroll_offset = 7;
        r.list_index = 8;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 9);
        r.pending_announcement = None;
        handle_page_down(&mut r);
        assert_eq!(r.list_index, 9);
        assert!(said(&r).is_some(), "a page key at the end still speaks");
    }

    /// Every list the app builds speaks the row a page key lands on.
    #[test]
    fn page_keys_speak_in_every_list_mode() {
        for mode in [
            Coordinate::SimpleSearch,
            Coordinate::ExtendedSearch,
            Coordinate::Command,
            Coordinate::Manual,
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
            Coordinate::Paste,
            Coordinate::ConfirmCloseTab,
        ] {
            let mut r = drawn_ten(mode);
            r.list_index = 0;
            r.pending_announcement = None;
            handle_page_up(&mut r);
            assert!(said(&r).is_some(), "{mode:?} said nothing at the top");
        }
    }

    /// In General a move to a row with other text is spoken by the focus moving,
    /// so the key only speaks itself where the row stayed the same.
    #[test]
    fn page_keys_in_general_speak_at_an_end_and_leave_a_move_to_the_focus() {
        let mut r = drawn_ten(Coordinate::General);
        r.pending_announcement = None;
        handle_page_down(&mut r);
        assert_eq!(r.current_id.last(), Some(3));
        assert_eq!(said(&r), None, "the focus move says it");
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        r.scroll_offset = 0;
        handle_page_up(&mut r);
        assert_eq!(r.current_id.last(), Some(0));
        assert!(said(&r).unwrap_or_default().contains("item 0"));
    }

    #[test]
    fn home_and_end_in_general_speak_when_already_there() {
        let mut r = drawn_ten(Coordinate::General);
        r.pending_announcement = None;
        handle_home(&mut r);
        assert!(said(&r).unwrap_or_default().contains("item 0"));
        r.current_id.set_last(9);
        list::create_list_current_layer(&mut r);
        r.pending_announcement = None;
        handle_end(&mut r);
        assert!(said(&r).unwrap_or_default().contains("item 9"));
    }

    /// Scroll mode and its search are read with the eyes.
    #[test]
    fn page_keys_in_scroll_mode_say_nothing() {
        for mode in [Coordinate::Scroll, Coordinate::ScrollSearch] {
            let mut r = make_renderer_paged();
            r.coordinate = mode;
            r.text_scroll_total_height = 200;
            r.pending_announcement = None;
            handle_page_down(&mut r);
            handle_page_up(&mut r);
            assert_eq!(said(&r), None, "{mode:?}");
        }
    }

    #[test]
    fn page_down_in_scroll_search_asks_for_the_match_at_the_same_height() {
        let mut r = make_renderer_paged();
        r.coordinate = Coordinate::ScrollSearch;
        r.text_scroll_total_height = 200;
        r.text_scroll_offset = 0;
        r.scroll_search_current_match_y = 7;
        handle_page_down(&mut r);
        assert_eq!(r.text_scroll_offset, 20);
        assert_eq!(
            r.scroll_search_page,
            Some(crate::app_state::ScrollSearchPage {
                screen_y: 7,
                down: true,
                moved: true,
            })
        );
        r.scroll_search_page = None;
        handle_page_up(&mut r);
        handle_page_up(&mut r);
        assert_eq!(r.scroll_search_page.map(|p| p.moved), Some(false));
    }

    /// Thirty lines, `l0` to `l29`, being edited, with a five-line screen.
    fn editing_lines(coordinate: Coordinate) -> AppRenderer {
        let mut r = make_renderer();
        r.coordinate = coordinate;
        r.input_buffer = (0..30)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        r.cursor_position = 0;
        r.cached_line_height = 10;
        r.cached_list_viewport_h = 50.0;
        r
    }

    #[test]
    fn page_keys_move_the_caret_a_screen_of_lines_and_say_the_line() {
        for mode in [Coordinate::Insert, Coordinate::Normal, Coordinate::Visual] {
            let mut r = editing_lines(mode);
            r.cursor_position = 1; // after the "l" of l0
            handle_page_down(&mut r);
            let at = r.input_buffer.find("l5").unwrap();
            assert_eq!(r.cursor_position, at + 1, "{mode:?} kept its column");
            assert_eq!(said(&r).as_deref(), Some("l5"), "{mode:?}");
            handle_page_up(&mut r);
            assert_eq!(r.cursor_position, 1, "{mode:?}");
            assert_eq!(said(&r).as_deref(), Some("l0"), "{mode:?}");
        }
    }

    #[test]
    fn page_down_from_the_last_line_goes_to_the_end_of_the_text() {
        let mut r = editing_lines(Coordinate::Insert);
        r.cursor_position = r.input_buffer.find("l28").unwrap();
        handle_page_down(&mut r);
        assert_eq!(r.cursor_position, r.input_buffer.len());
        assert_eq!(said(&r).as_deref(), Some("l29"));
    }

    #[test]
    fn a_password_line_is_said_as_stars() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        r.input_buffer = "secret".into();
        r.input_is_password = true;
        r.password_revealed = false;
        r.cursor_position = 3;
        handle_end(&mut r);
        assert_eq!(said(&r).as_deref(), Some("******"));
    }

    #[test]
    fn home_and_end_in_a_text_field_say_the_line() {
        let mut r = editing_lines(Coordinate::Insert);
        r.cursor_position = r.input_buffer.find("l12").unwrap() + 2;
        handle_home(&mut r);
        assert_eq!(said(&r).as_deref(), Some("l12"));
        r.pending_announcement = None;
        handle_end(&mut r);
        assert_eq!(said(&r).as_deref(), Some("l12"));
    }

    #[test]
    fn ctrl_left_and_right_move_by_word_and_say_it() {
        let mut r = make_input_renderer("hello brave  world");
        r.cursor_position = r.input_buffer.len();
        handle_word_left(&mut r);
        assert_eq!(r.cursor_position, 13);
        assert_eq!(said(&r).as_deref(), Some("world"));
        handle_word_left(&mut r);
        assert_eq!(r.cursor_position, 6);
        assert_eq!(said(&r).as_deref(), Some("brave"));
        handle_word_right(&mut r);
        assert_eq!(r.cursor_position, 11);
        assert_eq!(said(&r).as_deref(), Some("brave"));
        assert_eq!(r.selection_anchor, None);
    }

    #[test]
    fn ctrl_shift_left_and_right_grow_the_selection_by_words() {
        let mut r = make_input_renderer("one two three");
        r.cursor_position = r.input_buffer.len();
        handle_shift_word_left(&mut r);
        handle_shift_word_left(&mut r);
        assert_eq!(selection_range(&r), Some((4, 13)));
        handle_shift_word_right(&mut r);
        assert_eq!(selection_range(&r), Some((7, 13)));
        handle_word_left(&mut r);
        assert_eq!(r.selection_anchor, None, "a plain word move drops it");
    }

    #[test]
    fn a_password_field_has_no_words_to_give_away() {
        let mut r = make_input_renderer("abc def");
        r.input_is_password = true;
        r.cursor_position = 5;
        handle_word_left(&mut r);
        assert_eq!(r.cursor_position, 0);
        assert_eq!(said(&r).as_deref(), Some("*****"));
        handle_word_right(&mut r);
        assert_eq!(r.cursor_position, 7);
        r.cursor_position = 5;
        handle_delete_word_back(&mut r);
        assert_eq!(r.input_buffer, "ef");
        assert_eq!(said(&r).as_deref(), Some("*****"));
    }

    #[test]
    fn ctrl_backspace_deletes_the_word_before_and_says_it() {
        let mut r = make_input_renderer("hello brave world");
        r.cursor_position = 11;
        handle_delete_word_back(&mut r);
        assert_eq!(r.input_buffer, "hello  world");
        assert_eq!(r.cursor_position, 6);
        assert_eq!(said(&r).as_deref(), Some("brave"));
        assert_eq!(r.selection_anchor, None);
        r.cursor_position = 0;
        r.pending_announcement = None;
        handle_delete_word_back(&mut r);
        assert_eq!(r.input_buffer, "hello  world", "nothing before the caret");
        assert_eq!(said(&r), None);
    }

    #[test]
    fn ctrl_delete_deletes_the_word_after_and_says_it() {
        let mut r = make_input_renderer("hello brave world");
        r.cursor_position = 5;
        handle_delete_word_forward(&mut r);
        assert_eq!(r.input_buffer, "hello world");
        assert_eq!(r.cursor_position, 5);
        assert_eq!(said(&r).as_deref(), Some("brave"));
    }

    #[test]
    fn a_word_delete_takes_the_selection_when_there_is_one() {
        let mut r = make_input_renderer("hello brave world");
        r.selection_anchor = Some(2);
        r.cursor_position = 8;
        handle_delete_word_back(&mut r);
        assert_eq!(r.input_buffer, "heave world");
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn ctrl_backspace_in_a_search_deletes_a_word_of_the_query_and_refilters() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "item 1".to_owned();
        r.cursor_position = r.search_string.len();
        list::populate_list_current_layer(&mut r, "item 1");
        handle_delete_word_back(&mut r);
        assert_eq!(r.search_string, "item ");
        assert_eq!(r.cursor_position, 5);
        assert!(r.active_list_len() > 1, "the list widened again");
    }

    #[test]
    fn backspace_in_a_search_deletes_the_selected_part_of_the_query() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "item 1".to_owned();
        r.selection_anchor = Some(2);
        r.cursor_position = 6;
        handle_backspace(&mut r);
        assert_eq!(r.search_string, "it");
        assert_eq!(r.cursor_position, 2);
    }

    #[test]
    fn left_and_right_in_the_search_inside_a_field_move_in_the_query() {
        let mut r = make_input_renderer("element text");
        r.coordinate = Coordinate::InputSearch;
        r.search_string = "ab".to_owned();
        r.cursor_position = 2;
        handle_text_cursor_left(&mut r);
        assert_eq!(r.cursor_position, 1);
        assert_eq!(said(&r).as_deref(), Some("b"));
        handle_text_cursor_right(&mut r);
        assert_eq!(r.cursor_position, 2);
        assert_eq!(said(&r).as_deref(), Some("b"));
    }

    #[test]
    fn ctrl_home_and_ctrl_end_in_a_text_field_go_to_the_whole_text() {
        let mut r = editing_lines(Coordinate::Insert);
        r.cursor_position = r.input_buffer.find("l12").unwrap() + 2;
        handle_ctrl_end(&mut r);
        assert_eq!(r.cursor_position, r.input_buffer.len());
        assert_eq!(said(&r).as_deref(), Some("l29"));
        handle_ctrl_home(&mut r);
        assert_eq!(r.cursor_position, 0);
        assert_eq!(said(&r).as_deref(), Some("l0"));
        handle_shift_text_end(&mut r);
        assert_eq!(selection_range(&r), Some((0, r.input_buffer.len())));
    }

    #[test]
    fn home_and_end_in_the_apps_own_lists_go_to_the_first_and_last_row() {
        for mode in [
            Coordinate::Meta,
            Coordinate::TimelineView,
            Coordinate::TabSwitcher,
        ] {
            let mut r = make_renderer();
            r.coordinate = mode;
            let len = r.active_list_len();
            assert!(len > 1, "{mode:?}");
            let id = r.current_id.clone();
            handle_end(&mut r);
            assert_eq!(r.list_index, len - 1, "{mode:?}");
            handle_home(&mut r);
            assert_eq!(r.list_index, 0, "{mode:?}");
            handle_ctrl_end(&mut r);
            assert_eq!(r.list_index, len - 1, "{mode:?}");
            assert_eq!(r.current_id, id, "{mode:?} does not move the tree cursor");
        }
    }

    #[test]
    fn home_in_a_search_query_says_the_query() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.search_string = "notes".into();
        r.cursor_position = 3;
        handle_home(&mut r);
        assert_eq!(r.cursor_position, 0);
        assert_eq!(said(&r).as_deref(), Some("notes"));
    }

    #[test]
    fn an_empty_line_is_said_as_blank() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::Insert;
        r.input_buffer = "a\n\nb".into();
        r.cursor_position = 2;
        handle_home(&mut r);
        let blank = sicompass_sdk::localize::t("speech-blank-line");
        let blank = if blank == "speech-blank-line" {
            "blank".to_string()
        } else {
            blank
        };
        assert_eq!(said(&r), Some(blank));
    }

    fn make_renderer_general_with_counts(counts: Vec<usize>) -> AppRenderer {
        // Build a flat list large enough to match counts.len().
        let mut root = FfonElement::new_obj("provider");
        for i in 0..counts.len() {
            root.as_obj_mut()
                .unwrap()
                .push(FfonElement::new_str(format!("item {i}")));
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.window_height = 130;
        r.cached_line_height = 10;
        r.cached_line_counts = counts;
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn step_forward_basic() {
        // counts=[1,1,1,1,8,1,1,1,1,1,1,1], budget=10
        // from 0: consume item0(1)+item1(1)+item2(1)+item3(1)+item4(8)=12 → stop before item4
        // so we consume 0→1→2→3 (4 lines) and then item4 would push to 12 > 10, stop at 4
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        assert_eq!(step_forward_by_lines(&counts, 0, 11, 10), 4);
    }

    #[test]
    fn step_forward_lands_on_image_when_budget_allows() {
        // counts=[8,1,1], budget=10, cur=0: image(8)+item1(1)+item2(1)=10 → all consumed, land at 2
        let counts = vec![8usize, 1, 1];
        assert_eq!(step_forward_by_lines(&counts, 0, 2, 10), 2);
    }

    #[test]
    fn step_forward_advances_at_least_one_on_oversized_image() {
        // counts=[1,50,1], budget=10, cur=0 — item1 is huge; must still reach it
        let counts = vec![1usize, 50, 1];
        assert_eq!(step_forward_by_lines(&counts, 0, 2, 10), 1);
    }

    #[test]
    fn step_forward_clamps_at_max() {
        let counts = vec![1usize, 1, 1];
        assert_eq!(step_forward_by_lines(&counts, 2, 2, 10), 2);
    }

    #[test]
    fn step_back_basic() {
        // from 11, budget=10: consume items 10,9,8,7,6,5 (6×1=6 lines),
        // item 4 is 8 lines → 6+8=14 > 10 → stop; i is still 5 when we break
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        assert_eq!(step_back_by_lines(&counts, 11, 10), 5);
    }

    #[test]
    fn step_back_retreats_at_least_one_on_oversized_image() {
        // counts=[1,50,1], budget=10, cur=2 — land on item1 (the big image)
        let counts = vec![1usize, 50, 1];
        assert_eq!(step_back_by_lines(&counts, 2, 10), 1);
    }

    #[test]
    fn step_back_clamps_at_zero() {
        let counts = vec![1usize, 1, 1];
        assert_eq!(step_back_by_lines(&counts, 0, 10), 0);
    }

    #[test]
    fn page_down_general_uses_visual_lines_for_image() {
        // counts=[1,1,1,1,8,1,1,1,1,1,1,1], page_size=10, start at 0 → land at index 4
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        let mut r = make_renderer_general_with_counts(counts);
        r.coordinate = Coordinate::General;
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        handle_page_down(&mut r);
        assert_eq!(
            r.current_id.last(),
            Some(4),
            "should land on the image, not skip past it"
        );
    }

    #[test]
    fn page_up_general_uses_visual_lines_for_image() {
        // A 10-line screen. From 11 the view starts at 5, the cursor 6 lines down.
        // A screen up starts it at 2, and 6 lines down from there is the image (4).
        // An element-index step would land at 1, skipping the image entirely.
        let counts = vec![1usize, 1, 1, 1, 8, 1, 1, 1, 1, 1, 1, 1];
        let mut r = make_renderer_general_with_counts(counts);
        r.coordinate = Coordinate::General;
        r.current_id.set_last(11);
        list::create_list_current_layer(&mut r);
        handle_page_up(&mut r);
        assert_eq!(
            r.current_id.last(),
            Some(4),
            "should land on the image, not skip past it"
        );
    }

    #[test]
    fn page_down_general_advances_one_on_oversized_image() {
        let counts = vec![1usize, 50, 1];
        let mut r = make_renderer_general_with_counts(counts);
        r.coordinate = Coordinate::General;
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        handle_page_down(&mut r);
        assert_eq!(
            r.current_id.last(),
            Some(1),
            "must advance at least one index onto the image"
        );
    }

    #[test]
    fn page_down_general_falls_back_when_cache_empty() {
        // No cached_line_counts → old element-index arithmetic
        let mut r = make_renderer_paged_large();
        r.coordinate = Coordinate::General;
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        let max_id = {
            let slice = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id).unwrap();
            slice.len().saturating_sub(1)
        };
        handle_page_down(&mut r);
        // page_size=10, list only has 3 items (indices 0-2) → clamps at max_id
        assert_eq!(r.current_id.last(), Some(max_id));
    }

    // -----------------------------------------------------------------------
    // handle_ctrl_home / handle_ctrl_end
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_home_in_simple_search_resets_scroll_offset() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 3;
        r.scroll_offset = 3;
        handle_ctrl_home(&mut r);
        assert_eq!(r.list_index, 0);
        assert_eq!(r.scroll_offset, 0);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_home_empty_list_no_crash() {
        let mut r = AppRenderer::new();
        handle_ctrl_home(&mut r); // should not panic
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_end_in_simple_search_sets_scroll_offset_minus_one() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.list_index = 0;
        let last = r.active_list_len() - 1;
        handle_ctrl_end(&mut r);
        assert_eq!(r.list_index, last);
        assert_eq!(r.scroll_offset, -1);
        assert!(r.needs_redraw);
    }

    #[test]
    fn ctrl_end_empty_list_no_crash() {
        let mut r = AppRenderer::new();
        handle_ctrl_end(&mut r); // should not panic
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_enter_search
    // -----------------------------------------------------------------------

    #[test]
    fn enter_search_no_item_returns_to_previous() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::SimpleSearch;
        r.previous_coordinate = Coordinate::General;
        r.search_string = "abc".to_owned();
        // total_list is empty → current_list_item_id() returns None
        handle_enter_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.search_string.is_empty());
        assert!(r.needs_redraw);
    }

    #[test]
    fn enter_search_selects_item_and_exits() {
        let mut r = make_renderer();
        r.coordinate = Coordinate::SimpleSearch;
        r.previous_coordinate = Coordinate::General;
        r.list_index = 2;
        r.search_string = "item".to_owned();
        r.sync_current_id_from_list();
        handle_enter_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.search_string.is_empty());
        assert!(r.needs_redraw);
    }

    #[test]
    fn enter_search_extended_empty_list_escapes() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::ExtendedSearch;
        r.previous_coordinate = Coordinate::General;
        // Empty list → handle_enter_extended_search will escape
        handle_enter_search(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(r.needs_redraw);
    }

    // -----------------------------------------------------------------------
    // handle_enter_insert — guard clause paths
    // -----------------------------------------------------------------------

    #[test]
    fn enter_insert_no_element_escapes() {
        let mut r = AppRenderer::new();
        r.coordinate = Coordinate::Insert;
        // ffon is empty → get_ffon_at_id returns None → handle_escape called
        handle_enter_insert(&mut r);
        // After escape, coordinate should not be Insert
        assert_ne!(r.coordinate, Coordinate::Insert);
    }

    #[test]
    fn enter_insert_no_input_tag_escapes() {
        let mut r = make_renderer_with_items(&["plain text"]);
        r.coordinate = Coordinate::Insert;
        handle_enter_insert(&mut r);
        // No <input> tag → escape
        assert_ne!(r.coordinate, Coordinate::Insert);
    }

    #[test]
    fn enter_insert_unchanged_content_escapes() {
        let mut r = make_renderer_with_items(&["<input>hello</input>"]);
        r.coordinate = Coordinate::Insert;
        r.input_buffer = "hello".to_owned(); // same as element content
        handle_enter_insert(&mut r);
        // Unchanged → escape
        assert_ne!(r.coordinate, Coordinate::Insert);
    }

    // ---- find_id_path ----

    #[test]
    fn find_id_path_flat() {
        // [str "plain", str "<id>target</id>Main content", obj "other"]
        let arr = vec![
            FfonElement::new_str("plain"),
            FfonElement::new_str("<id>target</id>Main content"),
            FfonElement::new_obj("other"),
        ];
        let mut base = IdArray::new();
        base.push(0); // provider index
        base.push(0); // dummy slot
        let result = find_id_path(&arr, &base, "target");
        assert!(result.is_some(), "should find the element with id=target");
        let path = result.unwrap();
        assert_eq!(path.last(), Some(1), "should point to index 1 in arr");
    }

    #[test]
    fn find_id_path_nested() {
        // provider → section (obj) → "<id>deep</id>Deep heading"
        let mut section = FfonElement::new_obj("section");
        section
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<id>deep</id>Deep heading"));
        let arr = vec![FfonElement::new_str("before"), section];
        let mut base = IdArray::new();
        base.push(0);
        base.push(0); // dummy slot
        let result = find_id_path(&arr, &base, "deep");
        assert!(result.is_some(), "should find nested element");
    }

    #[test]
    fn find_id_path_not_found() {
        let arr = vec![FfonElement::new_str("no id here")];
        let mut base = IdArray::new();
        base.push(0);
        base.push(0);
        assert!(find_id_path(&arr, &base, "missing").is_none());
    }

    // ---- navigate_right_raw fragment jump ----

    #[test]
    fn navigate_right_raw_fragment_link_jumps_to_target() {
        // Build a webbrowser-style provider tree:
        //   r.ffon[0] = Obj("web") with children:
        //     [0] Obj("skip <link>#main</link>")   ← link row
        //     [1] Str("<id>main</id>Main content")  ← target row
        let mut provider = FfonElement::new_obj("web");
        let link_obj = FfonElement::new_obj("skip <link>#main</link>");
        let target_str = FfonElement::new_str("<id>main</id>Main content");
        provider.as_obj_mut().unwrap().push(link_obj);
        provider.as_obj_mut().unwrap().push(target_str);

        let mut r = AppRenderer::new();
        r.ffon = vec![provider];
        // Position cursor on the link row: [provider=0, child=0]
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id;

        let navigated = navigate_right_raw(&mut r);
        assert!(
            navigated,
            "navigate_right_raw should return true for a fragment link"
        );
        // Cursor should now be on the target row [0, 1]
        assert_eq!(
            r.current_id.last(),
            Some(1),
            "cursor should point to target at index 1"
        );
    }

    #[test]
    fn navigate_right_raw_unresolved_fragment_returns_false() {
        // Fragment link pointing to a non-existent id → cursor stays, returns false
        let mut provider = FfonElement::new_obj("web");
        provider
            .as_obj_mut()
            .unwrap()
            .push(FfonElement::new_obj("go <link>#nowhere</link>"));

        let mut r = AppRenderer::new();
        r.ffon = vec![provider];
        let mut id = IdArray::new();
        id.push(0);
        id.push(0);
        r.current_id = id.clone();

        let navigated = navigate_right_raw(&mut r);
        assert!(!navigated, "unresolved fragment should return false");
        assert_eq!(r.current_id, id, "cursor should be unchanged");
    }

    // ---------------------------------------------------------------------------
    // parse_placeholder
    // ---------------------------------------------------------------------------

    #[test]
    fn placeholder_plain_text_is_str() {
        assert!(matches!(parse_placeholder("foo"), PlaceholderKind::Str(s) if s == "foo"));
    }

    #[test]
    fn placeholder_dash_is_kept_as_typed() {
        assert!(matches!(parse_placeholder("- foo"), PlaceholderKind::Str(s) if s == "- foo"));
    }

    #[test]
    fn placeholder_dash_no_space_is_kept_as_typed() {
        assert!(matches!(parse_placeholder("-bar"), PlaceholderKind::Str(s) if s == "-bar"));
    }

    #[test]
    fn placeholder_plus_is_kept_as_typed() {
        assert!(matches!(parse_placeholder("+ foo"), PlaceholderKind::Str(s) if s == "+ foo"));
    }

    #[test]
    fn placeholder_plus_no_space_is_kept_as_typed() {
        assert!(matches!(parse_placeholder("+bar"), PlaceholderKind::Str(s) if s == "+bar"));
    }

    #[test]
    fn placeholder_trailing_colon_is_obj() {
        assert!(matches!(parse_placeholder("foo:"), PlaceholderKind::Obj(s) if s == "foo"));
    }

    #[test]
    fn placeholder_trailing_colon_with_spaces_is_obj() {
        assert!(matches!(parse_placeholder("  foo :"), PlaceholderKind::Obj(s) if s == "foo"));
    }

    #[test]
    fn placeholder_empty_is_empty() {
        assert!(matches!(parse_placeholder(""), PlaceholderKind::Empty));
    }

    #[test]
    fn placeholder_whitespace_only_is_empty() {
        assert!(matches!(parse_placeholder("   "), PlaceholderKind::Empty));
    }

    #[test]
    fn placeholder_lone_plus_is_str() {
        assert!(matches!(parse_placeholder("+"), PlaceholderKind::Str(s) if s == "+"));
    }

    #[test]
    fn placeholder_lone_minus_is_str() {
        assert!(matches!(parse_placeholder("-"), PlaceholderKind::Str(s) if s == "-"));
    }

    #[test]
    fn placeholder_plus_and_whitespace_is_str() {
        assert!(matches!(parse_placeholder("+   "), PlaceholderKind::Str(s) if s == "+"));
    }

    #[test]
    fn placeholder_lone_colon_is_empty() {
        assert!(matches!(parse_placeholder(":"), PlaceholderKind::Empty));
    }

    // ---------------------------------------------------------------------------
    // parse_placeholder — commit-path integration (handle_enter_insert)
    // ---------------------------------------------------------------------------

    /// Build a minimal renderer with a single-element FFON list inside a provider,
    /// positioned on an `<input></input>` placeholder, and `placeholder_insert_mode = true`.
    fn make_placeholder_renderer() -> AppRenderer {
        let mut root = FfonElement::new_obj("provider");
        root.as_obj_mut()
            .unwrap()
            .push(FfonElement::new_str("<input></input>"));
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.coordinate = Coordinate::Insert;
        r.previous_coordinate = Coordinate::General;
        r.placeholder_insert_mode = true;
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn placeholder_commit_plain_text_becomes_str() {
        let mut r = make_placeholder_renderer();
        r.input_buffer = "hello".to_owned();
        handle_enter_insert(&mut r);
        let arr = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id).unwrap();
        let idx = r.current_id.last().unwrap_or(0);
        // Should be a Str wrapping the text in <input> tags
        assert!(matches!(&arr[idx], FfonElement::Str(s) if s.contains("hello")));
        assert!(!r.placeholder_insert_mode);
    }

    /// A leading dash or plus is text like any other: one plain row, as typed.
    #[test]
    fn placeholder_commit_keeps_a_leading_dash_or_plus() {
        for typed in ["- myfile", "+ mydir"] {
            let mut r = make_placeholder_renderer();
            r.input_buffer = typed.to_owned();
            handle_enter_insert(&mut r);
            assert_eq!(
                r.ffon[0].as_obj().unwrap().children,
                vec![FfonElement::new_str(format!("<input>{typed}</input>"))]
            );
            assert!(!r.placeholder_insert_mode);
        }
    }

    #[test]
    fn placeholder_commit_trailing_colon_becomes_obj() {
        let mut r = make_placeholder_renderer();
        r.input_buffer = "section:".to_owned();
        handle_enter_insert(&mut r);
        let arr = &r.ffon;
        if let Some(FfonElement::Obj(provider)) = arr.first() {
            let child = provider.children.first();
            assert!(
                matches!(child, Some(FfonElement::Obj(o)) if o.key == "section"),
                "expected Obj(section), got {:?}",
                child
            );
        } else {
            panic!("root element should be an Obj provider");
        }
        assert!(!r.placeholder_insert_mode);
    }

    #[test]
    fn placeholder_commit_empty_stays_in_insert_with_error() {
        let mut r = make_placeholder_renderer();
        r.input_buffer = String::new();
        handle_enter_insert(&mut r);
        // Should remain in Insert with an error message
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert!(!r.error_message.is_empty());
        assert!(r.placeholder_insert_mode);
    }

    /// The file browser in a folder that needs sudo: every commit is refused,
    /// with the reason.
    struct RefusingProvider {
        error: Option<String>,
        /// What `cannot_add_here` answers.
        add: Option<String>,
    }

    impl sicompass_sdk::provider::Provider for RefusingProvider {
        fn name(&self) -> &str {
            "filebrowser"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            vec![]
        }
        fn current_path(&self) -> &str {
            "/etc"
        }
        fn set_current_path(&mut self, _: &str) {}
        fn commit_edit(&mut self, _: &str, new: &str) -> bool {
            let name = new.trim_end_matches(':');
            self.error = Some(format!("could not create {name}: permission denied"));
            false
        }
        fn take_error(&mut self) -> Option<String> {
            self.error.take()
        }
        fn cannot_add_here(&mut self) -> Option<String> {
            self.add.clone()
        }
    }

    /// A refused create is not shown as created: the edit stays open with what
    /// was typed and the reason, and Escape cancels it as usual.
    fn assert_refused_placeholder_commit(typed: &str, error: &str) {
        let mut r = make_placeholder_renderer();
        r.providers = vec![Box::new(RefusingProvider {
            error: None,
            add: None,
        })];
        r.input_buffer = typed.to_owned();
        handle_enter_insert(&mut r);
        assert_eq!(r.error_message, error);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert!(r.placeholder_insert_mode);
        assert_eq!(r.input_buffer, typed);
        let children = || r.ffon[0].as_obj().unwrap().children.clone();
        assert_eq!(children(), vec![FfonElement::new_str("<input></input>")]);
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert!(
            r.ffon[0]
                .as_obj()
                .unwrap()
                .children
                .iter()
                .all(|c| !matches!(
                    c,
                    FfonElement::Str(s) if s.contains("new")
                ) && !matches!(c, FfonElement::Obj(_))),
            "nothing was created: {:?}",
            r.ffon[0]
        );
    }

    /// A level the provider says cannot take a new row, holding `children`,
    /// the cursor on the first.
    fn renderer_where_nothing_can_be_added(children: Vec<FfonElement>) -> AppRenderer {
        let mut root = FfonElement::new_obj("file browser");
        for c in children {
            root.as_obj_mut().unwrap().push(c);
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.providers = vec![Box::new(RefusingProvider {
            error: None,
            add: Some("cannot add to /etc: permission denied".to_owned()),
        })];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        list::create_list_current_layer(&mut r);
        r
    }

    /// Every key that opens a row to type into is refused at once, with the
    /// provider's reason, and opens nothing.
    #[test]
    fn keys_that_add_a_row_say_at_once_that_nothing_can_be_added_here() {
        type Press = fn(&mut AppRenderer);
        let keys: [(&str, Press); 6] = [
            ("Ctrl+A", handle_ctrl_a_general),
            ("Ctrl+I", handle_ctrl_i_general),
            ("Ctrl+Shift+A", handle_ctrl_shift_a_placeholder),
            ("Ctrl+Shift+I", handle_ctrl_shift_i_placeholder),
            ("text editor Ctrl+A", handle_editor_ctrl_a),
            ("text editor Ctrl+I", handle_editor_ctrl_i),
        ];
        for (key, press) in keys {
            let kept = FfonElement::new_str("<input>passwd</input>");
            let mut r = renderer_where_nothing_can_be_added(vec![kept.clone()]);
            press(&mut r);
            assert_eq!(
                r.error_message, "cannot add to /etc: permission denied",
                "{key}"
            );
            assert_eq!(r.coordinate, Coordinate::General, "{key}");
            assert!(!r.placeholder_insert_mode, "{key}");
            assert_eq!(r.ffon[0].as_obj().unwrap().children, vec![kept], "{key}");
        }
    }

    /// `i` on the `i` row of an empty level is refused the same way, while
    /// `i` on a name (a rename) is not asked about.
    #[test]
    fn i_on_the_add_row_says_at_once_that_nothing_can_be_added_here() {
        for (key, press) in [
            ("i", handle_i as fn(&mut AppRenderer)),
            ("a", handle_a),
            ("text editor i", handle_editor_provider_i),
            ("text editor a", handle_editor_provider_a),
        ] {
            let mut r =
                renderer_where_nothing_can_be_added(vec![FfonElement::new_str(I_PLACEHOLDER)]);
            press(&mut r);
            assert_eq!(
                r.error_message, "cannot add to /etc: permission denied",
                "{key}"
            );
            assert_eq!(r.coordinate, Coordinate::General, "{key}");
        }

        let mut r = renderer_where_nothing_can_be_added(vec![FfonElement::new_str(
            "<input>passwd</input>",
        )]);
        handle_i(&mut r);
        assert!(r.error_message.is_empty());
        assert_eq!(r.coordinate, Coordinate::Insert);
    }

    /// An edit the provider refuses with a reason (a line of a file that
    /// needs sudo) is not shown as saved: the edit stays open with the reason,
    /// and Escape puts the row back.
    #[test]
    fn a_refused_edit_stays_in_insert_with_the_reason() {
        let line = FfonElement::new_str("<input>x</input>");
        let mut r = renderer_where_nothing_can_be_added(vec![line.clone()]);
        handle_a(&mut r);
        handle_input(&mut r, "y");
        handle_enter_insert(&mut r);
        assert_eq!(r.error_message, "could not create xy: permission denied");
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.input_buffer, "xy");
        handle_escape(&mut r);
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.ffon[0].as_obj().unwrap().children, vec![line]);
    }

    #[test]
    fn a_refused_file_create_stays_in_insert_with_the_reason() {
        assert_refused_placeholder_commit("new.txt", "could not create new.txt: permission denied");
    }

    #[test]
    fn a_refused_folder_create_stays_in_insert_with_the_reason() {
        assert_refused_placeholder_commit("new:", "could not create new: permission denied");
    }

    // -----------------------------------------------------------------------
    // Ctrl+C / Ctrl+Shift+C copy-string derivation (pure, no SDL)
    // -----------------------------------------------------------------------

    #[test]
    fn copy_display_text_strips_all_tags() {
        // Ctrl+C copies the visible display form regardless of tag type — exactly
        // what the rendered list label shows (sans prefix). Webbrowser links are
        // formatted "anchor text <link>url</link>", so the display keeps both.
        assert_eq!(
            copy_display_text("Visit us <link>https://x.test</link>"),
            "Visit us https://x.test"
        );
        assert_eq!(
            copy_display_text("<button>do_thing</button>Click me"),
            "Click me"
        );
        assert_eq!(
            copy_display_text("<input>typed value</input>"),
            "typed value"
        );
        assert_eq!(copy_display_text("plain item"), "plain item");
    }

    #[test]
    fn copy_display_text_password_is_masked_not_real() {
        // The masked display must never leak the real secret onto the clipboard.
        let display = copy_display_text("API key: <password>hunter2</password>");
        assert!(
            !display.contains("hunter2"),
            "real password must not be in display text"
        );
        assert_eq!(
            display, "API key: *******",
            "value masked one asterisk per char, label kept"
        );
    }

    #[test]
    fn copy_underlying_value_prefers_link_image_input() {
        // Ctrl+Shift+C copies the underlying value where it differs.
        assert_eq!(
            copy_underlying_value("Visit us <link>https://x.test</link>"),
            "https://x.test"
        );
        assert_eq!(
            copy_underlying_value("<image>/tmp/pic.png</image>alt"),
            "/tmp/pic.png"
        );
        assert_eq!(
            copy_underlying_value("<input>typed value</input>"),
            "typed value"
        );
    }

    /// The value is what the row shows, not how the row has to write it.
    #[test]
    fn copy_underlying_value_has_no_escapes() {
        assert_eq!(copy_underlying_value(r"<input>\<b\>x</input>"), "<b>x");
    }

    #[test]
    fn copy_underlying_value_falls_back_to_display_text() {
        // No special tag -> behaves like Ctrl+C.
        assert_eq!(copy_underlying_value("plain item"), "plain item");
        assert_eq!(
            copy_underlying_value("<button>do_thing</button>Click me"),
            "Click me"
        );
    }

    #[test]
    fn copy_underlying_value_never_extracts_password() {
        // A password field must not yield the real secret.
        let value = copy_underlying_value("<password>hunter2</password>");
        assert!(
            !value.contains("hunter2"),
            "real password must not be copied"
        );
    }

    // -----------------------------------------------------------------------
    // Image clipboard — local file decode + PNG re-encode
    // -----------------------------------------------------------------------

    #[test]
    fn image_path_to_png_local_file_roundtrips_to_png() {
        // Write a tiny JPEG, then confirm Ctrl+C's loader returns valid PNG bytes
        // (re-encoded for paste compatibility) of the same dimensions.
        let src = ::image::RgbaImage::from_pixel(3, 2, ::image::Rgba([10, 20, 30, 255]));
        let path = std::env::temp_dir().join("sicompass_clip_roundtrip.jpg");
        ::image::DynamicImage::ImageRgba8(src)
            .to_rgb8()
            .save_with_format(&path, ::image::ImageFormat::Jpeg)
            .expect("write test jpeg");

        let png = image_path_to_png(path.to_str().unwrap()).expect("should encode png");
        assert_eq!(
            &png[..8],
            b"\x89PNG\r\n\x1a\n",
            "output must be PNG-encoded"
        );
        let decoded = ::image::load_from_memory(&png).expect("png decodes");
        assert_eq!(decoded.width(), 3);
        assert_eq!(decoded.height(), 2);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn image_path_to_png_missing_file_errors() {
        assert!(image_path_to_png("/no/such/sicompass-image.png").is_err());
    }

    #[test]
    fn image_prefix_suffix_splits_around_tag() {
        assert_eq!(
            image_prefix_suffix("Image with prefix: <image>/p.png</image>and suffix"),
            ("Image with prefix: ".to_string(), "and suffix".to_string())
        );
        assert_eq!(
            image_prefix_suffix("<image>/p.png</image>and suffix"),
            (String::new(), "and suffix".to_string())
        );
        assert_eq!(
            image_prefix_suffix("just text, no image"),
            (String::new(), String::new())
        );
    }

    #[test]
    fn build_image_html_embeds_text_and_base64_png() {
        let png = b"\x89PNG\r\n\x1a\nfake".to_vec();
        let html = build_image_html("Before ", &png, " after");
        assert!(html.starts_with("Before <img src=\"data:image/png;base64,"));
        assert!(html.ends_with("\"> after"));
        // The prefix and suffix text are both present (the reported gap).
        assert!(html.contains("Before "));
        assert!(html.contains(" after"));
    }

    #[test]
    fn build_image_html_escapes_markup_in_text() {
        let html = build_image_html("a & b <x>", b"png", "");
        assert!(html.contains("a &amp; b &lt;x&gt;"));
        assert!(!html.contains("<x>"));
    }

    #[test]
    fn clipboard_image_encodes_both_png_and_bmp() {
        // Windows needs BMP (-> CF_DIB); Linux/macOS use PNG. Confirm both encode.
        let img = ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
            4,
            4,
            ::image::Rgba([200, 100, 50, 255]),
        ));
        let png = encode_image(&img, ::image::ImageFormat::Png).expect("png");
        let bmp = encode_image(&img, ::image::ImageFormat::Bmp).expect("bmp");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "png magic");
        assert_eq!(&bmp[..2], b"BM", "bmp magic");
        // Both must decode back to the same dimensions.
        assert_eq!(::image::load_from_memory(&png).unwrap().width(), 4);
        assert_eq!(::image::load_from_memory(&bmp).unwrap().height(), 4);
    }

    // -----------------------------------------------------------------------
    // The colon-command family: rest_coordinate, the reconcile, and the labels
    // -----------------------------------------------------------------------
    //
    // These assert against `Coordinate::display_label()` rather than English
    // literals: the exact wording is pinned in `app_state`'s tests, which hold a
    // lock while they swap the active locale, and this binary shares that global.

    /// The real claude contract: two commands in the session, so it advertises a
    /// second colon layer. [`ClaudeStub`] only offers `browse`, which is what
    /// makes it the *one*-layer case.
    struct SessionWithSecondLayer {
        in_session: bool,
    }
    impl sicompass_sdk::provider::Provider for SessionWithSecondLayer {
        fn name(&self) -> &str {
            "claude"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            if self.in_session {
                vec![
                    FfonElement::new_str("an earlier message"),
                    FfonElement::new_obj("send to claude: <input></input>"),
                ]
            } else {
                vec![FfonElement::new_obj("workspace")]
            }
        }
        fn commands(&self) -> Vec<String> {
            if self.in_session {
                vec![
                    "browse".to_owned(),
                    sicompass_sdk::plugin_abi::COMPOSE_COMMAND.to_owned(),
                ]
            } else {
                vec!["session".to_owned()]
            }
        }
        fn completions(&mut self) -> sicompass_sdk::provider::Completions {
            sicompass_sdk::provider::Completions {
                words: vec![sicompass_sdk::provider::ListItem {
                    label: "/greet - say hello".to_owned(),
                    data: "/greet".to_owned(),
                }],
                lines: Vec::new(),
            }
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            match cmd {
                "session" => self.in_session = true,
                "browse" => self.in_session = false,
                _ => {}
            }
            None
        }
    }

    fn make_renderer_with_second_layer() -> AppRenderer {
        use sicompass_sdk::provider::Provider as _;
        let mut r = AppRenderer::new();
        let mut prov = SessionWithSecondLayer { in_session: false };
        let mut root = FfonElement::new_obj("claude");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r
    }

    /// claude's three views, with the session list's `new session` button
    /// opening an empty session (a view swap, no row handed back).
    #[derive(Default)]
    struct SessionListStub {
        view: u8, // 0 folders, 1 session list, 2 session
        sent: Vec<String>,
    }
    impl sicompass_sdk::provider::Provider for SessionListStub {
        fn name(&self) -> &str {
            "claude"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            match self.view {
                0 => vec![FfonElement::new_obj("workspace")],
                1 => vec![
                    FfonElement::new_str("<button>new-session</button>new session"),
                    FfonElement::new_obj("an earlier session"),
                ],
                _ => {
                    let mut out: Vec<FfonElement> =
                        self.sent.iter().map(FfonElement::new_str).collect();
                    out.push(FfonElement::new_str("send to claude: <input></input>"));
                    out
                }
            }
        }
        fn commands(&self) -> Vec<String> {
            match self.view {
                0 => vec![VIEW_CMD_SESSION_LIST.to_owned()],
                1 => vec![VIEW_CMD_BROWSE.to_owned(), VIEW_CMD_SESSION_LIST.to_owned()],
                _ => vec![
                    VIEW_CMD_BROWSE.to_owned(),
                    VIEW_CMD_SESSION_LIST.to_owned(),
                    sicompass_sdk::plugin_abi::COMPOSE_COMMAND.to_owned(),
                ],
            }
        }
        fn completions(&mut self) -> sicompass_sdk::provider::Completions {
            sicompass_sdk::provider::Completions {
                words: vec![sicompass_sdk::provider::ListItem {
                    label: "/greet - say hello".to_owned(),
                    data: "/greet".to_owned(),
                }],
                lines: Vec::new(),
            }
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            match cmd {
                VIEW_CMD_SESSION_LIST => self.view = 1,
                VIEW_CMD_BROWSE => self.view = 0,
                VIEW_CMD_ACTIVATE_ROW => {
                    self.view = 2;
                    self.sent.clear();
                }
                _ => {}
            }
            None
        }
        fn commit_edit(&mut self, old: &str, new: &str) -> bool {
            if self.view != 2 || !old.is_empty() || new.trim().is_empty() {
                return false;
            }
            self.sent.push(new.trim().to_owned());
            true
        }
    }

    /// In the session list, on the `new session` button.
    fn make_renderer_on_the_new_session_button() -> AppRenderer {
        use sicompass_sdk::provider::Provider as _;
        let mut r = AppRenderer::new();
        let mut prov = SessionListStub::default();
        let mut root = FfonElement::new_obj("claude");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert!(in_session_list(&r));
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        r
    }

    #[test]
    fn the_new_session_button_lands_on_the_sessions_prompt_not_typing() {
        let mut r = make_renderer_on_the_new_session_button();
        handle_enter_general(&mut r);

        assert!(in_session_view(&r) && !in_session_list(&r));
        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "in the session's own mode, not in Insert"
        );
        assert_eq!(
            r.current_id.last(),
            trailing_input_slot_index(&r),
            "on the prompt row"
        );
        assert!(
            r.session_view_parent_label.is_none(),
            "no name until the first prompt"
        );
        handle_colon(&mut r);
        assert!(in_compose(&r), "the second `:` writes a line");
        assert!(
            r.total_list.iter().any(|i| i.label.contains("greet")),
            "labels: {:?}",
            r.total_list.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_session_list_is_first_command_mode_too() {
        let r = make_renderer_on_the_new_session_button();
        assert!(in_session_list(&r));
        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "reached by one `:`, so first, like the session it opens"
        );
    }

    #[test]
    fn a_new_session_is_named_after_its_first_prompt_only() {
        let mut r = make_renderer_on_the_new_session_button();
        handle_enter_general(&mut r);
        handle_i(&mut r);

        r.input_buffer = "what does this crate do?".to_owned();
        r.cursor_position = r.input_buffer.len();
        handle_enter_insert(&mut r);
        assert_eq!(
            r.session_view_parent_label.as_deref(),
            Some("what does this crate do?")
        );

        assert!(snap_to_trailing_input(&mut r));
        list::create_list_current_layer(&mut r);
        handle_i(&mut r);
        r.input_buffer = "and the tests?".to_owned();
        r.cursor_position = r.input_buffer.len();
        handle_enter_insert(&mut r);
        assert_eq!(
            r.session_view_parent_label.as_deref(),
            Some("what does this crate do?"),
            "the second prompt does not rename the session"
        );
    }

    #[test]
    fn rest_coordinate_follows_the_view_not_the_key() {
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;
        assert_eq!(
            rest_coordinate(&r),
            Coordinate::General,
            "the folder listing is plain General"
        );

        handle_colon(&mut r);
        assert!(in_session_view(&r));
        assert_eq!(
            rest_coordinate(&r),
            Coordinate::SessionFirstCommand,
            "reached by one `:`"
        );

        apply_view_command(&mut r, VIEW_CMD_BROWSE);
        assert_eq!(
            rest_coordinate(&r),
            Coordinate::General,
            "and back to General on the way out"
        );
    }

    #[test]
    fn a_provider_advertising_a_second_layer_is_the_first_of_two() {
        let mut r = make_renderer_with_second_layer();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert!(in_session_view(&r));
        assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);
        assert!(
            r.header_text()
                .starts_with(&Coordinate::SessionFirstCommand.display_label())
        );
    }

    #[test]
    fn the_at_rest_label_is_repaired_when_the_list_is_rebuilt() {
        // Nothing hunts down every path that can move the cursor into or out of
        // a session, so `create_list_current_layer` reconciles instead.
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::SessionFirstCommand);

        r.coordinate = Coordinate::General;
        list::create_list_current_layer(&mut r);
        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "a stale General inside a session is repaired"
        );
    }

    #[test]
    fn a_deliberate_mode_survives_the_reconcile() {
        // Only the at-rest family is reconciled — Insert, a search or a palette
        // must never be silently swapped out from under the user.
        let mut r = make_renderer_with_terminal();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        for c in [
            Coordinate::Insert,
            Coordinate::SimpleSearch,
            Coordinate::Command,
            Coordinate::SecondCommand,
            Coordinate::Meta,
        ] {
            r.coordinate = c;
            list::create_list_current_layer(&mut r);
            assert_eq!(r.coordinate, c, "{c:?} was clobbered");
        }
    }

    #[test]
    fn the_second_layer_reads_second_command_mode() {
        let mut r = make_renderer_with_second_layer();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        // Not on the prompt: the second `:` is offered anywhere in the session.
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        assert!(compose_available(&r));

        handle_colon(&mut r);

        assert_eq!(r.coordinate, Coordinate::SecondCommand);
        assert_eq!(r.current_command, CommandPhase::Compose);
        let label = Coordinate::SecondCommand.display_label();
        assert!(
            r.header_text().starts_with(&label),
            "header: {:?}",
            r.header_text()
        );
        r.speak_focus_position();
        let ann = r.pending_announcement.take().expect("ann set");
        assert!(
            ann.trim_end_matches('\u{200B}').starts_with(&label),
            "whereami: {ann:?}"
        );
    }

    #[test]
    fn arrowing_the_second_layer_moves_the_row_but_not_the_cursor_id() {
        // The palette list is built by the app, not read off the FFON level, so
        // `sync_current_id_from_list` must stay out of it. `handle_up`/`down`
        // route on `base()` but then re-check the raw coordinate, which is easy
        // to get wrong: syncing here would walk `current_id` through the
        // session's rows as the user browses commands.
        let mut r = make_renderer_with_second_layer();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        r.current_id.set_last(0);
        list::create_list_current_layer(&mut r);
        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::SecondCommand);
        r.compose.lines.push(sicompass_sdk::provider::ListItem {
            label: "hello".to_owned(),
            data: "hello".to_owned(),
        });
        list::create_list_current_layer(&mut r);
        assert!(r.total_list.len() >= 2, "need two rows to move between");

        let id_before = r.current_id.clone();
        handle_down(&mut r);
        assert_eq!(r.list_index, 1, "the highlighted row moved");
        assert_eq!(r.current_id, id_before, "but the cursor id did not");

        handle_up(&mut r);
        assert_eq!(r.list_index, 0);
        assert_eq!(r.current_id, id_before);
    }

    #[test]
    fn escaping_the_second_layer_lands_back_in_the_sessions_own_mode() {
        let mut r = make_renderer_with_second_layer();
        r.coordinate = Coordinate::General;
        handle_colon(&mut r);
        handle_colon(&mut r);
        assert_eq!(r.coordinate, Coordinate::SecondCommand);

        handle_escape(&mut r);
        assert_eq!(
            r.coordinate,
            Coordinate::SessionFirstCommand,
            "not General: the session is still up"
        );
    }
}

/// Tab, Shift+Tab and Backspace in a field, and the list Ctrl+: opens from it.
#[cfg(test)]
mod field_tests {
    use super::*;
    use sdl3::keyboard::{Keycode, Mod};
    use sicompass_sdk::provider::{Completions, ListItem, Provider};
    use std::sync::{Arc, Mutex};

    /// A provider with a prompt-less list: one input between two lines, a
    /// command, and a word and a line to complete from.
    struct Notes {
        ran: Arc<Mutex<Vec<String>>>,
        saved: Arc<Mutex<Vec<String>>>,
        /// Offer "bold" for a selection, as a word processor does.
        actions: bool,
        /// Send markup, the field holding some, as a word processor does.
        markup: bool,
    }
    impl Provider for Notes {
        fn name(&self) -> &str {
            "notes"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            let field = if self.markup {
                "<p><input><src=3>hello <b>wor</b></input></p>"
            } else {
                "<input>hello wor</input>"
            };
            vec![
                FfonElement::new_str("alpha line"),
                FfonElement::new_str(field),
                FfonElement::new_str("beta line"),
            ]
        }
        fn markup(&self) -> bool {
            self.markup
        }
        fn commit_edit(&mut self, _old: &str, new: &str) -> bool {
            self.saved.lock().unwrap().push(new.to_owned());
            true
        }
        fn commands(&self) -> Vec<String> {
            vec!["sort".to_owned()]
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            self.ran.lock().unwrap().push(cmd.to_owned());
            None
        }
        fn field_actions(&mut self, field: &sicompass_sdk::input::FieldContext) -> Vec<ListItem> {
            if !self.actions || field.selection().is_none() {
                return Vec::new();
            }
            vec![ListItem {
                label: "bold".to_owned(),
                data: "b".to_owned(),
            }]
        }
        fn apply_field_action(
            &mut self,
            data: &str,
            field: &sicompass_sdk::input::FieldContext,
        ) -> Option<sicompass_sdk::input::Edited> {
            let (from, to) = field.selection()?;
            let open = format!("<{data}>");
            let text = format!(
                "{}{open}{}</{data}>{}",
                &field.text[..from],
                &field.text[from..to],
                &field.text[to..]
            );
            Some(sicompass_sdk::input::Edited {
                text,
                caret: to + open.len(),
                anchor: Some(from + open.len()),
            })
        }
        fn completions(&mut self) -> Completions {
            Completions {
                words: vec![ListItem {
                    label: "world".to_owned(),
                    data: "world".to_owned(),
                }],
                lines: vec![ListItem {
                    label: "a whole line".to_owned(),
                    data: "a whole line".to_owned(),
                }],
            }
        }
    }

    struct Fixture {
        r: AppRenderer,
        ran: Arc<Mutex<Vec<String>>>,
        saved: Arc<Mutex<Vec<String>>>,
    }

    /// Editing the input, caret at the end of `hello wor`.
    fn editing() -> Fixture {
        editing_with(false)
    }

    /// Editing the input in a provider that can make a selection bold.
    fn editing_with(actions: bool) -> Fixture {
        editing_as(actions, false)
    }

    /// Editing a field that holds `hello <b>wor</b>`, in a list of markup.
    fn editing_markup() -> Fixture {
        editing_as(true, true)
    }

    fn editing_as(actions: bool, markup: bool) -> Fixture {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let saved = Arc::new(Mutex::new(Vec::new()));
        let mut prov = Notes {
            ran: ran.clone(),
            saved: saved.clone(),
            actions,
            markup,
        };
        let mut root = FfonElement::new_obj("notes");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(1);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        r.list_index = 1;
        handle_a(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        assert_eq!(r.input_buffer, "hello wor");
        Fixture { r, ran, saved }
    }

    fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
        crate::shortcuts::dispatch_key(r, Some(k), m);
    }

    fn labels(r: &AppRenderer) -> Vec<String> {
        r.total_list.iter().map(|it| it.label.clone()).collect()
    }

    fn pick(r: &mut AppRenderer, label_part: &str) {
        r.list_index = r
            .total_list
            .iter()
            .position(|it| it.label.contains(label_part))
            .unwrap_or_else(|| panic!("no row {label_part:?} in {:?}", labels(r)));
    }

    #[test]
    fn tab_puts_four_spaces_in_and_stays_in_the_field() {
        let mut f = editing();
        f.r.cursor_position = 0;
        key(&mut f.r, Keycode::Tab, Mod::empty());
        assert_eq!(f.r.coordinate, Coordinate::Insert, "no search any more");
        assert_eq!(f.r.input_buffer, "    hello wor");
        assert_eq!(f.r.cursor_position, 4);
    }

    #[test]
    fn shift_tab_and_backspace_take_a_tab_back() {
        let mut f = editing();
        f.r.cursor_position = 0;
        key(&mut f.r, Keycode::Tab, Mod::empty());
        key(&mut f.r, Keycode::Tab, Mod::empty());
        assert_eq!(f.r.input_buffer, "        hello wor");
        key(&mut f.r, Keycode::Tab, Mod::LSHIFTMOD);
        assert_eq!(f.r.input_buffer, "    hello wor");
        assert_eq!(f.r.cursor_position, 4);
        key(&mut f.r, Keycode::Backspace, Mod::empty());
        assert_eq!(f.r.input_buffer, "hello wor");
        assert_eq!(f.r.cursor_position, 0);
        // Past the start of a line, Backspace is one character, as ever.
        f.r.cursor_position = f.r.input_buffer.len();
        key(&mut f.r, Keycode::Backspace, Mod::empty());
        assert_eq!(f.r.input_buffer, "hello wo");
    }

    #[test]
    fn tab_does_nothing_in_a_password_field() {
        let mut f = editing();
        f.r.input_is_password = true;
        key(&mut f.r, Keycode::Tab, Mod::empty());
        assert_eq!(f.r.input_buffer, "hello wor");
        assert_eq!(f.r.coordinate, Coordinate::Insert);
    }

    #[test]
    fn ctrl_colon_lists_completions_commands_and_rows_and_escape_restores() {
        let mut f = editing();
        f.r.cursor_position = 3;
        f.r.selection_anchor = Some(1);
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        assert_eq!(f.r.coordinate, Coordinate::Command);
        assert_eq!(f.r.current_command, CommandPhase::Field);
        let l = labels(&f.r);
        assert_eq!(l.len(), 5, "{l:?}");
        // The provider's label is the text after the prefix, so a line's
        // first word is not drawn in the prefix column.
        assert_eq!(l[0], "- world");
        assert_eq!(l[1], "- a whole line");
        assert!(l[2].contains("sort"), "{l:?}");
        assert!(
            l[3].contains("alpha line") && l[4].contains("beta line"),
            "{l:?}"
        );
        assert!(f.r.input_buffer.is_empty(), "the search starts empty");

        handle_input(&mut f.r, "bet");
        handle_escape(&mut f.r);
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "hello wor");
        assert_eq!(f.r.cursor_position, 3);
        assert_eq!(f.r.selection_anchor, Some(1));
        assert!(f.r.field_stash.is_none());
    }

    #[test]
    fn the_providers_actions_on_a_selection_come_first() {
        let mut f = editing_with(true);
        f.r.cursor_position = 5;
        f.r.selection_anchor = Some(0);
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        let l = labels(&f.r);
        assert_eq!(l.len(), 6, "{l:?}");
        assert_eq!(l[0], "-b bold", "an action is a button");
        assert_eq!(l[1], "- world");
    }

    #[test]
    fn the_provider_is_shown_the_row_the_field_is_in() {
        let mut f = editing_with(true);
        assert_eq!(field_context(&f.r).row, "<input>hello wor</input>");
        f.r.cursor_position = 5;
        f.r.selection_anchor = Some(0);
        assert_eq!(field_context(&f.r).selection(), Some((0, 5)));
    }

    /// Once something is typed the live row is rebuilt from the field, and its
    /// `<src=N>` is gone. The provider is still shown the row it sent.
    #[test]
    fn the_row_shown_is_the_one_sent_even_after_typing() {
        let mut f = editing_markup();
        handle_input(&mut f.r, "ld");
        assert_eq!(
            field_context(&f.r).row,
            "<p><input><src=3>hello <b>wor</b></input></p>"
        );
    }

    /// No one meets a `<b>` while typing: the field is its text, and the
    /// provider is told the text, to put its markup back round.
    #[test]
    fn a_field_of_markup_is_edited_as_its_text() {
        let mut f = editing_markup();
        handle_input(&mut f.r, "ld");
        let live = f.r.ffon[0].as_obj().unwrap().children[1].clone();
        assert_eq!(
            live.as_str(),
            Some("<p><input>hello world</input></p>"),
            "the row shows what is typed, and no tags"
        );
        handle_enter_insert(&mut f.r);
        assert_eq!(f.saved.lock().unwrap().as_slice(), ["hello world"]);
    }

    #[test]
    fn no_selection_no_action() {
        let mut f = editing_with(true);
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        assert_eq!(labels(&f.r)[0], "- world");
    }

    #[test]
    fn enter_on_an_action_changes_the_field_and_stays_in_insert() {
        let mut f = editing_with(true);
        f.r.cursor_position = 5;
        f.r.selection_anchor = Some(0);
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        pick(&mut f.r, "bold");
        key(&mut f.r, Keycode::Return, Mod::empty());
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "<b>hello</b> wor");
        // The same word is still selected, inside the tags.
        assert_eq!(f.r.selection_anchor, Some(3));
        assert_eq!(f.r.cursor_position, 8);
        assert!(f.saved.lock().unwrap().is_empty(), "nothing saved yet");
        assert!(f.ran.lock().unwrap().is_empty());
    }

    #[test]
    fn ctrl_shift_semicolon_is_ctrl_colon_too() {
        let mut f = editing();
        key(&mut f.r, Keycode::Semicolon, Mod::LCTRLMOD | Mod::LSHIFTMOD);
        assert_eq!(f.r.current_command, CommandPhase::Field);
    }

    #[test]
    fn enter_on_a_word_completes_the_word_at_the_caret() {
        let mut f = editing();
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        pick(&mut f.r, "world");
        key(&mut f.r, Keycode::Return, Mod::empty());
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "hello world ");
        assert_eq!(f.r.cursor_position, "hello world ".len());
    }

    #[test]
    fn enter_on_a_line_replaces_the_text() {
        let mut f = editing();
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        pick(&mut f.r, "a whole line");
        key(&mut f.r, Keycode::Return, Mod::empty());
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "a whole line");
    }

    #[test]
    fn enter_on_a_row_puts_its_text_in_at_the_caret() {
        let mut f = editing();
        f.r.cursor_position = 5;
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        handle_input(&mut f.r, "beta");
        key(&mut f.r, Keycode::Return, Mod::empty());
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "hellobeta line wor");
    }

    #[test]
    fn enter_on_a_command_saves_the_field_then_runs_it() {
        let mut f = editing();
        handle_input(&mut f.r, "ld");
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        pick(&mut f.r, "sort");
        key(&mut f.r, Keycode::Return, Mod::empty());
        assert_eq!(f.saved.lock().unwrap().as_slice(), ["hello world"]);
        assert_eq!(f.ran.lock().unwrap().as_slice(), ["sort"]);
        assert_ne!(f.r.coordinate, Coordinate::Insert);
    }

    #[test]
    fn ctrl_colon_is_refused_in_a_password_field() {
        let mut f = editing();
        f.r.input_is_password = true;
        key(&mut f.r, Keycode::Colon, Mod::LCTRLMOD);
        assert_eq!(f.r.coordinate, Coordinate::Insert);
        assert_eq!(f.r.input_buffer, "hello wor");
    }
}

/// A standing notice in the header (the "update available" banner) is not an
/// error: it must not keep Enter in Insert or make the `:` commands look
/// refused, as it did on a Mac with an update waiting.
#[cfg(test)]
mod notice_tests {
    use super::*;
    use sdl3::keyboard::{Keycode, Mod};
    use sicompass_sdk::provider::Provider;
    use std::sync::{Arc, Mutex};

    const BANNER: &str = "Update available, Ctrl+U to install";

    /// A provider with one switch, shown as its only row, a `:` command that
    /// flips it, and no `commit_edit` of its own (as most providers).
    struct Switch {
        on: Arc<Mutex<bool>>,
        /// What the second step of `open with` answers, and why it failed.
        launch_error: Option<String>,
        error: Option<String>,
    }
    impl Provider for Switch {
        fn name(&self) -> &str {
            "switch"
        }
        fn fetch(&mut self) -> Vec<FfonElement> {
            let state = if *self.on.lock().unwrap() {
                "on"
            } else {
                "off"
            };
            vec![FfonElement::new_str(format!("<input>{state}</input>"))]
        }
        fn commands(&self) -> Vec<String> {
            vec!["flip".to_owned(), "open with".to_owned()]
        }
        fn handle_command(
            &mut self,
            cmd: &str,
            _k: &str,
            _t: i32,
            _e: &mut String,
        ) -> Option<FfonElement> {
            if cmd == "flip" {
                let mut on = self.on.lock().unwrap();
                *on = !*on;
            }
            None
        }
        fn command_list_items(&self, cmd: &str) -> Vec<sicompass_sdk::provider::ListItem> {
            if cmd != "open with" {
                return Vec::new();
            }
            vec![sicompass_sdk::provider::ListItem {
                label: "Editor".to_owned(),
                data: "editor".to_owned(),
            }]
        }
        fn execute_command(&mut self, _cmd: &str, _sel: &str) -> bool {
            self.error = self.launch_error.clone();
            self.error.is_none()
        }
        fn take_error(&mut self) -> Option<String> {
            self.error.take()
        }
    }

    fn switch_renderer(launch_error: Option<&str>) -> (AppRenderer, Arc<Mutex<bool>>) {
        let on = Arc::new(Mutex::new(false));
        let mut prov = Switch {
            on: on.clone(),
            launch_error: launch_error.map(str::to_owned),
            error: None,
        };
        let mut root = FfonElement::new_obj("switch");
        for child in prov.fetch() {
            root.as_obj_mut().unwrap().push(child);
        }
        let mut r = AppRenderer::new();
        r.ffon = vec![root];
        r.current_id = {
            let mut id = IdArray::new();
            id.push(0);
            id.push(0);
            id
        };
        r.providers.push(Box::new(prov));
        list::create_list_current_layer(&mut r);
        (r, on)
    }

    fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
        crate::shortcuts::dispatch_key(r, Some(k), m);
    }

    fn shown(r: &AppRenderer) -> Vec<FfonElement> {
        r.ffon[0].as_obj().unwrap().children.clone()
    }

    /// `:`, then Enter on the command `name`.
    fn run(r: &mut AppRenderer, name: &str) {
        handle_colon(r);
        assert_eq!(r.coordinate, Coordinate::Command);
        r.list_index = r
            .total_list
            .iter()
            .position(|it| it.nav_path.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("no command {name}"));
        key(r, Keycode::Return, Mod::empty());
    }

    #[test]
    fn enter_leaves_insert_with_a_notice_in_the_header() {
        let (mut r, _) = switch_renderer(None);
        r.notice_message = BANNER.to_owned();
        handle_a(&mut r);
        assert_eq!(r.coordinate, Coordinate::Insert);
        key(&mut r, Keycode::Return, Mod::empty());
        assert_eq!(r.coordinate, Coordinate::General, "Enter is not refused");
        assert_eq!(r.header_message(), BANNER, "the banner stays shown");
    }

    #[test]
    fn a_command_takes_effect_with_a_notice_in_the_header() {
        let (mut r, on) = switch_renderer(None);
        r.notice_message = BANNER.to_owned();
        run(&mut r, "flip");
        assert!(*on.lock().unwrap());
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(shown(&r), vec![FfonElement::new_str("<input>on</input>")]);
    }

    /// An error left over from an earlier key is not the command's refusal.
    #[test]
    fn a_command_takes_effect_past_an_old_error() {
        let (mut r, _) = switch_renderer(None);
        handle_colon(&mut r);
        r.error_message = "an earlier key's error".to_owned();
        r.list_index = 0;
        key(&mut r, Keycode::Return, Mod::empty());
        assert_eq!(shown(&r), vec![FfonElement::new_str("<input>on</input>")]);
    }

    /// The second step of a command (an application to open with) that fails
    /// says why, instead of closing in silence.
    #[test]
    fn a_failed_second_step_says_why() {
        let (mut r, _) = switch_renderer(Some("the application could not be started"));
        run(&mut r, "open with");
        assert_eq!(r.current_command, CommandPhase::Provider);
        r.list_index = 0;
        key(&mut r, Keycode::Return, Mod::empty());
        assert_eq!(r.coordinate, Coordinate::General);
        assert_eq!(r.error_message, "the application could not be started");
    }

    /// Ctrl+R refreshes as F5 does: a Mac keyboard's F5 never reaches the app.
    #[test]
    fn ctrl_r_refreshes() {
        let (mut r, on) = switch_renderer(None);
        *on.lock().unwrap() = true;
        key(&mut r, Keycode::R, Mod::LCTRLMOD);
        assert_eq!(shown(&r), vec![FfonElement::new_str("<input>on</input>")]);
        *on.lock().unwrap() = false;
        key(&mut r, Keycode::F5, Mod::empty());
        assert_eq!(shown(&r), vec![FfonElement::new_str("<input>off</input>")]);
    }

    /// The notice is spoken once, and not again each time an error in front of
    /// it clears.
    #[test]
    fn a_notice_is_spoken_once() {
        let mut r = AppRenderer::new();
        r.notice_message = BANNER.to_owned();
        r.announce_error_if_new();
        assert!(r.pending_announcement.take().unwrap().starts_with(BANNER));
        r.announce_error_if_new();
        assert_eq!(r.pending_announcement, None);
        r.error_message = "refused".to_owned();
        r.announce_error_if_new();
        assert!(
            r.pending_announcement
                .take()
                .unwrap()
                .starts_with("refused")
        );
        assert_eq!(r.header_message(), "refused");
        r.error_message.clear();
        r.announce_error_if_new();
        assert_eq!(r.pending_announcement, None);
        assert_eq!(r.header_message(), BANNER);
    }
}
