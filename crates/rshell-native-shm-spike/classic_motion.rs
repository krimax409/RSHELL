//! Per-surface animation state. Scheduling and input dispatch belong to the caller.
use crate::classic_geometry::{Canvas, Color, HOVER, PRESS, Rect};
use std::time::{Duration, Instant};

const HOVER_IN: Duration = Duration::from_millis(72);
const HOVER_OUT: Duration = Duration::from_millis(92);
const PRESS_IN: Duration = Duration::from_millis(36);
const PRESS_OUT: Duration = Duration::from_millis(72);
const PULSE_RISE: Duration = Duration::from_millis(28);
const PULSE_TOTAL: Duration = Duration::from_millis(88);

#[derive(Clone, Copy, Debug)]
struct Tween {
    rect: Rect,
    from: u8,
    to: u8,
    at: Instant,
    duration: Duration,
}

impl Tween {
    fn level(self, now: Instant) -> u8 {
        eased(
            self.from,
            self.to,
            now.saturating_duration_since(self.at),
            self.duration,
        )
    }
    fn moving(self, now: Instant) -> bool {
        self.from != self.to && now.saturating_duration_since(self.at) < self.duration
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Track {
    target: Option<Rect>,
    slots: [Option<Tween>; 2],
}

impl Track {
    fn set(&mut self, to: Option<Rect>, now: Instant, enter: Duration, leave: Duration) -> bool {
        let to = to.filter(|rect| {
            rect.x.is_finite()
                && rect.y.is_finite()
                && rect.w.is_finite()
                && rect.h.is_finite()
                && rect.w > 0.
                && rect.h > 0.
                && rect.right().is_finite()
                && rect.bottom().is_finite()
        });
        if self.target == to {
            return false;
        }
        let old = self.slots;
        let prior_level = |wanted| {
            old.into_iter()
                .flatten()
                .find(|tween| tween.rect == wanted)
                .map_or(0, |tween| tween.level(now))
        };
        let next_in = to.map(|rect| Tween {
            rect,
            from: prior_level(rect),
            to: 255,
            at: now,
            duration: enter,
        });
        // At three simultaneous regions, keep the strongest departing region.
        // Ties prefer the older track order, making damage deterministic.
        let mut next_out = None;
        for tween in old.into_iter().flatten() {
            if Some(tween.rect) == to {
                continue;
            }
            let level = tween.level(now);
            if level != 0 && next_out.is_none_or(|out: Tween| out.from < level) {
                next_out = Some(Tween {
                    rect: tween.rect,
                    from: level,
                    to: 0,
                    at: now,
                    duration: leave,
                });
            }
        }
        self.target = to;
        self.slots = [next_in, next_out];
        true
    }

    fn sample(&self, now: Instant) -> [Option<(Rect, u8)>; 2] {
        self.slots
            .map(|slot| slot.map(|tween| (tween.rect, tween.level(now))))
    }
    fn moving(&self, now: Instant) -> bool {
        self.slots
            .into_iter()
            .flatten()
            .any(|tween| tween.moving(now))
    }
}

/// One instance for each visible surface, never shared between outputs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Motion {
    hover: Track,
    press: Track,
    opening: Option<Instant>,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionSample {
    hover: [Option<(Rect, u8)>; 2],
    press: [Option<(Rect, u8)>; 2],
    pub pulse: u8,
    pub animating: bool,
}

impl Motion {
    /// Returns true if the target changed; repeated motion inside it is free.
    pub fn set_hover(&mut self, target: Option<Rect>, now: Instant) -> bool {
        self.hover.set(target, now, HOVER_IN, HOVER_OUT)
    }

    pub fn set_pressed(&mut self, target: Option<Rect>, now: Instant) -> bool {
        self.press.set(target, now, PRESS_IN, PRESS_OUT)
    }

    /// A valid click can arrive within a single compositor dispatch. Keep its
    /// visual confirmation even when down/up had no intervening frame.
    pub fn confirm_press(&mut self, r: Rect, now: Instant) {
        self.press = Track {
            target: None,
            slots: [
                Some(Tween {
                    rect: r,
                    from: 205,
                    to: 0,
                    at: now,
                    duration: PRESS_OUT,
                }),
                None,
            ],
        };
    }

    /// Begin an 88 ms open/focus accent. Do not retrigger while already active.
    pub fn pulse(&mut self, now: Instant) -> bool {
        if self
            .opening
            .is_some_and(|at| now.saturating_duration_since(at) < PULSE_TOTAL)
        {
            return false;
        }
        self.opening = Some(now);
        true
    }

    pub fn sample(&self, now: Instant) -> MotionSample {
        let elapsed = self.opening.map(|at| now.saturating_duration_since(at));
        let pulsing = elapsed.is_some_and(|time| time < PULSE_TOTAL);
        let pulse = elapsed.map_or(0, |time| {
            if time <= PULSE_RISE {
                eased(0, 255, time, PULSE_RISE)
            } else {
                eased(255, 0, time - PULSE_RISE, PULSE_TOTAL - PULSE_RISE)
            }
        });
        MotionSample {
            hover: self.hover.sample(now),
            press: self.press.sample(now),
            pulse,
            animating: self.hover.moving(now) || self.press.moving(now) || pulsing,
        }
    }

    /// Cancel all tracks and opening accents, for hidden/destroyed surfaces.
    pub fn reset(&mut self) -> bool {
        let dirty = self.hover.slots.iter().any(Option::is_some)
            || self.press.slots.iter().any(Option::is_some)
            || self.opening.is_some();
        *self = Self::default();
        dirty
    }
}

impl MotionSample {
    pub fn hover(&self, rect: Rect) -> u8 {
        level(self.hover, rect)
    }
    pub fn press(&self, rect: Rect) -> u8 {
        level(self.press, rect)
    }

    /// Includes zero endpoints to clear the last departing paint. With partial
    /// damage, union this and the last drawn sample: a fast retarget can evict
    /// an older rectangle. Pulse may require separate, non-rectangular damage.
    pub fn damage_rects(&self) -> impl Iterator<Item = Rect> + '_ {
        let all = [self.hover[0], self.hover[1], self.press[0], self.press[1]];
        all.into_iter().enumerate().filter_map(move |(i, slot)| {
            slot.filter(|(rect, _)| !all[..i].iter().flatten().any(|(old, _)| old == rect))
                .map(|(rect, _)| rect)
        })
    }
}

fn level(slots: [Option<(Rect, u8)>; 2], rect: Rect) -> u8 {
    slots
        .into_iter()
        .flatten()
        .filter(|(old, _)| {
            old.intersects(rect) && rect.contains(old.mid_x() as f64, old.mid_y() as f64)
        })
        .map(|(_, level)| level)
        .max()
        .unwrap_or(0)
}

fn eased(from: u8, to: u8, elapsed: Duration, span: Duration) -> u8 {
    if elapsed >= span {
        return to;
    }
    if elapsed.is_zero() {
        return from;
    }
    let t = elapsed.as_secs_f32() / span.as_secs_f32();
    let ease = t * t * (3. - 2. * t);
    mix(from, to, (ease * 255.).round() as u8)
}

/// Exact byte endpoints; valid for channels stored in the same color space.
pub fn mix(from: u8, to: u8, level: u8) -> u8 {
    let n = u16::from(level);
    ((u16::from(from) * (255 - n) + u16::from(to) * n + 127) / 255) as u8
}
pub fn opacity(alpha: u8, level: u8) -> u8 {
    mix(0, alpha, level)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Visual {
    pub sample: Option<MotionSample>,
    pub pointer: Option<(f64, f64)>,
}

impl Visual {
    pub fn level(self, rect: Rect) -> u8 {
        self.sample.map_or_else(
            || {
                if self.pointer.is_some_and(|(x, y)| rect.contains(x, y)) {
                    255
                } else {
                    0
                }
            },
            |m| m.hover(rect),
        )
    }
    pub fn press(self, rect: Rect) -> u8 {
        self.sample.map_or(0, |m| m.press(rect))
    }
    pub fn pulse(self) -> u8 {
        self.sample.map_or(0, |m| m.pulse)
    }
    pub fn background(self, rect: Rect, selected: bool) -> Color {
        let press = self.press(rect);
        let hover = if selected {
            255
        } else {
            self.level(rect).max(press)
        };
        faded(color_mix(HOVER, PRESS, press), hover)
    }
}

pub(crate) fn faded(mut c: Color, level: u8) -> Color {
    c[3] = opacity(c[3], level);
    c
}

pub(crate) fn color_mix(from: Color, to: Color, level: u8) -> Color {
    std::array::from_fn(|i| mix(from[i], to[i], level))
}

/// Restrained orange highlight over the existing hairline. The frame is already
/// opaque/readable; this never fades content or changes anchors and input.
pub(crate) fn glow(canvas: &mut Canvas<'_>, r: Rect, level: u8) {
    if level == 0 || !canvas.painting(r) {
        return;
    }
    const N: usize = 32;
    let step = r.w / N as f32;
    for i in 0..N {
        let x = (2. * (i as f32 + 0.5) / N as f32 - 1.).abs();
        let strength = ((1. - x * x).powi(3) * 112.).round() as u8;
        canvas.fill(
            Rect::new(r.x + i as f32 * step, r.y, step, r.h),
            [255, 136, 60, opacity(strength, level)],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Rect = Rect::new(0., 0., 12., 16.);
    const B: Rect = Rect::new(15., 0., 12., 16.);
    const C: Rect = Rect::new(30., 0., 12., 16.);

    #[test]
    fn exact_endpoints_and_idle_require_no_timer() {
        let now = Instant::now();
        let mut motion = Motion::default();
        assert!(!motion.sample(now).animating);
        assert!(motion.set_hover(Some(A), now));
        assert_eq!(motion.sample(now).hover(A), 0);
        assert!(motion.sample(now).animating);
        assert!(!motion.set_hover(Some(A), now));
        let midsample = motion.sample(now + HOVER_IN / 2);
        assert!((126..=129).contains(&midsample.hover(A)));
        let stable = now + HOVER_IN;
        assert_eq!(motion.sample(stable).hover(A), 255);
        assert!(!motion.sample(stable).animating);
        assert!(motion.set_hover(None, stable));
        assert_eq!(motion.sample(stable).hover(A), 255);
        let gone = motion.sample(stable + HOVER_OUT);
        assert_eq!(gone.hover(A), 0);
        assert!(gone.damage_rects().any(|rect| rect == A));
        assert!(!gone.animating);
        assert!(!motion.set_hover(None, stable + HOVER_OUT));
    }

    #[test]
    fn rapid_retarget_preserves_dominant_and_never_uses_three_hover_slots() {
        let now = Instant::now();
        let mut motion = Motion::default();
        motion.set_hover(Some(A), now);
        let b = now + HOVER_IN;
        motion.set_hover(Some(B), b);
        let c = b + Duration::from_millis(18);
        let prev = motion.sample(c);
        assert!(prev.hover(A) > prev.hover(B) && prev.hover(B) > 0);
        motion.set_hover(Some(C), c);
        let next = motion.sample(c);
        assert_eq!(next.hover(A), prev.hover(A));
        assert_eq!(next.hover(C), 0);
        assert_eq!(next.hover(B), 0);
        assert_eq!(next.damage_rects().count(), 2);
        assert!(prev.damage_rects().any(|rect| rect == B));
        let retarget = c + Duration::from_millis(8);
        let before = motion.sample(retarget).hover(A);
        motion.set_hover(Some(A), retarget);
        assert_eq!(motion.sample(retarget).hover(A), before);
    }

    #[test]
    fn press_release_pulse_and_reset_are_independent() {
        let now = Instant::now();
        let mut motion = Motion::default();
        assert!(motion.pulse(now));
        assert_eq!(motion.sample(now).pulse, 0);
        assert!(!motion.pulse(now + Duration::from_millis(8)));
        assert_eq!(motion.sample(now + PULSE_RISE).pulse, 255);
        assert_eq!(motion.sample(now + PULSE_TOTAL).pulse, 0);
        assert!(!motion.sample(now + PULSE_TOTAL).animating);
        assert!(motion.set_pressed(Some(B), now));
        let endpoint = now + PRESS_IN;
        assert_eq!(motion.sample(endpoint).press(B), 255);
        assert!(motion.set_pressed(None, endpoint));
        assert_eq!(motion.sample(endpoint + PRESS_OUT).press(B), 0);
        assert!(motion.reset());
        assert!(!motion.reset());
        let reset = motion.sample(now + Duration::from_millis(7));
        assert_eq!(reset.pulse, 0);
        assert!(!reset.animating);
        assert!(reset.damage_rects().next().is_none());
    }

    #[test]
    fn byte_blend_endpoints_and_degenerate_rect_rejection() {
        assert_eq!(mix(255, 0, 0), 255);
        assert_eq!(mix(255, 0, 255), 0);
        assert_eq!(mix(255, 255, 255), 255);
        assert_eq!(opacity(17, 255), 17);
        let mut motion = Motion::default();
        assert!(!motion.set_hover(Some(Rect::new(f32::NAN, 0., 1., 1.)), Instant::now()));
    }
}
