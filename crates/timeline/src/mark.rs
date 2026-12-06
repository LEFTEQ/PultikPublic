//! What the engine draws, normalized by a lens: a mark (an item's time, row, flags and paint),
//! a density bin, a band across a group, a schedule whose repeats are computed, never loaded.
//! The engine never looks inside an item; a lens turns its items into these
//! ([`crate::lens`]).

use crate::time::Ms;
use canvas_draw::Rgba;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Circle,
    Rect,
    Diamond,
}

/// A border inside the shape (a scheduled run, a cancelled job).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Inset {
    pub color: Rgba,
    pub width: f32,
}

/// An item with a duration: a thin lead line from its start to `run` (its wait), then the bar
/// from `run` to `end`.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    /// When it began running; `None`: still waiting, the lead reaches now.
    pub run: Option<Ms>,
    /// When it finished; `None`: running, the bar reaches now.
    pub end: Option<Ms>,
    pub lead: Rgba,
    /// The wait's length ("waited 41 s"), written in its band when there is room.
    pub wait: Option<Arc<str>>,
    /// The bar's measure filled to this fraction (a job's peak over its reservation).
    pub core: Option<f32>,
    /// Labels shortest first: the longest that fits is written inside the bar.
    pub text: Vec<Arc<str>>,
    pub ink: Rgba,
    /// The bar as consecutive coloured stretches (empty: one bar in the paint's fill). In time
    /// order, never overlapping; a gap between two is a thin line in `lead`, and while the span
    /// runs (`end` is `None`) the last stretch reaches now whatever its `to`.
    pub stretches: Vec<Stretch>,
    /// A solid cap ending at its instant (done).
    pub cap: Option<Cap>,
}

/// One stretch of a bar: a state it was in from `from` to `to`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stretch {
    pub from: Ms,
    pub to: Ms,
    pub color: Rgba,
}

/// A bar's end cap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cap {
    pub at: Ms,
    pub color: Rgba,
}

/// How one mark is drawn. Lengths are base points (times the size's `k`).
#[derive(Debug, Clone, PartialEq)]
pub struct Paint {
    pub shape: Shape,
    pub w: f32,
    pub h: f32,
    pub r: f32,
    /// The centre's offset from the row centre (a backup bar stands on its row).
    pub dy: f32,
    /// `None`: hollow.
    pub fill: Option<Rgba>,
    pub inset: Option<Inset>,
    /// A dashed ring outside the shape (a missed run).
    pub ring: Option<Rgba>,
    /// A glyph in the shape (✓ ✕ ↺).
    pub glyph: Option<(Arc<str>, Rgba)>,
    /// Text over the mark once the zoom has room (a large backup's size).
    pub above: Option<Arc<str>>,
    /// Text beside the mark, on its right (a chip's name): it holds its room in a track.
    pub beside: Option<Arc<str>>,
    /// Running: its head breathes in this colour.
    pub live: Option<Rgba>,
    pub span: Option<Span>,
}

