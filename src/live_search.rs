//! Ctrl+F below what the user has opened.
//!
//! Extended search lists the tree in memory, and most providers fill a folder
//! only when the user steps into it, so on its own it finds the current list
//! and whatever was opened before. Two ways reach deeper:
//!
//! - **The provider's own walk** (`Provider::start_extended_search`). It runs
//!   on the provider's thread, so the window goes on drawing and taking keys,
//!   and what it finds is added to the list as it arrives ([`drain`]). Its rows
//!   carry a `nav_path`, and Enter goes there with `navigate_to_path`.
//! - **Otherwise, the levels scroll mode loads** (`prefetch_subtree`): a few
//!   levels, within a size and time budget, added to the tree first.
//!
//! The list reads depth first, however the walk goes about it: a folder, then
//! everything in it, then the folder's next sibling ([`LiveSearch::arrange`]).
//! A walk may well go breadth first, so that its budget is spent on what is
//! nearest, and its rows are put under their folder here.
//!
//! The rows already in the tree are kept: they open on the focused element, and
//! show the provider's own labels. A walk's row for an element the tree already
//! shows is left out.

use std::collections::{HashMap, HashSet};

use crate::app_state::{AppRenderer, Coordinate, RenderListItem};
use sicompass_sdk::SearchResultItem;
use sicompass_sdk::ffon::{FfonElement, IdArray, get_ffon_at_id};

/// How often the walk's results are taken while it runs. A take is a call to
/// the provider, and adding rows re-filters the whole list.
const TAKE_EVERY_MS: u64 = 100;

/// A walk that ends sooner is not announced: it ended before the screen reader
/// finished saying the mode's name, and the count already shows it.
const ANNOUNCE_AFTER_MS: u64 = 1000;

/// The last index of a walk's row id. The id's list is the one the walk
/// started from, so the row belongs to that provider and level, but no element
/// is there: whatever looks a row up in the tree (its style, Ctrl+C, a
/// checkbox) finds nothing, and the cursor id is never set to it.
pub const NOT_IN_TREE: usize = usize::MAX;

/// The walk behind an open Ctrl+F.
pub struct LiveSearch {
    provider_idx: usize,
    /// `current_id` where the walk started.
    base_id: IdArray,
    /// The provider's path there: the folder the walk lists. `None` in trash mode, where
    /// a row is known by its id.
    root_path: Option<String>,
    /// What the walk found that the tree does not show, in the order found.
    rows: Vec<FoundRow>,
    /// The first of `rows` at each path.
    by_path: HashMap<String, usize>,
    /// The `rows` whose folder is not one of them, by that folder's path: one
    /// the tree shows, or one that was never found.
    under: HashMap<String, Vec<usize>>,
    /// Where each row of `total_list` came from, in the same order.
    order: Vec<Source>,
    /// The paths of the rows the tree shows, refreshed with every rebuild.
    in_tree: HashSet<String>,
    done: bool,
    /// It ended before it had seen everything (its budget).
    cut_short: bool,
    started: u64,
    last_take: u64,
}

/// A row the walk found.
struct FoundRow {
    item: RenderListItem,
    /// Its path, normalized.
    path: String,
    /// What the walk found directly in it, as indices into `LiveSearch::rows`.
    children: Vec<usize>,
}

/// Where a row of the search's list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// The tree in memory: the how-manieth of its rows.
    Tree(usize),
    /// The walk: an index into `LiveSearch::rows`.
    Walk(usize),
}

/// Where the walk behind the open search stands, for the header and speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkStatus {
    /// Still looking: more rows may come.
    Searching,
    /// Over, and finished.
    Finished,
    /// Over, but stopped at its limit: the results are incomplete.
    CutShort,
}

/// The walk behind the open search, if there is one.
pub fn status(r: &AppRenderer) -> Option<WalkStatus> {
    let live = r.live_search.as_ref()?;
    Some(match (live.done, live.cut_short) {
        (false, _) => WalkStatus::Searching,
        (true, false) => WalkStatus::Finished,
        (true, true) => WalkStatus::CutShort,
    })
}

/// What the header adds to the result count: `, searching` while the walk
/// runs, `, stopped at the limit` when it was cut short, nothing otherwise.
pub fn header_suffix(r: &AppRenderer) -> String {
    match status(r) {
        Some(WalkStatus::Searching) => {
            format!(", {}", sicompass_sdk::localize::t("search-searching"))
        }
        Some(WalkStatus::CutShort) => {
            format!(
                ", {}",
                sicompass_sdk::localize::t("search-stopped-at-limit")
            )
        }
        Some(WalkStatus::Finished) | None => String::new(),
    }
}

