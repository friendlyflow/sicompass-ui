//! CSS motion: `opacity`, `transform`, `@keyframes`, `animation` and `transition`,
//! sampled at draw time, every frame.
//!
//! Only what is painted moves: opacity, the transform, and the text, background and
//! border colours. Nothing here changes a box's size or place in the layout, so the
//! rows, the keys and the screen reader's tree are the same on every frame of an
//! animation. A transform moves what is drawn and nothing else: a click still reaches
//! the box where the layout put it.
//!
//! Some guards sit on top of what a stylesheet says, and it cannot turn them off:
//!
//! - **Reduce motion** (the accessibility setting) holds everything still: an animation
//!   shows the state it ends in when it keeps one (`animation-fill-mode: forwards` or
//!   `both`), otherwise none at all, and a transition is instant.
//! - **No flashing**: an animation that changes colour or opacity takes at least
//!   [`MIN_FLASH_MS`] per cycle, so nothing flashes three times a second (WCAG 2.3.1).
//! - **Contrast** is checked on what is drawn, every frame: see
//!   [`readable_opacity`] and `style::readable_color`.

use crate::style::{Length, LengthContext};
use cssparser::{ParseError, Parser as CssParser, Token};
use std::collections::HashMap;
use std::sync::Arc;

type ValueResult<'i, T> = Result<T, ParseError<'i, ()>>;

/// The shortest cycle an animation that changes colour or opacity runs in, so nothing
/// flashes more than three times a second.
pub const MIN_FLASH_MS: f32 = 350.0;

/// How long an element not drawn keeps its clock and transitions.
const FORGET_AFTER_MS: f64 = 10_000.0;

/// At most this many animations on one element; any more are ignored.
pub const MAX_ANIMATIONS: usize = 4;

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// One function of a `transform`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformFn {
    /// A percentage is of the box's own width (x) or height (y).
    Translate(Length, Length),
    Scale(f32, f32),
    /// In radians, clockwise.
    Rotate(f32),
}

/// `transform`: its functions, applied about the box's centre. Empty is `none`.
pub type Transform = Vec<TransformFn>;

/// Where a `steps()` timing jumps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPosition {
    Start,
    End,
}

/// An easing function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Timing {
    Linear,
    /// `cubic-bezier(x1, y1, x2, y2)`.
    Bezier(f32, f32, f32, f32),
    Steps(u32, StepPosition),
}

/// `ease`, CSS's default.
pub const EASE: Timing = Timing::Bezier(0.25, 0.1, 0.25, 1.0);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Iterations {
    Count(f32),
    Infinite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

impl FillMode {
    fn forwards(self) -> bool {
        matches!(self, FillMode::Forwards | FillMode::Both)
    }
    fn backwards(self) -> bool {
        matches!(self, FillMode::Backwards | FillMode::Both)
    }
}

/// The `animation-*` properties as CSS keeps them: one list each. There are as many
/// animations as names, and a shorter list repeats.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnimationLists {
    pub names: Vec<String>,
    pub durations: Vec<f32>,
    pub timings: Vec<Timing>,
    pub delays: Vec<f32>,
    pub iterations: Vec<Iterations>,
    pub directions: Vec<Direction>,
    pub fill_modes: Vec<FillMode>,
}

/// One animation, its lists read at one index.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub name: String,
    pub duration_ms: f32,
    pub timing: Timing,
    pub delay_ms: f32,
    pub iterations: Iterations,
    pub direction: Direction,
    pub fill: FillMode,
}

/// The `i`th of a CSS list that repeats, or `default` for an empty one.
fn nth<T: Copy>(list: &[T], i: usize, default: T) -> T {
    if list.is_empty() {
        default
    } else {
        list[i % list.len()]
    }
}

impl AnimationLists {
    /// How many animations there are, at most [`MAX_ANIMATIONS`].
    pub fn count(&self) -> usize {
        self.names.len().min(MAX_ANIMATIONS)
    }

    pub fn get(&self, i: usize) -> Animation {
        Animation {
            name: self.names[i].clone(),
            duration_ms: nth(&self.durations, i, 0.0),
            timing: nth(&self.timings, i, EASE),
            delay_ms: nth(&self.delays, i, 0.0),
            iterations: nth(&self.iterations, i, Iterations::Count(1.0)),
            direction: nth(&self.directions, i, Direction::Normal),
            fill: nth(&self.fill_modes, i, FillMode::None),
        }
    }
}

/// What a transition or a keyframe can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Animatable {
    Opacity,
    Transform,
    Color,
    Background,
    BorderColor,
}

const ANIMATABLE: [Animatable; 5] = [
    Animatable::Opacity,
    Animatable::Transform,
    Animatable::Color,
    Animatable::Background,
    Animatable::BorderColor,
];

/// What `transition-property` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionProperty {
    All,
    One(Animatable),
    /// `none`, or a property that cannot move here.
    Nothing,
}

/// The `transition-*` properties, one list each, like [`AnimationLists`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransitionLists {
    pub properties: Vec<TransitionProperty>,
    pub durations: Vec<f32>,
    pub timings: Vec<Timing>,
    pub delays: Vec<f32>,
}

/// How one property changes: over how long, after how long, and how it eases.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionSpec {
    pub duration_ms: f32,
    pub delay_ms: f32,
    pub timing: Timing,
}

impl TransitionLists {
    /// The transition for `what`, as the last entry naming it (or `all`) says.
    pub fn for_property(&self, what: Animatable) -> Option<TransitionSpec> {
        let i = self.properties.iter().rposition(|p| match p {
            TransitionProperty::All => true,
            TransitionProperty::One(a) => *a == what,
            TransitionProperty::Nothing => false,
        })?;
        let spec = TransitionSpec {
            duration_ms: nth(&self.durations, i, 0.0),
            delay_ms: nth(&self.delays, i, 0.0),
            timing: nth(&self.timings, i, EASE),
        };
        (spec.duration_ms > 0.0).then_some(spec)
    }
}

/// What a keyframe sets. `None` leaves the property to the keyframes around it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyframeValues {
    pub opacity: Option<f32>,
    pub transform: Option<Transform>,
    pub color: Option<u32>,
    pub background: Option<u32>,
    pub border_color: Option<u32>,
}

