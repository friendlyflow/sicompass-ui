//! Deleting, cutting and pasting files in the background, with their undo and redo.
//!
//! A tab has a queue ([`Queue`], kept with its timeline), and one job of it runs at a
//! time, on a thread of the program that shows the files
//! ([`sicompass_sdk::file_job`]). [`poll`] follows them all, every frame.
//!
//! The step on the timeline is there from the start: a [`TimelineEntry::Visual`] with one
//! [`TimelineEntry::FsOp`] for each file. `before` is the path of the file, `after` of a
//! paste is the path of the copy, and `side_effect` is there while the file is deleted or
//! copied: the invariant undo and redo work from. A job reads its steps from that entry
//! when it starts, and writes what it did in it. So an undo pressed while a job runs only
//! has to stop it and wait in line.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sicompass_sdk::ffon::FfonElement;
use sicompass_sdk::file_job::{FileFailed, FileJob, FileRefusal, FileStep};
use sicompass_sdk::fs_snapshot;
use sicompass_sdk::timeline::{FsOpKind, FsSideEffect, TimelineEntry};

use crate::app_state::{AppRenderer, Coordinate, Timeline};
use crate::visual::{Failure, failure_message, raw, rows_text, say};

/// How long a key waits for its job, so a small one is done before the next frame.
const WAIT: Duration = Duration::from_millis(50);

/// A job is spoken of from here on: it takes long enough to wonder about.
const SPEAK_AFTER: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Do,
    Undo,
    Redo,
}

#[derive(Debug)]
struct Request {
    /// The timeline entry it is about.
    visual: u64,
    what: What,
    provider_idx: usize,
    provider: String,
    /// The folder whose list it changes.
    dir: String,
    /// The first time of a cut: where each file is copied to.
    cut_to: Vec<String>,
    /// The row the cursor was on. While it stays there, it follows the files.
    row: Option<String>,
}

#[derive(Debug)]
struct Running {
    request: Request,
    /// Which entry of the visual step each file step is about, and the name of its file.
    steps: Vec<(usize, String)>,
    progress: &'static str,
    started: Instant,
    finished: usize,
    percent: Option<u8>,
    failed: Vec<Failure>,
    /// The first file it put there, for the cursor.
    made: Option<String>,
    stopped: bool,
    said: bool,
}

/// A list that no longer says what is in its folder.
#[derive(Debug)]
struct Stale {
    provider: String,
    dir: String,
    row: Option<String>,
    land: Option<String>,
}

/// The file jobs of one tab.
#[derive(Debug, Default)]
pub struct Queue {
    running: Option<Running>,
    waiting: VecDeque<Request>,
    stale: Option<Stale>,
    /// What went wrong, for the header once the list is read again.
    message: Option<String>,
}

/// A job belongs to one tab: a copy of its timeline has none.
impl Clone for Queue {
    fn clone(&self) -> Self {
        Queue::default()
    }
}

impl Queue {
    pub fn is_busy(&self) -> bool {
        self.running.is_some() || !self.waiting.is_empty()
    }

    /// Whether a job that runs or waits works from this step.
    pub(crate) fn needs(&self, entry: &TimelineEntry) -> bool {
        let TimelineEntry::Visual { id, .. } = entry else {
            return false;
        };
        self.running
            .iter()
            .map(|j| &j.request)
            .chain(&self.waiting)
            .any(|q| q.visual == *id)
    }

    fn will_cut_to(&self, files: &[String]) -> bool {
        self.running
            .iter()
            .map(|j| &j.request)
            .chain(&self.waiting)
            .any(|q| q.cut_to.iter().any(|f| files.contains(f)))
    }
}

// ---------------------------------------------------------------------------
// Asking
// ---------------------------------------------------------------------------

/// Move `files`, of the folder on screen, to the trash.
pub(crate) fn delete(r: &mut AppRenderer, files: Vec<String>) {
    let entries = entries(r, FsOpKind::Delete, &files, None);
    begin(r, "visual-delete", files, entries, Vec::new());
}

