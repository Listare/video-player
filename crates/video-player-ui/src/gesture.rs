//! GUI-independent touch gesture recognition for video playback surfaces.

use std::time::{Duration, Instant};

const TAP_MAX_DISTANCE: f32 = 14.0;
const TAP_MAX_DURATION: Duration = Duration::from_millis(320);
const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(320);
const DOUBLE_TAP_MAX_DISTANCE: f32 = 48.0;
const DRAG_SLOP: f32 = 14.0;
const SEEK_PIXELS_PER_SECOND: f32 = 6.0;
const VOLUME_DRAG_RANGE: f32 = 220.0;

/// Lifecycle phase of a single touch contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    /// A finger touched the surface.
    Start,
    /// The active finger moved.
    Move,
    /// The active finger lifted cleanly.
    End,
    /// The touch sequence was interrupted by the system.
    Cancel,
}

/// Transient feedback shown while a touch drag gesture is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchFeedback {
    /// Horizontal drag previewing a signed seek offset in seconds.
    SeekDelta(i64),
    /// Vertical drag adjusting normalized volume (`0.0..=1.0`).
    Volume(f32),
}

/// Completed or continuous action emitted by [`TouchGestureRecognizer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchAction {
    /// A single tap on the video surface.
    Tap,
    /// A double tap on the left third of the video (typically seek backward).
    DoubleTapLeft,
    /// A double tap on the center third of the video (typically toggle play).
    DoubleTapCenter,
    /// A double tap on the right third of the video (typically seek forward).
    DoubleTapRight,
    /// Commit a horizontal swipe seek offset in seconds.
    SeekDelta(i64),
    /// Update normalized playback volume (`0.0..=1.0`).
    SetVolume(f32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragAxis {
    None,
    Horizontal,
    VerticalVolume,
}

#[derive(Clone, Copy, Debug)]
struct ActiveTouch {
    id: u64,
    start: (f32, f32),
    last: (f32, f32),
    started_at: Instant,
    axis: DragAxis,
    start_volume: f32,
}

#[derive(Clone, Copy, Debug)]
struct LastTap {
    pos: (f32, f32),
    at: Instant,
}

/// Recognizes taps, double-taps, horizontal seek drags, and vertical volume
/// drags on a video surface.
#[derive(Debug, Default)]
pub struct TouchGestureRecognizer {
    active: Option<ActiveTouch>,
    last_tap: Option<LastTap>,
    feedback: Option<TouchFeedback>,
}

impl TouchGestureRecognizer {
    /// Create a new recognizer with no active touch state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Transient drag feedback for rendering an on-screen HUD overlay.
    pub fn feedback(&self) -> Option<TouchFeedback> {
        self.feedback
    }

    /// Clear any in-progress touch state and feedback.
    pub fn reset(&mut self) {
        self.active = None;
        self.feedback = None;
    }

    /// Process a touch event at `pos` relative to a surface of size `(width, height)`.
    /// `current_volume` is the player's current normalized volume (`0.0..=1.0`).
    pub fn on_touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        pos: (f32, f32),
        surface_size: (f32, f32),
        current_volume: f32,
    ) -> Option<TouchAction> {
        self.on_touch_at(id, phase, pos, surface_size, current_volume, Instant::now())
    }

    fn on_touch_at(
        &mut self,
        id: u64,
        phase: TouchPhase,
        pos: (f32, f32),
        surface_size: (f32, f32),
        current_volume: f32,
        now: Instant,
    ) -> Option<TouchAction> {
        match phase {
            TouchPhase::Start => {
                if self.active.is_some() {
                    // Multi-touch cancels single-finger drag gestures.
                    self.active = None;
                    self.feedback = None;
                    return None;
                }
                self.active = Some(ActiveTouch {
                    id,
                    start: pos,
                    last: pos,
                    started_at: now,
                    axis: DragAxis::None,
                    start_volume: current_volume.clamp(0.0, 1.0),
                });
                self.feedback = None;
                None
            }
            TouchPhase::Move => {
                let touch = self.active.as_mut()?;
                if touch.id != id {
                    return None;
                }
                touch.last = pos;
                let dx = pos.0 - touch.start.0;
                let dy = pos.1 - touch.start.1;
                if touch.axis == DragAxis::None {
                    if dx.abs() >= DRAG_SLOP && dx.abs() > dy.abs() * 1.2 {
                        touch.axis = DragAxis::Horizontal;
                    } else if dy.abs() >= DRAG_SLOP
                        && dy.abs() > dx.abs() * 1.2
                        && surface_size.0 > 0.0
                        && touch.start.0 >= surface_size.0 * 0.5
                    {
                        touch.axis = DragAxis::VerticalVolume;
                    }
                }
                match touch.axis {
                    DragAxis::None => None,
                    DragAxis::Horizontal => {
                        let seconds = (dx / SEEK_PIXELS_PER_SECOND).round() as i64;
                        self.feedback = Some(TouchFeedback::SeekDelta(seconds));
                        None
                    }
                    DragAxis::VerticalVolume => {
                        let range = (surface_size.1 * 0.6).clamp(100.0, VOLUME_DRAG_RANGE);
                        let volume = (touch.start_volume - dy / range).clamp(0.0, 1.0);
                        self.feedback = Some(TouchFeedback::Volume(volume));
                        Some(TouchAction::SetVolume(volume))
                    }
                }
            }
            TouchPhase::End => {
                let touch = self.active.take()?;
                if touch.id != id {
                    self.active = Some(touch);
                    return None;
                }
                let feedback = self.feedback.take();
                match touch.axis {
                    DragAxis::Horizontal => {
                        if let Some(TouchFeedback::SeekDelta(seconds)) = feedback
                            && seconds != 0
                        {
                            return Some(TouchAction::SeekDelta(seconds));
                        }
                        None
                    }
                    DragAxis::VerticalVolume => None,
                    DragAxis::None => {
                        let dist = hypot(pos.0 - touch.start.0, pos.1 - touch.start.1);
                        if dist > TAP_MAX_DISTANCE
                            || now.saturating_duration_since(touch.started_at) > TAP_MAX_DURATION
                        {
                            return None;
                        }
                        if let Some(prev) = self.last_tap
                            && now.saturating_duration_since(prev.at) <= DOUBLE_TAP_WINDOW
                            && hypot(pos.0 - prev.pos.0, pos.1 - prev.pos.1)
                                <= DOUBLE_TAP_MAX_DISTANCE
                        {
                            self.last_tap = None;
                            let width = surface_size.0.max(1.0);
                            let fraction = (pos.0 / width).clamp(0.0, 1.0);
                            return Some(if fraction < 1.0 / 3.0 {
                                TouchAction::DoubleTapLeft
                            } else if fraction > 2.0 / 3.0 {
                                TouchAction::DoubleTapRight
                            } else {
                                TouchAction::DoubleTapCenter
                            });
                        }
                        self.last_tap = Some(LastTap { pos, at: now });
                        Some(TouchAction::Tap)
                    }
                }
            }
            TouchPhase::Cancel => {
                if self.active.is_some_and(|t| t.id == id) {
                    self.active = None;
                    self.feedback = None;
                }
                None
            }
        }
    }
}

