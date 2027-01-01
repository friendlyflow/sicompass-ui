//! Visual mode (`crate::visual`) and the file jobs (`crate::file_jobs`), by key as the
//! user presses them. Files are real, in a temporary folder, with a trash of their own.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::file_job::{FileDesk, FileJob, FileJobProgress, FileJobRun, rename_new};
use sicompass_sdk::provider::Provider;
use sicompass_sdk::tags;
use sicompass_sdk::timeline::TimelineEntry;

use crate::app_state::{AppRenderer, Coordinate};
use crate::registry::HostHooks;
use crate::{file_jobs, handlers, list, shortcuts};

// ---------------------------------------------------------------------------
// A folder
// ---------------------------------------------------------------------------

/// A trash that is a folder, and that waits while `hold` is set.
#[derive(Clone)]
struct Desk {
    trash: PathBuf,
    hold: Arc<Mutex<bool>>,
}

impl FileDesk for Desk {
    fn trash(&self, path: &Path) -> Result<(), String> {
        while *self.hold.lock().unwrap() {
            std::thread::sleep(Duration::from_millis(1));
        }
        if path.to_string_lossy().contains("locked") {
            return Err("Permission denied (os error 13)".to_owned());
        }
        std::fs::rename(path, self.trash.join(path.file_name().unwrap())).map_err(|e| e.to_string())
    }
    fn restore(&self, path: &Path) -> Result<(), String> {
        std::fs::rename(self.trash.join(path.file_name().unwrap()), path).map_err(|e| e.to_string())
    }
}

/// The file browser, as far as visual mode sees it.
struct Files {
    path: String,
    desk: Desk,
    job: Option<FileJobRun>,
    visual: bool,
    error: Option<String>,
    visual_calls: Arc<Mutex<Vec<&'static str>>>,
}

impl Provider for Files {
    fn name(&self) -> &str {
        "filebrowser"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        let mut names: Vec<(String, bool)> = std::fs::read_dir(&self.path)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().into_string().unwrap(),
                    e.file_type().unwrap().is_dir(),
                )
            })
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|(n, dir)| {
                let key = format!("<input>{}</input>", tags::escape(&n));
                if dir {
                    FfonElement::new_obj(key)
                } else {
                    FfonElement::new_str(key)
                }
            })
            .collect()
    }
    fn current_path(&self) -> &str {
        &self.path
    }
    fn set_current_path(&mut self, path: &str) {
        self.path = path.to_owned();
    }
    fn push_path(&mut self, segment: &str) {
        self.path = format!("{}/{segment}", self.path);
    }
    fn pop_path(&mut self) {
        if let Some((up, _)) = self.path.rsplit_once('/') {
            self.path = up.to_owned();
        }
    }
    fn path_is_filesystem(&self) -> bool {
        true
    }
    fn commit_edit(&mut self, old: &str, new: &str) -> bool {
        let name = |s: &str| {
            let s = tags::extract_input(s).unwrap_or_else(|| s.to_owned());
            tags::unescape(&s)
        };
        let dir = Path::new(&self.path);
        match rename_new(&dir.join(name(old)), &dir.join(name(new))) {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }
    fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
    fn visual_here(&self) -> bool {
        self.visual
    }
    fn visual_begin(&mut self) -> Result<(), String> {
        self.visual_calls.lock().unwrap().push("begin");
        Ok(())
    }
    fn visual_end(&mut self) -> Result<(), String> {
        self.visual_calls.lock().unwrap().push("end");
        Ok(())
    }
    fn start_file_job(&mut self, job: FileJob) -> bool {
        self.job = Some(FileJobRun::start(job, Box::new(self.desk.clone())));
        true
    }
    fn take_file_job(&mut self) -> FileJobProgress {
        self.job.as_ref().map(|j| j.take()).unwrap_or_default()
    }
    fn stop_file_job(&mut self) {
        if let Some(j) = &self.job {
            j.stop();
        }
    }
}

struct Folder {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    desk: Desk,
    visual_calls: Arc<Mutex<Vec<&'static str>>>,
}