/// Whether a row came from a walk rather than from the tree.
pub fn is_walk_row(item: &RenderListItem) -> bool {
    item.id.last() == Some(NOT_IN_TREE)
}

/// Before an extended search is built from where the cursor is now: Ctrl+F,
/// and a step left or right inside the search. Starts the active provider's
/// walk, or else loads the levels below the way scroll mode does. On the list of
/// programs it fetches the rows of each that has none yet, which starts the plugins that
/// were not opened in this tab.
pub fn prepare(r: &mut AppRenderer) {
    stop(r);
    if r.search_in_manual {
        return;
    }
    if r.current_id.depth() < 2 {
        for idx in 0..r.providers.len() {
            crate::provider::fetch_empty_program(r, idx);
        }
        return;
    }
    let Some(idx) = crate::provider::active_provider_index(r).filter(|&i| i < r.providers.len())
    else {
        return;
    };
    if r.providers[idx].start_extended_search() {
        r.live_search = Some(LiveSearch {
            provider_idx: idx,
            base_id: r.current_id.clone(),
            root_path: (!crate::trash::here(r))
                .then(|| crate::provider::current_path(r).to_owned()),
            rows: Vec::new(),
            by_path: HashMap::new(),
            under: HashMap::new(),
            order: Vec::new(),
            in_tree: HashSet::new(),
            done: false,
            cut_short: false,
            started: crate::handlers::sdl_ticks(),
            last_take: 0,
        });
        return;
    }
    crate::scroll_fill::prefetch_subtree(r);
}

/// The search is over, or starts again from elsewhere: stop the walk.
pub fn stop(r: &mut AppRenderer) {
    if let Some(live) = r.live_search.take()
        && !live.done
        && let Some(p) = r.providers.get_mut(live.provider_idx)
    {
        p.stop_extended_search();
    }
}

/// Put the walk's rows among the tree's, in `create_list_extended_search`.
pub(crate) fn add_rows(r: &mut AppRenderer) {
    let Some(live) = r.live_search.as_mut() else {
        return;
    };
    live.in_tree = tree_paths(&r.ffon, &live.base_id, live.root_path.as_deref());
    let tree_rows = std::mem::take(&mut r.total_list);
    r.total_list = live.arrange(tree_rows, &r.ffon);
}

/// Every frame: take what the walk found since the last time and add it to
/// the list, keeping the cursor on the row it is on. Stops the walk once the
/// user has left the search, whichever way they left.
pub fn drain(r: &mut AppRenderer) {
    let Some(live) = r.live_search.as_ref() else {
        return;
    };
    if r.coordinate.base() != Coordinate::ExtendedSearch || r.search_in_manual {
        stop(r);
        return;
    }
    if live.done {
        return;
    }
    let now = crate::handlers::sdl_ticks();
    if now.saturating_sub(live.last_take) < TAKE_EVERY_MS {
        return;
    }
    let idx = live.provider_idx;
    let Some(provider) = r.providers.get_mut(idx) else {
        r.live_search = None;
        return;
    };
    let progress = provider.take_extended_search_items();
    let Some(live) = r.live_search.as_mut() else {
        return;
    };
    live.last_take = now;
    live.done = progress.done;
    live.cut_short = progress.done && progress.cut_short;
    let announce = progress.done && now.saturating_sub(live.started) >= ANNOUNCE_AFTER_MS;
    let before = live.rows.len();
    for found in progress.items {
        live.add(found);
    }
    if live.rows.len() > before {
        place_new_rows(r);
    }
    if announce {
        announce_end(r);
    }
    r.needs_redraw = true;
}

/// Rebuild the list with the rows just found in their places, keeping the
/// cursor on its row, and that row where it is on the screen.
fn place_new_rows(r: &mut AppRenderer) {
    let selected = selected_row(r);
    let Some(live) = r.live_search.as_mut() else {
        return;
    };
    let selected = selected.and_then(|raw| live.order.get(raw).copied());
    let mut tree_rows = std::mem::take(&mut r.total_list);
    tree_rows.retain(|row| !is_walk_row(row));
    r.total_list = live.arrange(tree_rows, &r.ffon);
    crate::list::rows_changed(r);
    let Some(live) = r.live_search.as_ref() else {
        return;
    };
    let raw = selected.and_then(|row| live.order.iter().position(|&o| o == row));

    let filtered = !r.input_buffer.is_empty();
    if filtered {
        let query = r.input_buffer.clone();
        crate::list::populate_list_current_layer(r, &query);
    }
    let Some(raw) = raw else {
        return;
    };
    let pos = if filtered {
        r.filtered_list_indices.iter().position(|&i| i == raw)
    } else {
        Some(raw)
    };
    if let Some(pos) = pos {
        if r.scroll_offset >= 0 {
            let moved = pos as i64 - r.list_index as i64;
            r.scroll_offset = (i64::from(r.scroll_offset) + moved).max(0) as i32;
        }
        r.list_index = pos;
    }
}

