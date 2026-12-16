//! Laser pointer trails for live screen drawing.
//!
//! A trail never becomes an annotation: every point stays fully visible for
//! [`LASER_HOLD`], then fades out linearly over [`LASER_FADE`], so the tail of
//! a gesture disappears first. Time is always passed in, which keeps the model
//! testable and lets the host decide when to repaint: an animation frame only
//! while something is fading ([`LaserTrails::next_change`] is zero), a single
//! timer while points are merely held, and nothing at all once every trail is
//! gone.

use std::time::{Duration, Instant};

use gpui_kit::{Pixels, Point, Window, px};

use super::{Style, length, paint_gpui_pen, rgba_gpui};

pub const LASER_HOLD: Duration = Duration::from_millis(1500);
pub const LASER_FADE: Duration = Duration::from_millis(500);
const LASER_LIFETIME: Duration = LASER_HOLD.saturating_add(LASER_FADE);
/// Opacity steps a trail is split into when painted: each step is one path.
const FADE_STEPS: f32 = 8.0;
/// The soft glow around the core stroke, relative to the core width.
const HALO_WIDTH: f32 = 2.6;
const HALO_ALPHA: f32 = 0.3;

#[derive(Clone, Copy, Debug)]
struct LaserPoint {
    at: [f32; 2],
    born: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct LaserTrails {
    /// Oldest first; the last one is being drawn while `head` is set.
    trails: Vec<Vec<LaserPoint>>,
    /// The pointer while the button is held: always painted at full opacity,
    /// so a pointer held still keeps its dot.
    head: Option<[f32; 2]>,
}

impl LaserTrails {
    /// Start a trail at the press.
    pub fn begin(&mut self, at: [f32; 2], now: Instant) {
        self.trails.push(vec![LaserPoint { at, born: now }]);
        self.head = Some(at);
    }

    /// Follow the pointer. Returns whether a gesture is in progress.
    pub fn extend(&mut self, at: [f32; 2], now: Instant) -> bool {
        if self.head.is_none() {
            return false;
        }
        self.head = Some(at);
        if let Some(trail) = self.trails.last_mut()
            && trail.last().is_none_or(|last| length(last.at, at) >= 1.0)
        {
            trail.push(LaserPoint { at, born: now });
        }
        true
    }

    /// Release: the trail fades out on its own from here.
    pub fn end(&mut self) -> bool {
        self.head.take().is_some()
    }

    pub fn is_drawing(&self) -> bool {
        self.head.is_some()
    }

    pub fn clear(&mut self) {
        self.trails.clear();
        self.head = None;
    }

    /// Drop the points that have faded out. Returns whether any were dropped.
    pub fn prune(&mut self, now: Instant) -> bool {
        let before: usize = self.trails.iter().map(Vec::len).sum();
        for trail in &mut self.trails {
            trail.retain(|point| now.saturating_duration_since(point.born) < LASER_LIFETIME);
        }
        let drawing = self.head.is_some();
        let last = self.trails.len().saturating_sub(1);
        let mut ix = 0;
        // The trail being drawn stays even when empty, so new points join it.
        self.trails.retain(|trail| {
            let keep = !trail.is_empty() || (drawing && ix == last);
            ix += 1;
            keep
        });
        let after: usize = self.trails.iter().map(Vec::len).sum();
        after != before
    }

    /// How long until the picture changes by itself: zero while a point is
    /// fading (animate), the time until the oldest held point starts fading,
    /// or `None` when nothing is left to fade.
    pub fn next_change(&self, now: Instant) -> Option<Duration> {
        self.trails
            .iter()
            .flatten()
            .map(|point| LASER_HOLD.saturating_sub(now.saturating_duration_since(point.born)))
            .min()
    }

    /// Paint every trail, plus the pointer dot while drawing. `origin` is the
    /// window position of the layer's (0, 0).
    pub fn paint(&self, origin: Point<Pixels>, style: Style, now: Instant, window: &mut Window) {
        let core = style.size.max(1.0);
        for trail in &self.trails {
            for (points, alpha) in fade_runs(trail, now) {
                stroke(window, origin, &points, core, style.color, alpha);
            }
        }
        if let Some(head) = self.head {
            stroke(window, origin, &[head], core * 1.6, style.color, 1.0);
        }
    }
}

/// Opacity of a point `age` old: held at 1, then a linear fade to 0.
pub fn opacity(age: Duration) -> f32 {
    if age <= LASER_HOLD {
        1.0
    } else if age >= LASER_LIFETIME {
        0.0
    } else {
        1.0 - age.checked_sub(LASER_HOLD).unwrap().as_secs_f32() / LASER_FADE.as_secs_f32()
    }
}

/// Split a trail into polylines of equal (quantized) opacity. A segment takes
/// the opacity of its older end, so the tail fades first; consecutive runs
/// share their boundary point to stay connected.
#[expect(
    clippy::float_cmp,
    reason = "points join a run only when `step` gave them the exact same alpha"
)]
fn fade_runs(trail: &[LaserPoint], now: Instant) -> Vec<(Vec<[f32; 2]>, f32)> {
    let step = |point: &LaserPoint| {
        let alpha = opacity(now.saturating_duration_since(point.born));
        (alpha * FADE_STEPS).ceil() / FADE_STEPS
    };
    let mut runs: Vec<(Vec<[f32; 2]>, f32)> = Vec::new();
    match trail {
        [] => {}
        [only] => {
            let alpha = step(only);
            if alpha > 0.0 {
                runs.push((vec![only.at], alpha));
            }
        }
        _ => {
            for pair in trail.windows(2) {
                let alpha = step(&pair[0]);
                if alpha <= 0.0 {
                    continue;
                }
                match runs.last_mut() {
                    Some((points, run_alpha))
                        if *run_alpha == alpha && points.last() == Some(&pair[0].at) =>
                    {
                        points.push(pair[1].at);
                    }
                    _ => runs.push((vec![pair[0].at, pair[1].at], alpha)),
                }
            }
        }
    }
    runs
}

