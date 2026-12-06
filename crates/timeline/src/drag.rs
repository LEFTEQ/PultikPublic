//! Moving an item by hand: what a host lets a drag change of each item, the drag in flight and
//! the drop it reports. The engine moves nothing itself: a drop is a request the host applies (a
//! new plan) or refuses (nothing), and the item stays where its data puts it until then.
//!
//! A drag changes the item's lane (its row), its time (by whole steps: [`snap_step`]), or both.
//! Lanes a rule leaves out are never offered: the pointer over one names no target, and the keys
//! skip it. A pointer pressed on a bar's start or end ([`EDGE_PT`]) instead moves that end alone
//! (an [`Edge`]), in time only, the bar kept at least [`MIN_SPAN`] long.

use crate::time::{DAY_MS, HOUR_MS, MIN_MS, Ms, Zone};
use std::sync::Arc;

/// What a drag may change of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axes {
    /// Its lane only.
    Lane,
    /// Its time only, inside its lane.
    Time,
    /// Both.
    Both,
}

impl Axes {
    /// The drag may move it to another lane.
    pub fn lane(self) -> bool {
        matches!(self, Axes::Lane | Axes::Both)
    }
    /// The drag may move it in time.
    pub fn time(self) -> bool {
        matches!(self, Axes::Time | Axes::Both)
    }
}

/// How one item may be dragged: what may change, and which lanes take it (`None`: every lane;
/// its own lane always does).
#[derive(Debug, Clone, PartialEq)]
pub struct DragRule {
    pub axes: Axes,
    pub lanes: Option<Arc<[Arc<str>]>>,
    /// A pointer moves it in time by whole days at any zoom (a plan dated in days), not by the
    /// zoom's step ([`snap_step`]).
    pub day: bool,
}

impl DragRule {
    /// Whether `lane` takes the item, which lives in `own`.
    pub fn accepts(&self, own: &str, lane: &str) -> bool {
        lane == own
            || (self.axes.lane()
                && self
                    .lanes
                    .as_ref()
                    .is_none_or(|ls| ls.iter().any(|l| &**l == lane)))
    }
}

/// How a drag was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// A pointer pressed on the item and moved past the threshold.
    Pointer,
    /// The keys on the item's button.
    Key,
}

/// The end of a bar a pointer drag moves alone (vitrinka's Roadmap, VIT-3327).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
}

/// A press this close to a bar's start or end, view points, grips that end (inside the bar, or
/// just outside it), when the bar is at least three times as wide; a narrower bar moves whole.
pub const EDGE_PT: f32 = 6.0;

/// An edge drag keeps its bar at least this long (one day), or as long as it was when shorter.
pub const MIN_SPAN: Ms = DAY_MS;

/// A drag in flight.
#[derive(Debug, Clone, PartialEq)]
pub struct Drag {
    pub id: Arc<str>,
    /// The lane the item lives in.
    pub from: Arc<str>,
    /// The lane it would land in (`None`: no lane here takes it; a release cancels).
    pub to: Option<Arc<str>>,
    /// How far its start (an edge drag: that edge) would move, ms (0 when time may not change).
    pub shift: Ms,
    pub via: Via,
    pub axes: Axes,
    /// Its start before the drag.
    pub start: Ms,
    /// Its end before the drag (a bar's; `None`: a point, or an open bar).
    pub end: Option<Ms>,
    /// The end a pointer gripped (`None`: the whole item moves).
    pub edge: Option<Edge>,
    /// A pointer drag: where the pointer pressed and where it is, view points.
    pub(crate) grab: Option<((f32, f32), (f32, f32))>,
}