impl KeyframeValues {
    fn sets(&self, what: Animatable) -> bool {
        match what {
            Animatable::Opacity => self.opacity.is_some(),
            Animatable::Transform => self.transform.is_some(),
            Animatable::Color => self.color.is_some(),
            Animatable::Background => self.background.is_some(),
            Animatable::BorderColor => self.border_color.is_some(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Keyframe {
    /// 0 to 1.
    pub offset: f32,
    pub values: KeyframeValues,
    /// `animation-timing-function` inside the keyframe: how the way to the next one eases.
    pub timing: Option<Timing>,
}

/// An `@keyframes` rule, its frames sorted by offset.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Keyframes {
    pub frames: Vec<Keyframe>,
}

impl Keyframes {
    /// Whether any frame changes colour or opacity, which the flash guard slows.
    fn changes_light(&self) -> bool {
        self.frames.iter().any(|f| {
            f.values.opacity.is_some()
                || f.values.color.is_some()
                || f.values.background.is_some()
                || f.values.border_color.is_some()
        })
    }
}

/// What the cascade says about motion for one element.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionStyle {
    pub opacity: f32,
    pub transform: Transform,
    pub animations: AnimationLists,
    /// Each animation's `@keyframes`, by index, `None` where no sheet has the name.
    pub keyframes: Vec<Option<Arc<Keyframes>>>,
    pub transitions: TransitionLists,
}

impl Default for MotionStyle {
    fn default() -> Self {
        MotionStyle {
            opacity: 1.0,
            transform: Vec::new(),
            animations: AnimationLists::default(),
            keyframes: Vec::new(),
            transitions: TransitionLists::default(),
        }
    }
}

impl MotionStyle {
    /// Whether this element could look different from one frame to the next, or is
    /// moved or faded: what makes a row worth drawing as boxes.
    pub fn is_active(&self) -> bool {
        self.opacity < 1.0
            || !self.transform.is_empty()
            || self.animations.count() > 0
            || self
                .transitions
                .properties
                .iter()
                .any(|p| *p != TransitionProperty::Nothing)
    }
}

// ---------------------------------------------------------------------------
// Parsing values (the rules themselves are read in `style`)
// ---------------------------------------------------------------------------

/// A time: `2s`, `150ms`, or `0`. In milliseconds.
pub fn parse_time<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, f32> {
    let location = input.current_source_location();
    let ms = match input.next()? {
        Token::Dimension { value, unit, .. } => match unit.to_ascii_lowercase().as_str() {
            "s" => Some(*value * 1000.0),
            "ms" => Some(*value),
            _ => None,
        },
        Token::Number { value, .. } if *value == 0.0 => Some(0.0),
        _ => None,
    };
    ms.filter(|ms| *ms >= 0.0)
        .ok_or_else(|| location.new_custom_error(()))
}

/// An angle: `45deg`, `0.5turn`, `1rad`, `100grad`, or `0`. In radians.
fn parse_angle<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, f32> {
    let location = input.current_source_location();
    let rad = match input.next()? {
        Token::Dimension { value, unit, .. } => match unit.to_ascii_lowercase().as_str() {
            "deg" => Some(value.to_radians()),
            "rad" => Some(*value),
            "turn" => Some(*value * std::f32::consts::TAU),
            "grad" => Some(*value * std::f32::consts::PI / 200.0),
            _ => None,
        },
        Token::Number { value, .. } if *value == 0.0 => Some(0.0),
        _ => None,
    };
    rad.ok_or_else(|| location.new_custom_error(()))
}

/// An easing function.
pub fn parse_timing<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Timing> {
    let location = input.current_source_location();
    let token = input.next()?.clone();
    let timing = match &token {
        Token::Ident(name) => match name.to_ascii_lowercase().as_str() {
            "linear" => Some(Timing::Linear),
            "ease" => Some(EASE),
            "ease-in" => Some(Timing::Bezier(0.42, 0.0, 1.0, 1.0)),
            "ease-out" => Some(Timing::Bezier(0.0, 0.0, 0.58, 1.0)),
            "ease-in-out" => Some(Timing::Bezier(0.42, 0.0, 0.58, 1.0)),
            "step-start" => Some(Timing::Steps(1, StepPosition::Start)),
            "step-end" => Some(Timing::Steps(1, StepPosition::End)),
            _ => None,
        },
        Token::Function(name) if name.eq_ignore_ascii_case("cubic-bezier") => input
            .parse_nested_block(|args| {
                let x1 = args.expect_number()?;
                args.expect_comma()?;
                let y1 = args.expect_number()?;
                args.expect_comma()?;
                let x2 = args.expect_number()?;
                args.expect_comma()?;
                let y2 = args.expect_number()?;
                if !(0.0..=1.0).contains(&x1) || !(0.0..=1.0).contains(&x2) {
                    return Err(args.new_custom_error::<_, ()>(()));
                }
                Ok(Timing::Bezier(x1, y1, x2, y2))
            })
            .ok(),
        Token::Function(name) if name.eq_ignore_ascii_case("steps") => input
            .parse_nested_block(|args| {
                let n = args.expect_integer()?;
                let position = args
                    .try_parse(|a| {
                        a.expect_comma()?;
                        let location = a.current_source_location();
                        match a.expect_ident()?.to_ascii_lowercase().as_str() {
                            "start" | "jump-start" => Ok(StepPosition::Start),
                            "end" | "jump-end" => Ok(StepPosition::End),
                            _ => Err(location.new_custom_error::<_, ()>(())),
                        }
                    })
                    .unwrap_or(StepPosition::End);
                if n < 1 {
                    return Err(args.new_custom_error::<_, ()>(()));
                }
                Ok(Timing::Steps(n.min(10_000) as u32, position))
            })
            .ok(),
        _ => None,
    };
    timing.ok_or_else(|| location.new_custom_error(()))
}

fn parse_translate_length<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Length> {
    let location = input.current_source_location();
    match crate::style::parse_length(input)? {
        Length::Auto | Length::Fr(_) => Err(location.new_custom_error(())),
        l => Ok(l),
    }
}

/// A scale factor: a number or a percentage.
fn parse_factor<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, f32> {
    let location = input.current_source_location();
    match input.next()? {
        Token::Number { value, .. } => Ok(*value),
        Token::Percentage { unit_value, .. } => Ok(*unit_value),
        _ => Err(location.new_custom_error(())),
    }
}

/// `transform`: `none`, or translate, scale and rotate functions in any number.
pub fn parse_transform<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Transform> {
    if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let mut functions = Vec::new();
    while !input.is_exhausted() {
        let location = input.current_source_location();
        let name = input.expect_function()?.to_ascii_lowercase();
        let f = input.parse_nested_block(|args| {
            let comma = |a: &mut CssParser<'i, '_>| a.try_parse(|a| a.expect_comma()).is_ok();
            Ok(match name.as_str() {
                "translate" => {
                    let x = parse_translate_length(args)?;
                    let y = if comma(args) {
                        parse_translate_length(args)?
                    } else {
                        Length::Px(0.0)
                    };
                    TransformFn::Translate(x, y)
                }
                "translatex" => {
                    TransformFn::Translate(parse_translate_length(args)?, Length::Px(0.0))
                }
                "translatey" => {
                    TransformFn::Translate(Length::Px(0.0), parse_translate_length(args)?)
                }
                "scale" => {
                    let x = parse_factor(args)?;
                    let y = if comma(args) { parse_factor(args)? } else { x };
                    TransformFn::Scale(x, y)
                }
                "scalex" => TransformFn::Scale(parse_factor(args)?, 1.0),
                "scaley" => TransformFn::Scale(1.0, parse_factor(args)?),
                "rotate" => TransformFn::Rotate(parse_angle(args)?),
                _ => return Err(location.new_custom_error::<_, ()>(())),
            })
        })?;
        functions.push(f);
        if functions.len() > 16 {
            return Err(location.new_custom_error(()));
        }
    }
    Ok(functions)
}

/// `opacity`: a number or a percentage, held to 0 to 1.
pub fn parse_opacity<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, f32> {
    Ok(parse_factor(input)?.clamp(0.0, 1.0))
}

fn parse_iterations<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Iterations> {
    if input
        .try_parse(|i| i.expect_ident_matching("infinite"))
        .is_ok()
    {
        return Ok(Iterations::Infinite);
    }
    let location = input.current_source_location();
    let n = input.expect_number()?;
    if n < 0.0 {
        return Err(location.new_custom_error(()));
    }
    Ok(Iterations::Count(n))
}

fn parse_direction<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Direction> {
    let location = input.current_source_location();
    match input.expect_ident()?.to_ascii_lowercase().as_str() {
        "normal" => Ok(Direction::Normal),
        "reverse" => Ok(Direction::Reverse),
        "alternate" => Ok(Direction::Alternate),
        "alternate-reverse" => Ok(Direction::AlternateReverse),
        _ => Err(location.new_custom_error(())),
    }
}

fn parse_fill_mode<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, FillMode> {
    let location = input.current_source_location();
    match input.expect_ident()?.to_ascii_lowercase().as_str() {
        "none" => Ok(FillMode::None),
        "forwards" => Ok(FillMode::Forwards),
        "backwards" => Ok(FillMode::Backwards),
        "both" => Ok(FillMode::Both),
        _ => Err(location.new_custom_error(())),
    }
}

fn parse_name<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, String> {
    let location = input.current_source_location();
    match input.next()? {
        Token::Ident(name) => Ok(name.to_string()),
        Token::QuotedString(name) => Ok(name.to_string()),
        _ => Err(location.new_custom_error(())),
    }
}

/// A comma-separated list of `item`.
pub fn parse_list<'i, T>(
    input: &mut CssParser<'i, '_>,
    item: impl Fn(&mut CssParser<'i, '_>) -> ValueResult<'i, T>,
) -> ValueResult<'i, Vec<T>> {
    input.parse_comma_separated(|i| item(i))
}