impl Paint {
    /// A filled rounded square `w` points wide.
    pub fn rect(w: f32, fill: Rgba) -> Paint {
        Paint {
            shape: Shape::Rect,
            w,
            h: w,
            r: w * 0.28,
            dy: 0.0,
            fill: Some(fill),
            inset: None,
            ring: None,
            glyph: None,
            above: None,
            beside: None,
            live: None,
            span: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    /// Unique across the timeline; stepping orders equal starts by it.
    pub id: Arc<str>,
    /// Its row's key (a lane, a box's "Backups"); a row the layout lacks is not drawn.
    pub row: Arc<str>,
    pub start: Ms,
    /// Where its outcome holds (a job's end, a rollout's end): what ← / → and replay land on.
    pub outcome: Ms,
    /// Frees its track (`None`: still running). A point's end is its start.
    pub end: Option<Ms>,
    pub scheduled: bool,
    /// Running or waiting: drawn to now.
    pub live: bool,
    /// Needs a look or runs: never folded.
    pub stands_out: bool,
    /// ← / → land on it.
    pub steppable: bool,
    /// A released playhead snaps to the nearest outcome, its distance times this.
    pub snap_weight: f32,
    /// What a folded cluster counts it by ("backup", a repository).
    pub sort: Arc<str>,
    /// The schedule a scheduled run is a repeat of.
    pub schedule: Option<Arc<str>>,
    pub paint: Paint,
}

impl Mark {
    /// This mark `dt` later: every instant it holds moved (an open bar's last stretch still
    /// reaches now). What a dragged or gliding item is drawn as.
    pub fn shifted(&self, dt: Ms) -> Mark {
        let mut m = self.clone();
        if dt == 0.0 {
            return m;
        }
        m.start += dt;
        m.outcome += dt;
        m.end = m.end.map(|t| t + dt);
        if let Some(s) = &mut m.paint.span {
            s.run = s.run.map(|t| t + dt);
            s.end = s.end.map(|t| t + dt);
            for st in &mut s.stretches {
                st.from += dt;
                st.to += dt;
            }
            if let Some(c) = &mut s.cap {
                c.at += dt;
            }
        }
        m
    }

    /// This mark with its start `dt` later and its end `dt1` later: a bar's edge moved (an edge
    /// drag, its held drop, its glide). Every instant inside the bar keeps its place in it (its
    /// stretches stretch with it, its cap stays at its end). A mark with no end, or with both
    /// ends moved alike, is [`Mark::shifted`].
    pub fn resized(&self, dt: Ms, dt1: Ms) -> Mark {
        let Some(end) = self.end.filter(|&e| e > self.start && dt1 != dt) else {
            return self.shifted(dt);
        };
        let (s0, s1) = (self.start + dt, end + dt1);
        let k = (s1 - s0) / (end - self.start);
        let start = self.start;
        let map = |t: Ms| s0 + (t - start) * k;
        let mut m = self.clone();
        m.start = s0;
        m.outcome = map(m.outcome);
        m.end = Some(s1);
        if let Some(s) = &mut m.paint.span {
            s.run = s.run.map(map);
            s.end = s.end.map(map);
            for st in &mut s.stretches {
                st.from = map(st.from);
                st.to = map(st.to);
            }
            if let Some(c) = &mut s.cap {
                c.at = map(c.at);
            }
        }
        m
    }

    /// This mark with every colour it paints at `alpha` times its own (a fade).
    pub fn faded(&self, alpha: f32) -> Mark {
        let mut m = self.clone();
        if alpha >= 1.0 {
            return m;
        }
        let f = |c: Rgba| c.with_alpha(c.a * alpha);
        let p = &mut m.paint;
        p.fill = p.fill.map(f);
        p.ring = p.ring.map(f);
        p.live = p.live.map(f);
        if let Some(i) = &mut p.inset {
            i.color = f(i.color);
        }
        if let Some((_, c)) = &mut p.glyph {
            *c = f(*c);
        }
        if let Some(s) = &mut p.span {
            s.lead = f(s.lead);
            s.ink = f(s.ink);
            for st in &mut s.stretches {
                st.color = f(st.color);
            }
            if let Some(c) = &mut s.cap {
                c.color = f(c.color);
            }
        }
        m
    }
}

/// How many items one row had in `[from, from + width)`, and how many failed.
#[derive(Debug, Clone, PartialEq)]
pub struct Bin {
    pub row: Arc<str>,
    pub from: Ms,
    pub width: Ms,
    pub count: u32,
    pub failures: u32,
    pub scheduled: bool,
    pub color: Rgba,
    /// Bar growth per item, base points (3 at least, 20 at most).
    pub grow: f32,
}

/// A band over a time range across a whole group (a rollback pin), or across every group.
#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub key: Arc<str>,
    /// `None`: across every group.
    pub group: Option<Arc<str>>,
    pub from: Ms,
    /// `None`: still in force, it reaches now.
    pub to: Option<Ms>,
    pub label: Arc<str>,
    pub color: Rgba,
}

/// A vertical line across every group at an instant (a release, a sprint's end). Now is the
/// engine's own line.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub key: Arc<str>,
    pub at: Ms,
    pub color: Rgba,
    /// Written beside its top (empty: none).
    pub label: Arc<str>,
}

/// A timer whose repeats the engine computes instead of loading.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    pub key: Arc<str>,
    pub row: Arc<str>,
    /// The next run.
    pub next: Ms,
    pub period: Ms,
    /// Its name on a cadence rail.
    pub name: Arc<str>,
    pub color: Rgba,
    /// What one repeat looks like.
    pub paint: Paint,
}

impl Schedule {
    /// Repeat `k` (0 is the next run).
    pub fn at(&self, k: i64) -> Ms {
        self.next + k as f64 * self.period
    }

    /// Repeat `k` as a mark.
    pub fn repeat(&self, k: i64) -> Mark {
        let t = self.at(k);
        Mark {
            id: format!("{}@{k}", self.key).into(),
            row: self.row.clone(),
            start: t,
            outcome: t,
            end: Some(t),
            scheduled: true,
            live: false,
            stands_out: false,
            steppable: true,
            snap_weight: 1.0,
            sort: self.name.clone(),
            schedule: Some(self.key.clone()),
            paint: self.paint.clone(),
        }
    }

    /// The repeat number a mark id names, if it is one of this schedule's.
    pub fn repeat_k(&self, id: &str) -> Option<i64> {
        id.strip_prefix(&*self.key)?.strip_prefix('@')?.parse().ok()
    }

    pub fn is_periodic(&self) -> bool {
        self.period > 0.0 && self.next.is_finite()
    }
}