/// A finished drag that changed something: the host's to apply or refuse.
#[derive(Debug, Clone, PartialEq)]
pub struct Drop {
    pub id: Arc<str>,
    pub from: Arc<str>,
    pub to: Arc<str>,
    /// The new start, when the drag may move the item in time.
    pub at: Option<Ms>,
    /// The new end of an item that has one (a bar that is not open), when the drag may move it
    /// in time.
    pub end: Option<Ms>,
    /// The end a pointer moved alone (`None`: the whole item moved).
    pub edge: Option<Edge>,
    pub via: Via,
}

impl Drag {
    /// How far its start and its end would move, ms: both by `shift` for a whole move, one of
    /// them for an edge drag.
    pub fn deltas(&self) -> (Ms, Ms) {
        match self.edge {
            None => (self.shift, self.shift),
            Some(Edge::Start) => (self.shift, 0.0),
            Some(Edge::End) => (0.0, self.shift),
        }
    }

    /// The shift an edge drag may take: its bar stays at least [`MIN_SPAN`] long (as long as it
    /// was, when it was shorter). A whole move takes any.
    pub fn clamp_shift(&self, shift: Ms) -> Ms {
        let (Some(edge), Some(end)) = (self.edge, self.end) else {
            return shift;
        };
        let min = MIN_SPAN.min(end - self.start);
        match edge {
            Edge::Start => shift.min(end - min - self.start),
            Edge::End => shift.max(self.start + min - end),
        }
    }
}

/// A pointer moves a dragged item in time by whole steps: the smallest of 15 min, an hour, a
/// day and a week that is at least this many points wide.
pub const SNAP_PT: f64 = 8.0;
const STEPS: [Ms; 4] = [15.0 * MIN_MS, HOUR_MS, DAY_MS, 7.0 * DAY_MS];

/// The step a pointer's time drag snaps to at `scale` points per ms.
pub fn snap_step(scale: f64) -> Ms {
    STEPS
        .into_iter()
        .find(|s| s * scale >= SNAP_PT)
        .unwrap_or(STEPS[3])
}

/// `start` moved by `n` steps of `step`: a day or a week keeps the wall-clock time in `zone`
/// across a change of its offset.
pub fn shifted(start: Ms, n: f64, step: Ms, zone: &Zone) -> Ms {
    let t = start + n * step;
    if step < DAY_MS {
        return t;
    }
    let before = zone.offset_min(start);
    let after = zone.offset_min(t);
    t + f64::from(before - after) * MIN_MS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{ZoneTable, utc};

    #[test]
    fn a_rule_takes_its_own_lane_and_the_listed_ones() {
        let r = DragRule {
            axes: Axes::Both,
            lanes: Some(vec!["ana".into(), "ben".into()].into()),
            day: false,
        };
        assert!(r.accepts("cy", "cy"), "its own lane always");
        assert!(r.accepts("cy", "ben"));
        assert!(!r.accepts("cy", "dan"));
        let time = DragRule {
            axes: Axes::Time,
            lanes: None,
            day: false,
        };
        assert!(!time.accepts("cy", "ana"), "a time drag keeps its lane");
    }

    #[test]
    fn steps_follow_the_scale_and_days_keep_the_wall_clock() {
        assert_eq!(snap_step(1000.0 / DAY_MS), 15.0 * MIN_MS);
        assert_eq!(snap_step(900.0 / (14.0 * DAY_MS)), DAY_MS);
        assert_eq!(snap_step(900.0 / (730.0 * DAY_MS)), 7.0 * DAY_MS);
        // New York leaves summer time on 1 Nov 2026: a day later is still 09:00 local.
        let ny = Zone::Table(
            ZoneTable::new(-240, vec![(utc(2026, 11, 1, 6, 0, 0), -300)]).expect("a table"),
        );
        let nine = utc(2026, 10, 31, 13, 0, 0);
        assert_eq!(shifted(nine, 1.0, DAY_MS, &ny), utc(2026, 11, 1, 14, 0, 0));
        assert_eq!(shifted(nine, 2.0, HOUR_MS, &ny), nine + 2.0 * HOUR_MS);
    }
}