/// `animation-name`: `none` is no animation.
pub fn parse_animation_names<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<String>> {
    let names = parse_list(input, parse_name)?;
    Ok(
        if names.len() == 1 && names[0].eq_ignore_ascii_case("none") {
            Vec::new()
        } else {
            names
        },
    )
}

pub fn parse_times<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<f32>> {
    parse_list(input, parse_time)
}

pub fn parse_timings<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<Timing>> {
    parse_list(input, parse_timing)
}

pub fn parse_iteration_list<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<Iterations>> {
    parse_list(input, parse_iterations)
}

pub fn parse_directions<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<Direction>> {
    parse_list(input, parse_direction)
}

pub fn parse_fill_modes<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, Vec<FillMode>> {
    parse_list(input, parse_fill_mode)
}

/// `animation`: per animation, a name, times (duration, then delay), a timing, an
/// iteration count, a direction and a fill mode, in any order.
pub fn parse_animation<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, AnimationLists> {
    let mut lists = AnimationLists::default();
    let parts = input.parse_comma_separated(|one| {
        let mut name = None;
        let mut times = Vec::new();
        let (mut timing, mut iterations, mut direction, mut fill) = (None, None, None, None);
        while !one.is_exhausted() {
            if let Ok(t) = one.try_parse(parse_time) {
                times.push(t);
            } else if let Ok(t) = one.try_parse(parse_timing) {
                timing = Some(t);
            } else if let Ok(n) = one.try_parse(parse_iterations) {
                iterations = Some(n);
            } else if let Ok(d) = one.try_parse(parse_direction) {
                direction = Some(d);
            } else if let Ok(f) = one.try_parse(|i| {
                // `none` is a fill mode only once there is a name, as in CSS.
                let location = i.current_source_location();
                let f = parse_fill_mode(i)?;
                if f == FillMode::None && name.is_none() {
                    return Err(location.new_custom_error(()));
                }
                Ok(f)
            }) {
                fill = Some(f);
            } else if one
                .try_parse(|i| {
                    i.expect_ident_matching("running")
                        .or(i.expect_ident_matching("paused"))
                })
                .is_ok()
            {
                // `animation-play-state`: everything here runs.
            } else {
                name = Some(parse_name(one)?);
            }
        }
        Ok((name, times, timing, iterations, direction, fill))
    })?;
    for (name, times, timing, iterations, direction, fill) in parts {
        let name = name.unwrap_or_else(|| "none".to_owned());
        if name.eq_ignore_ascii_case("none") {
            continue;
        }
        lists.names.push(name);
        lists.durations.push(times.first().copied().unwrap_or(0.0));
        lists.delays.push(times.get(1).copied().unwrap_or(0.0));
        lists.timings.push(timing.unwrap_or(EASE));
        lists
            .iterations
            .push(iterations.unwrap_or(Iterations::Count(1.0)));
        lists
            .directions
            .push(direction.unwrap_or(Direction::Normal));
        lists.fill_modes.push(fill.unwrap_or(FillMode::None));
    }
    Ok(lists)
}

/// A property `transition-property` may name.
fn parse_transition_property<'i>(
    input: &mut CssParser<'i, '_>,
) -> ValueResult<'i, TransitionProperty> {
    let name = input.expect_ident()?.to_ascii_lowercase();
    Ok(match name.as_str() {
        "all" => TransitionProperty::All,
        "none" => TransitionProperty::Nothing,
        "opacity" => TransitionProperty::One(Animatable::Opacity),
        "transform" => TransitionProperty::One(Animatable::Transform),
        "color" => TransitionProperty::One(Animatable::Color),
        "background" | "background-color" => TransitionProperty::One(Animatable::Background),
        "border-color" => TransitionProperty::One(Animatable::BorderColor),
        other => {
            warn_unmovable(other);
            TransitionProperty::Nothing
        }
    })
}

fn warn_unmovable(name: &str) {
    crate::style::warn_once(&format!("transition of {name}, which cannot move"));
}

pub fn parse_transition_properties<'i>(
    input: &mut CssParser<'i, '_>,
) -> ValueResult<'i, Vec<TransitionProperty>> {
    parse_list(input, parse_transition_property)
}

/// `transition`: per entry, a property, times (duration, then delay) and a timing.
pub fn parse_transition<'i>(input: &mut CssParser<'i, '_>) -> ValueResult<'i, TransitionLists> {
    let mut lists = TransitionLists::default();
    let parts = input.parse_comma_separated(|one| {
        let (mut property, mut times, mut timing) = (None, Vec::new(), None);
        while !one.is_exhausted() {
            if let Ok(t) = one.try_parse(parse_time) {
                times.push(t);
            } else if let Ok(t) = one.try_parse(parse_timing) {
                timing = Some(t);
            } else {
                property = Some(parse_transition_property(one)?);
            }
        }
        Ok((property, times, timing))
    })?;
    for (property, times, timing) in parts {
        lists
            .properties
            .push(property.unwrap_or(TransitionProperty::All));
        lists.durations.push(times.first().copied().unwrap_or(0.0));
        lists.delays.push(times.get(1).copied().unwrap_or(0.0));
        lists.timings.push(timing.unwrap_or(EASE));
    }
    Ok(lists)
}

// ---------------------------------------------------------------------------
// Easing
// ---------------------------------------------------------------------------

/// `timing` at `x` (0 to 1).
pub fn ease(timing: Timing, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    match timing {
        Timing::Linear => x,
        Timing::Bezier(x1, y1, x2, y2) => bezier(x1, y1, x2, y2, x),
        Timing::Steps(n, position) => {
            let n = n.max(1) as f32;
            let step = match position {
                StepPosition::Start => (x * n).ceil(),
                StepPosition::End => (x * n).floor(),
            };
            (step / n).clamp(0.0, 1.0)
        }
    }
}

/// The cubic Bézier from (0, 0) to (1, 1) through (x1, y1) and (x2, y2), as y at `x`.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let coord = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    // t for x: Newton's method, then halving if it strays.
    let mut t = x;
    for _ in 0..8 {
        let err = coord(x1, x2, t) - x;
        if err.abs() < 1e-5 {
            return coord(y1, y2, t);
        }
        let u = 1.0 - t;
        let slope = 3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2);
        if slope.abs() < 1e-6 {
            break;
        }
        t = (t - err / slope).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    t = x;
    for _ in 0..30 {
        let v = coord(x1, x2, t);
        if (v - x).abs() < 1e-5 {
            break;
        }
        if v < x {
            lo = t;
        } else {
            hi = t;
        }
        t = (lo + hi) / 2.0;
    }
    coord(y1, y2, t)
}

