//! A canvas dashboard (`crate::canvas`) as the app drives it: asked for once a
//! visit, given the keys, the text, the mouse and the time, and left by double
//! Ctrl+C or by the game itself. The frames go through `handlers::canvas_step`,
//! the part of a frame that does not need a window.

use std::sync::{Arc, Mutex};

use sdl3::keyboard::{Keycode, Mod};
use sicompass_sdk::canvas::{CanvasEvent, CanvasFrame, CanvasInput, CanvasSize, CanvasSpec};
use sicompass_sdk::ffon::{FfonElement, IdArray};
use sicompass_sdk::provider::Provider;
use sicompass_sdk::{DashboardKeysym, DashboardMouseButton, DashboardMouseKind, DashboardPalette};

use crate::app_state::{AppRenderer, Coordinate};
use crate::pointer::{self, Button, CellGrid, HitMap};
use crate::{handlers, list, registry, shortcuts};

#[derive(Default)]
struct Seen {
    inputs: Vec<CanvasInput>,
    keys: Vec<String>,
    specs_asked: usize,
    left: usize,
}

type Log = Arc<Mutex<Seen>>;

/// A game: it draws one box, and its next frame says what it was told to say.
struct Game {
    log: Log,
    canvas: bool,
    /// What the next frame carries besides its box.
    next: Arc<Mutex<CanvasFrame>>,
    /// The frame is not ready, as a plugin still working on the last one.
    slow: Arc<Mutex<bool>>,
}

impl Provider for Game {
    fn name(&self) -> &str {
        "game"
    }
    fn fetch(&mut self) -> Vec<FfonElement> {
        vec![FfonElement::Str("play".to_owned())]
    }
    fn push_path(&mut self, _seg: &str) {}
    fn pop_path(&mut self) {}
    fn current_path(&self) -> &str {
        "/"
    }
    fn dashboard_kind(&self) -> sicompass_sdk::DashboardKind {
        sicompass_sdk::DashboardKind::Interactive
    }
    fn canvas_spec(&mut self) -> Option<CanvasSpec> {
        self.log.lock().unwrap().specs_asked += 1;
        self.canvas.then(|| CanvasSpec {
            size: CanvasSize::Fit {
                width: 320.0,
                height: 180.0,
            },
            sprites: Vec::new(),
            sounds: Vec::new(),
            smooth: false,
            description: "meteors, lane middle".into(),
        })
    }
    fn canvas_frame(&mut self, input: CanvasInput) -> Option<CanvasFrame> {
        self.log.lock().unwrap().inputs.push(input);
        if *self.slow.lock().unwrap() {
            return None;
        }
        let mut frame = std::mem::take(&mut *self.next.lock().unwrap());
        frame.rect(10.0, 10.0, 20.0, 20.0, 0xFFFFFFFF);
        Some(frame)
    }
    fn dashboard_key(&mut self, key: sicompass_sdk::DashboardKey) -> bool {
        self.log
            .lock()
            .unwrap()
            .keys
            .push(format!("key {:?}", key.keysym));
        true
    }
    fn dashboard_text(&mut self, text: &str) {
        self.log.lock().unwrap().keys.push(format!("text {text}"));
    }
    fn leave_dashboard(&mut self) {
        self.log.lock().unwrap().left += 1;
    }
}

struct Board {
    r: AppRenderer,
    log: Log,
    next: Arc<Mutex<CanvasFrame>>,
    slow: Arc<Mutex<bool>>,
    now: u64,
}

/// The window below the header, where the canvas goes: 1280 by 720 pixels, so a
/// 320 by 180 canvas is drawn four times over with no bars.
const AREA: [f32; 4] = [0.0, 40.0, 1280.0, 720.0];