/// Say that the walk is over, and how many rows the search shows now.
fn announce_end(r: &mut AppRenderer) {
    let key = match status(r) {
        Some(WalkStatus::CutShort) => "search-finished-at-limit",
        _ => "search-finished",
    };
    let mut args = sicompass_sdk::localize::Args::new();
    args.set("count", r.active_list_len() as i64);
    let text = sicompass_sdk::localize::t_args(key, &args);
    r.announce_provider_line(text);
}

/// Let the next [`drain`] take at once, whenever the last one was. For tests,
/// which have no frames to wait for.
#[cfg(test)]
pub(crate) fn take_next_frame(r: &mut AppRenderer) {
    if let Some(live) = r.live_search.as_mut() {
        live.last_take = 0;
    }
}

/// Make the walk a long one, as if it had started a minute ago. For tests.
#[cfg(test)]
pub(crate) fn started_long_ago(r: &mut AppRenderer) {
    if let Some(live) = r.live_search.as_mut() {
        live.started = live.started.saturating_sub(60_000);
    }
}

impl LiveSearch {
    fn row(&self, found: SearchResultItem) -> RenderListItem {
        let mut id = self.base_id.clone();
        id.set_last(NOT_IN_TREE);
        RenderListItem {
            id,
            label: found.label,
            data: (!found.breadcrumb.is_empty()).then_some(found.breadcrumb),
            nav_path: Some(found.nav_path),
            ext_prefix: None,
        }
    }

    /// Keep a row the walk found, under its folder, unless the tree shows it.
    fn add(&mut self, found: SearchResultItem) {
        let path = normalize(&found.nav_path);
        if self.in_tree.contains(&path) {
            return;
        }
        let folder = normalize(crate::handlers::split_nav_path(&found.nav_path).0);
        let item = self.row(found);
        let i = self.rows.len();
        match self.by_path.get(&folder) {
            Some(&parent) => self.rows[parent].children.push(i),
            None => self.under.entry(folder).or_default().push(i),
        }
        // Rows that came before their folder did are its own from here on.
        let children = if self.by_path.contains_key(&path) {
            Vec::new()
        } else {
            self.by_path.insert(path.clone(), i);
            self.under.remove(&path).unwrap_or_default()
        };
        self.rows.push(FoundRow {
            item,
            path,
            children,
        });
    }

    /// The whole list, depth first: the tree's rows in their own order, and
    /// after what the tree shows of a folder, what the walk found in it, each
    /// row with everything below it. Rows in a folder that no row shows come
    /// last. `self.order` is left saying where each row came from.
    fn arrange(
        &mut self,
        tree_rows: Vec<RenderListItem>,
        ffon: &[FfonElement],
    ) -> Vec<RenderListItem> {
        let paths: HashMap<Vec<usize>, String> =
            tree_row_paths(ffon, &self.base_id, self.root_path.as_deref())
                .into_iter()
                .collect();
        let mut out = Arranged {
            live: self,
            placed: vec![false; self.rows.len()],
            items: Vec::with_capacity(tree_rows.len() + self.rows.len()),
            order: Vec::with_capacity(tree_rows.len() + self.rows.len()),
        };
        // The tree's rows whose subtree is not over yet, the outermost first:
        // how deep each is, and its path.
        let mut open: Vec<(usize, Option<&String>)> = Vec::new();
        for (n, row) in tree_rows.into_iter().enumerate() {
            let depth = row.id.depth();
            while let Some((_, path)) = open.pop_if(|(d, _)| *d >= depth) {
                out.place_in(path);
            }
            open.push((depth, paths.get(row.id.as_slice())));
            out.items.push(row);
            out.order.push(Source::Tree(n));
        }
        while let Some((_, path)) = open.pop() {
            out.place_in(path);
        }
        for i in 0..out.live.rows.len() {
            out.place(i);
        }
        let Arranged { items, order, .. } = out;
        self.order = order;
        items
    }
}

/// The list [`LiveSearch::arrange`] is putting together.
struct Arranged<'a> {
    live: &'a LiveSearch,
    /// Which of the walk's rows are in the list already.
    placed: Vec<bool>,
    items: Vec<RenderListItem>,
    order: Vec<Source>,
}