// ---------------------------------------------------------------------------
// Values on screen and how they blend
// ---------------------------------------------------------------------------

/// One transform function in pixels, for one box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resolved {
    Translate(f32, f32),
    Scale(f32, f32),
    Rotate(f32),
}

/// `transform` in pixels for a box `w` by `h`, with `cx` for its lengths.
pub fn resolve(transform: &[TransformFn], w: f32, h: f32, cx: &LengthContext) -> Vec<Resolved> {
    transform
        .iter()
        .map(|f| match *f {
            TransformFn::Translate(x, y) => {
                let along = |l: Length, size: f32| {
                    l.px(&LengthContext {
                        percent_of: size,
                        ..*cx
                    })
                    .unwrap_or(0.0)
                };
                Resolved::Translate(along(x, w), along(y, h))
            }
            TransformFn::Scale(x, y) => Resolved::Scale(x, y),
            TransformFn::Rotate(a) => Resolved::Rotate(a),
        })
        .collect()
}

/// What an element looks like on one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Paint {
    pub opacity: f32,
    pub transform: Vec<Resolved>,
    pub color: u32,
    /// Alpha 0 is no background.
    pub background: u32,
    pub border_color: u32,
}

impl Paint {
    /// The transform as a map of screen pixels, about the centre `(cx, cy)`.
    pub fn affine(&self, cx: f32, cy: f32) -> glam::Affine2 {
        if self.transform.is_empty() {
            return glam::Affine2::IDENTITY;
        }
        let mut m = glam::Affine2::IDENTITY;
        for f in &self.transform {
            m *= match *f {
                Resolved::Translate(x, y) => glam::Affine2::from_translation(glam::vec2(x, y)),
                Resolved::Scale(x, y) => glam::Affine2::from_scale(glam::vec2(x, y)),
                Resolved::Rotate(a) => glam::Affine2::from_angle(a),
            };
        }
        let centre = glam::vec2(cx, cy);
        glam::Affine2::from_translation(centre) * m * glam::Affine2::from_translation(-centre)
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Blend two `0xRRGGBBAA` colours. A fully transparent end takes the other's colour, so
/// a fade from no background comes in as that colour and not through grey.
pub fn lerp_color(a: u32, b: u32, t: f32) -> u32 {
    let a = if a & 0xFF == 0 { b & 0xFFFF_FF00 } else { a };
    let b = if b & 0xFF == 0 { a & 0xFFFF_FF00 } else { b };
    let channel = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xFF) as f32, ((b >> shift) & 0xFF) as f32);
        (lerp(x, y, t).round().clamp(0.0, 255.0) as u32) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

/// The function that does nothing, of the same kind as `f`.
fn identity_of(f: &Resolved) -> Resolved {
    match f {
        Resolved::Translate(..) => Resolved::Translate(0.0, 0.0),
        Resolved::Scale(..) => Resolved::Scale(1.0, 1.0),
        Resolved::Rotate(_) => Resolved::Rotate(0.0),
    }
}

/// Blend two transforms function by function. A shorter list is padded with functions
/// that do nothing, as CSS does. Lists of different kinds of function cannot blend:
/// they switch halfway.
pub fn lerp_transform(a: &[Resolved], b: &[Resolved], t: f32) -> Vec<Resolved> {
    let n = a.len().max(b.len());
    let pad = |list: &[Resolved], other: &[Resolved], i: usize| {
        list.get(i)
            .copied()
            .unwrap_or_else(|| identity_of(&other[i]))
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (x, y) = (pad(a, b, i), pad(b, a, i));
        out.push(match (x, y) {
            (Resolved::Translate(x0, y0), Resolved::Translate(x1, y1)) => {
                Resolved::Translate(lerp(x0, x1, t), lerp(y0, y1, t))
            }
            (Resolved::Scale(x0, y0), Resolved::Scale(x1, y1)) => {
                Resolved::Scale(lerp(x0, x1, t), lerp(y0, y1, t))
            }
            (Resolved::Rotate(a0), Resolved::Rotate(a1)) => Resolved::Rotate(lerp(a0, a1, t)),
            _ => {
                crate::style::warn_once("a transform that cannot blend with the one it moves to");
                return if t < 0.5 { a.to_vec() } else { b.to_vec() };
            }
        });
    }
    out
}

/// The value of one property, for blending.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Number(f32),
    Color(u32),
    Transform(Vec<Resolved>),
}

fn get(paint: &Paint, what: Animatable) -> Value {
    match what {
        Animatable::Opacity => Value::Number(paint.opacity),
        Animatable::Transform => Value::Transform(paint.transform.clone()),
        Animatable::Color => Value::Color(paint.color),
        Animatable::Background => Value::Color(paint.background),
        Animatable::BorderColor => Value::Color(paint.border_color),
    }
}

fn set(paint: &mut Paint, what: Animatable, value: Value) {
    match (what, value) {
        (Animatable::Opacity, Value::Number(v)) => paint.opacity = v.clamp(0.0, 1.0),
        (Animatable::Transform, Value::Transform(v)) => paint.transform = v,
        (Animatable::Color, Value::Color(c)) => paint.color = c,
        (Animatable::Background, Value::Color(c)) => paint.background = c,
        (Animatable::BorderColor, Value::Color(c)) => paint.border_color = c,
        _ => {}
    }
}

fn blend(a: &Value, b: &Value, t: f32) -> Value {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => Value::Number(lerp(*x, *y, t)),
        (Value::Color(x), Value::Color(y)) => Value::Color(lerp_color(*x, *y, t)),
        (Value::Transform(x), Value::Transform(y)) => Value::Transform(lerp_transform(x, y, t)),
        _ => b.clone(),
    }
}

/// What a keyframe sets for `what`, in pixels for this box.
fn keyframe_value(
    values: &KeyframeValues,
    what: Animatable,
    size: (f32, f32),
    cx: &LengthContext,
) -> Option<Value> {
    Some(match what {
        Animatable::Opacity => Value::Number(values.opacity?.clamp(0.0, 1.0)),
        Animatable::Transform => {
            Value::Transform(resolve(values.transform.as_ref()?, size.0, size.1, cx))
        }
        Animatable::Color => Value::Color(values.color?),
        Animatable::Background => Value::Color(values.background?),
        Animatable::BorderColor => Value::Color(values.border_color?),
    })
}

