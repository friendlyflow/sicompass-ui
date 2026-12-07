//! The canvas dashboard: a provider's own drawing, for games. What a provider sends
//! is in [`sicompass_sdk::canvas`]; this is the app's half.
//!
//! - [`CanvasRun`] is one visit to a canvas: its sprites and sounds, loaded as it
//!   opened, what the user did since the last frame, which keys are held, and the
//!   last frame to draw.
//! - [`letterbox`] puts the canvas in the window, keeping its shape.
//! - [`draw`] turns a frame's ops into rectangles, text and sprites. The three are
//!   drawn rectangles first, then text, then pictures, so an op drawn after one of a
//!   later kind starts a layer of its own ([`starts_layer`]), clipped to the canvas.

use std::collections::HashMap;

use sicompass_sdk::DashboardKeysym;
use sicompass_sdk::canvas::{
    CanvasEvent, CanvasFrame, CanvasInput, CanvasOp, CanvasSize, CanvasSpec, MAX_OPS, SoundSource,
    SpriteSource, TextAlign,
};

use crate::sound::{Mixer, Sound};

/// Where the canvas is in the window, in physical pixels, and how big a unit is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Letterbox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Physical pixels a unit.
    pub scale: f32,
    /// The canvas in its own units.
    pub units: (f32, f32),
}

/// Put a canvas of `size` in `area` (`[x, y, w, h]`, physical pixels). `px_per_pt`
/// is the window's physical pixels per logical one, which is a unit of a `Fill`
/// canvas.
pub fn letterbox(area: [f32; 4], size: CanvasSize, px_per_pt: f32) -> Letterbox {
    let [ax, ay, aw, ah] = area;
    let (aw, ah) = (aw.max(1.0), ah.max(1.0));
    match size {
        CanvasSize::Fill => {
            let scale = px_per_pt.max(0.01);
            Letterbox {
                x: ax,
                y: ay,
                w: aw,
                h: ah,
                scale,
                units: (aw / scale, ah / scale),
            }
        }
        CanvasSize::Fit { width, height } => {
            let scale = (aw / width).min(ah / height);
            let (w, h) = (width * scale, height * scale);
            Letterbox {
                // Whole pixels, so the edges of the canvas are sharp.
                x: (ax + (aw - w) / 2.0).round(),
                y: (ay + (ah - h) / 2.0).round(),
                w,
                h,
                scale,
                units: (width, height),
            }
        }
    }
}

impl Letterbox {
    pub fn to_screen(&self, x: f32, y: f32) -> (f32, f32) {
        (self.x + x * self.scale, self.y + y * self.scale)
    }

    /// The canvas point under screen pixel `(px, py)`, or `None` on the bars round it.
    pub fn to_canvas(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        let inside = px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h;
        inside.then(|| ((px - self.x) / self.scale, (py - self.y) / self.scale))
    }

    /// The clip a layer of the canvas gets: `[x, y, w, h]`.
    pub fn clip(&self) -> [f32; 4] {
        [self.x, self.y, self.w, self.h]
    }
}

/// The top and height of an underline below baseline `baseline`, for an em of `em`
/// pixels and the font's underline position and thickness (shares of the em): at
/// least a pixel thick, so it never vanishes when the page is small.
pub fn underline_rect(baseline: f32, em: f32, below: f32, thick: f32) -> (f32, f32) {
    let h = (thick * em).max(1.0);
    (baseline + below * em - h / 2.0, h)
}

/// Which of the three queues an op lands in, in the order they are drawn.
pub fn queue_of(op: &CanvasOp) -> u8 {
    match op {
        CanvasOp::Clear(_) | CanvasOp::Rect { .. } | CanvasOp::Line { .. } => 0,
        CanvasOp::Text { .. } | CanvasOp::StyledText { .. } => 1,
        CanvasOp::Sprite { .. } => 2,
    }
}

/// Whether an op for `queue` needs a layer of its own to be on top of what the
/// current layer holds, the latest of which is in queue `top`.
pub fn starts_layer(top: u8, queue: u8) -> bool {
    queue < top
}