fn hypot(dx: f32, dy: f32) -> f32 {
    (dx * dx + dy * dy).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_single_and_double_taps() {
        let mut rec = TouchGestureRecognizer::new();
        let t0 = Instant::now();
        let size = (900.0, 500.0);

        // Single tap on left side.
        assert_eq!(
            rec.on_touch_at(1, TouchPhase::Start, (100.0, 200.0), size, 0.5, t0),
            None
        );
        assert_eq!(
            rec.on_touch_at(
                1,
                TouchPhase::End,
                (102.0, 201.0),
                size,
                0.5,
                t0 + Duration::from_millis(50)
            ),
            Some(TouchAction::Tap)
        );

        // Second tap shortly after on left third -> DoubleTapLeft.
        let t1 = t0 + Duration::from_millis(150);
        rec.on_touch_at(2, TouchPhase::Start, (105.0, 200.0), size, 0.5, t1);
        assert_eq!(
            rec.on_touch_at(
                2,
                TouchPhase::End,
                (105.0, 200.0),
                size,
                0.5,
                t1 + Duration::from_millis(40)
            ),
            Some(TouchAction::DoubleTapLeft)
        );

        // Double tap on right third.
        let t2 = t1 + Duration::from_millis(500);
        rec.on_touch_at(3, TouchPhase::Start, (800.0, 200.0), size, 0.5, t2);
        rec.on_touch_at(
            3,
            TouchPhase::End,
            (800.0, 200.0),
            size,
            0.5,
            t2 + Duration::from_millis(30),
        );
        let t3 = t2 + Duration::from_millis(120);
        rec.on_touch_at(4, TouchPhase::Start, (805.0, 200.0), size, 0.5, t3);
        assert_eq!(
            rec.on_touch_at(
                4,
                TouchPhase::End,
                (805.0, 200.0),
                size,
                0.5,
                t3 + Duration::from_millis(30)
            ),
            Some(TouchAction::DoubleTapRight)
        );

        // Double tap in center.
        let t4 = t3 + Duration::from_millis(500);
        rec.on_touch_at(5, TouchPhase::Start, (450.0, 250.0), size, 0.5, t4);
        rec.on_touch_at(
            5,
            TouchPhase::End,
            (450.0, 250.0),
            size,
            0.5,
            t4 + Duration::from_millis(30),
        );
        let t5 = t4 + Duration::from_millis(120);
        rec.on_touch_at(6, TouchPhase::Start, (452.0, 250.0), size, 0.5, t5);
        assert_eq!(
            rec.on_touch_at(
                6,
                TouchPhase::End,
                (452.0, 250.0),
                size,
                0.5,
                t5 + Duration::from_millis(30)
            ),
            Some(TouchAction::DoubleTapCenter)
        );
    }

    #[test]
    fn recognizes_horizontal_seek_and_vertical_volume_drags() {
        let mut rec = TouchGestureRecognizer::new();
        let t0 = Instant::now();
        let size = (600.0, 400.0);

        // Horizontal drag right by 60px -> +10s.
        rec.on_touch_at(1, TouchPhase::Start, (200.0, 200.0), size, 0.5, t0);
        assert_eq!(
            rec.on_touch_at(
                1,
                TouchPhase::Move,
                (260.0, 202.0),
                size,
                0.5,
                t0 + Duration::from_millis(40)
            ),
            None
        );
        assert_eq!(rec.feedback(), Some(TouchFeedback::SeekDelta(10)));
        assert_eq!(
            rec.on_touch_at(
                1,
                TouchPhase::End,
                (260.0, 202.0),
                size,
                0.5,
                t0 + Duration::from_millis(80)
            ),
            Some(TouchAction::SeekDelta(10))
        );
        assert_eq!(rec.feedback(), None);

        // Vertical drag up on right half -> volume increases.
        rec.on_touch_at(2, TouchPhase::Start, (450.0, 250.0), size, 0.5, t0);
        let action = rec.on_touch_at(
            2,
            TouchPhase::Move,
            (450.0, 140.0),
            size,
            0.5,
            t0 + Duration::from_millis(40),
        );
        let Some(TouchAction::SetVolume(vol)) = action else {
            panic!("expected volume adjustment, got {action:?}");
        };
        assert!(vol > 0.9 && vol <= 1.0);
        assert_eq!(rec.feedback(), Some(TouchFeedback::Volume(vol)));
        assert_eq!(
            rec.on_touch_at(
                2,
                TouchPhase::Cancel,
                (450.0, 140.0),
                size,
                vol,
                t0 + Duration::from_millis(60)
            ),
            None
        );
        assert_eq!(rec.feedback(), None);
    }
}