fn board(canvas: bool) -> Board {
    let log: Log = Arc::default();
    let next: Arc<Mutex<CanvasFrame>> = Arc::default();
    let slow: Arc<Mutex<bool>> = Arc::default();
    let mut r = AppRenderer::new();
    registry::register_provider(
        &mut r,
        Box::new(Game {
            log: Arc::clone(&log),
            canvas,
            next: Arc::clone(&next),
            slow: Arc::clone(&slow),
        }),
    );
    let mut id = IdArray::new();
    id.push(0);
    id.push(0);
    r.current_id = id;
    list::create_list_current_layer(&mut r);
    r.sync_list_index_from_current_id();
    r.coordinate = Coordinate::General;
    r.hit_map = HitMap {
        px_per_pt: 2.0,
        ..HitMap::default()
    };
    handlers::enter_dashboard_for_active(&mut r);
    assert_eq!(r.coordinate, Coordinate::Dashboard);
    Board {
        r,
        log,
        next,
        slow,
        now: 1000,
    }
}

impl Board {
    /// One frame, 16 ms after the last.
    fn frame(&mut self) -> bool {
        self.now += 16;
        handlers::ensure_canvas(&mut self.r);
        // The grid a canvas frame leaves for the mouse: a pixel a cell.
        self.r.hit_map.grid = Some(CellGrid {
            top: 0.0,
            cell_w: 1.0,
            cell_h: 1.0,
            cols: 1280,
            rows: 800,
        });
        handlers::canvas_step(&mut self.r, AREA, DashboardPalette::default(), self.now)
    }

    fn key(&mut self, k: Keycode, keymod: Mod) {
        shortcuts::dispatch_key(&mut self.r, Some(k), keymod);
    }

    fn last_input(&self) -> CanvasInput {
        self.log
            .lock()
            .unwrap()
            .inputs
            .last()
            .cloned()
            .expect("a frame was asked for")
    }
}

#[test]
fn a_canvas_is_asked_for_once_a_visit_and_said_with_how_to_leave_it() {
    let mut b = board(true);
    assert!(b.frame());
    assert!(b.frame());
    assert_eq!(b.log.lock().unwrap().specs_asked, 1);
    let said = b.r.pending_announcement.clone().unwrap();
    assert!(said.contains("meteors, lane middle"), "{said}");
    assert!(said.contains("Ctrl+C"), "{said}");
    // The screen reader finds the game's own words on it.
    let (label, spoken) = crate::accesskit_sdl::current_element(&b.r);
    assert_eq!(
        (label.as_str(), spoken.as_str()),
        ("meteors, lane middle", "meteors, lane middle")
    );

    // Leaving and coming back is a new visit.
    handlers::handle_dashboard_leave(&mut b.r);
    assert!(b.r.canvas.is_none());
    handlers::enter_dashboard_for_active(&mut b.r);
    b.frame();
    assert_eq!(b.log.lock().unwrap().specs_asked, 2);
}

#[test]
fn a_provider_with_no_canvas_keeps_its_grid_and_its_keys() {
    let mut b = board(false);
    assert!(!b.frame());
    assert!(b.r.canvas.is_none());
    b.key(Keycode::A, Mod::NOMOD);
    handlers::handle_input(&mut b.r, "a");
    assert_eq!(b.log.lock().unwrap().keys, vec!["key Char('a')", "text a"]);
    assert!(b.log.lock().unwrap().inputs.is_empty());
}

#[test]
fn keys_reach_the_canvas_going_down_repeating_and_coming_up_and_text_does_not() {
    let mut b = board(true);
    b.frame();
    b.key(Keycode::Left, Mod::NOMOD);
    b.r.key_repeat = true;
    b.key(Keycode::Left, Mod::NOMOD);
    b.r.key_repeat = false;
    b.key(Keycode::A, Mod::LSHIFTMOD);
    handlers::handle_input(&mut b.r, "A");
    b.frame();
    let input = b.last_input();
    assert_eq!(
        input.events,
        vec![
            CanvasEvent::KeyDown {
                key: DashboardKeysym::Left,
                ctrl: false,
                shift: false,
                alt: false,
                repeat: false,
            },
            CanvasEvent::KeyDown {
                key: DashboardKeysym::Left,
                ctrl: false,
                shift: false,
                alt: false,
                repeat: true,
            },
            CanvasEvent::KeyDown {
                key: DashboardKeysym::Char('a'),
                ctrl: false,
                shift: true,
                alt: false,
                repeat: false,
            },
        ]
    );
    assert_eq!(
        input.held,
        vec![DashboardKeysym::Left, DashboardKeysym::Char('a')]
    );
    assert!(
        b.log.lock().unwrap().keys.is_empty(),
        "nothing went to the grid's keys"
    );

    shortcuts::canvas_key_up(&mut b.r, Some(Keycode::Left));
    // A key the canvas never saw go down says nothing coming up.
    shortcuts::canvas_key_up(&mut b.r, Some(Keycode::Tab));
    b.frame();
    let input = b.last_input();
    assert_eq!(
        input.events,
        vec![CanvasEvent::KeyUp(DashboardKeysym::Left)]
    );
    assert_eq!(input.held, vec![DashboardKeysym::Char('a')]);
}