/// How many layers `ops` take: the first, and one at every op drawn under what came
/// before it in the same layer.
pub fn layers_for(ops: &[CanvasOp]) -> usize {
    let mut top = 0;
    let mut layers = 1;
    for op in ops {
        let queue = queue_of(op);
        if starts_layer(top, queue) {
            layers += 1;
            top = 0;
        }
        top = top.max(queue);
    }
    layers
}

/// A turn as an angle, for glam: clockwise on screen, where y grows down.
fn turn(turns: f32) -> f32 {
    if turns.is_finite() {
        turns * std::f32::consts::TAU
    } else {
        0.0
    }
}

/// `angle` (turns) about `(cx, cy)`, in screen pixels.
fn about(cx: f32, cy: f32, turns: f32) -> glam::Affine2 {
    if turns == 0.0 || !turns.is_finite() {
        return glam::Affine2::IDENTITY;
    }
    glam::Affine2::from_translation(glam::vec2(cx, cy))
        * glam::Affine2::from_angle(turn(turns))
        * glam::Affine2::from_translation(glam::vec2(-cx, -cy))
}

/// A line from `a` to `b`, `width` thick, as a rectangle and its turn about its
/// middle: `(x, y, w, h, turns)`.
pub fn line_rect(a: (f32, f32), b: (f32, f32), width: f32) -> (f32, f32, f32, f32, f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    let (mx, my) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let turns = dy.atan2(dx) / std::f32::consts::TAU;
    (mx - len / 2.0, my - width / 2.0, len, width, turns)
}

/// Where a line of text `width` wide starts, for `align` against `x`.
pub fn text_start(x: f32, width: f32, align: TextAlign) -> f32 {
    match align {
        TextAlign::Left => x,
        TextAlign::Center => x - width / 2.0,
        TextAlign::Right => x - width,
    }
}

/// The part `src` (`[x, y, w, h]` in a sprite's pixels, all of it for `None`) of a
/// sprite `size` big, as `[u0, v0, u1, v1]`, mirrored for `flip_x`.
pub fn sprite_uv(src: Option<[f32; 4]>, size: (u32, u32), flip_x: bool) -> [f32; 4] {
    let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let [x, y, sw, sh] = src.unwrap_or([0.0, 0.0, w, h]);
    let (u0, u1) = (x / w, (x + sw) / w);
    let (v0, v1) = (y / h, (y + sh) / h);
    if flip_x {
        [u1, v0, u0, v1]
    } else {
        [u0, v0, u1, v1]
    }
}

/// A colour as the renderers take a tint: RGBA, 0 to 1.
fn tint(color: u32) -> [f32; 4] {
    [
        ((color >> 24) & 0xFF) as f32 / 255.0,
        ((color >> 16) & 0xFF) as f32 / 255.0,
        ((color >> 8) & 0xFF) as f32 / 255.0,
        (color & 0xFF) as f32 / 255.0,
    ]
}

/// A sprite's pixels, uploaded the first time it is drawn.
struct SpriteImage {
    key: String,
    size: (u32, u32),
    pixels: Vec<u8>,
}

/// What a frame asked of the app besides being drawn.
#[derive(Debug, Default, PartialEq)]
pub struct Asked {
    pub announce: Option<String>,
    pub leave: bool,
}

/// One visit to a canvas.
pub struct CanvasRun {
    pub size: CanvasSize,
    pub smooth: bool,
    /// What the screen reader finds on the canvas.
    pub description: String,
    sprites: HashMap<u16, SpriteImage>,
    /// The clips, until the sound is opened on the first frame.
    mixer: Option<Mixer>,
    sound: Option<Sound>,
    events: Vec<CanvasEvent>,
    held: Vec<DashboardKeysym>,
    focused: bool,
    /// The last frame, drawn until another comes.
    frame: CanvasFrame,
    last_ms: Option<u64>,
    palette: Option<sicompass_sdk::DashboardPalette>,
    /// The size the canvas was last asked a frame for.
    asked_units: Option<(f32, f32)>,
    /// Where it was drawn, for the mouse.
    pub letterbox: Option<Letterbox>,
    /// The focus or the size changed since the last frame.
    changed: bool,
    /// The provider had no frame ready for the last input: ask again, idle or not.
    pending: bool,
}