/// Copy `files` to a folder of the cut and copy buffers, and delete them. They are what
/// Ctrl+V pastes from now on: a paste waits until they are there.
pub(crate) fn cut(r: &mut AppRenderer, files: Vec<String>) {
    let Some(folder) = crate::buffers::new_cut_folder(r) else {
        r.error_message = say("cut-no-folder", &[]);
        r.needs_redraw = true;
        return;
    };
    let cut_to: Vec<String> = files
        .iter()
        .map(|f| text(&folder.join(file_name(f))))
        .collect();
    crate::buffers::cut_files_to(r, &files, &cut_to);
    let entries = entries(r, FsOpKind::Delete, &files, None);
    begin(r, "visual-cut", files, entries, cut_to);
}

/// Copy `files` into the folder on screen.
pub(crate) fn paste(r: &mut AppRenderer, files: Vec<String>) {
    let dir = PathBuf::from(crate::provider::current_path(r));
    let entries = entries(r, FsOpKind::Paste, &files, Some(&dir));
    begin(r, "visual-paste", files, entries, Vec::new());
}

fn entries(
    r: &AppRenderer,
    op: FsOpKind,
    files: &[String],
    into: Option<&Path>,
) -> Vec<TimelineEntry> {
    files
        .iter()
        .map(|f| TimelineEntry::FsOp {
            provider_idx: r.current_id.get(0).unwrap_or(0),
            id: r.current_id.clone(),
            op,
            before: Some(FfonElement::new_str(f.clone())),
            after: into.map(|dir| {
                FfonElement::new_str(text(&dir.join(crate::buffers::copied_name(r, f))))
            }),
            side_effect: FsSideEffect::None,
        })
        .collect()
}

fn begin(
    r: &mut AppRenderer,
    label: &str,
    files: Vec<String>,
    entries: Vec<TimelineEntry>,
    cut_to: Vec<String>,
) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let Some(provider) = crate::provider::get_active_provider_ref(r).map(|p| p.name().to_owned())
    else {
        return;
    };
    let visual = LAST.fetch_add(1, Ordering::Relaxed) + 1;
    let names: Vec<String> = files
        .iter()
        .map(|f| crate::buffers::copied_name(r, f))
        .collect();
    let request = Request {
        visual,
        what: What::Do,
        provider_idx: r.current_id.get(0).unwrap_or(0),
        provider,
        dir: crate::provider::current_path(r).to_owned(),
        cut_to,
        row: crate::handlers::focused_element_raw(r),
    };
    crate::state::record_entry(
        r,
        TimelineEntry::Visual {
            id: visual,
            label: say(label, &[("what", &rows_text(&names))]),
            entries,
        },
    );
    r.active_timeline_mut().jobs.waiting.push_back(request);
    wait_a_moment(r);
    show_message(r);
}

/// Undo or redo the visual step, when it is one of files. `false` when it is not.
pub(crate) fn walk(
    r: &mut AppRenderer,
    visual: u64,
    entries: &[TimelineEntry],
    undo: bool,
) -> bool {
    let Some(TimelineEntry::FsOp {
        provider_idx,
        op,
        before,
        after,
        ..
    }) = entries.first()
    else {
        return false;
    };
    let place = match op {
        FsOpKind::Delete => before,
        FsOpKind::Paste => after,
        _ => return false,
    };
    let dir = place
        .as_ref()
        .and_then(|e| Path::new(raw(e)).parent())
        .map(text)
        .unwrap_or_default();
    let Some(provider) = r.providers.get(*provider_idx).map(|p| p.name().to_owned()) else {
        return true;
    };
    let request = Request {
        visual,
        what: if undo { What::Undo } else { What::Redo },
        provider_idx: *provider_idx,
        provider,
        dir,
        cut_to: Vec::new(),
        row: crate::handlers::focused_element_raw(r),
    };
    let tab = r.active_tab;
    // One that is still waiting never happens.
    let (dropped, waiting): (VecDeque<Request>, VecDeque<Request>) =
        std::mem::take(&mut r.tab_timelines[tab].jobs.waiting)
            .into_iter()
            .partition(|q| q.visual == visual);
    r.tab_timelines[tab].jobs.waiting = waiting;
    for q in dropped {
        crate::buffers::forget_files(r, &q.cut_to);
    }
    let mut stop = None;
    if let Some(job) = r.tab_timelines[tab].jobs.running.as_mut()
        && job.request.visual == visual
    {
        job.stopped = true;
        stop = Some((job.request.provider_idx, job.request.provider.clone()));
    }
    if let Some((idx, name)) = stop
        && let Host::Here(p) = host(r, tab, idx, &name)
    {
        p.stop_file_job();
    }
    r.tab_timelines[tab].jobs.waiting.push_back(request);
    wait_a_moment(r);
    true
}