#[test]
fn double_ctrl_c_leaves_the_canvas_and_stops_it() {
    let mut b = board(true);
    b.frame();
    b.key(Keycode::C, Mod::LCTRLMOD);
    assert_eq!(b.r.coordinate, Coordinate::Dashboard);
    b.key(Keycode::C, Mod::LCTRLMOD);
    assert_ne!(b.r.coordinate, Coordinate::Dashboard);
    assert!(b.r.canvas.is_none());
    assert_eq!(b.log.lock().unwrap().left, 1);
}

#[test]
fn a_game_can_say_something_and_leave_by_itself() {
    let mut b = board(true);
    b.frame();
    b.next.lock().unwrap().say("score 5");
    assert!(b.frame());
    assert!(
        b.r.pending_announcement
            .as_deref()
            .unwrap()
            .starts_with("score 5")
    );
    b.next.lock().unwrap().leave = true;
    assert!(!b.frame());
    assert_ne!(b.r.coordinate, Coordinate::Dashboard);
    assert_eq!(b.log.lock().unwrap().left, 1);
}

#[test]
fn a_slow_frame_keeps_the_last_on_screen_and_the_time_goes_on() {
    let mut b = board(true);
    b.frame();
    assert_eq!(b.r.canvas.as_ref().unwrap().ops().len(), 1);
    *b.slow.lock().unwrap() = true;
    assert!(b.frame());
    assert!(b.frame());
    assert_eq!(b.r.canvas.as_ref().unwrap().ops().len(), 1, "still drawn");
    *b.slow.lock().unwrap() = false;
    b.frame();
    let inputs = &b.log.lock().unwrap().inputs;
    assert_eq!(inputs.len(), 4);
    assert!(inputs[1..].iter().all(|i| i.dt_ms == 16));
}

#[test]
fn the_mouse_reaches_the_canvas_in_its_own_units() {
    let mut b = board(true);
    b.frame();
    // Four pixels a unit, the canvas starting 40 pixels down.
    pointer::button_down(&mut b.r, Button::Left, 400.0, 440.0, 1, false);
    crate::provider::forward_dashboard_mouse(&mut b.r);
    b.frame();
    match b.last_input().events.as_slice() {
        [
            CanvasEvent::Mouse {
                kind: DashboardMouseKind::Press,
                button: Some(DashboardMouseButton::Left),
                x,
                y,
            },
        ] => {
            assert!((x - 100.125).abs() < 1e-3, "{x}");
            assert!((y - 100.125).abs() < 1e-3, "{y}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn losing_the_window_lets_go_of_the_keys() {
    let mut b = board(true);
    b.frame();
    b.key(Keycode::Space, Mod::NOMOD);
    b.r.canvas.as_mut().unwrap().focus(false);
    b.frame();
    let input = b.last_input();
    assert!(!input.focused && input.held.is_empty());
    assert_eq!(
        input.events.last(),
        Some(&CanvasEvent::KeyUp(DashboardKeysym::Char(' ')))
    );
    // The real key up, later, says nothing more.
    shortcuts::canvas_key_up(&mut b.r, Some(Keycode::Space));
    b.r.canvas.as_mut().unwrap().focus(true);
    b.frame();
    assert!(b.last_input().events.is_empty());
}