/// Each canvas's sprites get keys of their own in the texture cache.
static NEXT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl CanvasRun {
    /// Load what `spec` names. A sprite or a sound that cannot be read is left out and
    /// logged, so a game with a missing picture still runs. `Err` for a spec that
    /// cannot be used at all.
    pub fn new(spec: CanvasSpec) -> Result<CanvasRun, String> {
        sicompass_sdk::canvas::check_spec(&spec)?;
        let run = NEXT_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut sprites = HashMap::new();
        for sprite in spec.sprites {
            let loaded = match sprite.source {
                SpriteSource::Rgba {
                    width,
                    height,
                    pixels,
                } => Ok(((width, height), pixels)),
                SpriteSource::Asset(uri) => crate::image::decode_image_source(&uri)
                    .map(|img| {
                        let rgba = img.into_rgba8();
                        (rgba.dimensions(), rgba.into_raw())
                    })
                    .map_err(|e| format!("{uri}: {e}")),
            };
            match loaded {
                Ok((size, pixels)) => {
                    sprites.insert(
                        sprite.id,
                        SpriteImage {
                            key: format!("canvas:{run}:{}", sprite.id),
                            size,
                            pixels,
                        },
                    );
                }
                Err(e) => tracing::warn!("canvas sprite {}: {e}", sprite.id),
            }
        }
        let mut mixer = Mixer::new();
        for sound in spec.sounds {
            let clip = match sound.source {
                SoundSource::Pcm {
                    rate,
                    channels,
                    samples,
                } => crate::sound::pcm(rate, channels, &samples),
                SoundSource::Asset(uri) => sicompass_sdk::assets::resolve(&uri)
                    .ok_or_else(|| format!("no such asset: {uri}"))
                    .and_then(|bytes| crate::sound::parse_wav(&bytes)),
            };
            match clip {
                Ok(clip) => mixer.add_clip(sound.id, clip),
                Err(e) => tracing::warn!("canvas sound {}: {e}", sound.id),
            }
        }
        Ok(CanvasRun {
            size: spec.size,
            smooth: spec.smooth,
            description: spec.description,
            sprites,
            mixer: Some(mixer),
            sound: None,
            events: Vec::new(),
            held: Vec::new(),
            focused: true,
            frame: CanvasFrame::default(),
            last_ms: None,
            palette: None,
            asked_units: None,
            letterbox: None,
            changed: true,
            pending: false,
        })
    }

    /// Open the sound, on the first frame. `sdl` is `None` in a test.
    pub fn open_sound(&mut self, sdl: Option<&sdl3::Sdl>) {
        if let Some(mixer) = self.mixer.take() {
            self.sound = Some(Sound::open(sdl, mixer));
        }
    }

    pub fn key_down(&mut self, key: DashboardKeysym, mods: (bool, bool, bool), repeat: bool) {
        if key != DashboardKeysym::Unknown && !self.held.contains(&key) {
            self.held.push(key);
        }
        let (ctrl, shift, alt) = mods;
        self.events.push(CanvasEvent::KeyDown {
            key,
            ctrl,
            shift,
            alt,
            repeat,
        });
    }

    /// A key let go. Only one the canvas saw go down, so a key the app kept (Ctrl+Tab)
    /// or one already let go when the window lost the keyboard says nothing.
    pub fn key_up(&mut self, key: DashboardKeysym) {
        let Some(at) = self.held.iter().position(|k| *k == key) else {
            return;
        };
        self.held.remove(at);
        self.events.push(CanvasEvent::KeyUp(key));
    }

    /// The window gained or lost the keyboard. Losing it lets go of every key, as the
    /// key ups will never come.
    pub fn focus(&mut self, focused: bool) {
        if !focused {
            for key in std::mem::take(&mut self.held) {
                self.events.push(CanvasEvent::KeyUp(key));
            }
        }
        if self.focused != focused {
            self.focused = focused;
            self.changed = true;
        }
    }

    /// A mouse event at screen pixel `(px, py)`. A press on the bars round the canvas
    /// is not the canvas's; a move or a release there is, held to its edge, so a drag
    /// that leaves it still ends.
    pub fn mouse(
        &mut self,
        kind: sicompass_sdk::DashboardMouseKind,
        button: Option<sicompass_sdk::DashboardMouseButton>,
        px: f32,
        py: f32,
    ) {
        let Some(lb) = self.letterbox else { return };
        let point = lb.to_canvas(px, py).or_else(|| {
            (kind != sicompass_sdk::DashboardMouseKind::Press).then(|| {
                (
                    ((px - lb.x) / lb.scale).clamp(0.0, lb.units.0),
                    ((py - lb.y) / lb.scale).clamp(0.0, lb.units.1),
                )
            })
        });
        if let Some((x, y)) = point {
            self.events.push(CanvasEvent::Mouse { kind, button, x, y });
        }
    }

    /// What to send for the frame at `now_ms` drawn in `lb`, or `None` when the last
    /// frame said nothing moves and nothing has happened since.
    pub fn input(
        &mut self,
        now_ms: u64,
        lb: Letterbox,
        palette: sicompass_sdk::DashboardPalette,
        reduce_motion: bool,
    ) -> Option<CanvasInput> {
        self.letterbox = Some(lb);
        if self.asked_units != Some(lb.units) {
            self.changed = true;
        }
        let palette_changed = self.palette != Some(palette);
        let quiet = self.events.is_empty() && !self.changed && !palette_changed;
        if self.frame.idle && quiet && !self.pending {
            // Time stands still for it too: the first frame after is not a jump.
            self.last_ms = Some(now_ms);
            return None;
        }
        let dt_ms = self.last_ms.map_or(0, |last| {
            now_ms.saturating_sub(last).min(u64::from(u32::MAX)) as u32
        });
        self.last_ms = Some(now_ms);
        self.asked_units = Some(lb.units);
        self.changed = false;
        self.palette = Some(palette);
        Some(CanvasInput {
            width: lb.units.0,
            height: lb.units.1,
            px_per_unit: lb.scale,
            dt_ms,
            now_ms,
            events: std::mem::take(&mut self.events),
            held: if self.focused {
                self.held.clone()
            } else {
                Vec::new()
            },
            palette: palette_changed.then_some(palette),
            reduce_motion,
            focused: self.focused,
        })
    }

    /// Take what the provider answered: a frame, whose sounds are played, whose ops
    /// are kept to draw and the rest said in [`Asked`], or `None`, no frame yet, which
    /// keeps the last one on screen and asks again next frame.
    pub fn take(&mut self, frame: Option<CanvasFrame>) -> Asked {
        self.pending = frame.is_none();
        let Some(frame) = frame else {
            return Asked::default();
        };
        if let Some(sound) = &self.sound {
            sound.apply(&frame.sounds);
        }
        if let Some(description) = &frame.description {
            self.description.clone_from(description);
        }
        let asked = Asked {
            announce: frame.announce.clone(),
            leave: frame.leave,
        };
        self.frame = frame;
        self.frame.sounds.clear();
        asked
    }

    /// The ops of the frame being drawn.
    pub fn ops(&self) -> &[CanvasOp] {
        &self.frame.ops[..self.frame.ops.len().min(MAX_OPS)]
    }
}