impl Arranged<'_> {
    /// Add what the walk found in the tree's folder at `path`.
    fn place_in(&mut self, path: Option<&String>) {
        let Some(path) = path else {
            return;
        };
        let live = self.live;
        // The folder is a row of the walk's too when the tree came to show it
        // only after the walk found it.
        let own = live.by_path.get(path).map(|&i| &live.rows[i].children);
        for &i in own.into_iter().chain(live.under.get(path)).flatten() {
            self.place(i);
        }
    }

    /// Add a row of the walk's and everything below it, but no row twice, and
    /// none the tree shows.
    fn place(&mut self, i: usize) {
        let live = self.live;
        let mut next = vec![i];
        while let Some(i) = next.pop() {
            let row = &live.rows[i];
            if std::mem::replace(&mut self.placed[i], true) {
                continue;
            }
            if !live.in_tree.contains(&row.path) {
                self.items.push(row.item.clone());
                self.order.push(Source::Walk(i));
            }
            next.extend(row.children.iter().rev());
        }
    }
}

/// The index in `total_list` of the row the cursor is on.
fn selected_row(r: &AppRenderer) -> Option<usize> {
    if r.search_found_nothing() {
        None
    } else if r.filtered_list_indices.is_empty() {
        Some(r.list_index)
    } else {
        r.filtered_list_indices.get(r.list_index).copied()
    }
}

/// The paths of the elements in the list at `base_id` and below, so the walk's
/// rows for them can be left out.
fn tree_paths(ffon: &[FfonElement], base_id: &IdArray, root_path: Option<&str>) -> HashSet<String> {
    tree_row_paths(ffon, base_id, root_path)
        .into_iter()
        .map(|(_, path)| path)
        .collect()
}

/// The id and the path of each element in the list at `base_id` and below. The
/// path is built the way the provider builds a walk's `nav_path`: its own path,
/// then each element's name. Without one (trash mode) it is the row's id, which holds all
/// of where the row is.
fn tree_row_paths(
    ffon: &[FfonElement],
    base_id: &IdArray,
    root_path: Option<&str>,
) -> Vec<(Vec<usize>, String)> {
    fn walk(
        list: &[FfonElement],
        id: &[usize],
        path: Option<&str>,
        out: &mut Vec<(Vec<usize>, String)>,
    ) {
        for (i, elem) in list.iter().enumerate() {
            let raw = match elem {
                FfonElement::Str(s) => s.as_str(),
                FfonElement::Obj(o) => o.key.as_str(),
            };
            let child = match path {
                None => crate::provider::row_id(raw),
                Some(path) => {
                    let name = crate::provider::element_nav_name(raw);
                    let name = sicompass_sdk::tags::unescape(&name);
                    (!name.is_empty()).then(|| join(path, &name))
                }
            };
            let Some(child) = child else {
                continue;
            };
            let mut child_id = id.to_vec();
            child_id.push(i);
            if let FfonElement::Obj(o) = elem {
                walk(&o.children, &child_id, path.map(|_| child.as_str()), out);
            }
            out.push((child_id, normalize(&child)));
        }
    }
    let mut out = Vec::new();
    if let Some(list) = get_ffon_at_id(ffon, base_id) {
        // The last index is the cursor's row, which any of the list's is.
        let id = base_id.as_slice();
        walk(list, &id[..id.len().saturating_sub(1)], root_path, &mut out);
    }
    out
}

fn join(dir: &str, name: &str) -> String {
    if dir.ends_with(['/', '\\']) {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// One spelling for a path from either side: Windows joins with `\`.
fn normalize(path: &str) -> String {
    path.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_paths_follow_the_names_below_the_list() {
        let mut docs = sicompass_sdk::ffon::FfonObject::new("<input>docs</input>");
        docs.push(FfonElement::new_str(format!(
            "<input>{}</input>",
            sicompass_sdk::tags::escape("a <b>.txt")
        )));
        let tree = vec![FfonElement::Obj({
            let mut root = sicompass_sdk::ffon::FfonObject::new("Files");
            root.push(FfonElement::Obj(docs));
            root.push(FfonElement::new_str("<input>top.txt</input>"));
            root
        })];
        let mut base = IdArray::new();
        base.push(0);
        base.push(0);
        let paths = tree_paths(&tree, &base, Some("/home/u/"));
        assert!(paths.contains("/home/u/docs"));
        assert!(paths.contains("/home/u/top.txt"));
        // The name the file has, not the escaped one the row carries.
        assert!(paths.contains("/home/u/docs/a <b>.txt"), "{paths:?}");
        assert_eq!(paths.len(), 3);
    }

    #[test]
    fn a_windows_path_reads_like_any_other() {
        assert_eq!(normalize(r"C:\Users\u\x.txt"), "C:/Users/u/x.txt");
        assert_eq!(join(r"C:\", "x"), r"C:\x");
        assert_eq!(join("/a", "x"), "/a/x");
    }
}