impl Folder {
    fn names(&self) -> Vec<String> {
        names_in(&self.dir)
    }
    fn hold(&self, on: bool) {
        *self.desk.hold.lock().unwrap() = on;
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

struct Hooks(PathBuf);
impl HostHooks for Hooks {
    fn buffers_dir(&self) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

/// General mode on the first row of a folder with these files, each holding its name.
fn folder(names: &[&str]) -> (AppRenderer, Folder) {
    let tmp = tempfile::tempdir().unwrap();
    let (dir, trash) = (tmp.path().join("here"), tmp.path().join("trash"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&trash).unwrap();
    for n in names {
        std::fs::write(dir.join(n), n).unwrap();
    }
    let f = Folder {
        dir: dir.clone(),
        desk: Desk {
            trash,
            hold: Default::default(),
        },
        visual_calls: Default::default(),
        _tmp: tmp,
    };
    let mut r = with(Files {
        path: dir.to_str().unwrap().to_owned(),
        desk: f.desk.clone(),
        job: None,
        visual: true,
        error: None,
        visual_calls: f.visual_calls.clone(),
    });
    r.hooks = Box::new(Hooks(f._tmp.path().join("buffers")));
    (r, f)
}

fn with(prov: impl Provider + 'static) -> AppRenderer {
    shortcuts::register_translations();
    let mut r = AppRenderer::new();
    crate::registry::register_provider(&mut r, Box::new(prov));
    let mut id = IdArray::new();
    id.push(0);
    id.push(0);
    r.current_id = id;
    r.coordinate = Coordinate::General;
    crate::provider::refresh_current_directory(&mut r);
    list::create_list_current_layer(&mut r);
    r.list_index = 0;
    r
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

/// A text of lines, as the text editor has them.
#[derive(Default)]
struct Lines {
    lines: Vec<String>,
    entries: Vec<TimelineEntry>,
    calls: Arc<Mutex<Vec<String>>>,
    /// `visual_end` says so.
    full: bool,
}

impl Lines {
    fn note(&self, call: impl Into<String>) {
        self.calls.lock().unwrap().push(call.into());
    }
    fn op(&mut self, command: &str) {
        self.entries.push(TimelineEntry::ProviderOp {
            provider_idx: 0,
            command: command.to_owned(),
            payload: FfonElement::new_str(""),
            label: command.to_owned(),
        });
    }
}

fn line_of(raw: &str) -> usize {
    let text = tags::extract_input(raw).unwrap_or_else(|| raw.to_owned());
    tags::extract_src(&text).unwrap().0
}

#[async_trait::async_trait]
impl Provider for Lines {
    fn name(&self) -> &str {
        "texteditor"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        self.note("fetch");
        self.lines
            .iter()
            .enumerate()
            .map(|(i, l)| FfonElement::new_str(format!("<input><src={i}>{l}</input>")))
            .collect()
    }
    fn visual_here(&self) -> bool {
        true
    }
    fn commit_edit(&mut self, old: &str, new: &str) -> bool {
        self.note("commit");
        let new = tags::extract_input(new).unwrap_or_else(|| new.to_owned());
        let new = tags::extract_src(&new).map_or(new.as_str(), |(_, t)| t);
        self.lines[line_of(old)] = new.to_owned();
        true
    }
    fn delete_item(&mut self, name: &str) -> bool {
        let n = line_of(name);
        self.note(format!("delete {n}"));
        self.lines.remove(n);
        self.op("delete");
        true
    }
    fn paste_rows(&mut self, after: &str, rows: &[FfonElement]) -> Result<(), String> {
        let at = line_of(after) + 1;
        for (i, row) in rows.iter().enumerate() {
            let text = tags::extract_input(row.as_str().unwrap()).unwrap();
            let text = tags::extract_src(&text).unwrap().1.to_owned();
            self.lines.insert(at + i, text);
        }
        self.op("paste");
        Ok(())
    }
    fn visual_begin(&mut self) -> Result<(), String> {
        self.note("begin");
        Ok(())
    }
    fn visual_end(&mut self) -> Result<(), String> {
        self.note("end");
        if self.full {
            Err("the disk is full".to_owned())
        } else {
            Ok(())
        }
    }
    fn take_timeline_entries(&mut self) -> Vec<TimelineEntry> {
        std::mem::take(&mut self.entries)
    }
    async fn undo(&mut self, entry: &TimelineEntry, _error: &mut String) {
        if let TimelineEntry::ProviderOp { command, .. } = entry {
            self.note(format!("undo {command}"));
        }
    }
}

fn lines(texts: &[&str]) -> (AppRenderer, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let r = with(Lines {
        lines: texts.iter().map(|s| s.to_string()).collect(),
        calls: calls.clone(),
        ..Default::default()
    });
    calls.lock().unwrap().clear();
    (r, calls)
}

// ---------------------------------------------------------------------------
// Keys and what is on screen
// ---------------------------------------------------------------------------

fn key(r: &mut AppRenderer, k: Keycode, m: Mod) {
    shortcuts::dispatch_key(r, Some(k), m);
}
fn plain(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::NOMOD);
}
fn ctrl(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::LCTRLMOD);
}
fn shift(r: &mut AppRenderer, k: Keycode) {
    key(r, k, Mod::LSHIFTMOD);
}
fn typed(r: &mut AppRenderer, text: &str) {
    for c in text.chars() {
        handlers::handle_input(r, &c.to_string());
    }
}

fn shown(r: &AppRenderer) -> Vec<String> {
    if r.filtered_list_indices.is_empty() {
        r.total_list.iter().map(|i| i.label.clone()).collect()
    } else {
        r.filtered_list_indices
            .iter()
            .map(|&i| r.total_list[i].label.clone())
            .collect()
    }
}

/// Go on as the main loop does, until the jobs are done.
fn finish_jobs(r: &mut AppRenderer) {
    let until = Instant::now() + Duration::from_secs(10);
    while (0..r.tab_timelines.len()).any(|t| file_jobs::busy(r, t)) {
        assert!(Instant::now() < until, "a job never ended");
        file_jobs::poll(r);
        std::thread::sleep(Duration::from_millis(1));
    }
    file_jobs::poll(r);
}

fn finish_undo(r: &mut AppRenderer) {
    let until = Instant::now() + Duration::from_secs(10);
    while !r.pending_provider_ops.is_empty() {
        assert!(Instant::now() < until, "the undo never ended");
        if crate::state::drain_pending_provider_ops(r) {
            crate::provider::refresh_current_directory(r);
            list::create_list_current_layer(r);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

// ---------------------------------------------------------------------------
// The mode
// ---------------------------------------------------------------------------

#[test]
fn v_opens_it_with_the_row_checked_and_escape_closes_it() {
    let (mut r, _f) = folder(&["a", "b", "c"]);
    assert_eq!(shown(&r), ["-i a", "-i b", "-i c"]);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::V);
    assert_eq!(r.coordinate, Coordinate::VisualList);
    assert_eq!(shown(&r), ["-ic a", "-icc b", "-ic c"]);
    assert_eq!(r.list_index, 1, "the cursor stays");

    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Escape);
    assert_eq!(r.coordinate, Coordinate::General);
    assert!(r.visual.is_none());
    assert_eq!(shown(&r), ["-i a", "-i b", "-i c"]);
    assert_eq!(r.current_id.last(), Some(2), "on the row it was on");
}

#[test]
fn a_program_without_it_has_no_v() {
    let (mut r, _f) = folder(&["a"]);
    let tmp = tempfile::tempdir().unwrap();
    r.providers[0] = Box::new(Files {
        path: tmp.path().to_str().unwrap().to_owned(),
        desk: Desk {
            trash: PathBuf::new(),
            hold: Default::default(),
        },
        job: None,
        visual: false,
        error: None,
        visual_calls: Default::default(),
    });
    plain(&mut r, Keycode::V);
    assert_eq!(r.coordinate, Coordinate::General);
    assert!(!shortcuts::hints_for(&r).iter().any(|h| h.starts_with("v ")));
}

#[test]
fn a_folder_keeps_its_own_mark_and_an_empty_list_has_no_box() {
    let (mut r, f) = folder(&["a"]);
    std::fs::create_dir(f.dir.join("sub")).unwrap();
    handlers::handle_f5(&mut r);
    plain(&mut r, Keycode::V);
    assert_eq!(shown(&r), ["-icc a", "+ic sub"]);
    assert_eq!(list::boxed("+di sub", true), "+dicc sub");
    assert_eq!(list::boxed("+dic sub", true), "+dicc sub");
    assert_eq!(list::boxed("+fi x", false), "+fic x");
    assert_eq!(list::boxed("-ci line", false), "-ic line");
    assert!(
        ["-ic", "+icc", "+dicc", "+fic"]
            .iter()
            .all(|p| list::is_toggle_prefix(p))
    );
    assert!(
        !["-i", "+di", "-ci", "-icx"]
            .iter()
            .any(|p| list::is_toggle_prefix(p))
    );

    // Drawn and spoken with the `i` after the last `c`.
    for (label, letters) in [
        ("-ic a", "ci"),
        ("-icc a", "cci"),
        ("+dic a", "dci"),
        ("+dicc a", "dcci"),
        ("+fic a", "fci"),
        ("+ficc a", "fcci"),
        ("-iccv a", "cciv"),
    ] {
        let drawn = crate::view::label_for_display(label);
        assert!(drawn.ends_with(&format!(" {letters} a")), "{drawn}");
        let spoken = crate::accesskit_sdl::label_to_speech(label);
        let arrow = if label.starts_with('+') { "ra " } else { "" };
        assert_eq!(spoken, format!("{arrow}{letters} a"));
    }

    let (mut r, _f) = folder(&[]);
    plain(&mut r, Keycode::V);
    assert_eq!(shown(&r), ["i"]);
    plain(&mut r, Keycode::Return);
    plain(&mut r, Keycode::Delete);
    assert_eq!(r.error_message, "Nothing is checked");
    assert_eq!(r.coordinate, Coordinate::VisualList);
}

#[test]
fn enter_checks_and_unchecks_and_left_and_right_do_nothing() {
    let (mut r, _f) = folder(&["a", "b"]);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    assert_eq!(shown(&r), ["-icc a", "-icc b"]);
    plain(&mut r, Keycode::Return);
    assert_eq!(shown(&r), ["-icc a", "-ic b"]);
    let at = r.current_id.clone();
    plain(&mut r, Keycode::Left);
    plain(&mut r, Keycode::Right);
    assert_eq!(r.current_id, at);
    assert_eq!(r.coordinate, Coordinate::VisualList);
}

#[test]
fn shift_checks_a_range_and_moving_back_unchecks_only_what_it_added() {
    let (mut r, _f) = folder(&["a", "b", "c", "d"]);
    plain(&mut r, Keycode::V);
    for _ in 0..3 {
        plain(&mut r, Keycode::Down);
    }
    // From d up: d, c and b, and a was checked already.
    shift(&mut r, Keycode::Up);
    shift(&mut r, Keycode::Up);
    shift(&mut r, Keycode::Up);
    assert_eq!(shown(&r), ["-icc a", "-icc b", "-icc c", "-icc d"]);
    shift(&mut r, Keycode::Down);
    shift(&mut r, Keycode::Down);
    assert_eq!(shown(&r), ["-icc a", "-ic b", "-icc c", "-icc d"]);
    // Any other key ends the range: the next one begins where the cursor is.
    plain(&mut r, Keycode::Up);
    shift(&mut r, Keycode::Up);
    assert_eq!(shown(&r), ["-icc a", "-icc b", "-icc c", "-icc d"]);
}

#[test]
fn ctrl_a_checks_the_rows_shown_and_then_unchecks_them() {
    let (mut r, _f) = folder(&["one.jpg", "two.txt", "three.jpg"]);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    assert!(shown(&r).iter().all(|l| l.starts_with("-icc ")));
    ctrl(&mut r, Keycode::A);
    assert!(shown(&r).iter().all(|l| l.starts_with("-ic ")));

    // Only what the search shows.
    plain(&mut r, Keycode::F);
    typed(&mut r, "jpg");
    plain(&mut r, Keycode::Return);
    ctrl(&mut r, Keycode::A);
    plain(&mut r, Keycode::F);
    plain(&mut r, Keycode::Escape);
    assert_eq!(shown(&r), ["-icc one.jpg", "-icc three.jpg", "-ic two.txt"]);
}

#[test]
fn ctrl_a_in_the_search_checks_the_rows_it_shows() {
    let (mut r, _f) = folder(&["one.jpg", "two.txt", "three.jpg"]);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::F);
    typed(&mut r, "jpg");
    ctrl(&mut r, Keycode::A);
    assert_eq!(r.coordinate, Coordinate::SimpleSearch, "still searching");
    assert_eq!(shown(&r), ["-icc one.jpg", "-icc three.jpg"]);
    assert!(r.selection_anchor.is_none(), "the text is not selected");
    ctrl(&mut r, Keycode::A);
    assert_eq!(shown(&r), ["-ic one.jpg", "-ic three.jpg"]);
    ctrl(&mut r, Keycode::A);
    typed(&mut r, "x");
    ctrl(&mut r, Keycode::A);
    assert_eq!(
        crate::visual::spoken_count(&r).unwrap(),
        "2 checked",
        "nothing is shown, so nothing changes"
    );
    plain(&mut r, Keycode::Escape);
    assert_eq!(shown(&r), ["-icc one.jpg", "-icc three.jpg", "-ic two.txt"]);

    // With nothing typed it is every row.
    plain(&mut r, Keycode::F);
    ctrl(&mut r, Keycode::A);
    assert!(shown(&r).iter().all(|l| l.starts_with("-icc ")));

    // Another search still selects its text.
    let (mut r, _f) = folder(&["one.jpg"]);
    plain(&mut r, Keycode::F);
    typed(&mut r, "one");
    ctrl(&mut r, Keycode::A);
    assert_eq!(r.selection_anchor, Some(0));
}

#[test]
fn the_search_narrows_the_list_and_hides_no_check() {
    let (mut r, f) = folder(&["a.jpg", "b.txt", "c.jpg"]);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::F);
    assert_eq!(r.coordinate, Coordinate::SimpleSearch);
    typed(&mut r, "jpg");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.coordinate, Coordinate::VisualList);
    assert_eq!(shown(&r), ["-ic a.jpg", "-ic c.jpg"], "still narrowed");
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    assert_eq!(shown(&r), ["-ic a.jpg", "-icc c.jpg"]);
    assert_eq!(r.list_index, 1);
    assert_eq!(crate::visual::spoken_count(&r).unwrap(), "2 checked");

    // Meta mode comes back to the same rows.
    ctrl(&mut r, Keycode::M);
    assert!(r.total_list.iter().any(|i| i.label.contains("Toggle")));
    plain(&mut r, Keycode::Escape);
    assert_eq!(shown(&r), ["-ic a.jpg", "-icc c.jpg"]);
    assert_eq!(r.list_index, 1);

    // b.txt is checked and out of sight, and goes too.
    plain(&mut r, Keycode::Delete);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a.jpg"]);
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(shown(&r), ["-i a.jpg"]);
}

#[test]
fn a_letter_of_the_mark_matches_nothing_in_the_search() {
    let (mut r, _f) = folder(&["a", "b"]);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::F);
    typed(&mut r, "c");
    assert!(r.search_found_nothing());
    plain(&mut r, Keycode::Return);
    assert_eq!(
        shown(&r),
        ["-icc a", "-ic b"],
        "a search without a match is dropped"
    );
}

