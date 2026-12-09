//! Per-element CSS animation state: start times, paused holds, and the
//! `animationstart` / `animationiteration` / `animationend` /
//! `animationcancel` events of CSS Animations 1 §4.
//!
//! The cascade is a pure function of the DOM and a time. An
//! [`AnimationRegistry`] is the state a caller keeps between cascade runs:
//!
//! 1. Style with [`PreparedStyles::style_with_animations`](crate::PreparedStyles::style_with_animations),
//!    passing the registry. Each animation is sampled from its own start time,
//!    or its held time while `animation-play-state` is `paused`.
//! 2. Pass the resulting styles and the same time to
//!    [`AnimationRegistry::update`]. It starts tracking animations that
//!    appeared, applies pauses and resumes, forgets animations that were
//!    removed, and returns the events to dispatch at their elements.
//!
//! An animation is identified by its element and its `animation-name`; two
//! entries with the same name on one element share one record.
//!
//! Limitations: only element animations are tracked (animations on
//! `::before` and `::after` are not), so events always report an empty
//! `pseudoElement`. The first [`AnimationRegistry::update`] treats every
//! animation it sees as started at the timeline origin, so a registry created
//! for a page that has already been running replays what it first sees from
//! the origin. Changing an animation's name restarts it, but changing
//! other `animation-*` values while it plays keeps its start time.

use std::collections::BTreeMap;
use std::time::Duration;

use html::NodeID;

use crate::animation::{Animation, Phase};
use crate::computed::ComputedStyles;

/// Which CSS animation event an [`AnimationEvent`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationEventKind {
    /// `animationstart`: the animation left its delay and began playing.
    Start,
    /// `animationiteration`: a new iteration began after the first.
    Iteration,
    /// `animationend`: the animation finished its last iteration.
    End,
    /// `animationcancel`: the animation was removed before it finished.
    Cancel,
}

impl AnimationEventKind {
    /// The DOM event type, such as `"animationstart"`.
    pub fn event_type(self) -> &'static str {
        match self {
            Self::Start => "animationstart",
            Self::Iteration => "animationiteration",
            Self::End => "animationend",
            Self::Cancel => "animationcancel",
        }
    }
}

/// An `AnimationEvent` to dispatch at an element, as produced by
/// [`AnimationRegistry::update`].
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationEvent {
    /// The element the event targets. The event bubbles.
    pub node: NodeID,
    /// Which event this is; see [`AnimationEventKind::event_type`].
    pub kind: AnimationEventKind,
    /// The event's `animationName`: the `animation-name` of the animation.
    pub animation_name: String,
    /// The event's `elapsedTime`, in seconds of animation time excluding the
    /// delay.
    pub elapsed_time: f64,
    /// The event's `pseudoElement`. Always empty: only element animations
    /// are tracked.
    pub pseudo_element: String,
}

/// A snapshot of one tracked animation, for scripting surfaces such as
/// `Element.getAnimations()`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationInfo {
    /// The `animation-name`, which is also the animation's `animationName`.
    pub name: String,
    /// The timeline time, in seconds, at which the animation started. While
    /// the animation is paused this moves forward at each resume so that
    /// `current_time` is continuous.
    pub start_time: f64,
    /// Seconds since the animation started, counting the delay, as of the
    /// last [`AnimationRegistry::update`]. Held while paused.
    pub current_time: f64,
    /// Whether `animation-play-state` is `paused`.
    pub paused: bool,
    /// The delay in seconds; negative starts the animation partway through.
    pub delay: f64,
    /// The duration of one iteration in seconds.
    pub duration: f64,
    /// The iteration count; may be fractional or infinite.
    pub iterations: f64,
}

/// What the registry remembers about one animation.
#[derive(Debug, Clone)]
struct Tracked {
    /// Timeline seconds at which the animation's own clock read zero.
    start: f64,
    /// The animation's own time, frozen while it is paused.
    hold: Option<f64>,
    /// The animation's latest parameters.
    animation: Animation,
    /// The animation time sampled by the last update.
    elapsed: f64,
    /// The phase and iteration seen by the last update; `None` before the
    /// first one, when no event has been decided yet.
    last: Option<(Phase, f64)>,
}

/// Per-element start times, paused holds, and event state for CSS
/// animations. Each frame, style with
/// [`PreparedStyles::style_with_animations`](crate::PreparedStyles::style_with_animations)
/// passing the registry, then call [`AnimationRegistry::update`] with the
/// resulting styles and the same time.
///
/// A registry is cheap to create and cloned by value. Use one registry per
/// document, and drop it (or create a new one) when the document changes.
#[derive(Debug, Clone, Default)]
pub struct AnimationRegistry {
    entries: BTreeMap<(usize, String), Tracked>,
    /// Whether [`Self::update`] has run, after which animations the cascade
    /// has not seen start at the next update instead of the origin.
    initialized: bool,
}

impl AnimationRegistry {
    /// Creates an empty registry. Until the first [`Self::update`], styling
    /// with it behaves like styling without one.
    pub fn new() -> Self {
        Self::default()
    }