/// `keyframes` at `progress` (0 to 1) over `base`, for a box of `size`. A property no
/// keyframe sets is left as it is, and one without a `from` or `to` frame starts or
/// ends at its value in `base`.
pub fn apply_keyframes(
    keyframes: &Keyframes,
    progress: f32,
    timing: Timing,
    base: &mut Paint,
    size: (f32, f32),
    cx: &LengthContext,
) {
    for what in ANIMATABLE {
        if !keyframes.frames.iter().any(|f| f.values.sets(what)) {
            continue;
        }
        let start = get(base, what);
        // The frames that set it, with the base at 0 and 1 where none is.
        let mut stops: Vec<(f32, Value, Option<Timing>)> = keyframes
            .frames
            .iter()
            .filter_map(|f| {
                keyframe_value(&f.values, what, size, cx).map(|v| (f.offset, v, f.timing))
            })
            .collect();
        if stops.first().is_none_or(|s| s.0 > 0.0) {
            stops.insert(0, (0.0, start.clone(), None));
        }
        if stops.last().is_none_or(|s| s.0 < 1.0) {
            stops.push((1.0, start, None));
        }
        let i = stops
            .windows(2)
            .position(|w| progress >= w[0].0 && progress <= w[1].0)
            .unwrap_or(if progress < stops[0].0 {
                0
            } else {
                stops.len() - 2
            });
        let (a, b) = (&stops[i], &stops[i + 1]);
        let span = b.0 - a.0;
        let local = if span <= 0.0 {
            1.0
        } else {
            (progress - a.0) / span
        };
        let eased = ease(a.2.unwrap_or(timing), local);
        set(base, what, blend(&a.1, &b.1, eased));
    }
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

/// Where `anim` is in its keyframes `elapsed` ms after it started (0 to 1, direction
/// applied), or `None` while it has no effect: in its delay without a backwards fill,
/// or done without a forwards fill.
pub fn progress(anim: &Animation, elapsed_ms: f32) -> Option<f32> {
    let duration = anim.duration_ms.max(0.0);
    let active = elapsed_ms - anim.delay_ms;
    let iterations = match anim.iterations {
        Iterations::Count(n) => Some(n.max(0.0)),
        Iterations::Infinite => None,
    };
    let directed = |iteration: f32, frac: f32| {
        let odd = (iteration as i64).rem_euclid(2) == 1;
        let reversed = match anim.direction {
            Direction::Normal => false,
            Direction::Reverse => true,
            Direction::Alternate => odd,
            Direction::AlternateReverse => !odd,
        };
        if reversed { 1.0 - frac } else { frac }
    };
    if active < 0.0 {
        return anim.fill.backwards().then(|| directed(0.0, 0.0));
    }
    let total = iterations.map(|n| n * duration);
    if total.is_some_and(|total| active >= total) {
        if !anim.fill.forwards() {
            return None;
        }
        let n = iterations.unwrap_or(0.0);
        // Ending on a whole iteration ends at the end of the one before.
        let (iteration, frac) = if n > 0.0 && n.fract() == 0.0 {
            (n - 1.0, 1.0)
        } else {
            (n.floor(), n.fract())
        };
        return Some(directed(iteration, frac));
    }
    if duration <= 0.0 {
        return Some(directed(0.0, 1.0));
    }
    let iteration = (active / duration).floor();
    let frac = (active / duration).fract();
    Some(directed(iteration, frac))
}

/// Whether `anim` has played to its end `elapsed` ms after it started, so it looks
/// the same from now on. One that never ends has not.
pub fn has_ended(anim: &Animation, elapsed_ms: f32) -> bool {
    match anim.iterations {
        Iterations::Infinite => false,
        Iterations::Count(n) => {
            elapsed_ms - anim.delay_ms >= n.max(0.0) * anim.duration_ms.max(0.0)
        }
    }
}

/// Where a still animation rests, for reduce motion: its end when it keeps one, else
/// `None`. One that never ends has no end to rest at.
pub fn resting_progress(anim: &Animation) -> Option<f32> {
    if !anim.fill.forwards() || anim.iterations == Iterations::Infinite {
        return None;
    }
    progress(anim, f32::MAX)
}

/// Which element of which row: a hash of the row's place and text, and the element's
/// index in the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ElementKey {
    pub row: u64,
    pub part: u16,
}

/// A hash of a row's place in the tree and its text, for [`ElementKey`].
pub fn row_hash(id: &sicompass_sdk::ffon::IdArray, text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for d in 0..id.depth() {
        id.get(d).hash(&mut h);
    }
    text.hash(&mut h);
    h.finish()
}

#[derive(Debug, Clone)]
struct Running {
    from: Value,
    to: Value,
    start_ms: f64,
    spec: TransitionSpec,
}

#[derive(Debug, Clone)]
struct PropertyState {
    /// The value the cascade gave last frame, to see it change.
    target: Value,
    running: Option<Running>,
    seen_ms: f64,
}

/// The clocks of everything moving on screen. Lives on `AppRenderer`.
#[derive(Debug, Default)]
pub struct Motion {
    /// When each animation started: by element, animation index and name.
    started: HashMap<(ElementKey, usize, String), (f64, f64)>,
    /// Each element's transitions, by property.
    properties: HashMap<(ElementKey, Animatable), PropertyState>,
    last_prune_ms: f64,
    /// The list on screen, as `row_hash` of the row it belongs to.
    list: Option<u64>,
    /// Something sampled since the last [`Motion::take_moving`] is still moving or
    /// waiting to, so the window must draw again.
    moving: bool,
}

impl Motion {
    /// The list `list` (`row_hash` of the row it belongs to) is on screen. When it is
    /// another list than before, everything in it starts from the beginning, as an
    /// element put into a page does. The same list built again (a refresh) changes
    /// nothing.
    pub fn enter_list(&mut self, list: u64) {
        if self.list != Some(list) {
            self.list = Some(list);
            self.started.clear();
            self.properties.clear();
        }
    }

    /// Whether anything drawn since the last call is still moving or waiting to,
    /// so the next frame looks different. Clears it. The main loop asks after each
    /// frame and draws again only when this says so.
    pub fn take_moving(&mut self) -> bool {
        std::mem::take(&mut self.moving)
    }

    /// Whether anything is moving or waiting to.
    pub fn is_empty(&self) -> bool {
        self.started.is_empty() && self.properties.is_empty()
    }

    /// What the element `key` looks like at `now_ms`: `base` is what the cascade says,
    /// colours already taken from the palette where the cascade left them, and `style`
    /// says how it moves. `size` is the box's, for percentages.
    #[allow(clippy::too_many_arguments)]
    pub fn sample(
        &mut self,
        key: ElementKey,
        style: &MotionStyle,
        mut base: Paint,
        size: (f32, f32),
        cx: &LengthContext,
        now_ms: f64,
        reduce_motion: bool,
    ) -> Paint {
        self.prune(now_ms);
        // Transitions, below the animations, as in CSS.
        for what in ANIMATABLE {
            let target = get(&base, what);
            let spec = style.transitions.for_property(what);
            let state_key = (key, what);
            let Some(state) = self.properties.get_mut(&state_key) else {
                if spec.is_some() {
                    self.properties.insert(
                        state_key,
                        PropertyState {
                            target,
                            running: None,
                            seen_ms: now_ms,
                        },
                    );
                }
                continue;
            };
            state.seen_ms = now_ms;
            if state.target != target {
                // From what shows now, so a change that comes back halfway turns round
                // instead of jumping.
                let shown = state
                    .running
                    .as_ref()
                    .map_or(state.target.clone(), |r| running_value(r, now_ms));
                state.running = match spec {
                    Some(spec) if !reduce_motion => Some(Running {
                        from: shown,
                        to: target.clone(),
                        start_ms: now_ms + spec.delay_ms as f64,
                        spec,
                    }),
                    _ => None,
                };
                state.target = target;
            }
            if let Some(running) = &state.running {
                if now_ms >= running.start_ms + running.spec.duration_ms as f64 {
                    state.running = None;
                } else {
                    set(&mut base, what, running_value(running, now_ms));
                    self.moving = true;
                }
            }
        }
        // Animations, later ones over earlier ones.
        for i in 0..style.animations.count() {
            let mut anim = style.animations.get(i);
            let Some(Some(keyframes)) = style.keyframes.get(i) else {
                continue;
            };
            if keyframes.changes_light() {
                anim.duration_ms = anim.duration_ms.max(MIN_FLASH_MS);
            }
            let at = if reduce_motion {
                resting_progress(&anim)
            } else {
                let entry = self
                    .started
                    .entry((key, i, anim.name.clone()))
                    .or_insert((now_ms, now_ms));
                entry.1 = now_ms;
                let elapsed = (now_ms - entry.0) as f32;
                if !has_ended(&anim, elapsed) {
                    self.moving = true;
                }
                progress(&anim, elapsed)
            };
            if let Some(at) = at {
                apply_keyframes(keyframes, at, anim.timing, &mut base, size, cx);
            }
        }
        base
    }