#[test]
fn a_list_that_is_read_again_keeps_the_checks_on_their_rows() {
    let (mut r, f) = folder(&["b", "c", "d"]);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    std::fs::write(f.dir.join("a"), "").unwrap();
    std::fs::remove_file(f.dir.join("b")).unwrap();
    crate::provider::refresh_current_directory(&mut r);
    list::create_list_current_layer(&mut r);
    assert_eq!(shown(&r), ["-ic a", "-icc c", "-ic d"]);
}

#[test]
fn its_keys_are_in_meta_mode() {
    let (mut r, _f) = folder(&["a"]);
    assert!(shortcuts::hints_for(&r).contains(&"v      Visual mode".to_owned()));
    plain(&mut r, Keycode::V);
    let hints = shortcuts::hints_for(&r);
    for want in [
        "Enter  Toggle",
        "Ctrl+A Select all",
        "Del    Delete",
        "F      Search",
    ] {
        assert!(hints.contains(&want.to_owned()), "{want} in {hints:?}");
    }
    assert!(!hints.iter().any(|h| h.contains("Extended search")));
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

#[test]
fn deleting_the_checked_files_is_one_undo_and_one_redo() {
    let (mut r, f) = folder(&["a", "b", "c", "d"]);
    plain(&mut r, Keycode::V);
    shift(&mut r, Keycode::Down);
    shift(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Delete);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["d"]);
    assert_eq!(shown(&r), ["-i d"]);
    assert_eq!(r.active_timeline().entries.len(), 1);
    assert_eq!(
        list::timeline_entry_label(&r.active_timeline().entries[0], &[]),
        "delete 3 rows: a, b, c"
    );

    ctrl(&mut r, Keycode::Z);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b", "c", "d"]);
    assert_eq!(std::fs::read(f.dir.join("b")).unwrap(), b"b");
    assert_eq!(shown(&r).len(), 4);

    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["d"]);
    ctrl(&mut r, Keycode::Z);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b", "c", "d"]);
}