/// Give the job just asked for a moment, so that a small one is done at once.
fn wait_a_moment(r: &mut AppRenderer) {
    let until = Instant::now() + WAIT;
    let tab = r.active_tab;
    loop {
        pump(r, tab);
        if !r.tab_timelines[tab].jobs.is_busy() || Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    refresh_stale(r);
    show_progress(r);
}

// ---------------------------------------------------------------------------
// Following
// ---------------------------------------------------------------------------

/// Whether files are being moved for tab `tab`, or wait to be.
pub(crate) fn busy(r: &AppRenderer, tab: usize) -> bool {
    r.tab_timelines.get(tab).is_some_and(|t| t.jobs.is_busy())
}

/// Every frame: hear how far the jobs of all tabs are, and start the next ones.
pub fn poll(r: &mut AppRenderer) {
    for tab in 0..r.tab_timelines.len() {
        if r.tab_timelines[tab].jobs.is_busy() {
            pump(r, tab);
        }
    }
    refresh_stale(r);
    show_progress(r);
    show_message(r);
}

fn pump(r: &mut AppRenderer, tab: usize) {
    loop {
        let Some(job) = r.tab_timelines[tab].jobs.running.as_ref() else {
            if start_next(r, tab) {
                continue;
            }
            return;
        };
        let (idx, name) = (job.request.provider_idx, job.request.provider.clone());
        let progress = match host(r, tab, idx, &name) {
            Host::Here(p) => p.take_file_job(),
            Host::Away => return,
            // Its program is gone, and the job with it.
            Host::Gone => Default::default(),
        };
        speak_of(r, tab);
        let timeline = &mut r.tab_timelines[tab];
        let Some(job) = timeline.jobs.running.as_mut() else {
            return;
        };
        job.finished = progress.finished as usize;
        job.percent = progress.percent;
        for done in progress.done {
            let Some((entry, name)) = job.steps.get(done.step as usize) else {
                continue;
            };
            let put_there = note_done(
                &mut timeline.entries,
                job.request.visual,
                *entry,
                job.request.what,
                &done.side_effect,
            );
            if put_there && job.made.is_none() {
                job.made = Some(name.clone());
            }
        }
        for FileFailed { step, reason } in progress.failed {
            if let Some((_, name)) = job.steps.get(step as usize) {
                job.failed
                    .push((name.clone(), failed_text(job.progress, name, &reason)));
            }
        }
        if !progress.ended {
            return;
        }
        if let Some(job) = timeline.jobs.running.take() {
            finish(r, tab, job);
        }
    }
}

/// Write in the timeline that a step was done. Whether there is a file now that was not
/// there before.
fn note_done(
    timeline: &mut [TimelineEntry],
    visual: u64,
    entry: usize,
    what: What,
    snapshot: &[u8],
) -> bool {
    let Some(TimelineEntry::FsOp {
        op,
        before,
        after,
        side_effect,
        ..
    }) = visual_entries(timeline, visual).and_then(|e| e.get_mut(entry))
    else {
        // The timeline went on without it.
        return what == What::Undo;
    };
    let path = |e: &Option<FfonElement>| PathBuf::from(e.as_ref().map(raw).unwrap_or_default());
    let paste = *op == FsOpKind::Paste;
    *side_effect = match (what, paste) {
        (What::Undo, _) => FsSideEffect::None,
        (_, true) => FsSideEffect::RenameOnly {
            from: path(before),
            to: path(after),
        },
        // Without a snapshot the trash has it, under the path it had.
        (_, false) => match fs_snapshot::decode(snapshot) {
            Some(FsSideEffect::None) | None => FsSideEffect::RenameOnly {
                from: path(before),
                to: path(before),
            },
            Some(effect) => effect,
        },
    };
    paste != (what == What::Undo)
}

fn visual_entries(timeline: &mut [TimelineEntry], visual: u64) -> Option<&mut Vec<TimelineEntry>> {
    timeline.iter_mut().rev().find_map(|e| match e {
        TimelineEntry::Visual { id, entries, .. } if *id == visual => Some(entries),
        _ => None,
    })
}

enum Host<'a> {
    Here(&'a mut Box<dyn sicompass_sdk::Provider>),
    /// It is doing an undo, and comes back.
    Away,
    Gone,
}

/// The program that does the jobs of `tab`: in the list of the tab on screen, or parked
/// with its own. By name when another program was added or removed before it.
fn host<'a>(r: &'a mut AppRenderer, tab: usize, idx: usize, name: &str) -> Host<'a> {
    let on_screen = tab == r.active_tab;
    let providers = if on_screen {
        &mut r.providers
    } else {
        match r.tabs.get_mut(tab) {
            Some(t) => &mut t.providers,
            None => return Host::Gone,
        }
    };
    let is_it = |i: usize| providers.get(i).is_some_and(|p| p.name() == name);
    let Some(i) = (if is_it(idx) {
        Some(idx)
    } else {
        (0..providers.len()).find(|i| is_it(*i))
    }) else {
        return Host::Gone;
    };
    if on_screen && r.pending_provider_ops.iter().any(|op| op.idx == i) {
        return Host::Away;
    }
    Host::Here(&mut providers[i])
}

