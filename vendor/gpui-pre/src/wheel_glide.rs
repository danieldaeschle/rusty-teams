//! Lets a scroll area glide through a mouse wheel step over the next frames
//! instead of jumping a few lines.
//!
//! An area takes the step as a whole when the wheel turns, so what the pointer
//! or the content does meanwhile cannot send the rest somewhere else.

use std::{mem, rc::Rc, time::Duration};

use scheduler::Instant;

use crate::{App, Pixels, PlatformInput, Point, ScrollDelta, ScrollWheelEvent, Window, point, px};

/// Time in which a glide covers about two thirds of what is left.
const SETTLE: Duration = Duration::from_millis(50);
/// Age given to a new glide, so that it moves in the same frame.
const FIRST_FRAME: Duration = Duration::from_millis(16);
/// Smaller steps come from devices that already scroll finely.
const WHEEL_STEP_LINES: f32 = 1.;
/// A glide that could not move for this long is given up.
const LONGEST_WAIT: Duration = Duration::from_millis(250);
/// A rest this small is scrolled at once.
const LAST_PIXELS: Pixels = px(1.);

/// What a scroll area did with a part of a glide.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GlideStep {
    Scrolled,
    /// The area has to be laid out first; the part stays with the rest.
    NotYet,
}

pub(crate) type ScrollArea = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) -> GlideStep>;

/// The scroll areas of a window that are gliding.
#[derive(Default)]
pub(crate) struct WheelGlides {
    running: Vec<Glide>,
    tick_scheduled: bool,
    button_held: bool,
}

struct Glide {
    area_id: usize,
    area: ScrollArea,
    rest: Point<Pixels>,
    moved_at: Instant,
}

impl WheelGlides {
    /// Keys and clicks act on what is shown now, so nothing may move after them.
    pub(crate) fn note_input(&mut self, input: &PlatformInput) {
        match input {
            PlatformInput::MouseDown(_) => self.button_held = true,
            PlatformInput::MouseUp(_) => self.button_held = false,
            PlatformInput::MouseMove(event) => self.button_held = event.pressed_button.is_some(),
            _ => {}
        }
        if ends_glides(input) {
            self.running.clear();
        }
    }

    /// Dragging follows the content under the pointer, which a glide would move on.
    fn takes(&self, lines: Point<f32>, area_id: usize) -> bool {
        let is_coarse = lines.x.abs().max(lines.y.abs()) >= WHEEL_STEP_LINES;
        let is_gliding = self.running.iter().any(|glide| glide.area_id == area_id);
        !self.button_held && (is_coarse || is_gliding)
    }

    fn add(&mut self, area_id: usize, delta: Point<Pixels>, area: ScrollArea, now: Instant) {
        let running = self
            .running
            .iter_mut()
            .find(|glide| glide.area_id == area_id);
        if let Some(glide) = running {
            glide.rest = point(
                keep_direction(glide.rest.x, delta.x) + delta.x,
                keep_direction(glide.rest.y, delta.y) + delta.y,
            );
            glide.area = area;
        } else {
            self.running.push(Glide {
                area_id,
                area,
                rest: delta,
                moved_at: now - FIRST_FRAME,
            });
        }
    }

    /// Lets a running glide go on in the area as it was painted last.
    pub(crate) fn repaint_area(&mut self, area_id: usize, area: &ScrollArea) {
        for glide in &mut self.running {
            if glide.area_id == area_id {
                glide.area = area.clone();
            }
        }
    }

    /// The content the glide was meant for is gone.
    pub(crate) fn end(&mut self, area_id: usize) {
        self.running.retain(|glide| glide.area_id != area_id);
    }

    fn claim_tick(&mut self) -> bool {
        !self.running.is_empty() && !mem::replace(&mut self.tick_scheduled, true)
    }
}

impl Glide {
    /// Scrolls the part that is due and tells whether there is more to come.
    fn advance(&mut self, now: Instant, window: &mut Window, cx: &mut App) -> bool {
        let due = self.due(now);
        match (self.area)(due, window, cx) {
            GlideStep::Scrolled => {
                self.rest -= due;
                self.moved_at = now;
                self.rest != Point::default()
            }
            GlideStep::NotYet => now.saturating_duration_since(self.moved_at) < LONGEST_WAIT,
        }
    }

    fn due(&self, now: Instant) -> Point<Pixels> {
        let elapsed = now.saturating_duration_since(self.moved_at);
        let left = (-elapsed.as_secs_f32() / SETTLE.as_secs_f32()).exp();
        if longest(self.rest * left) < LAST_PIXELS {
            return self.rest;
        }
        self.rest * (1. - left)
    }
}

impl Window {
    /// Starts or extends the glide of the area for a mouse wheel step of `delta`
    /// pixels. Returns `false` for an event the area has to scroll itself.
    pub(crate) fn glide_wheel_step(
        &mut self,
        event: &ScrollWheelEvent,
        delta: Point<Pixels>,
        area_id: usize,
        area: ScrollArea,
        cx: &mut App,
    ) -> bool {
        let ScrollDelta::Lines(lines) = event.delta else {
            return false;
        };
        if cx.reduce_motion() || !self.wheel_glides.takes(lines, area_id) {
            return false;
        }
        let now = cx.background_executor().now();
        self.wheel_glides.add(area_id, delta, area, now);
        self.advance_wheel_glides(Some(area_id), cx);
        true
    }

    /// Moves the glide of one area on, or every glide.
    fn advance_wheel_glides(&mut self, area_id: Option<usize>, cx: &mut App) {
        let now = cx.background_executor().now();
        let mut running = mem::take(&mut self.wheel_glides.running);
        running.retain_mut(|glide| {
            let is_due = area_id.is_none_or(|area_id| glide.area_id == area_id);
            !is_due || glide.advance(now, self, cx)
        });
        self.wheel_glides.running = running;
        if self.wheel_glides.claim_tick() {
            self.on_next_frame(|window, cx| {
                window.wheel_glides.tick_scheduled = false;
                window.advance_wheel_glides(None, cx);
            });
        }
    }
}

fn ends_glides(input: &PlatformInput) -> bool {
    match input {
        PlatformInput::ScrollWheel(event) => event.delta.precise(),
        PlatformInput::KeyDown(_)
        | PlatformInput::MouseDown(_)
        | PlatformInput::Pinch(_)
        | PlatformInput::Touch(_) => true,
        _ => false,
    }
}

fn longest(delta: Point<Pixels>) -> Pixels {
    delta.x.abs().max(delta.y.abs())
}

/// Turning the wheel back drops what was left in the old direction.
fn keep_direction(rest: Pixels, turned: Pixels) -> Pixels {
    if f32::from(rest) * f32::from(turned) < 0. {
        px(0.)
    } else {
        rest
    }
}