#[test]
fn one_file_in_general_mode_goes_the_same_way() {
    let (mut r, f) = folder(&["a", "b"]);
    plain(&mut r, Keycode::Delete);
    assert_eq!(f.names(), ["b"], "done before the next frame");
    assert_eq!(shown(&r), ["-i b"]);
    ctrl(&mut r, Keycode::Z);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b"]);
}

#[test]
fn what_fails_is_told_and_the_others_go_through() {
    let (mut r, f) = folder(&["a", "locked", "z"]);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    plain(&mut r, Keycode::Delete);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["locked"]);
    assert_eq!(
        r.error_message,
        "1 of 3 failed. could not delete locked: permission denied"
    );
    // The undo puts back the two that went.
    ctrl(&mut r, Keycode::Z);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "locked", "z"]);

    // Nothing done is nothing to undo.
    let (mut r, _f) = folder(&["locked"]);
    plain(&mut r, Keycode::Delete);
    finish_jobs(&mut r);
    assert!(r.active_timeline().entries.is_empty());
    assert_eq!(
        r.error_message,
        "could not delete locked: permission denied"
    );
}

#[test]
fn a_cut_and_a_paste_right_after_it_move_the_files() {
    let (mut r, f) = folder(&["a", "b", "c"]);
    let sub = f.dir.join("sub");
    std::fs::create_dir(&sub).unwrap();
    f.hold(true);
    plain(&mut r, Keycode::V);
    shift(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::X);
    assert_eq!(r.header_message(), "cutting 1 of 2, 50%");
    // Into the folder and paste, while the cut still runs.
    crate::provider::set_provider_path(&mut r, sub.to_str().unwrap());
    ctrl(&mut r, Keycode::V);
    assert!(names_in(&sub).is_empty(), "it waits for the cut");
    f.hold(false);
    finish_jobs(&mut r);
    assert_eq!(names_in(&sub), ["a", "b"]);
    assert_eq!(f.names(), ["c", "sub"]);
    assert_eq!(r.header_message(), "");
}

