//! One timeline on screen: its lens's data, the view (time at the left edge, zoom, vertical
//! scroll), the selection and the playhead, and the rule for when the scene is built again.
//! Gestures and keys move the view; a move that stays inside the scene's semantic is a camera
//! move ([`Timeline::camera`]) and builds nothing.

use crate::density::{nearest_outcome, step_marks, step_outcomes};
use crate::drag::{Drag, DragRule, Drop, EDGE_PT, Edge, Via, shifted, snap_step};
use crate::geometry::{
    Chrome, MAX_SPAN_MS, MIN_SPAN_MS, Semantic, View, level_scale, scale_limits,
};
use crate::layout::GroupSpec;
use crate::lens::data::PlanError;
use crate::lens::{LensSpec, Palette};
use crate::link::Link;
use crate::mark::{Band, Bin, Line, Mark, Schedule};
use crate::motion::Motion;
use crate::scene::{Ghost, Hit, Item, ItemRef, Moved, Overlay, PARK_PT, Scene, SceneInput, Snap};
use crate::time::{Clock, DAY_MS, Ms, local_in};
use crate::tracks::TRACK_PAD;
use canvas_draw::{Camera, DisplayList, Rect};
use canvas_text::TextSystem;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// The label column's width, points.
pub const LABEL_W: f32 = 168.0;
/// One −/= press: a level (√2) per step.
const ZOOM_STEP: f64 = std::f64::consts::SQRT_2;
/// ⌥←/→: a fifth of the screen.
const PAN_STEP: f64 = 0.2;
/// How far a released playhead looks for an outcome to snap to, points.
const SNAP_PT: f64 = 12.0;
/// A drop waits this long for the host's next plan before it glides back (motion on, or
/// reduced: then it is home at once), counted from the drop's frame (the first after it).
pub const HOLD_MS: Ms = 600.0;
/// The item a drag lifted stays at its place this faint.
const LIFTED_ALPHA: f32 = 0.35;
/// A glide shorter than this (points, either axis) is no glide.
const STILL_PT: f64 = 0.5;
/// Two boxes overlapping by less than this, across or down, only touch (one bar ending where the
/// next starts): their f32 edges, summed at the view's scale, land a rounding either side of the
/// instant they share, which must not decide whether one covers the other.
const TOUCH_PT: f32 = 0.5;

/// Whether box `a` covers part of `b`: they overlap by more than [`TOUCH_PT`] both ways, so two
/// that only touch do not, at any view.
fn covers(a: &Rect, b: &Rect) -> bool {
    a.max_x().min(b.max_x()) - a.x.max(b.x) > TOUCH_PT
        && a.max_y().min(b.max_y()) - a.y.max(b.y) > TOUCH_PT
}

/// Where an item stood when the data changed (with motion on): what it glides or fades from.
#[derive(Debug, Clone)]
struct Was {
    t: Ms,
    /// Where its end stood (a bar's; a resized one's held drop moved it alone).
    t1: Option<Ms>,
    y: f32,
    mark: Mark,
    item: Item,
}

/// An item gliding (`dt`, `dy` to nothing) or fading (`alpha` from `a0` to `a1`); a leaving one
/// is drawn from its `ghost`.
#[derive(Debug, Clone)]
struct Anim {
    id: Arc<str>,
    ghost: Option<(Mark, Item)>,
    dt: Ms,
    /// Its end's glide: `dt` but for a resized bar (an edge drag's, VIT-3327).
    dt1: Ms,
    dy: f32,
    a0: f32,
    a1: f32,
    /// `None`: an input started it since the last frame, and it starts at the next
    /// ([`Timeline::set_now`]): the clock the engine holds is that last frame's.
    start: Option<Ms>,
    dur: Ms,
}

/// A zoom step gliding: the scale from `s0` to `s1` (geometrically), the time under lanes point
/// `x` from `t0` to `t1`.
#[derive(Debug, Clone, Copy)]
struct ViewAnim {
    x: f64,
    t0: Ms,
    t1: Ms,
    s0: f64,
    s1: f64,
    to: View,
    /// `None` until the frame after the key that started it ([`Anim::start`]).
    start: Option<Ms>,
    dur: Ms,
}

/// A drop waiting for the host's answer, drawn where it was let go.
#[derive(Debug, Clone)]
struct Held {
    id: Arc<str>,
    dt: Ms,
    dt1: Ms,
    dy: f32,
    /// `None` until the drop's frame, the next after it ([`Anim::start`]).
    since: Option<Ms>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// ←/→: finished outcomes, by outcome time.
    Outcome,
    /// ⇧←/→: every mark, by (start, id).
    Every,
}

pub struct Timeline {
    pub spec: LensSpec,
    pub palette: Palette,
    marks: Vec<Mark>,
    bins: Vec<Bin>,
    bands: Vec<Band>,
    /// Dependencies between items, routed again on every emission ([`crate::link`]).
    links: Vec<Link>,
    schedules: Vec<Schedule>,
    groups: Vec<GroupSpec>,
    lines: Vec<Line>,
    /// Marks with no time yet, drawn parked just after now.
    parked: Vec<Mark>,
    /// Accessible names by mark id (the item feed's; a mark without one reads its own text).
    names: HashMap<Arc<str>, Arc<str>>,
    /// The time the view may show (`None`: the lens's own limits around now).
    range: Option<(Ms, Ms)>,
    chrome: Chrome,
    clock: Clock,
    view: View,
    /// The lanes' vertical scroll, points.
    scroll: f32,
    size: (f32, f32),
    k: f32,
    now: Ms,
    selected: Option<Arc<str>>,
    playhead: Option<Ms>,
    scene: Option<Scene>,
    /// Data, selection, size or playhead changed since the scene was built.
    stale: bool,
    /// The view's scale at the last build when a bar of several colours was in it: its text's
    /// runs are placed for that scale ([`Timeline::refit`]).
    runs_at: Option<f64>,
    /// The widest span the lanes show at once ([`Timeline::set_max_span`]).
    max_span: Ms,
    motion: Motion,
    /// What a drag may change, by mark id (none: nothing is draggable).
    rules: HashMap<Arc<str>, DragRule>,
    drag: Option<Drag>,
    anims: Vec<Anim>,
    view_anim: Option<ViewAnim>,
    held: Option<Held>,
    /// The items as they stood before the data changed, while motion is on.
    before: Option<HashMap<Arc<str>, Was>>,
    /// Only what moves over the scene changed: emit the built scene again.
    restyle: bool,
}

impl Timeline {
    pub fn new(spec: LensSpec, palette: Palette, now: Ms) -> Timeline {
        let width = 1000.0;
        Timeline {
            spec,
            palette,
            marks: Vec::new(),
            bins: Vec::new(),
            bands: Vec::new(),
            links: Vec::new(),
            schedules: Vec::new(),
            groups: Vec::new(),
            lines: Vec::new(),
            parked: Vec::new(),
            names: HashMap::new(),
            range: None,
            chrome: Chrome::default(),
            clock: Clock::default(),
            // The first view: the last and the next twelve hours.
            view: View {
                t0: now - DAY_MS / 2.0,
                scale: width / DAY_MS,
                width,
            },
            scroll: 0.0,
            size: (width as f32 + LABEL_W, 400.0),
            k: 1.0,
            now,
            selected: None,
            playhead: None,
            scene: None,
            stale: true,
            runs_at: None,
            max_span: MAX_SPAN_MS,
            motion: Motion::NONE,
            rules: HashMap::new(),
            drag: None,
            anims: Vec::new(),
            view_anim: None,
            held: None,
            before: None,
            restyle: false,
        }
    }