/// Start the first job in line. `false` when there is none that can start.
fn start_next(r: &mut AppRenderer, tab: usize) -> bool {
    let Some(request) = r.tab_timelines[tab].jobs.waiting.front() else {
        return false;
    };
    let (visual, what) = (request.visual, request.what);
    let (idx, name) = (request.provider_idx, request.provider.clone());
    let cut = !request.cut_to.is_empty();
    let cut_to = request.cut_to.clone();

    let mut entries = visual_entries(&mut r.tab_timelines[tab].entries, visual)
        .cloned()
        .unwrap_or_default();
    // A file that is still being cut in another tab is not there to paste yet.
    let sources: Vec<String> = entries
        .iter()
        .filter_map(|e| match e {
            TimelineEntry::FsOp {
                op: FsOpKind::Paste,
                before: Some(before),
                ..
            } => Some(raw(before).to_owned()),
            _ => None,
        })
        .collect();
    if what != What::Undo
        && r.tab_timelines
            .iter()
            .enumerate()
            .any(|(t, other)| t != tab && other.jobs.will_cut_to(&sources))
    {
        return false;
    }
    if matches!(host(r, tab, idx, &name), Host::Away) {
        return false;
    }

    let mut steps = Vec::new();
    let mut file_steps = Vec::new();
    let mut taken = Vec::new();
    let mut progress = "job-deleting";
    let count = entries.len();
    let order: Vec<usize> = if what == What::Undo {
        (0..count).rev().collect()
    } else {
        (0..count).collect()
    };
    for i in order {
        let TimelineEntry::FsOp {
            op,
            before: Some(before),
            after,
            side_effect,
            ..
        } = &mut entries[i]
        else {
            continue;
        };
        let done = *side_effect != FsSideEffect::None;
        if done != (what == What::Undo) {
            continue;
        }
        let from = raw(before).to_owned();
        let (step, shown) = match (*op == FsOpKind::Paste, what) {
            (true, What::Undo) => {
                let path = after
                    .as_ref()
                    .map(|e| raw(e).to_owned())
                    .unwrap_or_default();
                let shown = file_name(&path);
                (FileStep::Trash { path }, shown)
            }
            (true, _) => {
                progress = "job-copying";
                let wanted = after
                    .as_ref()
                    .map(|e| PathBuf::from(raw(e)))
                    .unwrap_or_default();
                let to = free_name(&wanted, &crate::buffers::copied_name(r, &from), &taken);
                taken.push(to.clone());
                let to = text(&to);
                *after = Some(FfonElement::new_str(to.clone()));
                let shown = file_name(&to);
                (FileStep::Copy { from, to }, shown)
            }
            (false, What::Undo) => {
                progress = "job-restoring";
                let shown = file_name(&from);
                let side_effect = fs_snapshot::encode(side_effect);
                (FileStep::Restore { side_effect }, shown)
            }
            (false, _) => {
                let shown = file_name(&from);
                match cut_to.get(i) {
                    Some(to) => {
                        progress = "job-cutting";
                        let to = to.clone();
                        (FileStep::Cut { from, to }, shown)
                    }
                    None => (FileStep::Trash { path: from }, shown),
                }
            }
        };
        steps.push((i, shown));
        file_steps.push(step);
    }
    if let Some(real) = visual_entries(&mut r.tab_timelines[tab].entries, visual) {
        *real = entries;
    }
    let Some(request) = r.tab_timelines[tab].jobs.waiting.pop_front() else {
        return false;
    };
    let mut job = Running {
        request,
        steps,
        progress,
        started: Instant::now(),
        finished: 0,
        percent: None,
        failed: Vec::new(),
        made: None,
        stopped: false,
        said: false,
    };
    if file_steps.is_empty() {
        // An undo of a job that was stopped before it did anything.
        if cut {
            finish(r, tab, job);
        }
        return true;
    }
    let job_for_host = FileJob { steps: file_steps };
    let started = match host(r, tab, idx, &name) {
        Host::Here(p) => p.start_file_job(job_for_host),
        _ => false,
    };
    if started {
        r.tab_timelines[tab].jobs.running = Some(job);
    } else {
        job.failed = job
            .steps
            .iter()
            .map(|(_, name)| (name.clone(), String::new()))
            .collect();
        finish(r, tab, job);
    }
    true
}