#[test]
fn a_copy_gets_a_free_name_and_the_cursor() {
    let (mut r, f) = folder(&["a", "b"]);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    ctrl(&mut r, Keycode::C);
    assert_eq!(r.coordinate, Coordinate::General);
    ctrl(&mut r, Keycode::V);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "a (copy 1)", "b", "b (copy 1)"]);
    assert_eq!(r.current_id.last(), Some(1), "on the first copy");
    ctrl(&mut r, Keycode::Z);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b"]);
    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "a (copy 1)", "b", "b (copy 1)"]);
}

#[test]
fn what_could_not_be_cut_is_not_there_to_paste() {
    let (mut r, f) = folder(&["a", "locked"]);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    ctrl(&mut r, Keycode::X);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["locked"]);
    assert_eq!(
        r.error_message,
        "1 of 2 failed. could not cut locked: permission denied"
    );
    ctrl(&mut r, Keycode::V);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "locked"], "one file, and no second locked");
}

#[test]
fn a_folder_is_not_copied_into_itself() {
    let (mut r, f) = folder(&[]);
    let sub = f.dir.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("x"), "x").unwrap();
    handlers::handle_f5(&mut r);
    ctrl(&mut r, Keycode::C);
    crate::provider::set_provider_path(&mut r, sub.to_str().unwrap());
    ctrl(&mut r, Keycode::V);
    finish_jobs(&mut r);
    assert_eq!(names_in(&sub), ["x"]);
    assert_eq!(
        r.error_message,
        "could not paste sub: a folder cannot be copied into itself"
    );
    assert!(r.active_timeline().entries.is_empty());
}