    /// The marks to draw, any order (they are sorted by start here).
    pub fn set_marks(&mut self, mut marks: Vec<Mark>) {
        self.remember();
        marks.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        self.marks = marks;
        self.stale = true;
    }
    pub fn set_bins(&mut self, bins: Vec<Bin>) {
        self.bins = bins;
        self.stale = true;
    }
    pub fn set_bands(&mut self, bands: Vec<Band>) {
        self.bands = bands;
        self.stale = true;
    }
    /// The plan's dependencies; a link whose end is no drawn item draws nothing.
    pub fn set_links(&mut self, links: Vec<Link>) {
        self.links = links;
        self.stale = true;
    }
    pub fn set_schedules(&mut self, schedules: Vec<Schedule>) {
        self.schedules = schedules;
        self.stale = true;
    }
    pub fn set_groups(&mut self, groups: Vec<GroupSpec>) {
        self.groups = groups;
        self.stale = true;
    }
    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.stale = true;
    }
    /// Vertical lines across every group (a release, a sprint's end).
    pub fn set_lines(&mut self, lines: Vec<Line>) {
        self.lines = lines;
        self.stale = true;
    }
    /// Marks with no time yet: each is drawn just after now, on its own track of its row.
    pub fn set_parked(&mut self, parked: Vec<Mark>) {
        self.remember();
        self.parked = parked;
        self.stale = true;
    }
    /// Accessible names by mark id, for the item feed ([`Timeline::feed`]).
    pub fn set_names(&mut self, names: HashMap<Arc<str>, Arc<str>>) {
        self.names = names;
    }
    /// The time the view may show: pan and zoom stay inside `[from, to]` (`None`: the lens's
    /// limits around now). Refused unless both are finite and `from < to`.
    pub fn set_range(&mut self, range: Option<(Ms, Ms)>) -> Result<(), PlanError> {
        if let Some((from, to)) = range
            && !(from.is_finite() && to.is_finite() && from < to)
        {
            return Err(PlanError::Range { from, to });
        }
        self.range = range;
        self.clamp();
        self.stale = true;
        Ok(())
    }
    /// The label column's width, the axis strip and the future: the lanes keep the time at
    /// their centre.
    pub fn set_chrome(&mut self, chrome: Chrome) {
        self.chrome = chrome;
        let (w, h) = self.size;
        self.resize(w, h);
    }
    /// The zone and the words the axis and the labels read.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
        self.stale = true;
    }

    pub fn chrome(&self) -> Chrome {
        self.chrome
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn marks(&self) -> &[Mark] {
        &self.marks
    }

    pub fn parked(&self) -> &[Mark] {
        &self.parked
    }

    /// The surface is `w` × `h` points.
    pub fn resize(&mut self, w: f32, h: f32) {
        let lanes = f64::from((w - self.chrome.label_w).max(1.0));
        // Keep the time at the lanes' centre where it was.
        let centre = self.view.t_of(self.view.width / 2.0);
        self.view.width = lanes;
        self.view.t0 = centre - lanes / 2.0 / self.view.scale;
        self.size = (w, h);
        self.clamp();
        self.stale = true;
    }

    /// The host's clock moved on: what moves ([`Timeline::set_motion`]) moves with it.
    pub fn set_now(&mut self, now: Ms) {
        self.now = now;
        self.advance();
    }

    /// The widest span the lanes show at once, ms: [`MAX_SPAN_MS`] (90 days) unless a host
    /// plans further out (a roadmap over quarters). At least [`MIN_SPAN_MS`]; a value that is
    /// not finite keeps the default.
    pub fn set_max_span(&mut self, span: Ms) {
        self.max_span = if span.is_finite() {
            span.max(MIN_SPAN_MS)
        } else {
            MAX_SPAN_MS
        };
        self.clamp();
        self.stale = true;
    }

    pub fn max_span(&self) -> Ms {
        self.max_span
    }

    /// How the timeline moves ([`Motion`]); the default animates nothing. What moves now
    /// finishes where it was going.
    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
        if motion.glide() <= 0.0 && motion.fade() <= 0.0 {
            self.finish_motion();
        }
    }

    pub fn motion(&self) -> Motion {
        self.motion
    }

    /// Something glides or fades, or a drop waits for the host: the host draws every frame
    /// until it stops ([`Timeline::next_build_in`] answers 0 meanwhile).
    pub fn animating(&self) -> bool {
        !self.anims.is_empty() || self.view_anim.is_some() || self.held.is_some()
    }

    /// Every move and fade at its end, now.
    fn finish_motion(&mut self) {
        if let Some(a) = self.view_anim.take() {
            self.view = a.to;
            self.clamp();
        }
        if !self.anims.is_empty() || self.held.is_some() {
            self.anims.clear();
            self.held = None;
            self.restyle = true;
        }
        self.before = None;
    }

    /// Move what moves to where it stands at `now`, and end what has arrived. What an input
    /// started since the last frame starts now: the clock it read was that frame's, and a move
    /// rests between keys (a pointer before its release), so from there it would have run out.
    fn advance(&mut self) {
        let now = self.now;
        if let Some(a) = self.view_anim.as_mut() {
            a.start.get_or_insert(now);
        }
        for a in &mut self.anims {
            a.start.get_or_insert(now);
        }
        if let Some(h) = self.held.as_mut() {
            h.since.get_or_insert(now);
        }
        if let Some(a) = self.view_anim {
            let start = a.start.unwrap_or(now);
            let p = ((now - start) / a.dur).clamp(0.0, 1.0);
            if p >= 1.0 || now < start {
                self.view = a.to;
                self.view_anim = None;
            } else {
                let e = self.motion.ease.at(p);
                let s = (a.s0.ln() + (a.s1.ln() - a.s0.ln()) * e).exp();
                let t = a.t0 + (a.t1 - a.t0) * e;
                self.view.scale = s;
                self.view.t0 = t - a.x / s;
            }
            self.clamp();
        }
        let before = self.anims.len();
        self.anims
            .retain(|a| a.start.is_some_and(|s| now >= s && now - s < a.dur));
        if self.anims.len() != before || !self.anims.is_empty() {
            self.restyle = true;
        }
        if let Some(h) = &self.held
            && h.since.is_some_and(|s| now - s >= HOLD_MS || now < s)
        {
            // The host did not answer with a plan: the item glides back to its place.
            let h = self.held.take().expect("checked");
            self.glide_back(h.id, (h.dt, h.dt1), h.dy, Some(now));
        }
    }

    /// Item `id`, drawn `dt` and `dy` away from its place (its end `dt1`), glides back to it (or is
    /// there at once without motion), from `start` (`None`: an input's, from the next frame).
    fn glide_back(&mut self, id: Arc<str>, (dt, dt1): (Ms, Ms), dy: f32, start: Option<Ms>) {
        self.restyle = true;
        let glide = self.motion.glide();
        let still = |d: Ms| (d * self.view.scale).abs() < STILL_PT;
        if glide <= 0.0 || still(dt) && still(dt1) && f64::from(dy.abs()) < STILL_PT {
            return;
        }
        self.anims.retain(|a| a.id != id || a.ghost.is_some());
        self.anims.push(Anim {
            id,
            ghost: None,
            dt,
            dt1,
            dy,
            a0: 1.0,
            a1: 1.0,
            start,
            dur: glide,
        });
    }

    /// Where item `id` is drawn now, off its place: (`dt`, its end's `dt1`, `dy`) and its alpha.
    fn offset_of(&self, id: &str) -> (Ms, Ms, f32, f32) {
        if let Some(h) = self.held.as_ref().filter(|h| &*h.id == id) {
            return (h.dt, h.dt1, h.dy, 1.0);
        }
        match self
            .anims
            .iter()
            .find(|a| &*a.id == id && a.ghost.is_none())
        {
            Some(a) => {
                let e = self.eased(a);
                (
                    a.dt * (1.0 - e),
                    a.dt1 * (1.0 - e),
                    a.dy * (1.0 - e) as f32,
                    a.a0 + (a.a1 - a.a0) * e as f32,
                )
            }
            None => (0.0, 0.0, 0.0, 1.0),
        }
    }

    /// How far `a` has eased: nothing yet until its first frame.
    fn eased(&self, a: &Anim) -> f64 {
        a.start.map_or(0.0, |s| {
            self.motion
                .ease
                .at(((self.now - s) / a.dur).clamp(0.0, 1.0))
        })
    }

    /// The data is about to change: with motion on, note where each drawn item stands (a drop
    /// held for the host's answer stands where it was let go), so the next build glides it from
    /// there.
    fn remember(&mut self) {
        if self.motion.glide() <= 0.0 && self.motion.fade() <= 0.0 {
            // Nothing glides: the plan answers a drop held under reduced motion, which stands at
            // the plan's place at once.
            self.held = None;
            return;
        }
        if self.before.is_some() {
            return;
        }
        let Some(s) = &self.scene else {
            return;
        };
        let mut was = HashMap::with_capacity(s.items.len());
        for it in &s.items {
            let ItemRef::Mark(mi) = it.what else {
                continue;
            };
            let m = &s.marks[mi];
            let (dt, dt1, dy, _) = self.offset_of(&m.id);
            was.insert(
                m.id.clone(),
                Was {
                    t: it.t + dt,
                    t1: it.t1.map(|t| t + dt1),
                    y: it.y + dy,
                    mark: m.clone(),
                    item: *it,
                },
            );
        }
        self.before = Some(was);
        self.held = None;
    }

    /// After a build on new data: what moved glides from where it was, what came fades in, what
    /// left fades out where it stood. What already moves goes on on its own clock where the new
    /// data leaves its place as it was, and what left before goes on fading.
    fn diff(&mut self, was: HashMap<Arc<str>, Was>) {
        let (glide, fade) = (self.motion.glide(), self.motion.fade());
        let Some(s) = &self.scene else {
            return;
        };
        let now = self.now;
        let mut anims = Vec::new();
        let mut seen = std::collections::HashSet::with_capacity(s.items.len());
        for it in &s.items {
            let ItemRef::Mark(mi) = it.what else {
                continue;
            };
            let id = &s.marks[mi].id;
            seen.insert(id.clone());
            match was.get(id) {
                Some(w) => {
                    let near = |a: Ms, b: Ms| ((a - b) * self.view.scale).abs() < STILL_PT;
                    let stays = near(w.item.t, it.t)
                        && near(w.item.t1.unwrap_or(w.item.t), it.t1.unwrap_or(it.t))
                        && f64::from((w.item.y - it.y).abs()) < STILL_PT;
                    if let Some(a) = self
                        .anims
                        .iter()
                        .find(|a| a.id == *id && a.ghost.is_none())
                        .filter(|_| stays)
                    {
                        anims.push(a.clone());
                        continue;
                    }
                    let (dt, dy) = (w.t - it.t, w.y - it.y);
                    // A resized bar glides each end from where it was drawn.
                    let dt1 = match (w.t1, it.t1) {
                        (Some(a), Some(b)) => a - b,
                        _ => dt,
                    };
                    if glide > 0.0
                        && (!near(dt, 0.0) || !near(dt1, 0.0) || f64::from(dy.abs()) >= STILL_PT)
                    {
                        anims.push(Anim {
                            id: id.clone(),
                            ghost: None,
                            dt,
                            dt1,
                            dy,
                            a0: 1.0,
                            a1: 1.0,
                            start: Some(now),
                            dur: glide,
                        });
                    }
                }
                None if fade > 0.0 => anims.push(Anim {
                    id: id.clone(),
                    ghost: None,
                    dt: 0.0,
                    dt1: 0.0,
                    dy: 0.0,
                    a0: 0.0,
                    a1: 1.0,
                    start: Some(now),
                    dur: fade,
                }),
                None => {}
            }
        }
        if fade > 0.0 {
            for (id, w) in was {
                if !seen.contains(&id) {
                    anims.push(Anim {
                        id,
                        ghost: Some((w.mark, w.item)),
                        dt: w.t - w.item.t,
                        dt1: match (w.t1, w.item.t1) {
                            (Some(a), Some(b)) => a - b,
                            _ => w.t - w.item.t,
                        },
                        dy: w.y - w.item.y,
                        a0: 1.0,
                        a1: 0.0,
                        start: Some(now),
                        dur: fade,
                    });
                }
            }
        }
        anims.extend(
            self.anims
                .iter()
                .filter(|a| a.ghost.is_some() && !seen.contains(&a.id))
                .cloned(),
        );
        self.anims = anims;
    }

    /// What moves over the built scene at this instant.
    fn overlay(&self) -> Overlay {
        let mut o = Overlay::default();
        let Some(s) = &self.scene else {
            return o;
        };
        if !self.animating() && self.drag.is_none() {
            return o;
        }
        // One pass over the items, not one per moving item: a plan that shifts every lane (a
        // lane added on top) glides every item at once.
        let at: HashMap<&str, usize> = s
            .items
            .iter()
            .enumerate()
            .filter_map(|(ii, it)| match it.what {
                ItemRef::Mark(mi) => Some((&*s.marks[mi].id, ii)),
                _ => None,
            })
            .collect();
        let index = |id: &str| at.get(id).copied();
        for a in &self.anims {
            let e = self.eased(a);
            let (dt, dt1, dy) = (a.dt * (1.0 - e), a.dt1 * (1.0 - e), a.dy * (1.0 - e) as f32);
            let alpha = a.a0 + (a.a1 - a.a0) * e as f32;
            match &a.ghost {
                Some((mark, item)) => o.ghosts.push(Ghost {
                    mark: mark.clone(),
                    item: *item,
                    dt,
                    dt1,
                    dy,
                    alpha,
                    lifted: false,
                }),
                None => o.moved.extend(index(&a.id).map(|item| Moved {
                    item,
                    dt,
                    dt1,
                    dy,
                    alpha,
                })),
            }
        }
        if let Some(h) = &self.held {
            o.moved.retain(|m| index(&h.id) != Some(m.item));
            o.moved.extend(index(&h.id).map(|item| Moved {
                item,
                dt: h.dt,
                dt1: h.dt1,
                dy: h.dy,
                alpha: 1.0,
            }));
        }
        if let Some(d) = &self.drag
            && let Some(ii) = index(&d.id)
        {
            o.moved.retain(|m| m.item != ii);
            o.moved.push(Moved {
                item: ii,
                dt: 0.0,
                dt1: 0.0,
                dy: 0.0,
                alpha: LIFTED_ALPHA,
            });
            let it = s.items[ii];
            let (ds, de) = d.deltas();
            if let ItemRef::Mark(mi) = it.what {
                o.ghosts.push(Ghost {
                    mark: s.marks[mi].clone(),
                    item: it,
                    dt: ds,
                    dt1: de,
                    dy: self.drag_dy(d),
                    alpha: 1.0,
                    lifted: true,
                });
            }
            o.target =
                d.to.as_ref()
                    .and_then(|to| s.layout.groups.iter().position(|g| g.key == *to));
            // Where it would land, dashed with its dates, once it moved somewhere that takes it
            // (vitrinka's Roadmap, VIT-3323): the keys' landing place, the pointer's too.
            let moved = d.shift != 0.0 || d.to.as_ref().is_some_and(|to| *to != d.from);
            if let ItemRef::Mark(mi) = it.what
                && moved
                && d.to.is_some()
            {
                let m = &s.marks[mi];
                let words = &self.clock.words;
                let day = |t: Ms| words.date(&words.tick_day, &local_in(t, &self.clock.zone));
                // An edge drag (VIT-3327) outlines the resized span: its start or its end moved.
                let label = match m.end.filter(|&e| m.paint.span.is_some() && e > m.start) {
                    Some(end) => format!("{} → {}", day(m.start + ds), day(end + de)),
                    None => day(m.start + ds),
                };
                // The keys' landing track; where every track of another lane is taken that
                // reads as none (0), and the outline still stands in the lane that takes it. An
                // edge drag keeps its place.
                let mut dy = if d.edge.is_some() {
                    0.0
                } else {
                    self.key_copy_dy(s, d)
                };
                if dy == 0.0
                    && let Some(to) = d.to.as_ref().filter(|to| **to != d.from)
                    && let Some(&ri) = s.layout.by_key.get(to)
                {
                    dy = s.layout.rows[ri].y - it.y;
                }
                o.snap = Some(Snap {
                    item: ii,
                    dt: ds,
                    dt1: de,
                    dy,
                    label,
                });
            }
        }
        // By item, one each: emission looks each scene item up by binary search.
        o.moved.sort_by_key(|m| m.item);
        o.moved.dedup_by_key(|m| m.item);
        o
    }

    pub fn now(&self) -> Ms {
        self.now
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    /// What a host loads: the visible span plus one span either side.
    pub fn wanted(&self) -> (Ms, Ms) {
        let s = Semantic::of(&self.view, &self.spec.zoom);
        (s.from, s.to)
    }

    /// The bin width the server is asked for at this zoom (`None`: marks).
    pub fn bucket(&self) -> Option<Ms> {
        crate::geometry::bucket_for(&self.view, &self.spec.zoom)
    }

    fn content_height(&self) -> f32 {
        self.scene
            .as_ref()
            .map_or(self.chrome.axis_h(), |s| s.layout.height)
    }

    fn clamp(&mut self) {
        let (_, mut hi) = scale_limits(self.view.width);
        let mut lo = self.view.width / self.max_span;
        if let Some((from, to)) = self.range {
            // The whole range across the lanes is as far out as the view goes; a range shorter
            // than the closest zoom is shown whole, never with time outside it.
            let whole = self.view.width / (to - from);
            hi = hi.max(whole);
            lo = lo.max(whole);
        }
        self.view.scale = self.view.scale.clamp(lo, hi);
        let (earliest, latest) = match self.range {
            Some((from, to)) => (from, to - self.view.span()),
            None => (
                self.now - MAX_SPAN_MS * 4.0,
                self.now + self.spec.future.max(0.0) - self.view.span() * 0.5,
            ),
        };
        self.view.t0 = self.view.t0.clamp(earliest, latest.max(earliest));
        let max_scroll = (self.content_height() - self.size.1).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
    }

    /// Two fingers moved the content by (`dx`, `dy`) points (momentum included: the system
    /// sends its own momentum events).
    pub fn scroll_by(&mut self, dx: f64, dy: f32) {
        self.view_anim = None;
        self.view.t0 -= dx / self.view.scale;
        self.scroll -= dy;
        self.clamp();
    }

    /// A pinch (or −/=) by `factor` around lanes point `x` (`None`: the lanes' centre).
    pub fn zoom_by(&mut self, factor: f64, x: Option<f64>) {
        self.view_anim = None;
        self.zoom_view(factor, x);
    }

    fn zoom_view(&mut self, factor: f64, x: Option<f64>) {
        let x = x.unwrap_or(self.view.width / 2.0);
        let t = self.view.t_of(x);
        self.view.scale *= factor;
        self.clamp();
        self.view.t0 = t - x / self.view.scale;
        self.clamp();
    }

    /// −/=: one level out (`dir` < 0) or in; with motion on it glides there from the next frame
    /// (a step pressed while one glides goes on from where that one was going).
    pub fn zoom_step(&mut self, dir: i32) {
        let f = if dir > 0 { ZOOM_STEP } else { 1.0 / ZOOM_STEP };
        let anchor = self
            .selected_mark()
            .map(|m| self.view.x_of(m.outcome))
            .filter(|x| (0.0..=self.view.width).contains(x));
        let glide = self.motion.glide();
        if glide <= 0.0 {
            self.zoom_by(f, anchor);
            return;
        }
        let shown = self.view;
        if let Some(a) = self.view_anim.take() {
            self.view = a.to;
        }
        self.zoom_view(f, anchor);
        let to = self.view;
        self.view = shown;
        if to == shown {
            return;
        }
        let x = anchor.unwrap_or(shown.width / 2.0);
        self.view_anim = Some(ViewAnim {
            x,
            t0: shown.t_of(x),
            t1: to.t_of(x),
            s0: shown.scale,
            s1: to.scale,
            to,
            start: None,
            dur: glide,
        });
    }

    /// ⌥←/→: a fifth of the screen.
    pub fn pan_step(&mut self, dir: i32) {
        self.view_anim = None;
        self.view.t0 += f64::from(dir.signum()) * self.view.span() * PAN_STEP;
        self.clamp();
    }

    /// N: now at the lanes' right third, the playhead released.
    pub fn go_now(&mut self) {
        self.view_anim = None;
        self.view.t0 = self.now - self.view.span() * 2.0 / 3.0;
        self.playhead = None;
        self.clamp();
        self.stale = true;
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The selected mark as the keys see it ([`Timeline::key_marks`]): a parked one at its place.
    fn selected_mark(&self) -> Option<Mark> {
        self.key_mark(self.selected.as_deref()?)
    }

    /// The marks the keys walk, sorted by start then id: the loaded marks, and every parked
    /// mark ([`Timeline::set_parked`]) at its parked place just after now, where the built scene
    /// draws it (live, so never a finished outcome), unless no view inside the range can show it.
    /// With nothing parked, the loaded marks themselves.
    pub fn key_marks(&self) -> Cow<'_, [Mark]> {
        if self.parked.is_empty() {
            return Cow::Borrowed(&self.marks);
        }
        let mut all = self.marks.clone();
        all.extend(self.parked.iter().filter_map(|m| self.parked_at(m)));
        all.sort_by(|a, b| a.start.total_cmp(&b.start).then_with(|| a.id.cmp(&b.id)));
        Cow::Owned(all)
    }

    /// Mark `id` as the keys see it ([`Timeline::key_marks`]).
    fn key_mark(&self, id: &str) -> Option<Mark> {
        match self.marks.iter().find(|m| &*m.id == id) {
            Some(m) => Some(m.clone()),
            None => self
                .parked
                .iter()
                .find(|m| &*m.id == id)
                .and_then(|m| self.parked_at(m)),
        }
    }

    /// Parked mark `m` at its place just after now, as the keys see it: where the built scene
    /// drew it (its centre, [`PARK_PT`] and half its width after now at the scene's scale), else
    /// (before the first build, or parked since) where the next build will draw it. Live,
    /// so never a finished outcome. `None` when no view inside the range can show it: the scene
    /// draws it just after now wherever now is, and a range that leaves now out keeps the view
    /// away from it (a dot whose text beside it reaches into the range still shows).
    fn parked_at(&self, m: &Mark) -> Option<Mark> {
        // The scene's parked marks are its live points: a scene built before this mark was
        // parked holds it dated (a plan's dated point is never live, a bar has a span) or not
        // at all.
        let placed = self.scene.as_ref().and_then(|s| {
            let mi = s
                .marks
                .iter()
                .rposition(|p| p.id == m.id && p.live && p.paint.span.is_none())?;
            Some((s, mi))
        });
        let (t, shows) = match placed {
            Some((s, mi)) => {
                // Its drawn box (dot and text) as times at this zoom; a mark of a lane the scene
                // lays out no row for is not drawn at all.
                let ii = s.items.iter().position(|it| it.what == ItemRef::Mark(mi))?;
                let r = s.rect_of(ii, &self.view);
                let (a, b) = (
                    self.view.t_of(f64::from(r.x)),
                    self.view.t_of(f64::from(r.x + r.w)),
                );
                let shows = self.range.is_none_or(|(from, to)| b > from && a < to);
                (s.marks[mi].start, shows)
            }
            None => {
                // Where the next build draws it: the scene's own place at the view's zoom level.
                let scale = level_scale(Semantic::of(&self.view, &self.spec.zoom).level);
                let t = self.now + f64::from(PARK_PT + m.paint.w * self.k / 2.0) / scale;
                (
                    t,
                    self.range.is_none_or(|(from, to)| (from..=to).contains(&t)),
                )
            }
        };
        if !shows {
            return None;
        }
        let mut m = m.clone();
        (m.start, m.outcome, m.end, m.live) = (t, t, Some(t), true);
        Some(m)
    }

    /// Show `[from, to]` across the lanes (within the range and the zoom limits).
    pub fn show(&mut self, from: Ms, to: Ms) {
        if !(from.is_finite() && to.is_finite() && to > from) {
            return;
        }
        self.view_anim = None;
        self.view.scale = self.view.width / (to - from);
        self.clamp();
        self.view.t0 = (from + to) / 2.0 - self.view.span() / 2.0;
        self.clamp();
        // A jump, not a gesture: build for where it lands.
        self.stale = true;
    }

    /// Select a mark by id (`None` clears it); the view follows it into sight, a parked one
    /// ([`Timeline::set_parked`]) at its place just after now too.
    pub fn select(&mut self, id: Option<&str>) {
        self.selected = id.map(Arc::from);
        if let Some(m) = self.selected_mark() {
            let (x0, x1) = (self.view.x_of(m.start), self.view.x_of(m.outcome));
            if x1 < 0.0 || x0 > self.view.width {
                self.view.t0 = m.outcome - self.view.span() / 2.0;
                self.clamp();
            }
        }
        self.stale = true;
    }

    /// ←/→ (`Step::Outcome`) or ⇧←/→ (`Step::Every`): select the next mark that way and put the
    /// playhead on its outcome. Returns its id. A parked mark takes part at its parked place
    /// just after now ([`Timeline::key_marks`]); it is never a finished outcome.
    pub fn step(&mut self, how: Step, dir: i32) -> Option<Arc<str>> {
        let current = self.selected_mark();
        let id = current.as_ref().map_or("", |m| &*m.id).to_string();
        let next = match how {
            Step::Outcome => {
                let t = current
                    .as_ref()
                    .map_or_else(|| self.playhead.unwrap_or(self.now), |m| m.outcome);
                step_outcomes(&self.marks, self.now, t, &id, dir).map(|i| self.marks[i].clone())
            }
            Step::Every => {
                let t = current
                    .as_ref()
                    .map_or_else(|| self.playhead.unwrap_or(self.now), |m| m.start);
                let until = self.now + self.spec.future;
                step_marks(&self.key_marks(), &self.schedules, until, t, &id, dir)
            }
        }?;
        self.playhead = Some(next.outcome.min(self.now));
        self.select(Some(&next.id));
        Some(next.id)
    }

    /// The playhead dragged to lanes point `x`; on `release` it snaps to the nearest finished
    /// outcome near it.
    pub fn drag_playhead(&mut self, x: f64, release: bool) -> Ms {
        let mut t = self.view.t_of(x).min(self.now);
        if release
            && let Some(o) = nearest_outcome(
                &self.marks,
                t,
                SNAP_PT / self.view.scale,
                self.now,
                self.spec.fold.reach,
            )
        {
            t = o;
        }
        self.playhead = Some(t);
        self.stale = true;
        t
    }

    pub fn playhead(&self) -> Option<Ms> {
        self.playhead
    }

    pub fn release_playhead(&mut self) {
        self.playhead = None;
        self.stale = true;
    }

    /// ↑/↓: select the item nearest in time (to the start of item `from` when given, a host's
    /// focused one, else the selection's, else the playhead, else now) on the next row up
    /// (`dir` < 0) or down that holds one, and put the playhead on its outcome as ←/→ do. Rows
    /// run top to bottom as laid out; with neither ↓ starts at the first row and ↑ at the last.
    /// Returns its id; with nothing that way, `None` and the selection stays as it was. A parked
    /// mark counts at its parked place ([`Timeline::key_marks`]), so a lane of parked marks is a
    /// row like any other.
    pub fn step_lane(&mut self, dir: i32, from: Option<&str>) -> Option<Arc<str>> {
        let s = self.scene.as_ref()?;
        let rows: Vec<Arc<str>> = s.layout.rows.iter().map(|r| r.key.clone()).collect();
        // Parked marks are rows' items too, at their place just after now.
        let keyed = self.key_marks();
        let find = |id: &str| keyed.iter().find(|m| &*m.id == id);
        let current = from
            .and_then(find)
            .or_else(|| self.selected.as_deref().and_then(find));
        let t = current
            .map(|m| m.start)
            .unwrap_or_else(|| self.playhead.unwrap_or(self.now));
        let order: Vec<usize> = match current.and_then(|m| rows.iter().position(|r| *r == m.row)) {
            Some(i) if dir < 0 => (0..i).rev().collect(),
            Some(i) => (i + 1..rows.len()).collect(),
            None if dir < 0 => (0..rows.len()).rev().collect(),
            None => (0..rows.len()).collect(),
        };
        let next = order.into_iter().find_map(|ri| {
            let row = &rows[ri];
            keyed
                .iter()
                .filter(|m| m.row == *row)
                .min_by(|a, b| {
                    let d = |m: &Mark| {
                        if t < m.start {
                            m.start - t
                        } else if t > m.outcome {
                            t - m.outcome
                        } else {
                            0.0
                        }
                    };
                    d(a).total_cmp(&d(b)).then_with(|| a.id.cmp(&b.id))
                })
                .cloned()
        })?;
        drop(keyed);
        self.playhead = Some(next.outcome.min(self.now));
        self.select(Some(&next.id));
        Some(next.id)
    }

    // ---- Dragging ----------------------------------------------------------------------------

    /// What a drag may change of each item, by mark id (a plan sets it). An item without a rule
    /// never moves. A drag whose item lost its rule, or that the data moved meanwhile (another
    /// lane, another start), is cancelled: its drop would name where the item no longer is. So is
    /// a drag by keys whose target lane went, or which the item's rule no longer takes; a
    /// pointer's has no target until it moves again (a release there cancels).
    pub fn set_drag_rules(&mut self, rules: HashMap<Arc<str>, DragRule>) {
        self.rules = rules;
        let Some(d) = &self.drag else {
            return;
        };
        let moved = match self.marks.iter().find(|m| m.id == d.id) {
            // An edge drag's other end too (VIT-3327).
            Some(m) => {
                m.row != d.from || m.start != d.start || (d.edge.is_some() && m.end != d.end)
            }
            // A parked mark's start is placed at build: only its lane is its data's.
            None => self
                .parked
                .iter()
                .find(|m| m.id == d.id)
                .is_none_or(|m| m.row != d.from),
        };
        let rule = self.rules.get(&d.id).filter(|r| r.axes == d.axes);
        let lost = d.to.as_ref().is_some_and(|to| {
            *to != d.from
                && (!self.groups.iter().any(|g| g.key == *to)
                    || rule.is_some_and(|r| !r.accepts(&d.from, to)))
        });
        let by_keys = d.grab.is_none();
        if moved || rule.is_none() || (lost && by_keys) {
            self.drag_cancel();
        } else if lost && let Some(d) = self.drag.as_mut() {
            d.to = None;
            self.restyle = true;
        }
    }

    pub fn drag_rule(&self, id: &str) -> Option<&DragRule> {
        self.rules.get(id)
    }

    /// The draggable item under view point (`x`, `y`), if any: where a press may start a drag
    /// rather than a pan.
    pub fn draggable_at(&self, x: f32, y: f32) -> Option<Arc<str>> {
        self.grip_at(x, y).map(|(id, _)| id)
    }

    /// The draggable item under view point (`x`, `y`) and the end of it a press there grips
    /// (VIT-3327): within [`EDGE_PT`] of a bar's start or end as drawn (its box, wherever the
    /// view cuts it), when its rule moves it in time, it has an end (not open) and it is drawn at
    /// least three grips wide; else `None`, the whole item.
    pub fn grip_at(&self, x: f32, y: f32) -> Option<(Arc<str>, Option<Edge>)> {
        let h = self.hover(x, y)?;
        let rule = self.rules.get(&h.id)?;
        let edge = (|| {
            if !rule.axes.time() {
                return None;
            }
            let s = self.scene.as_ref()?;
            let m = s.marks.iter().find(|m| m.id == h.id)?;
            m.end
                .filter(|&e| m.paint.span.is_some() && !m.live && e > m.start)?;
            let (x0, x1) = (h.rect.x, h.rect.max_x());
            if x1 - x0 < 3.0 * EDGE_PT {
                return None;
            }
            if (x - x0).abs() <= EDGE_PT {
                Some(Edge::Start)
            } else if (x - x1).abs() <= EDGE_PT {
                Some(Edge::End)
            } else {
                None
            }
        })();
        Some((h.id, edge))
    }

    /// Lift item `id`: by a pointer pressed at view point `at` (once it moved past the host's
    /// threshold), or by the keys (`None`). False (nothing lifted) when the item has no rule or
    /// is not drawn. A drag never selects.
    pub fn drag_start(&mut self, id: &str, at: Option<(f32, f32)>) -> bool {
        self.drag_start_edge(id, at, None)
    }

    /// [`Timeline::drag_start`], a pointer gripping `edge` of the bar ([`Timeline::grip_at`]):
    /// the drag moves that end alone, in time. An edge the item cannot take (no time rule, no
    /// end, a point, a key drag) lifts it whole.
    pub fn drag_start_edge(
        &mut self,
        id: &str,
        at: Option<(f32, f32)>,
        edge: Option<Edge>,
    ) -> bool {
        let Some(rule) = self.rules.get(id) else {
            return false;
        };
        let axes = rule.axes;
        let Some(s) = &self.scene else {
            return false;
        };
        let Some(m) = s.marks.iter().find(|m| &*m.id == id) else {
            return false;
        };
        let (from, start) = (m.row.clone(), m.start);
        let end = m
            .end
            .filter(|&e| m.paint.span.is_some() && !m.live && e > start);
        let edge = edge.filter(|_| axes.time() && at.is_some() && end.is_some());
        // What moved this item a moment ago stops where it is: the drag takes it from its place.
        self.anims.retain(|a| &*a.id != id || a.ghost.is_some());
        if self.held.as_ref().is_some_and(|h| &*h.id == id) {
            self.held = None;
        }
        self.drag = Some(Drag {
            id: m.id.clone(),
            to: Some(from.clone()),
            from,
            shift: 0.0,
            via: if at.is_some() { Via::Pointer } else { Via::Key },
            axes,
            start,
            end,
            edge,
            grab: at.map(|p| (p, p)),
        });
        self.restyle = true;
        true
    }

    /// The drag in flight.
    pub fn dragging(&self) -> Option<&Drag> {
        self.drag.as_ref()
    }

    /// A pointer drag moved to view point (`x`, `y`): the lane under it becomes the target when
    /// it takes the item (outside the lanes, or over a lane that does not, there is none), and
    /// the item moves in time by whole steps ([`snap_step`]) when its rule allows. A lane is
    /// under any point of its whole box (the feed's [`LaneBox`]); two lanes share their edge. An edge
    /// drag (VIT-3327) moves its end alone, keeps its lane (outside the lanes there is none: a
    /// release cancels) and keeps its bar at least [`crate::drag::MIN_SPAN`] long.
    pub fn drag_to(&mut self, x: f32, y: f32) {
        let inside = x <= self.size.0 && y <= self.size.1;
        let over = self
            .lanes_point(x, y)
            .filter(|_| inside)
            .and_then(|(_, py)| self.lane_at(py));
        let (scale, zone) = (self.view.scale, self.clock.zone.clone());
        let Some(d) = self.drag.as_mut() else {
            return;
        };
        let Some((x0, _)) = d.grab.map(|(p, _)| p) else {
            return;
        };
        if let Some((p, _)) = d.grab {
            d.grab = Some((p, (x, y)));
        }
        let rule = self.rules.get(&d.id);
        let day = rule.is_some_and(|r| r.day);
        d.to = match over {
            Some(lane) if d.axes.lane() && d.edge.is_none() => rule
                .is_some_and(|r| r.accepts(&d.from, &lane))
                .then_some(lane),
            Some(_) => Some(d.from.clone()),
            None => None,
        };
        if d.axes.time() {
            // A rule that plans in days moves by whole days at any zoom.
            let step = if day { DAY_MS } else { snap_step(scale) };
            let n = (f64::from(x - x0) / scale / step).round();
            let from = match d.edge {
                Some(Edge::End) => d.end.unwrap_or(d.start),
                _ => d.start,
            };
            d.shift = d.clamp_shift(shifted(from, n, step, &zone) - from);
        }
        self.restyle = true;
    }

    /// The lane whose box holds content y `py`: its whole box as the feed and the web's
    /// `layout()` report it (a plan's lane is a group of one row, whose band stops short of the
    /// box), two lanes sharing their edge (the lower one's); in a group of several rows, the row
    /// whose band holds `py`, else the nearest.
    fn lane_at(&self, py: f32) -> Option<Arc<str>> {
        let l = &self.scene.as_ref()?.layout;
        let g = l.groups.iter().find(|g| py >= g.top && py < g.top + g.h)?;
        let rows = l.rows.get(g.rows.clone())?;
        rows.iter()
            .find(|r| py >= r.top && py < r.bottom)
            .or_else(|| {
                rows.iter()
                    .min_by(|a, b| (a.y - py).abs().total_cmp(&(b.y - py).abs()))
            })
            .map(|r| r.key.clone())
    }

    /// The keys: the target one lane up (`dir` < 0) or down among the lanes that take the item,
    /// skipping those that do not; it stays at the last one. Returns the target.
    pub fn drag_lane(&mut self, dir: i32) -> Option<Arc<str>> {
        let d = self.drag.as_ref()?;
        if !d.axes.lane() {
            return d.to.clone();
        }
        let s = self.scene.as_ref()?;
        let rule = self.rules.get(&d.id)?;
        let lanes: Vec<&Arc<str>> = s.layout.groups.iter().map(|g| &g.key).collect();
        let at = d.to.as_ref().unwrap_or(&d.from);
        let i = lanes.iter().position(|l| *l == at)?;
        let next = if dir < 0 {
            lanes[..i].iter().rev().find(|l| rule.accepts(&d.from, l))
        } else {
            lanes[i + 1..].iter().find(|l| rule.accepts(&d.from, l))
        };
        let to = next.map_or_else(|| at.clone(), |l| (*l).clone());
        let d = self.drag.as_mut()?;
        d.to = Some(to.clone());
        self.restyle = true;
        Some(to)
    }

    /// The keys: the item a day later (`dir` > 0) or earlier, its wall-clock time kept, when its
    /// rule allows time. Returns its new start.
    pub fn drag_time(&mut self, dir: i32) -> Option<Ms> {
        let zone = self.clock.zone.clone();
        let d = self.drag.as_mut()?;
        if !d.axes.time() {
            return None;
        }
        let at = shifted(d.start + d.shift, f64::from(dir.signum()), DAY_MS, &zone);
        d.shift = at - d.start;
        self.restyle = true;
        Some(at)
    }

    /// Let go: the drop the host decides on, or `None` (no lane takes it there, or nothing
    /// changed), in which case the item returns. With motion on a drop is drawn where it was let
    /// go until the host's next plan (then it settles from there) or [`HOLD_MS`] from the drop's
    /// frame (then it glides back); under reduced motion it is held too, still, and stands at the
    /// plan's place, or home, at once. With no motion it returns at once.
    pub fn drag_end(&mut self) -> Option<Drop> {
        let d = self.drag.take()?;
        self.restyle = true;
        let dy = self.drag_dy(&d);
        let moved = d.to.as_ref().is_some_and(|to| *to != d.from) || d.shift != 0.0;
        let (ds, de) = d.deltas();
        let Some(to) = d.to.clone().filter(|_| moved) else {
            self.glide_back(d.id, (ds, de), dy, None);
            return None;
        };
        if self.motion.glide() > 0.0 || self.motion.reduced {
            self.held = Some(Held {
                id: d.id.clone(),
                dt: ds,
                dt1: de,
                dy,
                since: None,
            });
        }
        let time = d.axes.time();
        Some(Drop {
            at: time.then_some(d.start + ds),
            end: d.end.filter(|_| time).map(|e| e + de),
            edge: d.edge,
            id: d.id,
            from: d.from,
            to,
            via: d.via,
        })
    }

    /// Escape, or a pointer lost: the item returns (with motion on gliding, its whole glide from
    /// the next frame) and nothing is reported.
    pub fn drag_cancel(&mut self) {
        if let Some(d) = self.drag.take() {
            let dy = self.drag_dy(&d);
            let deltas = d.deltas();
            self.glide_back(d.id, deltas, dy, None);
        }
    }

    /// How far a dragged copy is drawn below the item's place: a pointer's own travel when it may
    /// change lane, the keys' a free track of the target lane, or of its own for a move in time
    /// ([`Timeline::key_copy_dy`]). An edge drag stays in its place.
    fn drag_dy(&self, d: &Drag) -> f32 {
        match d.grab {
            Some(((_, y0), (_, y))) if d.axes.lane() && d.edge.is_none() => y - y0,
            Some(_) => 0.0,
            None => self.scene.as_ref().map_or(0.0, |s| self.key_copy_dy(s, d)),
        }
    }

    /// How far below its place a keyboard move draws its copy: in the target lane (its own, for
    /// a move in time only), on the first of its tracks where the copy (as wide as the item is
    /// drawn: its bar, or its dot and the text beside it) covers no other item ([`covers`]: one
    /// it only touches it does not), so it never stands on another item's label; with every
    /// track there taken, at its own place at its new time (the target lane's tint names where
    /// it goes); lifted and not moved, at its place. Read off the built scene: where it lands is
    /// the next plan's layout, which tracks may reshuffle and grow.
    fn key_copy_dy(&self, s: &Scene, d: &Drag) -> f32 {
        let Some(to) = d.to.as_ref() else {
            return 0.0;
        };
        if *to == d.from && d.shift == 0.0 {
            return 0.0;
        }
        let (Some(ii), Some(&ri)) = (
            s.items
                .iter()
                .position(|it| matches!(it.what, ItemRef::Mark(mi) if s.marks[mi].id == d.id)),
            s.layout.by_key.get(to),
        ) else {
            return 0.0;
        };
        let it = s.items[ii];
        let row = &s.layout.rows[ri];
        let k = s.layout.k;
        let home = s.rect_of(ii, &self.view);
        let dx = (d.shift * self.view.scale) as f32;
        let taken: Vec<Rect> = s
            .items
            .iter()
            .enumerate()
            .filter(|&(jj, other)| jj != ii && other.row == ri)
            .map(|(jj, _)| s.rect_of(jj, &self.view))
            .collect();
        // The target row's track centres, where the scene places an item on each.
        let centres: Vec<f32> = if s.tracking.on() {
            let n = s.tracks.rows.get(&row.key).copied().unwrap_or(1);
            let (pitch, _) = s.tracking.geometry(n, row.h / k, s.semantic.level);
            (0..n)
                .map(|t| row.top + (TRACK_PAD + pitch * (t as f32 + 0.5)) * k)
                .collect()
        } else {
            let dy = match it.what {
                ItemRef::Mark(mi) => s.marks[mi].paint.dy,
                ItemRef::Cluster(_) => 0.0,
            };
            vec![row.y + dy * k]
        };
        centres
            .into_iter()
            .map(|y| y - it.y)
            .find(|&dy| {
                let copy = Rect::new(home.x + dx, home.y + dy, home.w, home.h);
                !taken.iter().any(|r| covers(&copy, r))
            })
            .unwrap_or(0.0)
    }

    /// The view has rested: when a pinch inside the zoom level moved its scale since the scene was
    /// built, and a bar of several colours is in it (its text is set in runs by ink, each placed
    /// for the build's scale), mark the scene due and answer `true`. A host calls it once a
    /// gesture ends; nothing else changes, and a plain scene answers `false`.
    pub fn refit(&mut self) -> bool {
        let due = self.runs_at.is_some_and(|at| at != self.view.scale);
        self.stale |= due;
        due
    }

    /// How long until a running item on screen has grown by a point and the scene is due again
    /// (`None`: nothing runs in the window). A host sleeps until then instead of ticking.
    pub fn next_build_in(&self) -> Option<Ms> {
        // Something moves: the next frame. A drop held for the host's answer: when it gives up.
        if !self.anims.is_empty() || self.view_anim.is_some() {
            return Some(0.0);
        }
        if let Some(h) = &self.held {
            return Some(
                h.since
                    .map_or(HOLD_MS, |s| (HOLD_MS - (self.now - s)).clamp(0.0, HOLD_MS)),
            );
        }
        let s = self.scene.as_ref().filter(|s| s.live_in_window)?;
        Some((1.0 / self.view.scale - (self.now - s.now)).max(0.0))
    }

    /// Show `[from, to]` across a quarter of the lanes, at least twice the current zoom (a
    /// cluster or a band opened by a click).
    pub fn zoom_to(&mut self, from: Ms, to: Ms) {
        let extent = (to - from).max(crate::time::MIN_MS);
        let (_, max) = scale_limits(self.view.width);
        self.view.scale = max.min((self.view.scale * 2.0).max(self.view.width / 4.0 / extent));
        self.view.t0 = (from + to) / 2.0 - self.view.span() / 2.0;
        self.clamp();
    }

    /// Whether the scene must be built again before the next frame: the view left it, its data,
    /// size, selection or playhead changed, or a running item grew by a point.
    pub fn needs_build(&self) -> bool {
        let Some(s) = &self.scene else {
            return true;
        };
        self.stale
            || self.restyle
            || self.titles_moved()
            || s.semantic.left_by(&self.view, &self.spec.zoom)
            || (s.live_in_window && (self.now - s.now) * self.view.scale >= 1.0)
    }

    /// With titles pinned ([`Chrome::pinned_titles`]), the lanes' left edge moved a point since
    /// the last emission: the built scene is emitted again with its titles there.
    fn titles_moved(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| {
            s.title_left.is_some_and(|left| {
                f64::from((s.x(self.view.t0) - left).abs()) * self.view.scale / s.scale >= 1.0
            })
        })
    }

    /// Build the scene for the current view and return its display list; the camera then places
    /// it ([`Timeline::camera`]). When only what moves over it changed (a drag, a glide), the
    /// built scene is emitted again as it is.
    pub fn build(&mut self, text: &mut TextSystem) -> DisplayList {
        let reuse = (self.restyle || self.titles_moved())
            && !self.stale
            && self.scene.as_ref().is_some_and(|s| {
                let grew = s.live_in_window && (self.now - s.now) * self.view.scale >= 1.0;
                !(grew || s.semantic.left_by(&self.view, &self.spec.zoom))
            });
        if !reuse {
            self.build_scene(text);
        }
        if let Some(was) = self.before.take() {
            self.diff(was);
        }
        let overlay = self.overlay();
        let scene = self.scene.as_mut().expect("built above");
        scene.overlay = overlay;
        scene.title_left = self.chrome.pinned_titles.then(|| scene.x(self.view.t0));
        let dl = scene.emit(
            self.size,
            &self.chrome,
            &self.palette,
            &self.clock,
            text,
            &self.view,
        );
        let coloured = scene.marks.iter().any(|m| {
            m.paint
                .span
                .as_ref()
                .is_some_and(|s| s.stretches.len() + usize::from(s.cap.is_some()) > 1)
        });
        self.runs_at = coloured.then_some(self.view.scale);
        self.restyle = false;
        dl
    }

    /// Past the default zoom-out (a plan over quarters, [`Timeline::set_max_span`]) a point's
    /// text beside it is not drawn and holds no room, so chips are dots and a lane keeps few
    /// tracks: the density rule. Inside the default the view never gets there.
    fn beside_drawn(&self) -> bool {
        self.view.span() <= MAX_SPAN_MS * 1.001
    }

    fn build_scene(&mut self, text: &mut TextSystem) {
        let semantic = Semantic::of(&self.view, &self.spec.zoom);
        let bare = |ms: &[Mark]| -> Vec<Mark> {
            ms.iter()
                .map(|m| {
                    let mut m = m.clone();
                    if m.paint.span.is_none() {
                        m.paint.beside = None;
                    }
                    m
                })
                .collect()
        };
        let (marks, parked) = if self.beside_drawn() {
            (None, None)
        } else {
            (Some(bare(&self.marks)), Some(bare(&self.parked)))
        };
        let scene = Scene::build(
            SceneInput {
                spec: self.spec,
                marks: marks.as_deref().unwrap_or(&self.marks),
                parked: parked.as_deref().unwrap_or(&self.parked),
                bins: &self.bins,
                bands: &self.bands,
                lines: &self.lines,
                schedules: &self.schedules,
                groups: &self.groups,
                k: self.k,
                top: self.chrome.axis_h(),
                semantic,
                now: self.now,
                grid_origin: 0.0,
                selected: self.selected.as_deref(),
                playhead: self.playhead,
            },
            text,
        );
        let mut scene = scene;
        scene.link(&self.links);
        self.scene = Some(scene);
        self.stale = false;
        self.clamp();
    }

    /// Where the built scene's camera layers draw at the current view.
    pub fn camera(&self) -> Camera {
        self.scene.as_ref().map_or(Camera::IDENTITY, |s| {
            s.camera(&self.view, self.chrome.label_w, self.scroll)
        })
    }

    pub fn scene(&self) -> Option<&Scene> {
        self.scene.as_ref()
    }

    /// Lanes point and content y of view point (`x`, `y`), when it is over the lanes.
    fn lanes_point(&self, x: f32, y: f32) -> Option<(f64, f32)> {
        let label_w = self.chrome.label_w;
        (x >= label_w && y >= self.chrome.axis_h())
            .then(|| (f64::from(x - label_w), y + self.scroll))
    }

    /// What view point (`x`, `y`) is on.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let s = self.scene.as_ref()?;
        let (px, py) = self.lanes_point(x, y)?;
        s.hit(&self.view, px, py)
    }

    /// The mark under view point (`x`, `y`) and its box in view points: what a pointer resting
    /// there hovers. A hit test (a binary search per row), no allocation.
    pub fn hover(&self, x: f32, y: f32) -> Option<Hover> {
        let s = self.scene.as_ref()?;
        let (px, py) = self.lanes_point(x, y)?;
        let ii = s.hit_item(&self.view, px, py)?;
        let ItemRef::Mark(mi) = s.items[ii].what else {
            return None;
        };
        Some(Hover {
            id: s.marks[mi].id.clone(),
            rect: self.view_rect(s, ii),
        })
    }

    /// Item `ii`'s box in view points at the current view and scroll.
    fn view_rect(&self, s: &Scene, ii: usize) -> Rect {
        let r = s.rect_of(ii, &self.view);
        Rect::new(r.x + self.chrome.label_w, r.y - self.scroll, r.w, r.h)
    }

    /// What an accessibility layer reads at the current view, into `out` (cleared first, its
    /// capacity kept): every mark whose box shows in the lanes, in paint order, with its id,
    /// its accessible name and its box in view points; and every group's top and height.
    /// One pass over the built scene; nothing is allocated once `out` has grown.
    pub fn feed(&self, out: &mut Feed) {
        out.items.clear();
        out.lanes.clear();
        let Some(s) = &self.scene else {
            return;
        };
        let (w, h) = self.size;
        let lanes = Rect::new(
            self.chrome.label_w,
            self.chrome.axis_h(),
            (w - self.chrome.label_w).max(0.0),
            (h - self.chrome.axis_h()).max(0.0),
        );
        for &ii in &s.paint_order {
            let ItemRef::Mark(mi) = s.items[ii].what else {
                continue;
            };
            let rect = self.view_rect(s, ii);
            if !rect.intersects(&lanes) {
                continue;
            }
            let m = &s.marks[mi];
            out.items.push(FeedItem {
                id: m.id.clone(),
                name: self.name_of(m),
                rect,
            });
        }
        for g in &s.layout.groups {
            out.lanes.push(LaneBox {
                key: g.key.clone(),
                top: g.top - self.scroll,
                height: g.h,
            });
        }
    }

    /// A mark's accessible name: the host's, else its longest label, its text beside it, its id.
    fn name_of(&self, m: &Mark) -> Arc<str> {
        if let Some(n) = self.names.get(&m.id) {
            return n.clone();
        }
        m.paint
            .span
            .as_ref()
            .and_then(|s| s.text.last())
            .or(m.paint.beside.as_ref())
            .unwrap_or(&m.id)
            .clone()
    }
}