    /// Forget elements not drawn for a while, so rows that come and go cannot grow this.
    fn prune(&mut self, now_ms: f64) {
        if now_ms - self.last_prune_ms < 1000.0 {
            return;
        }
        self.last_prune_ms = now_ms;
        self.started
            .retain(|_, (_, seen)| now_ms - *seen < FORGET_AFTER_MS);
        self.properties
            .retain(|_, s| now_ms - s.seen_ms < FORGET_AFTER_MS);
    }
}

fn running_value(r: &Running, now_ms: f64) -> Value {
    let t = ((now_ms - r.start_ms) / r.spec.duration_ms.max(1.0) as f64).clamp(0.0, 1.0) as f32;
    blend(&r.from, &r.to, ease(r.spec.timing, t))
}

/// The least opacity at which text of `color` over `behind` still reads (4.5:1), and
/// never more than `wanted`'s own when that already reads. Text that does not read even
/// fully opaque stays as asked: `readable_color` has already chosen its colour.
pub fn readable_opacity(color: u32, behind: u32, wanted: f32) -> f32 {
    let wanted = wanted.clamp(0.0, 1.0);
    let reads =
        |o: f32| crate::style::contrast(lerp_color(behind | 0xFF, color | 0xFF, o), behind) >= 4.5;
    if wanted >= 1.0 || reads(wanted) || !reads(1.0) {
        return wanted.max(if reads(1.0) { 0.0 } else { wanted });
    }
    let (mut lo, mut hi) = (wanted, 1.0_f32);
    for _ in 0..12 {
        let mid = (lo + hi) / 2.0;
        if reads(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

#[cfg(test)]
mod tests {
    use super::*;
    use cssparser::ParserInput;

    fn parse<T>(
        css: &str,
        f: impl for<'i, 't> Fn(&mut CssParser<'i, 't>) -> ValueResult<'i, T>,
    ) -> Option<T> {
        let mut input = ParserInput::new(css);
        let mut parser = CssParser::new(&mut input);
        parser.parse_entirely(|p| f(p)).ok()
    }

    fn anim(duration: f32) -> Animation {
        Animation {
            name: "a".into(),
            duration_ms: duration,
            timing: Timing::Linear,
            delay_ms: 0.0,
            iterations: Iterations::Count(1.0),
            direction: Direction::Normal,
            fill: FillMode::None,
        }
    }

    fn cx() -> LengthContext {
        LengthContext {
            em: 16.0,
            ch: 8.0,
            percent_of: 100.0,
            px_scale: 1.0,
        }
    }

    fn paint() -> Paint {
        Paint {
            opacity: 1.0,
            transform: Vec::new(),
            color: 0xFFFF_FFFF,
            background: 0,
            border_color: 0xFFFF_FFFF,
        }
    }

    fn fade() -> Arc<Keyframes> {
        Arc::new(Keyframes {
            frames: vec![
                Keyframe {
                    offset: 0.0,
                    values: KeyframeValues {
                        opacity: Some(0.0),
                        ..Default::default()
                    },
                    timing: None,
                },
                Keyframe {
                    offset: 1.0,
                    values: KeyframeValues {
                        opacity: Some(1.0),
                        ..Default::default()
                    },
                    timing: None,
                },
            ],
        })
    }

    fn slide() -> Arc<Keyframes> {
        Arc::new(Keyframes {
            frames: vec![Keyframe {
                offset: 1.0,
                values: KeyframeValues {
                    transform: Some(vec![TransformFn::Translate(
                        Length::Px(10.0),
                        Length::Px(0.0),
                    )]),
                    ..Default::default()
                },
                timing: None,
            }],
        })
    }

    #[test]
    fn times_angles_and_timings_read() {
        assert_eq!(parse("1.5s", parse_time), Some(1500.0));
        assert_eq!(parse("150ms", parse_time), Some(150.0));
        assert_eq!(parse("0", parse_time), Some(0.0));
        assert_eq!(parse("-1s", parse_time), None);
        assert_eq!(parse("2px", parse_time), None);
        assert_eq!(
            parse("ease-in-out", parse_timing),
            Some(Timing::Bezier(0.42, 0.0, 0.58, 1.0))
        );
        assert_eq!(
            parse("steps(4, start)", parse_timing),
            Some(Timing::Steps(4, StepPosition::Start))
        );
        assert_eq!(
            parse("steps(3)", parse_timing),
            Some(Timing::Steps(3, StepPosition::End))
        );
        assert_eq!(
            parse("cubic-bezier(0.1, 0.7, 1, 0.1)", parse_timing),
            Some(Timing::Bezier(0.1, 0.7, 1.0, 0.1))
        );
        assert_eq!(parse("cubic-bezier(2, 0, 1, 1)", parse_timing), None);
    }

    #[test]
    fn every_transform_function_reads() {
        let t = parse(
            "translate(10px, 50%) translateX(1em) translateY(-2px) scale(1.5) scaleX(2) scaleY(50%) rotate(90deg) rotate(0.5turn)",
            parse_transform,
        )
        .unwrap();
        assert_eq!(
            t,
            vec![
                TransformFn::Translate(Length::Px(10.0), Length::Percent(50.0)),
                TransformFn::Translate(Length::Em(1.0), Length::Px(0.0)),
                TransformFn::Translate(Length::Px(0.0), Length::Px(-2.0)),
                TransformFn::Scale(1.5, 1.5),
                TransformFn::Scale(2.0, 1.0),
                TransformFn::Scale(1.0, 0.5),
                TransformFn::Rotate(std::f32::consts::FRAC_PI_2),
                TransformFn::Rotate(std::f32::consts::PI),
            ]
        );
        assert_eq!(parse("none", parse_transform), Some(vec![]));
        assert_eq!(parse("skew(10deg)", parse_transform), None);
        assert_eq!(parse("translate(auto)", parse_transform), None);
    }

    #[test]
    fn the_animation_shorthand_reads_in_any_order() {
        let a = parse(
            "wave 1.2s ease-in-out 150ms infinite alternate both",
            parse_animation,
        )
        .unwrap();
        assert_eq!(a.names, vec!["wave"]);
        assert_eq!(a.get(0).duration_ms, 1200.0);
        assert_eq!(a.get(0).delay_ms, 150.0);
        assert_eq!(a.get(0).iterations, Iterations::Infinite);
        assert_eq!(a.get(0).direction, Direction::Alternate);
        assert_eq!(a.get(0).fill, FillMode::Both);
        let b = parse("infinite 2s spin linear, 1s glow", parse_animation).unwrap();
        assert_eq!(b.names, vec!["spin", "glow"]);
        assert_eq!(b.get(0).timing, Timing::Linear);
        assert_eq!(b.get(1).iterations, Iterations::Count(1.0));
        assert_eq!(parse("none", parse_animation).unwrap().count(), 0);
    }

    #[test]
    fn longhand_lists_repeat() {
        let a = AnimationLists {
            names: vec!["a".into(), "b".into(), "c".into()],
            durations: vec![100.0, 200.0],
            ..Default::default()
        };
        assert_eq!(a.get(2).duration_ms, 100.0);
        assert_eq!(a.get(1).timing, EASE);
    }

    #[test]
    fn transitions_read_and_find_their_property() {
        let t = parse(
            "transform 250ms ease-out, background-color 1s 100ms",
            parse_transition,
        )
        .unwrap();
        assert_eq!(
            t.for_property(Animatable::Transform),
            Some(TransitionSpec {
                duration_ms: 250.0,
                delay_ms: 0.0,
                timing: Timing::Bezier(0.0, 0.0, 0.58, 1.0),
            })
        );
        assert_eq!(
            t.for_property(Animatable::Background).unwrap().delay_ms,
            100.0
        );
        assert_eq!(t.for_property(Animatable::Opacity), None);
        let all = parse("all 300ms", parse_transition).unwrap();
        assert!(all.for_property(Animatable::Color).is_some());
        // Width cannot move here: a transition of it does nothing.
        let width = parse("width 1s", parse_transition).unwrap();
        assert_eq!(width.for_property(Animatable::Opacity), None);
    }

    #[test]
    fn linear_is_halfway_at_half_time() {
        assert_eq!(progress(&anim(1000.0), 500.0), Some(0.5));
    }

    #[test]
    fn ease_matches_the_curve_browsers_draw() {
        // Reference values of `ease` from the CSS easing tables.
        assert!((ease(EASE, 0.5) - 0.8024).abs() < 0.002);
        assert!((ease(EASE, 0.25) - 0.4085).abs() < 0.002);
        assert_eq!(ease(EASE, 0.0), 0.0);
        assert!((ease(EASE, 1.0) - 1.0).abs() < 1e-4);
        assert_eq!(ease(Timing::Steps(4, StepPosition::End), 0.3), 0.25);
        assert_eq!(ease(Timing::Steps(4, StepPosition::Start), 0.3), 0.5);
    }

    #[test]
    fn alternate_comes_back() {
        let a = Animation {
            direction: Direction::Alternate,
            iterations: Iterations::Infinite,
            ..anim(1000.0)
        };
        assert_eq!(progress(&a, 250.0), Some(0.25));
        assert_eq!(progress(&a, 1250.0), Some(0.75));
        assert_eq!(progress(&a, 2250.0), Some(0.25));
        let r = Animation {
            direction: Direction::Reverse,
            ..anim(1000.0)
        };
        assert_eq!(progress(&r, 250.0), Some(0.75));
    }

    #[test]
    fn delay_and_fill_modes() {
        let delayed = Animation {
            delay_ms: 500.0,
            ..anim(1000.0)
        };
        assert_eq!(progress(&delayed, 100.0), None);
        assert_eq!(progress(&delayed, 1000.0), Some(0.5));
        assert_eq!(progress(&delayed, 2000.0), None);
        let backwards = Animation {
            fill: FillMode::Backwards,
            ..delayed.clone()
        };
        assert_eq!(progress(&backwards, 100.0), Some(0.0));
        let forwards = Animation {
            fill: FillMode::Forwards,
            ..delayed.clone()
        };
        assert_eq!(progress(&forwards, 5000.0), Some(1.0));
        let both_alternate = Animation {
            fill: FillMode::Both,
            direction: Direction::Alternate,
            iterations: Iterations::Count(2.0),
            ..anim(1000.0)
        };
        // Two iterations, the second backwards: it ends where it began.
        assert_eq!(progress(&both_alternate, 9000.0), Some(0.0));
    }

    #[test]
    fn an_infinite_animation_never_ends() {
        let a = Animation {
            iterations: Iterations::Infinite,
            ..anim(100.0)
        };
        assert!(progress(&a, 1.0e7).is_some());
        assert_eq!(resting_progress(&a), None);
    }

    #[test]
    fn keyframes_blend_and_missing_ends_take_the_base() {
        let mut p = paint();
        apply_keyframes(&fade(), 0.25, Timing::Linear, &mut p, (100.0, 20.0), &cx());
        assert_eq!(p.opacity, 0.25);
        // `slide` has only a `to` frame: it starts from no transform.
        let mut p = paint();
        apply_keyframes(&slide(), 0.5, Timing::Linear, &mut p, (100.0, 20.0), &cx());
        assert_eq!(p.transform, vec![Resolved::Translate(5.0, 0.0)]);
    }

    #[test]
    fn percent_translate_is_of_the_box() {
        let r = resolve(
            &[TransformFn::Translate(
                Length::Percent(50.0),
                Length::Percent(-100.0),
            )],
            200.0,
            30.0,
            &cx(),
        );
        assert_eq!(r, vec![Resolved::Translate(100.0, -30.0)]);
    }

    #[test]
    fn colours_blend_and_a_transparent_end_takes_the_other_colour() {
        assert_eq!(lerp_color(0x000000FF, 0xFFFFFFFF, 0.5), 0x808080FF);
        assert_eq!(lerp_color(0, 0x2040_60FF, 0.5), 0x2040_6080);
    }

    #[test]
    fn transforms_of_different_kinds_switch_halfway() {
        let a = [Resolved::Rotate(1.0)];
        let b = [Resolved::Translate(4.0, 0.0)];
        assert_eq!(lerp_transform(&a, &b, 0.4), a.to_vec());
        assert_eq!(lerp_transform(&a, &b, 0.6), b.to_vec());
        // A missing function is one that does nothing.
        assert_eq!(
            lerp_transform(&[], &[Resolved::Scale(3.0, 3.0)], 0.5),
            vec![Resolved::Scale(2.0, 2.0)]
        );
    }

    #[test]
    fn affine_turns_about_the_centre() {
        let p = Paint {
            transform: vec![Resolved::Rotate(std::f32::consts::PI)],
            ..paint()
        };
        let m = p.affine(10.0, 10.0);
        let moved = m.transform_point2(glam::vec2(0.0, 0.0));
        assert!((moved - glam::vec2(20.0, 20.0)).length() < 1e-4);
    }

    fn animated(name: &str, keyframes: Arc<Keyframes>, a: Animation) -> MotionStyle {
        MotionStyle {
            animations: AnimationLists {
                names: vec![name.into()],
                durations: vec![a.duration_ms],
                timings: vec![a.timing],
                delays: vec![a.delay_ms],
                iterations: vec![a.iterations],
                directions: vec![a.direction],
                fill_modes: vec![a.fill],
            },
            keyframes: vec![Some(keyframes)],
            ..Default::default()
        }
    }

    const KEY: ElementKey = ElementKey { row: 7, part: 0 };

    #[test]
    fn an_animation_runs_from_the_frame_it_is_first_drawn() {
        let style = animated("slide", slide(), anim(1000.0));
        let mut m = Motion::default();
        let at = |m: &mut Motion, t| m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), t, false);
        assert_eq!(
            at(&mut m, 5000.0).transform,
            vec![Resolved::Translate(0.0, 0.0)]
        );
        assert_eq!(
            at(&mut m, 5500.0).transform,
            vec![Resolved::Translate(5.0, 0.0)]
        );
        // Done, with no fill: back to the base.
        assert_eq!(at(&mut m, 7000.0).transform, Vec::<Resolved>::new());
    }

    #[test]
    fn entering_a_list_restarts_and_drawing_again_does_not() {
        let style = animated(
            "slide",
            slide(),
            Animation {
                iterations: Iterations::Infinite,
                ..anim(1000.0)
            },
        );
        let mut m = Motion::default();
        m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), 0.0, false);
        let later = m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), 250.0, false);
        assert_eq!(later.transform, vec![Resolved::Translate(2.5, 0.0)]);
        // The same list built again keeps its clocks.
        m.enter_list(1);
        m.enter_list(2);
        m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), 400.0, false);
        m.enter_list(2);
        let kept = m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), 500.0, false);
        assert_eq!(kept.transform, vec![Resolved::Translate(1.0, 0.0)]);
        // Another list starts over.
        m.enter_list(3);
        let again = m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), 600.0, false);
        assert_eq!(again.transform, vec![Resolved::Translate(0.0, 0.0)]);
    }

    #[test]
    fn reduce_motion_holds_still() {
        let forever = animated(
            "slide",
            slide(),
            Animation {
                iterations: Iterations::Infinite,
                ..anim(1000.0)
            },
        );
        let mut m = Motion::default();
        for t in [0.0, 300.0, 600.0] {
            assert!(
                m.sample(KEY, &forever, paint(), (100.0, 20.0), &cx(), t, true)
                    .transform
                    .is_empty()
            );
        }
        let kept = animated(
            "slide",
            slide(),
            Animation {
                fill: FillMode::Forwards,
                ..anim(1000.0)
            },
        );
        let shown = m.sample(KEY, &kept, paint(), (100.0, 20.0), &cx(), 0.0, true);
        assert_eq!(shown.transform, vec![Resolved::Translate(10.0, 0.0)]);
    }

    #[test]
    fn a_fast_colour_change_is_slowed_so_it_cannot_flash() {
        let style = animated(
            "fade",
            fade(),
            Animation {
                iterations: Iterations::Infinite,
                ..anim(50.0)
            },
        );
        let mut m = Motion::default();
        m.sample(KEY, &style, paint(), (1.0, 1.0), &cx(), 0.0, false);
        let at = m.sample(
            KEY,
            &style,
            paint(),
            (1.0, 1.0),
            &cx(),
            MIN_FLASH_MS as f64 / 2.0,
            false,
        );
        assert!((at.opacity - 0.5).abs() < 1e-3, "{}", at.opacity);
        // A transform alone may be quick.
        let quick = animated(
            "slide",
            slide(),
            Animation {
                iterations: Iterations::Infinite,
                ..anim(100.0)
            },
        );
        let mut m = Motion::default();
        m.sample(KEY, &quick, paint(), (1.0, 1.0), &cx(), 0.0, false);
        assert_eq!(
            m.sample(KEY, &quick, paint(), (1.0, 1.0), &cx(), 50.0, false)
                .transform,
            vec![Resolved::Translate(5.0, 0.0)]
        );
    }

    #[test]
    fn a_transition_starts_when_the_value_changes_and_turns_round_halfway() {
        let style = MotionStyle {
            transitions: TransitionLists {
                properties: vec![TransitionProperty::One(Animatable::Opacity)],
                durations: vec![1000.0],
                timings: vec![Timing::Linear],
                delays: vec![],
            },
            ..Default::default()
        };
        let with = |o: f32| Paint {
            opacity: o,
            ..paint()
        };
        let mut m = Motion::default();
        // The first value seen is where it starts, with nothing to move from.
        assert_eq!(
            m.sample(KEY, &style, with(1.0), (1.0, 1.0), &cx(), 0.0, false)
                .opacity,
            1.0
        );
        // The cursor arrives and the target becomes 0.
        assert_eq!(
            m.sample(KEY, &style, with(0.0), (1.0, 1.0), &cx(), 100.0, false)
                .opacity,
            1.0
        );
        assert_eq!(
            m.sample(KEY, &style, with(0.0), (1.0, 1.0), &cx(), 600.0, false)
                .opacity,
            0.5
        );
        // It leaves halfway: back from 0.5, not from 0.
        assert_eq!(
            m.sample(KEY, &style, with(1.0), (1.0, 1.0), &cx(), 600.0, false)
                .opacity,
            0.5
        );
        assert_eq!(
            m.sample(KEY, &style, with(1.0), (1.0, 1.0), &cx(), 1100.0, false)
                .opacity,
            0.75
        );
        assert_eq!(
            m.sample(KEY, &style, with(1.0), (1.0, 1.0), &cx(), 1700.0, false)
                .opacity,
            1.0
        );
        // With reduce motion the change is instant.
        assert_eq!(
            m.sample(KEY, &style, with(0.0), (1.0, 1.0), &cx(), 1800.0, true)
                .opacity,
            0.0
        );
    }

    #[test]
    fn moving_says_whether_the_next_frame_looks_different() {
        let style = animated("slide", slide(), anim(1000.0));
        let mut m = Motion::default();
        let mut at = |t| {
            m.sample(KEY, &style, paint(), (100.0, 20.0), &cx(), t, false);
            m.take_moving()
        };
        assert!(at(0.0));
        assert!(at(500.0));
        // Played to its end: nothing left to draw.
        assert!(!at(1000.0));
        assert!(!at(2000.0));
        // One that never ends keeps the window drawing, unless reduce motion holds it.
        let forever = animated(
            "slide",
            slide(),
            Animation {
                iterations: Iterations::Infinite,
                ..anim(1000.0)
            },
        );
        let mut m = Motion::default();
        m.sample(
            KEY,
            &forever,
            paint(),
            (100.0, 20.0),
            &cx(),
            50_000.0,
            false,
        );
        assert!(m.take_moving());
        assert!(!m.take_moving(), "taking clears it");
        m.sample(KEY, &forever, paint(), (100.0, 20.0), &cx(), 60_000.0, true);
        assert!(!m.take_moving());
    }

    #[test]
    fn a_transition_moves_only_while_it_runs() {
        let style = MotionStyle {
            transitions: TransitionLists {
                properties: vec![TransitionProperty::One(Animatable::Opacity)],
                durations: vec![1000.0],
                timings: vec![Timing::Linear],
                delays: vec![],
            },
            ..Default::default()
        };
        let with = |o: f32| Paint {
            opacity: o,
            ..paint()
        };
        let mut m = Motion::default();
        m.sample(KEY, &style, with(1.0), (1.0, 1.0), &cx(), 0.0, false);
        assert!(!m.take_moving(), "nothing to move from");
        m.sample(KEY, &style, with(0.0), (1.0, 1.0), &cx(), 100.0, false);
        assert!(m.take_moving());
        m.sample(KEY, &style, with(0.0), (1.0, 1.0), &cx(), 1100.0, false);
        assert!(!m.take_moving(), "arrived");
    }

    #[test]
    fn faded_text_keeps_enough_contrast() {
        // White on black reads at full opacity, and at 10% it would not.
        let o = readable_opacity(0xFFFF_FFFF, 0x0000_00FF, 0.1);
        assert!(o > 0.1 && o < 1.0);
        assert!(
            crate::style::contrast(lerp_color(0x0000_00FF, 0xFFFF_FFFF, o), 0x0000_00FF) >= 4.5
        );
        // Already readable: left alone.
        assert_eq!(readable_opacity(0xFFFF_FFFF, 0x0000_00FF, 0.9), 0.9);
    }
}