#[test]
fn undo_stops_a_running_job_and_puts_back_what_it_did() {
    let (mut r, f) = folder(&["a", "b", "c"]);
    f.hold(true);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    plain(&mut r, Keycode::Delete);
    assert!(file_jobs::busy(&r, 0));
    assert_eq!(r.header_message(), "deleting 1 of 3");
    // The window answers meanwhile.
    plain(&mut r, Keycode::Down);
    assert_eq!(r.current_id.last(), Some(1));
    ctrl(&mut r, Keycode::Z);
    f.hold(false);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b", "c"]);
    assert_eq!(r.active_timeline().position, 1);
    // And redone after all.
    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    finish_jobs(&mut r);
    assert!(f.names().is_empty());
}

#[test]
fn a_cut_that_was_undone_before_it_ran_leaves_nothing_to_paste() {
    let (mut r, f) = folder(&["a", "b"]);
    f.hold(true);
    plain(&mut r, Keycode::Delete);
    ctrl(&mut r, Keycode::X);
    assert!(!r.file_clipboard_path.is_empty());
    ctrl(&mut r, Keycode::Z);
    assert!(r.file_clipboard_path.is_empty());
    assert!(r.buffers.list.is_empty());
    f.hold(false);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["b"]);
}

#[test]
fn a_job_makes_its_tab_busy_and_goes_on_in_another() {
    let (mut r, f) = folder(&["a", "b"]);
    f.hold(true);
    plain(&mut r, Keycode::Delete);
    // As a switch to a new tab leaves it: the program parked with its tab.
    r.tab_timelines.push(Default::default());
    let tab = || crate::app_state::TabSnapshot::nav_only(IdArray::new(), String::new());
    let mut parked = tab();
    parked.providers = std::mem::take(&mut r.providers);
    r.tabs = vec![parked, tab()];
    r.active_tab = 1;
    r.ffon.clear();
    f.hold(false);
    assert!(file_jobs::busy(&r, 0) && !file_jobs::busy(&r, 1));
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["b"]);
}

fn fill_history(r: &mut AppRenderer) {
    for _ in 0..crate::app_state::TIMELINE_CAPACITY + 10 {
        crate::state::record_entry(
            r,
            TimelineEntry::ProviderOp {
                provider_idx: 0,
                command: String::new(),
                payload: FfonElement::new_str(""),
                label: String::new(),
            },
        );
    }
}

#[test]
fn a_job_keeps_its_step_in_a_full_history_until_it_is_done() {
    let (mut r, f) = folder(&["a", "b"]);
    f.hold(true);
    // The cut runs, and the paste of it waits.
    ctrl(&mut r, Keycode::X);
    ctrl(&mut r, Keycode::V);
    fill_history(&mut r);
    f.hold(false);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b"], "the paste found its step");

    fill_history(&mut r);
    let entries = &r.active_timeline().entries;
    assert_eq!(entries.len(), crate::app_state::TIMELINE_CAPACITY);
    assert!(
        !entries
            .iter()
            .any(|e| matches!(e, TimelineEntry::Visual { .. })),
        "and is a step like any other once it is done"
    );
}

#[test]
fn escape_leaves_no_typing_behind_when_a_job_that_did_nothing_lost_its_step() {
    let (mut r, f) = folder(&["a-locked", "b"]);
    f.hold(true);
    plain(&mut r, Keycode::Delete);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::I);
    assert_eq!(r.coordinate, Coordinate::Insert);
    handlers::handle_input(&mut r, "x");
    f.hold(false);
    finish_jobs(&mut r);
    plain(&mut r, Keycode::Escape);
    let typed = |e: &TimelineEntry| matches!(e, TimelineEntry::TextChunk { .. });
    assert!(!r.active_timeline().entries.iter().any(typed));
}

#[test]
fn several_files_are_one_buffer_that_pastes_them_all() {
    let (mut r, f) = folder(&["a", "b", "c"]);
    plain(&mut r, Keycode::V);
    shift(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::X);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["c"]);
    ctrl(&mut r, Keycode::C);
    assert_eq!(r.buffers.list.len(), 2);
    assert_eq!(r.buffers.list[1].label(), "-b 2 rows: a, b (cut)");

    key(&mut r, Keycode::V, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    finish_jobs(&mut r);
    assert_eq!(f.names(), ["a", "b", "c"]);

    // An older saved list, without parts, is still read.
    let old = r#"{"text":"x","cut":false}"#;
    let old: crate::buffers::Buffer = serde_json::from_str(old).unwrap();
    assert!(old.parts.is_empty());
}

// ---------------------------------------------------------------------------
// The shared edit
// ---------------------------------------------------------------------------