/// The mark a pointer rests on and its box, view points.
#[derive(Debug, Clone, PartialEq)]
pub struct Hover {
    pub id: Arc<str>,
    pub rect: Rect,
}

/// One visible mark as an accessibility layer reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem {
    pub id: Arc<str>,
    pub name: Arc<str>,
    /// Its box, view points.
    pub rect: Rect,
}

/// Where a group (a plan's lane) sits, view points: its top after the scroll and its height.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneBox {
    pub key: Arc<str>,
    pub top: f32,
    pub height: f32,
}

/// The item feed ([`Timeline::feed`]): reuse one across frames.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Feed {
    pub items: Vec<FeedItem>,
    pub lanes: Vec<LaneBox>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::stacked_group;
    use crate::lens::Lens;
    use crate::lens::ci::{CiJob, CiLens, CiResult};
    use crate::time::{HOUR_MS, MIN_MS};

    const NOW: Ms = 1_792_000_000_000.0;

    fn job(id: &str, lane: &str, queued: Ms, ran: Ms, result: CiResult) -> CiJob {
        CiJob {
            id: id.into(),
            lane: lane.into(),
            repo: "ExampleApp".into(),
            name: id.into(),
            queued_at: queued,
            started_at: Some(queued + MIN_MS),
            completed_at: (!result.open()).then_some(queued + MIN_MS + ran),
            result,
            peak_mib: None,
            reserved_mib: None,
        }
    }

    fn ci(jobs: &[CiJob]) -> Timeline {
        let p = Palette::default();
        let mut t = Timeline::new(CiLens.spec(), p, NOW);
        t.set_groups(vec![stacked_group(
            "org",
            "ExampleApp",
            &[
                ("a".into(), "lane a".into(), None),
                ("b".into(), "lane b".into(), None),
            ],
            0.0,
        )]);
        t.set_marks(jobs.iter().map(|j| CiLens.mark(j, &p)).collect());
        t.resize(1168.0, 400.0);
        t
    }

    #[test]
    fn a_pan_or_pinch_inside_a_level_builds_nothing() {
        let mut t = ci(&[job(
            "j1",
            "a",
            NOW - HOUR_MS,
            10.0 * MIN_MS,
            CiResult::Succeeded,
        )]);
        let mut text = TextSystem::new();
        t.build(&mut text);
        assert!(!t.needs_build());
        let before = t.camera();
        t.scroll_by(40.0, 0.0);
        let level = t.scene().expect("built").semantic.level;
        t.zoom_by(1.1, None);
        if crate::geometry::level_of(t.view().scale) == level {
            assert!(!t.needs_build(), "inside the level: a camera move");
            assert_ne!(t.camera(), before);
        }
        t.zoom_by(2.0, None);
        assert!(t.needs_build(), "a level away: built again");
    }

    #[test]
    fn origin_relative_world_points_stay_precise_at_any_date() {
        let mut t = ci(&[job(
            "j1",
            "a",
            NOW - HOUR_MS,
            10.0 * MIN_MS,
            CiResult::Succeeded,
        )]);
        t.zoom_by(1e6, None); // clamps to 15 min per screen
        let mut text = TextSystem::new();
        t.build(&mut text);
        let s = t.scene().expect("built");
        let cam = t.camera();
        // A mark's view x through the f32 world and camera equals the exact f64 mapping.
        let at = NOW - 3.0 * MIN_MS;
        let via_world = s.x(at) * cam.scale.x + cam.offset.x;
        let exact = LABEL_W as f64 + t.view().x_of(at);
        assert!(
            (f64::from(via_world) - exact).abs() < 0.01,
            "{via_world} vs {exact}"
        );
    }

    #[test]
    fn hits_prefer_the_selection_then_the_nearest() {
        let jobs = [
            job(
                "j1",
                "a",
                NOW - 2.0 * HOUR_MS,
                30.0 * MIN_MS,
                CiResult::Succeeded,
            ),
            job(
                "j2",
                "a",
                NOW - 2.0 * HOUR_MS + 5.0 * MIN_MS,
                30.0 * MIN_MS,
                CiResult::Failed,
            ),
        ];
        let mut t = ci(&jobs);
        let mut text = TextSystem::new();
        t.build(&mut text);
        let s = t.scene().expect("built");
        // Two tracks: j1 on the first, j2 (overlapping) on the second.
        let ys: Vec<f32> = s.items.iter().map(|i| i.y).collect();
        assert_ne!(ys[0], ys[1]);
        let x = LABEL_W + t.view().x_of(NOW - 2.0 * HOUR_MS + 15.0 * MIN_MS) as f32;
        let on = |t: &Timeline, y: f32| match t.hit(x, y - t.scroll()) {
            Some(Hit::Mark(id)) => Some(id.to_string()),
            _ => None,
        };
        assert_eq!(on(&t, ys[0]).as_deref(), Some("j1"));
        assert_eq!(on(&t, ys[1]).as_deref(), Some("j2"));
        t.select(Some("j1"));
        t.build(&mut text);
        let mid = (ys[0] + ys[1]) / 2.0;
        assert_eq!(
            on(&t, mid).as_deref(),
            Some("j1"),
            "the selection answers first"
        );
    }

    #[test]
    fn arrows_step_finished_outcomes_and_park_the_playhead() {
        let jobs = [
            job(
                "j1",
                "a",
                NOW - 3.0 * HOUR_MS,
                10.0 * MIN_MS,
                CiResult::Succeeded,
            ),
            job(
                "j2",
                "b",
                NOW - 2.0 * HOUR_MS,
                10.0 * MIN_MS,
                CiResult::Failed,
            ),
            job("j3", "a", NOW - HOUR_MS, 0.0, CiResult::Running),
        ];
        let mut t = ci(&jobs);
        assert_eq!(
            t.step(Step::Outcome, -1).as_deref(),
            Some("j2"),
            "← from now: the last finished"
        );
        assert_eq!(t.playhead(), Some(NOW - 2.0 * HOUR_MS + 11.0 * MIN_MS));
        assert_eq!(t.step(Step::Outcome, -1).as_deref(), Some("j1"));
        assert_eq!(t.step(Step::Outcome, -1), None);
        assert_eq!(t.step(Step::Every, 1).as_deref(), Some("j2"));
        assert_eq!(
            t.step(Step::Every, 1).as_deref(),
            Some("j3"),
            "⇧→ visits a running job too"
        );
        t.go_now();
        assert_eq!(t.playhead(), None);
    }
}