fn stroke(
    window: &mut Window,
    origin: Point<Pixels>,
    points: &[[f32; 2]],
    width: f32,
    color: u32,
    alpha: f32,
) {
    paint_gpui_pen(
        window,
        origin,
        points,
        1.0,
        px(width * HALO_WIDTH),
        rgba_gpui(color, alpha * HALO_ALPHA),
    );
    paint_gpui_pen(
        window,
        origin,
        points,
        1.0,
        px(width),
        rgba_gpui(color, alpha),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn is_empty(trails: &LaserTrails) -> bool {
        trails.head.is_none() && trails.trails.is_empty()
    }

    #[test]
    fn points_hold_then_fade_linearly() {
        assert_eq!(opacity(Duration::ZERO), 1.0);
        assert_eq!(opacity(LASER_HOLD), 1.0);
        let halfway = opacity(LASER_HOLD + LASER_FADE / 2);
        assert!((halfway - 0.5).abs() < 1e-3, "{halfway}");
        assert_eq!(opacity(LASER_HOLD + LASER_FADE), 0.0);
        assert_eq!(opacity(ms(60_000)), 0.0);
    }

    #[test]
    fn faded_points_are_pruned_and_empty_trails_dropped() {
        let start = Instant::now();
        let mut trails = LaserTrails::default();
        trails.begin([0.0, 0.0], start);
        trails.extend([10.0, 0.0], start + ms(100));
        trails.end();
        assert!(!trails.prune(start + ms(1000)), "nothing has faded yet");
        assert!(trails.prune(start + LASER_LIFETIME + ms(50)));
        assert!(!is_empty(&trails), "the newer point is still fading");
        assert!(trails.prune(start + LASER_LIFETIME + ms(150)));
        assert!(is_empty(&trails));
    }

    #[test]
    fn a_held_pointer_keeps_its_trail_while_old_points_expire() {
        let start = Instant::now();
        let mut trails = LaserTrails::default();
        trails.begin([0.0, 0.0], start);
        trails.prune(start + ms(5000));
        assert!(trails.is_drawing());
        // The pointer moves again after a long pause: the point joins the
        // trail that is still being drawn.
        assert!(trails.extend([20.0, 0.0], start + ms(5100)));
        assert_eq!(trails.trails.len(), 1);
        assert_eq!(trails.trails[0].len(), 1);
    }

    #[test]
    fn next_change_drives_animation_only_while_fading() {
        let start = Instant::now();
        let mut trails = LaserTrails::default();
        assert_eq!(trails.next_change(start), None, "idle: no timer at all");
        trails.begin([0.0, 0.0], start);
        trails.end();
        assert_eq!(
            trails.next_change(start + ms(500)),
            Some(LASER_HOLD.checked_sub(ms(500)).unwrap())
        );
        assert_eq!(trails.next_change(start + ms(1700)), Some(Duration::ZERO));
        trails.prune(start + LASER_LIFETIME);
        assert_eq!(trails.next_change(start + LASER_LIFETIME), None);
    }

    #[test]
    fn fade_runs_split_by_opacity_and_stay_connected() {
        let start = Instant::now();
        let trail: Vec<_> = (0..4)
            .map(|ix| LaserPoint {
                at: [ix as f32 * 10.0, 0.0],
                born: start + ms(ix * 200),
            })
            .collect();
        // At 1.9 s the first two points are fading, the rest are held.
        let runs = fade_runs(&trail, start + ms(1900));
        assert!(runs.len() >= 2, "{runs:?}");
        assert!(
            runs.windows(2)
                .all(|pair| pair[0].0.last() == pair[1].0.first())
        );
        assert_eq!(runs.last().unwrap().1, 1.0);
        assert!(runs[0].1 < 1.0);
    }

    #[test]
    fn extend_without_a_press_is_ignored() {
        let mut trails = LaserTrails::default();
        assert!(!trails.extend([1.0, 1.0], Instant::now()));
        assert!(is_empty(&trails));
        assert!(!trails.end());
    }
}