/// Visual mode with every row checked and the cursor on the first.
fn all_checked(r: &mut AppRenderer) {
    plain(r, Keycode::V);
    ctrl(r, Keycode::A);
}

#[test]
fn a_edits_all_names_from_their_ends() {
    let (mut r, f) = folder(&["beach.jpg", "me.jpg", "zoo at noon.jpg"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::A);
    assert_eq!(r.coordinate, Coordinate::Insert);
    assert_eq!(r.input_buffer, "beach.jpg");
    for _ in 0..4 {
        plain(&mut r, Keycode::Left);
    }
    typed(&mut r, " 2026");
    assert_eq!(
        shown(&r)[1..],
        ["-icc me 2026.jpg", "-icc zoo at noon 2026.jpg"],
        "all rows change while typing"
    );
    plain(&mut r, Keycode::Return);
    assert_eq!(
        f.names(),
        ["beach 2026.jpg", "me 2026.jpg", "zoo at noon 2026.jpg"]
    );
    assert_eq!(r.coordinate, Coordinate::General);
    assert_eq!(shown(&r)[0], "-i beach 2026.jpg");
    assert_eq!(*f.visual_calls.lock().unwrap(), ["begin", "end"]);

    // One undo for all of them.
    ctrl(&mut r, Keycode::Z);
    finish_undo(&mut r);
    assert_eq!(f.names(), ["beach.jpg", "me.jpg", "zoo at noon.jpg"]);
    key(&mut r, Keycode::Z, Mod::LCTRLMOD | Mod::LSHIFTMOD);
    finish_undo(&mut r);
    assert_eq!(f.names()[0], "beach 2026.jpg");
}

#[test]
fn i_edits_all_names_from_their_starts_and_short_rows_are_not_hurt() {
    let (mut r, f) = folder(&["IMG_1", "IM", "x"]);
    plain(&mut r, Keycode::V);
    ctrl(&mut r, Keycode::A);
    // The field is the row under the cursor.
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::I);
    assert_eq!(r.input_buffer, "IMG_1");
    for _ in 0..4 {
        plain(&mut r, Keycode::Right);
    }
    for _ in 0..4 {
        handlers::handle_backspace(&mut r);
    }
    assert_eq!(r.input_buffer, "1");
    // Both shorter names would be empty: refused as a whole, and the edit stays open.
    plain(&mut r, Keycode::Return);
    assert_eq!(r.error_message, "A name cannot be empty");
    assert_eq!(r.coordinate, Coordinate::Insert);
    typed(&mut r, "p");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.error_message, "Two rows would be called p");
    assert_eq!(f.names(), ["IM", "IMG_1", "x"]);
    plain(&mut r, Keycode::Escape);
    assert_eq!(
        shown(&r),
        ["-icc IM", "-icc IMG_1", "-icc x"],
        "all put back"
    );
    assert_eq!(r.coordinate, Coordinate::VisualList);
}