    /// The animation's own time, in seconds, for the cascade to sample at
    /// timeline `time`.
    pub(crate) fn elapsed(&self, node: usize, animation: &Animation, time: f64) -> f64 {
        if !self.initialized {
            return if animation.paused { 0.0 } else { time };
        }
        match self.entries.get(&(node, animation.name.clone())) {
            Some(tracked) => tracked.hold.unwrap_or(time - tracked.start).max(0.0),
            // Not started yet: it starts at the update that follows this
            // style run.
            None => 0.0,
        }
    }

    /// Records the animations in `styles`, which the cascade sampled at timeline
    /// `time` using this registry, and returns the events they produced in
    /// document order.
    ///
    /// Animations new to the registry start at `time` (the timeline origin
    /// for the first update), paused ones hold their time and resume from it,
    /// and animations that `styles` no longer contains produce
    /// [`AnimationEventKind::Cancel`] unless they had finished. Call this once
    /// per style run, with the same `time` the run used.
    pub fn update(&mut self, styles: &ComputedStyles, time: Duration) -> Vec<AnimationEvent> {
        let time = time.as_secs_f64();
        let first = !self.initialized;
        self.initialized = true;
        let mut events = Vec::new();

        let mut current: BTreeMap<(usize, String), &Animation> = BTreeMap::new();
        for (node, animations) in &styles.animations {
            for animation in animations {
                current.insert((node.get(), animation.name.clone()), animation);
            }
        }

        let removed: Vec<(usize, String)> = self
            .entries
            .keys()
            .filter(|key| !current.contains_key(*key))
            .cloned()
            .collect();
        for key in removed {
            let Some(tracked) = self.entries.remove(&key) else {
                continue;
            };
            if tracked.last.is_some_and(|(phase, _)| phase != Phase::After) {
                events.push(event(
                    NodeID::new(key.0),
                    AnimationEventKind::Cancel,
                    &tracked.animation,
                    active_time(&tracked.animation, tracked.elapsed),
                ));
            }
        }

        for (key, animation) in current {
            let tracked = self.entries.entry(key.clone()).or_insert_with(|| Tracked {
                start: if first && !animation.paused {
                    0.0
                } else {
                    time
                },
                hold: animation.paused.then_some(0.0),
                animation: animation.clone(),
                elapsed: 0.0,
                last: None,
            });
            tracked.animation = animation.clone();
            let own_time = tracked.hold.unwrap_or(time - tracked.start).max(0.0);
            if animation.paused && tracked.hold.is_none() {
                tracked.hold = Some(own_time);
            } else if !animation.paused && tracked.hold.is_some() {
                tracked.start = time - own_time;
                tracked.hold = None;
            }
            tracked.elapsed = own_time;

            let sample = animation.sample(own_time);
            let node = NodeID::new(key.0);
            let mut emit = |kind, elapsed| events.push(event(node, kind, animation, elapsed));
            let start_elapsed = (-animation.delay).clamp(0.0, animation.active_duration());
            match (tracked.last, sample.phase) {
                (None | Some((Phase::Before, _)), Phase::Active)
                | (Some((Phase::After, _)), Phase::Active) => {
                    emit(AnimationEventKind::Start, start_elapsed);
                }
                (None | Some((Phase::Before, _)), Phase::After) => {
                    emit(AnimationEventKind::Start, start_elapsed);
                    emit(AnimationEventKind::End, animation.active_duration());
                }
                (Some((Phase::Active, previous)), Phase::Active)
                    if previous != sample.iteration =>
                {
                    emit(
                        AnimationEventKind::Iteration,
                        animation.duration * sample.iteration,
                    );
                }
                (Some((Phase::Active, _)), Phase::After) => {
                    emit(AnimationEventKind::End, animation.active_duration());
                }
                (Some((Phase::Active, _)), Phase::Before) => {
                    emit(AnimationEventKind::End, start_elapsed);
                }
                _ => {}
            }
            tracked.last = Some((sample.phase, sample.iteration));
        }
        events
    }

    /// The animations tracked on `node`, in `animation-name` order, as of the
    /// last [`Self::update`].
    pub fn animations_for(&self, node: NodeID) -> Vec<AnimationInfo> {
        self.entries
            .range((node.get(), String::new())..)
            .take_while(|((id, _), _)| *id == node.get())
            .map(|(_, tracked)| AnimationInfo {
                name: tracked.animation.name.clone(),
                start_time: tracked.start,
                current_time: tracked.hold.unwrap_or(tracked.elapsed),
                paused: tracked.animation.paused,
                delay: tracked.animation.delay,
                duration: tracked.animation.duration,
                iterations: tracked.animation.iterations,
            })
            .collect()
    }

    /// Whether no animation is tracked.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Seconds into the active interval at animation time `elapsed`, clamped.
fn active_time(animation: &Animation, elapsed: f64) -> f64 {
    (elapsed - animation.delay).clamp(0.0, animation.active_duration())
}

fn event(
    node: NodeID,
    kind: AnimationEventKind,
    animation: &Animation,
    elapsed_time: f64,
) -> AnimationEvent {
    AnimationEvent {
        node,
        kind,
        animation_name: animation.name.clone(),
        elapsed_time,
        pseudo_element: String::new(),
    }
}