/// Draw `run`'s last frame into its letterbox. `line_px` is the font's line height at
/// a scale of 1, and `ascender` its ascender, which place text by its top.
pub fn draw(app: &mut crate::app_state::AppState, run: &CanvasRun, line_px: f32, ascender: f32) {
    let Some(lb) = run.letterbox else { return };
    let clip = Some(lb.clip());
    crate::render::begin_layer(app, clip);
    let mut top = 0;
    for op in run.ops() {
        let queue = queue_of(op);
        if starts_layer(top, queue) {
            crate::render::begin_layer(app, clip);
            top = 0;
        }
        top = top.max(queue);
        match *op {
            CanvasOp::Clear(color) => {
                if let Some(rr) = app.rect_renderer.as_mut() {
                    rr.prepare_rectangle(lb.x, lb.y, lb.w, lb.h, color, 0.0);
                }
            }
            CanvasOp::Rect {
                x,
                y,
                w,
                h,
                color,
                radius,
                rotate,
            } => {
                let (sx, sy) = lb.to_screen(x, y);
                let (sw, sh) = (w * lb.scale, h * lb.scale);
                let xf = about(sx + sw / 2.0, sy + sh / 2.0, rotate);
                if let Some(rr) = app.rect_renderer.as_mut() {
                    rr.prepare_rectangle_xf(sx, sy, sw, sh, color, radius * lb.scale, xf);
                }
            }
            CanvasOp::Line {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
            } => {
                let a = lb.to_screen(x1, y1);
                let b = lb.to_screen(x2, y2);
                let (x, y, w, h, turns) = line_rect(a, b, (width * lb.scale).max(1.0));
                let xf = about(x + w / 2.0, y + h / 2.0, turns);
                if let Some(rr) = app.rect_renderer.as_mut() {
                    rr.prepare_rectangle_xf(x, y, w, h, color, 0.0, xf);
                }
            }
            CanvasOp::Text {
                x,
                y,
                size,
                color,
                ref text,
                align,
            } => {
                let Some(fr) = app.font_renderer.as_mut() else {
                    continue;
                };
                let scale = (size * lb.scale / line_px.max(1.0)).max(0.01);
                let width = fr.measure_text_width(text, scale);
                let (sx, sy) = lb.to_screen(x, y);
                let start = text_start(sx, width, align);
                fr.prepare_text_xf(
                    text,
                    start,
                    sy + ascender * scale,
                    scale,
                    color,
                    (color & 0xFF) as f32 / 255.0,
                    glam::Affine2::IDENTITY,
                );
            }
            CanvasOp::StyledText {
                x,
                y,
                size,
                color,
                ref text,
                align,
                ref font,
                bold,
                italic,
                underline,
            } => {
                let Some(fr) = app.font_renderer.as_mut() else {
                    continue;
                };
                // `size` is the em and `y` the baseline, measured with the same font
                // the provider laid the line out in.
                let slot = fr.styled_face(font, bold, italic);
                fr.set_styled(slot);
                let scale = (size * lb.scale / fr.em_px(1.0)).max(0.0001);
                let width = fr.measure_text_width(text, scale);
                let (sx, sy) = lb.to_screen(x, y);
                let start = text_start(sx, width, align);
                fr.prepare_text_xf(
                    text,
                    start,
                    sy,
                    scale,
                    color,
                    (color & 0xFF) as f32 / 255.0,
                    glam::Affine2::IDENTITY,
                );
                let (below, thick) = fr.styled_underline(slot);
                fr.set_styled(0);
                if underline && let Some(rr) = app.rect_renderer.as_mut() {
                    let em = size * lb.scale;
                    let (uy, uh) = underline_rect(sy, em, below, thick);
                    rr.prepare_rectangle_xf(
                        start,
                        uy,
                        width,
                        uh,
                        color,
                        0.0,
                        glam::Affine2::IDENTITY,
                    );
                }
            }
            CanvasOp::Sprite {
                id,
                x,
                y,
                w,
                h,
                src,
                tint: color,
                rotate,
                flip_x,
            } => {
                let Some(sprite) = run.sprites.get(&id) else {
                    continue;
                };
                let (sx, sy) = lb.to_screen(x, y);
                let (sw, sh) = (w * lb.scale, h * lb.scale);
                let xf = about(sx + sw / 2.0, sy + sh / 2.0, rotate);
                let corner = |px: f32, py: f32| xf.transform_point2(glam::vec2(px, py)).to_array();
                let corners = [
                    corner(sx, sy),
                    corner(sx + sw, sy),
                    corner(sx + sw, sy + sh),
                    corner(sx, sy + sh),
                ];
                let uv = sprite_uv(src, sprite.size, flip_x);
                if let Some(ir) = app.image_renderer.as_mut() {
                    // SAFETY: on the render thread, with the device alive, as every
                    // image the frame draws.
                    unsafe {
                        ir.prepare_sprite(
                            &sprite.key,
                            sprite.size,
                            &sprite.pixels,
                            run.smooth,
                            corners,
                            uv,
                            tint(color),
                        );
                    }
                }
            }
        }
    }
    crate::render::begin_layer(app, None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use sicompass_sdk::canvas::{Sprite, SpriteSource};
    use sicompass_sdk::{DashboardMouseButton, DashboardMouseKind, DashboardPalette};

    fn spec() -> CanvasSpec {
        CanvasSpec {
            size: CanvasSize::Fit {
                width: 320.0,
                height: 180.0,
            },
            sprites: vec![Sprite {
                id: 4,
                source: SpriteSource::Rgba {
                    width: 2,
                    height: 2,
                    pixels: vec![255; 16],
                },
            }],
            sounds: Vec::new(),
            smooth: false,
            description: "meteors".into(),
        }
    }

    fn lb() -> Letterbox {
        letterbox([0.0, 40.0, 1280.0, 760.0], spec().size, 2.0)
    }

    #[test]
    fn a_fit_canvas_keeps_its_shape_with_bars() {
        // 1280 wide by 600 is wider than 16:9, so bars at the sides.
        let wide = letterbox([0.0, 40.0, 1280.0, 600.0], spec().size, 2.0);
        assert_eq!(wide.scale, 600.0 / 180.0);
        assert_eq!(wide.h, 600.0);
        assert!((wide.w - 320.0 * wide.scale).abs() < 1e-3);
        assert_eq!(wide.x, ((1280.0 - wide.w) / 2.0).round());
        assert_eq!(wide.y, 40.0);
        assert_eq!(wide.units, (320.0, 180.0));
        // 1280 by 760 is narrower, so bars above and below.
        let lb = lb();
        assert_eq!(lb.scale, 4.0);
        assert_eq!((lb.x, lb.w), (0.0, 1280.0));
        assert_eq!(lb.y, (40.0f32 + (760.0 - 720.0) / 2.0).round());
    }

    #[test]
    fn a_fill_canvas_is_the_window_in_logical_pixels() {
        let lb = letterbox([0.0, 40.0, 1280.0, 760.0], CanvasSize::Fill, 2.0);
        assert_eq!((lb.x, lb.y, lb.w, lb.h), (0.0, 40.0, 1280.0, 760.0));
        assert_eq!(lb.units, (640.0, 380.0));
    }

    #[test]
    fn screen_and_canvas_points_map_both_ways_and_the_bars_are_outside() {
        let lb = lb();
        let (sx, sy) = lb.to_screen(160.0, 90.0);
        let (x, y) = lb.to_canvas(sx, sy).unwrap();
        assert!((x - 160.0).abs() < 1e-3 && (y - 90.0).abs() < 1e-3);
        assert_eq!(lb.to_canvas(lb.x - 1.0, 400.0), None);
        assert_eq!(lb.to_canvas(lb.x + lb.w, 400.0), None);
    }

    #[test]
    fn text_after_a_sprite_and_a_rect_after_text_start_layers() {
        let rect = CanvasOp::Rect {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            color: 0,
            radius: 0.0,
            rotate: 0.0,
        };
        let sprite = CanvasOp::Sprite {
            id: 1,
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            src: None,
            tint: 0,
            rotate: 0.0,
            flip_x: false,
        };
        let text = CanvasOp::Text {
            x: 0.0,
            y: 0.0,
            size: 1.0,
            color: 0,
            text: "a".into(),
            align: TextAlign::Left,
        };
        // Background, sprites, then a score on top: one layer for the first two,
        // one for the score.
        assert_eq!(
            layers_for(&[rect.clone(), sprite.clone(), sprite.clone(), text.clone()]),
            2
        );
        // In the order the queues draw anyway: one layer.
        assert_eq!(layers_for(&[rect.clone(), text.clone(), sprite.clone()]), 1);
        // A box drawn over the text, then text on the box: the box needs a layer
        // above the first text, and the second text is above the box in it.
        assert_eq!(layers_for(&[text.clone(), rect, text]), 2);
        assert_eq!(layers_for(&[]), 1);
    }

    #[test]
    fn styled_text_is_text_for_the_layers() {
        let styled = CanvasOp::StyledText {
            x: 0.0,
            y: 0.0,
            size: 1.0,
            color: 0,
            text: "a".into(),
            align: TextAlign::Left,
            font: "Liberation Serif".into(),
            bold: true,
            italic: true,
            underline: true,
        };
        assert_eq!(queue_of(&styled), 1);
    }

    #[test]
    fn an_underline_sits_below_the_baseline_and_never_vanishes() {
        // DejaVu's underline: 0.085 of the em below, 0.044 thick.
        let (y, h) = underline_rect(100.0, 20.0, 0.085, 0.044);
        assert!((h - 0.88).abs() > 0.0 && h >= 1.0);
        assert!(y > 100.0 - h && y + h / 2.0 > 100.0);
        let (_, big) = underline_rect(100.0, 200.0, 0.085, 0.044);
        assert!((big - 8.8).abs() < 1e-3);
    }

    #[test]
    fn a_line_is_a_turned_rectangle_round_its_middle() {
        let (x, y, w, h, turns) = line_rect((0.0, 0.0), (0.0, 10.0), 2.0);
        assert_eq!((w, h), (10.0, 2.0));
        assert!(
            (turns - 0.25).abs() < 1e-6,
            "pointing down is a quarter turn"
        );
        assert_eq!((x + w / 2.0, y + h / 2.0), (0.0, 5.0));
    }

    #[test]
    fn text_is_placed_by_its_alignment() {
        assert_eq!(text_start(100.0, 40.0, TextAlign::Left), 100.0);
        assert_eq!(text_start(100.0, 40.0, TextAlign::Center), 80.0);
        assert_eq!(text_start(100.0, 40.0, TextAlign::Right), 60.0);
    }

    #[test]
    fn part_of_a_sprite_and_a_mirrored_one() {
        assert_eq!(sprite_uv(None, (32, 16), false), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(
            sprite_uv(Some([16.0, 0.0, 16.0, 16.0]), (32, 16), false),
            [0.5, 0.0, 1.0, 1.0]
        );
        assert_eq!(sprite_uv(None, (32, 16), true), [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_quarter_turn_about_a_point_turns_clockwise_on_screen() {
        let xf = about(10.0, 10.0, 0.25);
        let p = xf.transform_point2(glam::vec2(20.0, 10.0));
        assert!(
            (p.x - 10.0).abs() < 1e-4 && (p.y - 20.0).abs() < 1e-4,
            "{p:?}"
        );
        assert_eq!(about(0.0, 0.0, f32::NAN), glam::Affine2::IDENTITY);
    }

    #[test]
    fn keys_are_held_until_they_are_let_go_or_the_window_loses_focus() {
        let mut run = CanvasRun::new(spec()).unwrap();
        let palette = DashboardPalette::default();
        run.key_down(DashboardKeysym::Left, (false, false, false), false);
        run.key_down(DashboardKeysym::Left, (false, false, false), true);
        run.key_down(DashboardKeysym::Char(' '), (false, false, false), false);
        let input = run.input(1000, lb(), palette, false).unwrap();
        assert_eq!(input.events.len(), 3);
        assert_eq!(
            input.held,
            vec![DashboardKeysym::Left, DashboardKeysym::Char(' ')]
        );
        assert_eq!(input.dt_ms, 0, "the first frame");
        assert_eq!(
            input.palette,
            Some(palette),
            "the first frame has the colours"
        );

        run.key_up(DashboardKeysym::Left);
        let input = run.input(1016, lb(), palette, false).unwrap();
        assert_eq!(
            input.events,
            vec![CanvasEvent::KeyUp(DashboardKeysym::Left)]
        );
        assert_eq!(input.held, vec![DashboardKeysym::Char(' ')]);
        assert_eq!(input.dt_ms, 16);
        assert_eq!(input.palette, None, "unchanged colours are not sent again");

        run.focus(false);
        let input = run.input(1032, lb(), palette, false).unwrap();
        assert_eq!(
            input.events,
            vec![CanvasEvent::KeyUp(DashboardKeysym::Char(' '))]
        );
        assert!(input.held.is_empty() && !input.focused);
    }

    #[test]
    fn an_idle_canvas_is_not_asked_again_until_something_happens() {
        let mut run = CanvasRun::new(spec()).unwrap();
        let palette = DashboardPalette::default();
        run.input(0, lb(), palette, false).unwrap();
        run.take(Some(CanvasFrame {
            idle: true,
            ..Default::default()
        }));
        assert_eq!(run.input(16, lb(), palette, false), None);
        assert_eq!(run.input(5000, lb(), palette, false), None);
        run.key_down(DashboardKeysym::Escape, (false, false, false), false);
        let input = run.input(5016, lb(), palette, false).unwrap();
        assert_eq!(input.dt_ms, 16, "the pause is not a jump in time");
        // A new window size is something happening too.
        run.take(Some(CanvasFrame {
            idle: true,
            ..Default::default()
        }));
        let wider = letterbox([0.0, 40.0, 1280.0, 760.0], CanvasSize::Fill, 2.0);
        assert!(run.input(5032, wider, palette, false).is_some());
    }

    #[test]
    fn a_frame_is_drawn_until_the_next_and_its_sounds_and_words_are_taken_once() {
        let mut run = CanvasRun::new(spec()).unwrap();
        run.open_sound(None);
        let mut frame = CanvasFrame::default();
        frame.clear(0x000000FF).play(1, 0, 1.0, 0.0).say("go");
        frame.description = Some("lane middle".into());
        let asked = run.take(Some(frame));
        assert_eq!(asked.announce.as_deref(), Some("go"));
        assert_eq!(run.description, "lane middle");
        assert_eq!(run.ops().len(), 1);
        assert!(run.frame.sounds.is_empty());
    }

    #[test]
    fn a_frame_not_ready_keeps_the_last_on_screen_and_is_asked_for_again() {
        let mut run = CanvasRun::new(spec()).unwrap();
        let palette = DashboardPalette::default();
        let mut frame = CanvasFrame::default();
        frame.clear(0x000000FF);
        frame.idle = true;
        run.input(0, lb(), palette, false).unwrap();
        run.take(Some(frame));
        // A key: the provider is asked, but has nothing ready yet.
        run.key_down(DashboardKeysym::Escape, (false, false, false), false);
        run.input(16, lb(), palette, false).unwrap();
        assert_eq!(run.take(None), Asked::default());
        assert_eq!(run.ops().len(), 1, "the last frame is still drawn");
        // Idle or not, it is asked again until the frame comes.
        let input = run.input(32, lb(), palette, false).unwrap();
        assert_eq!(input.dt_ms, 16);
        assert!(input.events.is_empty());
        run.take(Some(CanvasFrame {
            idle: true,
            ..Default::default()
        }));
        assert_eq!(run.input(48, lb(), palette, false), None);
    }

    #[test]
    fn a_press_on_the_bars_is_not_the_canvas_s_but_a_release_there_is() {
        let mut run = CanvasRun::new(spec()).unwrap();
        run.letterbox = Some(lb());
        let lb = lb();
        run.mouse(
            DashboardMouseKind::Press,
            Some(DashboardMouseButton::Left),
            lb.x - 5.0,
            100.0,
        );
        run.mouse(
            DashboardMouseKind::Release,
            Some(DashboardMouseButton::Left),
            lb.x - 5.0,
            100.0,
        );
        assert_eq!(run.events.len(), 1);
        assert!(matches!(
            run.events[0],
            CanvasEvent::Mouse {
                kind: DashboardMouseKind::Release,
                x: 0.0,
                ..
            }
        ));
    }

    #[test]
    fn a_spec_that_cannot_be_used_is_refused_and_a_missing_sprite_left_out() {
        let mut bad = spec();
        bad.size = CanvasSize::Fit {
            width: -1.0,
            height: 1.0,
        };
        assert!(CanvasRun::new(bad).is_err());
        let mut missing = spec();
        missing.sprites.push(Sprite {
            id: 5,
            source: SpriteSource::Asset("asset:nobody/none.png".into()),
        });
        let run = CanvasRun::new(missing).unwrap();
        assert!(run.sprites.contains_key(&4) && !run.sprites.contains_key(&5));
    }
}