#[test]
fn backspace_past_the_start_of_a_short_row_takes_nothing_from_it_twice() {
    let (mut r, _f) = folder(&["abcdef", "xy"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::I);
    for _ in 0..4 {
        plain(&mut r, Keycode::Right);
    }
    // Behind the fourth letter. The other row has two, so the first two change nothing.
    handlers::handle_backspace(&mut r);
    handlers::handle_backspace(&mut r);
    assert_eq!(shown(&r)[1], "-icc xy");
    handlers::handle_backspace(&mut r);
    assert_eq!(shown(&r)[1], "-icc x");
    // Home and End change which side it counts from.
    plain(&mut r, Keycode::End);
    typed(&mut r, "!");
    plain(&mut r, Keycode::Home);
    typed(&mut r, "?");
    assert_eq!(r.input_buffer, "?aef!");
    assert_eq!(shown(&r)[1], "-icc ?x!");
}

#[test]
fn a_selection_typed_over_is_replaced_in_every_row() {
    let (mut r, _f) = folder(&["ab.txt", "xy.txt"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::I);
    shift(&mut r, Keycode::Right);
    shift(&mut r, Keycode::Right);
    // The same letter the field begins with: the other row must lose both of its own.
    typed(&mut r, "a");
    assert_eq!(r.input_buffer, "a.txt");
    assert_eq!(shown(&r)[1], "-icc a.txt");
    // Everything is everything, whatever the length.
    ctrl(&mut r, Keycode::A);
    typed(&mut r, "n");
    assert_eq!(shown(&r)[1], "-icc n");
}

#[test]
fn undo_in_the_edit_only_ends_the_edit() {
    let (mut r, _f) = folder(&["a", "b"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::F);
    typed(&mut r, "b");
    plain(&mut r, Keycode::Return);
    plain(&mut r, Keycode::A);
    typed(&mut r, "1");
    assert_eq!(shown(&r).len(), 2, "every edited row is seen");
    ctrl(&mut r, Keycode::Z);
    assert_eq!(r.coordinate, Coordinate::VisualList);
    assert_eq!(shown(&r), ["-icc b"], "narrowed as before");
    assert!(r.active_timeline().entries.is_empty());
}

#[test]
fn a_name_another_row_still_has_waits_for_it() {
    let (mut r, f) = folder(&["1", "11"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::A);
    typed(&mut r, "1");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.error_message, "");
    assert_eq!(f.names(), ["11", "111"]);
    assert_eq!(std::fs::read(f.dir.join("11")).unwrap(), b"1");
    ctrl(&mut r, Keycode::Z);
    finish_undo(&mut r);
    assert_eq!(std::fs::read(f.dir.join("11")).unwrap(), b"11");
}

#[test]
fn a_name_that_is_taken_is_refused_before_anything_is_renamed() {
    let (mut r, f) = folder(&["a", "b", "b1"]);
    plain(&mut r, Keycode::V);
    shift(&mut r, Keycode::Down);
    plain(&mut r, Keycode::A);
    typed(&mut r, "1");
    plain(&mut r, Keycode::Return);
    assert_eq!(r.error_message, "Two rows would be called b1");
    assert_eq!(f.names(), ["a", "b", "b1"]);
}

// ---------------------------------------------------------------------------
// Lines
// ---------------------------------------------------------------------------

#[test]
fn lines_are_deleted_from_the_bottom_up_and_undone_as_one() {
    let (mut r, calls) = lines(&["one", "two", "three"]);
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Down);
    plain(&mut r, Keycode::Return);
    ctrl(&mut r, Keycode::D);
    assert_eq!(
        *calls.lock().unwrap(),
        ["begin", "delete 2", "delete 0", "end", "fetch"]
    );
    assert_eq!(shown(&r), ["-ci two"]);
    assert_eq!(r.active_timeline().entries.len(), 1);

    calls.lock().unwrap().clear();
    ctrl(&mut r, Keycode::Z);
    finish_undo(&mut r);
    assert_eq!(
        calls.lock().unwrap()[..4],
        ["begin", "undo delete", "undo delete", "end"]
    );
}

#[test]
fn lines_are_cut_and_pasted_after_the_cursor() {
    let (mut r, _calls) = lines(&["one", "two", "three"]);
    plain(&mut r, Keycode::V);
    shift(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::X);
    assert_eq!(shown(&r), ["-ci three"]);
    // It needs no checks.
    plain(&mut r, Keycode::V);
    plain(&mut r, Keycode::Return);
    ctrl(&mut r, Keycode::V);
    assert_eq!(shown(&r), ["-ci three", "-ci one", "-ci two"]);
    assert_eq!(r.current_id.last(), Some(1));
    assert_eq!(r.coordinate, Coordinate::General);
}

/// In general mode too, one line at a time.
#[test]
fn a_line_is_cut_and_pasted_without_visual_mode() {
    let (mut r, _calls) = lines(&["one", "two", "three"]);
    assert!(shortcuts::hints_for(&r).contains(&"Ctrl+X Cut".to_owned()));
    ctrl(&mut r, Keycode::X);
    assert_eq!(shown(&r), ["-ci two", "-ci three"]);
    plain(&mut r, Keycode::Down);
    ctrl(&mut r, Keycode::V);
    assert_eq!(shown(&r), ["-ci two", "-ci three", "-ci one"]);
    ctrl(&mut r, Keycode::C);
    ctrl(&mut r, Keycode::V);
    assert_eq!(shown(&r).len(), 4);
}

#[test]
fn progress_is_not_in_the_colour_of_an_error() {
    let (mut r, _f) = folder(&["a"]);
    let p = crate::app_state::PALETTE_DARK;
    r.job_message = "copying 1 of 2".to_owned();
    assert_eq!(r.header_message_color(&p), p.text);
    r.error_message = "no".to_owned();
    assert_eq!(r.header_message_color(&p), p.error);
    r.error_message.clear();
    r.job_message.clear();
    r.notice_message = "update".to_owned();
    assert_eq!(r.header_message_color(&p), p.error, "as before");
}

#[test]
fn lines_edited_together_are_one_undo_through_their_new_text() {
    let (mut r, calls) = lines(&["one", "two"]);
    all_checked(&mut r);
    plain(&mut r, Keycode::I);
    typed(&mut r, "// ");
    plain(&mut r, Keycode::Return);
    assert_eq!(shown(&r), ["-ci // one", "-ci // two"]);
    calls.lock().unwrap().clear();
    ctrl(&mut r, Keycode::Z);
    finish_undo(&mut r);
    assert_eq!(shown(&r), ["-ci one", "-ci two"]);
    assert_eq!(
        calls.lock().unwrap()[..4],
        ["begin", "commit", "commit", "end"]
    );
}

#[test]
fn an_action_that_could_not_be_written_is_no_step() {
    let mut r = with(Lines {
        lines: vec!["one".into(), "two".into()],
        full: true,
        ..Default::default()
    });
    all_checked(&mut r);
    plain(&mut r, Keycode::Delete);
    assert_eq!(r.error_message, "the disk is full");
    assert!(r.active_timeline().entries.is_empty());
}