/// `wanted` when nothing has that name, else the name with ` (copy N)` behind it.
fn free_name(wanted: &Path, name: &str, taken: &[PathBuf]) -> PathBuf {
    let free = |p: &Path| std::fs::symlink_metadata(p).is_err() && !taken.iter().any(|t| t == p);
    if free(wanted) {
        return wanted.to_path_buf();
    }
    let dir = wanted.parent().unwrap_or(Path::new(""));
    let mut n = 0u32;
    loop {
        let candidate = if n == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{name} (copy {n})"))
        };
        if free(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// A job is over: what it left undone, what to say, and which list to read again.
fn finish(r: &mut AppRenderer, tab: usize, job: Running) {
    let request = job.request;
    let done: Vec<bool> = visual_entries(&mut r.tab_timelines[tab].entries, request.visual)
        .map(|entries| {
            entries
                .iter()
                .map(|e| {
                    matches!(e, TimelineEntry::FsOp { side_effect, .. }
                        if *side_effect != FsSideEffect::None)
                })
                .collect()
        })
        .unwrap_or_default();
    // What was not cut is not there to paste.
    let left: Vec<String> = request
        .cut_to
        .iter()
        .enumerate()
        .filter(|(i, _)| !done.get(*i).copied().unwrap_or(false))
        .map(|(_, f)| f.clone())
        .collect();
    if !left.is_empty() {
        crate::buffers::forget_files(r, &left);
    }
    // A step that did nothing is no step. One that was stopped can be redone.
    if request.what == What::Do && !job.stopped && !done.contains(&true) {
        drop_visual(&mut r.tab_timelines[tab], request.visual);
    }
    if job.said {
        let text = say("job-finished", &[]);
        crate::handlers::announce_text(r, &text);
    }
    let queue = &mut r.tab_timelines[tab].jobs;
    if let Some(message) = failure_message(&job.failed, job.steps.len()) {
        queue.message = Some(message);
    }
    queue.stale = Some(Stale {
        provider: request.provider,
        dir: request.dir,
        row: request.row,
        land: job.made,
    });
    r.needs_redraw = true;
}

fn drop_visual(timeline: &mut Timeline, visual: u64) {
    let Some(at) = timeline
        .entries
        .iter()
        .rposition(|e| matches!(e, TimelineEntry::Visual { id, .. } if *id == visual))
    else {
        return;
    };
    if at >= timeline.entries.len() - timeline.position {
        timeline.position -= 1;
    } else {
        timeline.removed += 1;
    }
    timeline.entries.remove(at);
    timeline.coalesce_break = true;
}

// ---------------------------------------------------------------------------
// Showing
// ---------------------------------------------------------------------------

/// Read the folder a job changed again, once the tab shows its program and nothing is
/// being typed.
fn refresh_stale(r: &mut AppRenderer) {
    if crate::view::is_insert_mode(r.coordinate) || r.coordinate.base() == Coordinate::Manual {
        return;
    }
    let shows = |r: &AppRenderer, s: &Stale| {
        r.current_id.depth() > 1
            && crate::provider::get_active_provider_ref(r).is_some_and(|p| p.name() == s.provider)
    };
    let ready = r
        .active_timeline()
        .jobs
        .stale
        .as_ref()
        .is_some_and(|s| shows(r, s));
    let Some(stale) = ready
        .then(|| r.active_timeline_mut().jobs.stale.take())
        .flatten()
    else {
        return;
    };
    let message = std::mem::take(&mut r.error_message);
    let before = crate::handlers::focused_label(r);
    let view = (r.scroll_offset_exact, r.scroll_offset);
    if crate::provider::current_path(r) == stale.dir {
        let row = crate::handlers::focused_element_raw(r);
        let at = r.current_id.last().unwrap_or(0);
        let land = stale.land.filter(|_| row == stale.row);
        crate::provider::refresh_current_directory(r);
        let rows = sicompass_sdk::ffon::get_ffon_at_id(&r.ffon, &r.current_id).unwrap_or_default();
        let found = land
            .and_then(|name| {
                rows.iter()
                    .position(|e| crate::provider::element_nav_name(raw(e)) == name)
            })
            .or_else(|| crate::provider::RowMark::of(&row?, at).find(rows))
            .unwrap_or(at)
            .min(rows.len().saturating_sub(1));
        r.current_id.set_last(found);
    } else {
        crate::provider::refresh_visible_path(r);
    }
    crate::list::create_list_current_layer(r);
    r.sync_list_index_from_current_id();
    (r.scroll_offset_exact, r.scroll_offset) = view;
    if r.error_message.is_empty() {
        r.error_message = message;
    }
    crate::handlers::speak_if_unchanged(r, before);
    r.needs_redraw = true;
}

/// How far the job of the tab on screen is, in the header.
fn show_progress(r: &mut AppRenderer) {
    let text = r
        .active_timeline()
        .jobs
        .running
        .as_ref()
        .map(|job| {
            let mut text = progress_text(job);
            if let Some(percent) = job.percent {
                text.push_str(&format!(", {percent}%"));
            }
            text
        })
        .unwrap_or_default();
    if text != r.job_message {
        r.job_message = text;
        r.needs_redraw = true;
    }
}

fn progress_text(job: &Running) -> String {
    let total = job.steps.len();
    let at = (job.finished + 1).min(total);
    say(
        job.progress,
        &[("done", &at.to_string()), ("total", &total.to_string())],
    )
}

/// Say that a job runs, once, when it takes a while.
fn speak_of(r: &mut AppRenderer, tab: usize) {
    let Some(job) = r.tab_timelines[tab].jobs.running.as_mut() else {
        return;
    };
    if job.said || job.started.elapsed() < SPEAK_AFTER {
        return;
    }
    job.said = true;
    let text = progress_text(job);
    crate::handlers::announce_text(r, &text);
}

/// What went wrong goes in the header. Not in the middle of an undo, which builds the
/// list again and clears it: the next frame shows it.
fn show_message(r: &mut AppRenderer) {
    if r.in_history_action {
        return;
    }
    if let Some(message) = r.active_timeline_mut().jobs.message.take() {
        r.error_message = message;
        r.needs_redraw = true;
    }
}

/// "could not delete a.txt: permission denied", for a job that shows `progress`. Empty when
/// the system gave no reason.
fn failed_text(progress: &str, name: &str, why: &FileRefusal) -> String {
    let why = refusal_text(why);
    if why.is_empty() {
        return why;
    }
    let key = match progress {
        "job-copying" => "file-failed-paste",
        "job-cutting" => "file-failed-cut",
        "job-restoring" => "file-failed-restore",
        _ => "file-failed-delete",
    };
    say(key, &[("name", name), ("err", &why)])
}

fn refusal_text(why: &FileRefusal) -> String {
    match why {
        FileRefusal::PermissionDenied => say("file-refused-permission", &[]),
        FileRefusal::Missing => say("file-refused-missing", &[]),
        FileRefusal::Exists => say("file-refused-exists", &[]),
        FileRefusal::IntoItself => say("file-refused-into-itself", &[]),
        FileRefusal::NoSpace => say("file-refused-no-space", &[]),
        FileRefusal::Other(text) => text.clone(),
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
