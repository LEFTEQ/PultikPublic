//! The drawn scene: everything a timeline paints and the pointer hits, built once per semantic
//! change (rendered window, zoom level, data, selection) and only read per frame. Items carry
//! their time and row; the camera maps world points to the view, so a pan or a pinch inside a
//! level touches neither the scene nor its display list.
//!
//! World coordinates are origin-relative: x = (t − origin) · the level's scale, with the origin
//! at the rendered window's start, so an `f32` keeps sub-point precision at any date.
//!
//! Hit testing is a per-row list sorted by start: a binary search to the pointer's time plus
//! the widest item, then back while an item can still reach the pointer (a running maximum of
//! ends, so a long job is found without scanning its row), keeping the nearest whose hit box
//! holds the pointer. Hits follow paint order: the selected mark, then items (the top ones on
//! a tie), then a rail's line, then a band.
//!
//! Hatching (the future, [`Future::Hatched`]) is diagonal strokes clipped to their region by
//! arithmetic, one `Path` per build in the x camera: no display-list op beyond what the
//! renderer already draws.

use crate::density::{Cluster, Drawn, Folded, Rail, fold_window};
use crate::geometry::{Chrome, Future, Semantic, View, level_scale};
use crate::layout::{GroupSpec, Layout};
use crate::lens::{LensSpec, Palette};
use crate::link::{LINK_GAP, LINK_HEAD, LINK_W, Link, head, route};
use crate::mark::{Band, Bin, Line, Mark, Schedule, Shape, Span};
use crate::time::{Clock, Ms, ticks_in};
use crate::tracks::{self, Tracking, Tracks};
use canvas_draw::{
    Align, Camera, Dash, DisplayList, Follow, Path, PathOp, Point, Rect, Rgba, RoundedRect, Stroke,
    TextRun, Weight,
};
use canvas_text::{FontSpec, TextSystem};
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

/// The hit area reaches this far past a mark's shape.
pub const HIT_PT: f32 = 6.0;
const PILL_H: f32 = 13.0;
const BAND_INSET: f32 = 4.0;
/// A bar this thick (points) writes its label inside.
const LABEL_MIN_H: f32 = 12.0;
/// Text beside a mark: its gap from the shape and its size, base points.
pub const BESIDE_GAP: f32 = 5.0;
pub const BESIDE_SIZE: f32 = 11.0;
/// A parked mark's left edge, points right of now.
pub const PARK_PT: f32 = 8.0;
/// A bar's end cap, base points wide.
const CAP_W: f32 = 4.0;
/// Hatch strokes: their spacing and width, points.
const HATCH_GAP: f32 = 7.0;
const HATCH_W: f32 = 1.0;
/// Under fixed tracking, the least gap (points) two items on one track keep.
const ROOM_PT: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRef {
    Mark(usize),
    Cluster(usize),
}

/// One hittable, drawable item in world terms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Item {
    pub what: ItemRef,
    pub row: usize,
    pub t: Ms,
    /// A span's end (`None`: running, to now); a point's is its start.
    pub t1: Option<Ms>,
    /// Centre, content points (unscrolled).
    pub y: f32,
    pub hw: f32,
    pub hh: f32,
    /// Points past a point mark's centre its text beside it reaches (0: none).
    pub tail: f32,
    /// Never folded (stands out, selected): drawn and hit on top.
    pub top: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Mark(Arc<str>),
    Cluster(Cluster),
    Rail(Rail),
    Band(Band),
}

/// Everything one scene is built from.
pub struct SceneInput<'a> {
    pub spec: LensSpec,
    /// Sorted by start.
    pub marks: &'a [Mark],
    /// Marks with no time yet, parked just after now (one track each in a tracked row).
    pub parked: &'a [Mark],
    pub bins: &'a [Bin],
    pub bands: &'a [Band],
    pub lines: &'a [Line],
    pub schedules: &'a [Schedule],
    pub groups: &'a [GroupSpec],
    pub k: f32,
    /// Where the first group starts, content points (the axis strip's height).
    pub top: f32,
    pub semantic: Semantic,
    pub now: Ms,
    /// The fold grid's anchor: fixed, so a pan never reshuffles clusters.
    pub grid_origin: Ms,
    pub selected: Option<&'a str>,
    pub playhead: Option<Ms>,
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub semantic: Semantic,
    /// World x = (t − origin) · `scale`.
    pub origin: Ms,
    pub scale: f64,
    pub now: Ms,
    pub layout: Layout,
    pub marks: Vec<Mark>,
    pub clusters: Vec<Cluster>,
    pub rails: Vec<Rail>,
    pub schedules: Vec<Schedule>,
    pub bins: Vec<Bin>,
    pub bands: Vec<Band>,
    pub lines: Vec<Line>,
    pub items: Vec<Item>,
    /// Item indices in the order they are painted (and so, reversed, hit).
    pub paint_order: Vec<usize>,
    /// Per row, item indices sorted by start, and each list's running maximum end.
    rows: Vec<Vec<usize>>,
    ends: Vec<Vec<Ms>>,
    /// The widest item's half width plus [`HIT_PT`].
    reach: f32,
    pub selected: Option<usize>,
    pub playhead: Option<Ms>,
    pub tracks: Tracks,
    pub tracking: Tracking,
    /// 0 marks only … 1 bins only, at the level's scale.
    pub aggregation: f32,
    pub until: Ms,
    pub live_in_window: bool,
    /// What moves over the scene at this emission (motion, a drag): the timeline sets it before
    /// each [`Scene::emit`]; empty, the scene draws as built.
    pub overlay: Overlay,
    /// The lanes' visible left edge, world x, when the host pins titles ([`Chrome::pinned_titles`]):
    /// a bar starting left of it sets its title from there. The timeline sets it before each
    /// [`Scene::emit`]; `None`, a title sits at its bar's start.
    pub title_left: Option<f32>,
    /// The plan's dependencies between this scene's items ([`Scene::link`]).
    pub links: Vec<SceneLink>,
}

/// A dependency between two scene items: from the blocker (`from`) to the item it blocks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneLink {
    pub from: usize,
    pub to: usize,
    pub color: Rgba,
}

/// What a timeline draws over its scene for a moment: items away from their place (gliding,
/// fading, the one a drag lifted shown faint), copies drawn on their own (an item leaving, a
/// dragged item at the pointer) and the lane a drag would land in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overlay {
    /// Sorted by `item`, one each (emission searches it).
    pub moved: Vec<Moved>,
    pub ghosts: Vec<Ghost>,
    /// The group (a plan's lane) a drag would land in.
    pub target: Option<usize>,
    /// Where a drag would land, drawn dashed with its dates.
    pub snap: Option<Snap>,
}

/// A drag's landing (vitrinka's Roadmap, VIT-3323): scene item `item` `dt` later (its end `dt1`
/// later: an edge drag resizes it, VIT-3327) and `dy` points lower, outlined dashed, `label` (its
/// dates there) above it.
#[derive(Debug, Clone, PartialEq)]
pub struct Snap {
    pub item: usize,
    pub dt: Ms,
    pub dt1: Ms,
    pub dy: f32,
    pub label: String,
}

/// Scene item `item` drawn `dt` later (its end `dt1` later: a resized bar's held drop or glide),
/// its centre `dy` points lower, its colours at `alpha`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moved {
    pub item: usize,
    pub dt: Ms,
    pub dt1: Ms,
    pub dy: f32,
    pub alpha: f32,
}

/// A mark drawn on its own at an item's geometry, moved like [`Moved`]: an item a new plan left
/// out (fading), or a dragged one (`lifted`: ringed in the accent).
#[derive(Debug, Clone, PartialEq)]
pub struct Ghost {
    pub mark: Mark,
    pub item: Item,
    pub dt: Ms,
    /// Its end's move (an edge drag's copy, resized); `dt` for a whole move.
    pub dt1: Ms,
    pub dy: f32,
    pub alpha: f32,
    pub lifted: bool,
}

impl Scene {
    /// Build the scene; `text` measures what a mark writes beside it, so its room is known.
    pub fn build(i: SceneInput<'_>, text: &mut TextSystem) -> Scene {
        let sem = i.semantic;
        let scale = level_scale(sem.level);
        let until = i.now + i.spec.future;
        let level_view = View {
            t0: sem.from,
            scale,
            width: (sem.to - sem.from) * scale / 3.0,
        };
        let aggregation = crate::geometry::aggregation(&level_view, &i.spec.zoom) as f32;
        let folded = if aggregation < 1.0 {
            fold_window(
                i.spec.fold,
                i.marks,
                i.schedules,
                sem.from,
                sem.to,
                until,
                sem.level,
                i.grid_origin,
                i.selected,
            )
        } else {
            Folded::default()
        };
        let mut marks: Vec<Mark> = folded
            .marks
            .iter()
            .map(|d| match d {
                Drawn::Loaded(ix) => i.marks[*ix].clone(),
                Drawn::Repeat(m) => (**m).clone(),
            })
            .collect();
        // Parked marks stand just right of now, wherever now is: live, so the scene is built
        // again once now has moved a point.
        for m in i.parked {
            let mut m = m.clone();
            let t = i.now + f64::from(PARK_PT + m.paint.w * i.k / 2.0) / scale;
            (m.start, m.outcome, m.end, m.live) = (t, t, Some(t), true);
            marks.push(m);
        }
        let tails: Vec<f32> = marks
            .iter()
            .map(|m| match &m.paint.beside {
                Some(s) if m.paint.span.is_none() => {
                    BESIDE_GAP * i.k + text.shape(s, FontSpec::ui(BESIDE_SIZE * i.k)).width
                }
                _ => 0.0,
            })
            .collect();
        let tracks = match i.spec.tracks {
            Tracking::Off => Tracks::default(),
            Tracking::Zoomed => tracks::assign(&marks, sem.from, sem.to, i.now),
            Tracking::Fixed { .. } => tracks::assign_with(&marks, sem.from, sem.to, i.now, |mi| {
                let m = &marks[mi];
                let hw = m.paint.w * i.k / 2.0;
                let (before, after) = match m.paint.span {
                    Some(_) => (0.0, ROOM_PT),
                    None => (hw, hw + tails[mi] + ROOM_PT),
                };
                (f64::from(before) / scale, f64::from(after) / scale)
            }),
        };
        let layout = Layout::of_at(i.groups, i.k, i.top, |row| {
            tracks
                .rows
                .get(row)
                .map(|&n| i.spec.tracks.row_height(n, sem.level))
        });
        let mut s = Scene {
            semantic: sem,
            origin: sem.from,
            scale,
            now: i.now,
            rows: vec![Vec::new(); layout.rows.len()],
            ends: vec![Vec::new(); layout.rows.len()],
            layout,
            marks,
            clusters: folded.clusters,
            rails: folded.rails,
            schedules: i.schedules.to_vec(),
            bins: if aggregation > 0.0 {
                i.bins
                    .iter()
                    .filter(|b| b.from + b.width > sem.from && b.from < sem.to)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            },
            bands: i
                .bands
                .iter()
                .filter(|b| b.to.unwrap_or(i.now) > sem.from && b.from < sem.to)
                .cloned()
                .collect(),
            lines: i
                .lines
                .iter()
                .filter(|l| l.at >= sem.from && l.at < sem.to)
                .cloned()
                .collect(),
            items: Vec::new(),
            paint_order: Vec::new(),
            reach: HIT_PT,
            selected: None,
            playhead: i.playhead,
            tracks,
            tracking: i.spec.tracks,
            aggregation,
            until,
            live_in_window: false,
            overlay: Overlay::default(),
            links: Vec::new(),
            title_left: None,
        };
        s.index(i.selected, &tails);
        s
    }

    fn index(&mut self, selected: Option<&str>, tails: &[f32]) {
        let k = self.layout.k;
        for (mi, m) in self.marks.iter().enumerate() {
            let Some(&ri) = self.layout.by_key.get(&m.row) else {
                continue;
            };
            let row = &self.layout.rows[ri];
            let (y, hh) = match self.tracks.of.get(&mi) {
                Some(&track) => {
                    let n = self.tracks.rows.get(&m.row).copied().unwrap_or(1);
                    let (pitch, bar) = self.tracking.geometry(n, row.h / k, self.semantic.level);
                    let fixed_point =
                        matches!(self.tracking, Tracking::Fixed { .. }) && m.paint.span.is_none();
                    (
                        row.top + (tracks::TRACK_PAD + pitch * (track as f32 + 0.5)) * k,
                        if fixed_point {
                            m.paint.h * k / 2.0
                        } else {
                            bar * k / 2.0
                        },
                    )
                }
                None => (row.y + m.paint.dy * k, m.paint.h * k / 2.0),
            };
            let t1 = match &m.paint.span {
                Some(_) => m.end,
                None => Some(m.start),
            };
            self.live_in_window |= m.live;
            let top = m.stands_out || selected == Some(&*m.id);
            if selected == Some(&*m.id) {
                self.selected = Some(self.items.len());
            }
            self.items.push(Item {
                what: ItemRef::Mark(mi),
                row: ri,
                t: m.start,
                t1,
                y,
                hw: m.paint.w * k / 2.0,
                hh,
                tail: tails.get(mi).copied().unwrap_or(0.0),
                top,
            });
        }
        for (ci, c) in self.clusters.iter().enumerate() {
            let Some(&ri) = self.layout.by_key.get(&c.row) else {
                continue;
            };
            let w = pill_width(c.count) * k;
            self.items.push(Item {
                what: ItemRef::Cluster(ci),
                row: ri,
                t: c.at,
                t1: Some(c.at),
                y: self.layout.rows[ri].y,
                hw: w / 2.0,
                hh: PILL_H * k / 2.0,
                tail: 0.0,
                top: false,
            });
        }
        for (ii, it) in self.items.iter().enumerate() {
            self.rows[it.row].push(ii);
            // A text beside a point reaches further as the camera stretches it (by < √2).
            let stretched = if it.tail > 0.0 {
                (it.hw + BESIDE_GAP * self.layout.k) * (std::f32::consts::SQRT_2 - 1.0)
            } else {
                0.0
            };
            self.reach = self.reach.max(it.hw + it.tail + stretched + HIT_PT);
        }
        let now = self.now;
        for (row, ends) in self.rows.iter_mut().zip(self.ends.iter_mut()) {
            row.sort_by(|&a, &b| self.items[a].t.total_cmp(&self.items[b].t));
            let mut run = f64::NEG_INFINITY;
            for &ii in row.iter() {
                let it = &self.items[ii];
                run = run.max(it.t1.unwrap_or(f64::INFINITY).max(it.t));
                ends.push(if it.t1.is_none() { now.max(run) } else { run });
            }
        }
        // Paint order: the rest, then what stands out, then the selection.
        let sel = self.selected;
        let order = &mut self.paint_order;
        for pass_top in [false, true] {
            order.extend(
                self.items
                    .iter()
                    .enumerate()
                    .filter(|&(ii, it)| it.top == pass_top && Some(ii) != sel)
                    .map(|(ii, _)| ii),
            );
        }
        order.extend(sel);
    }

    /// The scene's world x of time `t`, points.
    pub fn x(&self, t: Ms) -> f32 {
        ((t - self.origin) * self.scale) as f32
    }

    /// The camera that draws this scene's world at `view` (lanes `label_w` points from the
    /// left) scrolled down by `scroll`.
    pub fn camera(&self, view: &View, label_w: f32, scroll: f32) -> Camera {
        Camera {
            scale: Point::new((view.scale / self.scale) as f32, 1.0),
            offset: Point::new(
                label_w + ((self.origin - view.t0) * view.scale) as f32,
                -scroll,
            ),
        }
    }

    /// An item's extent at `view`, points across the lanes: a point's centre to its text's end,
    /// a span's whole run.
    fn extent(&self, it: &Item, v: &View) -> (f64, f64) {
        let x0 = v.x_of(it.t);
        match it.what {
            ItemRef::Mark(mi) if self.marks[mi].paint.span.is_some() => {
                let span = self.marks[mi].paint.span.as_ref().expect("checked");
                let end = it.t1.unwrap_or(self.now);
                let x1 = match span.run {
                    Some(run) => {
                        v.x_of(end).max(v.x_of(run) + f64::from(it.hw) * 2.0) - f64::from(it.hw)
                    }
                    None => v.x_of(end),
                };
                (x0, x1)
            }
            // The text's origin rides the x camera (inside a level the view stretches the level's
            // scale by up to √2) while its glyphs keep their size: the dot's half and the gap
            // stretch, the measured text does not.
            _ if it.tail > 0.0 => {
                let lead = f64::from(it.hw + BESIDE_GAP * self.layout.k);
                let stretch = v.scale / self.scale;
                (x0, x0 + f64::from(it.tail) + lead * (stretch - 1.0))
            }
            _ => (x0, x0),
        }
    }

    fn holds(&self, it: &Item, v: &View, px: f64, py: f32) -> Option<f64> {
        let (x0, x1) = self.extent(it, v);
        let dx = if px < x0 {
            x0 - px
        } else if px > x1 {
            px - x1
        } else {
            0.0
        };
        (dx <= f64::from(it.hw + HIT_PT) && (it.y - py).abs() <= it.hh + HIT_PT).then_some(dx)
    }

    /// Item `ii`'s drawn box at `view`: x across the lanes, y in content points (unscrolled).
    pub fn rect_of(&self, ii: usize, v: &View) -> Rect {
        let it = &self.items[ii];
        let (x0, x1) = self.extent(it, v);
        let span = matches!(it.what, ItemRef::Mark(mi) if self.marks[mi].paint.span.is_some());
        let left = if span { x0 } else { x0 - f64::from(it.hw) };
        let right = x1 + f64::from(it.hw);
        Rect::new(
            left as f32,
            it.y - it.hh,
            (right - left).max(0.0) as f32,
            it.hh * 2.0,
        )
    }

    /// The item lanes point (`px` across the lanes, `py` content points down, scroll added) is
    /// on, in paint order from the top: the selection, else the nearest (the top ones on a tie).
    pub fn hit_item(&self, v: &View, px: f64, py: f32) -> Option<usize> {
        if let Some(si) = self.selected
            && self.holds(&self.items[si], v, px, py).is_some()
        {
            return Some(si);
        }
        let row = self.layout.row_at(py)?;
        let mut best: Option<(usize, f64)> = None;
        let t = v.t_of(px);
        let reach = f64::from(self.reach) / v.scale;
        let lo = row.index.saturating_sub(1);
        let hi = (row.index + 1).min(self.rows.len() - 1);
        for ri in lo..=hi {
            if self.layout.rows[ri].group != row.group {
                continue;
            }
            let items = &self.rows[ri];
            let ends = &self.ends[ri];
            let upper = items.partition_point(|&ii| self.items[ii].t <= t + reach);
            for j in (0..upper).rev() {
                if ends[j] < t - reach {
                    break;
                }
                let it = &self.items[items[j]];
                let Some(dx) = self.holds(it, v, px, py) else {
                    continue;
                };
                let dy = f64::from(it.y - py);
                let d = dx * dx + dy * dy;
                let wins =
                    best.is_none_or(|(b, bd)| d < bd || (d == bd && it.top && !self.items[b].top));
                if wins {
                    best = Some((items[j], d));
                }
            }
        }
        best.map(|(ii, _)| ii)
    }

    /// What lanes point (`px` across the lanes, `py` content points down, scroll added) is on,
    /// in paint order from the top.
    pub fn hit(&self, v: &View, px: f64, py: f32) -> Option<Hit> {
        if let Some(ii) = self.hit_item(v, px, py) {
            return self.hit_of(ii);
        }
        let row = self.layout.row_at(py);
        if let Some(row) = row {
            for r in &self.rails {
                if r.row == row.key
                    && (py - row.y).abs() <= 5.0
                    && px >= v.x_of(r.from)
                    && px <= v.x_of(self.until)
                {
                    return Some(Hit::Rail(r.clone()));
                }
            }
        }
        for b in &self.bands {
            let Some((top, h)) = self.band_span(b) else {
                continue;
            };
            if py < top || py > top + h {
                continue;
            }
            if px >= v.x_of(b.from) && px <= v.x_of(b.to.unwrap_or(self.now)) {
                return Some(Hit::Band(b.clone()));
            }
        }
        None
    }

    /// A band's top and height, content points: its group's, or every group's.
    fn band_span(&self, b: &Band) -> Option<(f32, f32)> {
        match &b.group {
            Some(key) => self
                .layout
                .groups
                .iter()
                .find(|g| g.key == *key)
                .map(|g| (g.top, g.h)),
            None => {
                let first = self.layout.groups.first()?;
                Some((first.top, self.layout.height - first.top))
            }
        }
    }

    fn hit_of(&self, ii: usize) -> Option<Hit> {
        Some(match self.items[ii].what {
            ItemRef::Mark(mi) => Hit::Mark(self.marks[mi].id.clone()),
            ItemRef::Cluster(ci) => Hit::Cluster(self.clusters[ci].clone()),
        })
    }

    /// The scene as a display list: the surface `size` points, its chrome `chrome` (the label
    /// column, the axis strip, the future), labels on `clock`. Its camera layers are placed by
    /// [`Scene::camera`].
    pub fn emit(
        &self,
        size: (f32, f32),
        chrome: &Chrome,
        palette: &Palette,
        clock: &Clock,
        text: &mut TextSystem,
        view: &View,
    ) -> DisplayList {
        let (w, h) = size;
        let k = self.layout.k;
        let label_w = chrome.label_w;
        let axis = chrome.axis_h();
        let mut dl = DisplayList::new(palette.background);
        let lanes = Rect::new(label_w, axis, (w - label_w).max(0.0), (h - axis).max(0.0));

        // Group bands and lane borders: they scroll, they never pan.
        dl.push_clip(Rect::new(0.0, axis, w, (h - axis).max(0.0)));
        dl.push_camera(Follow::Y);
        for (gi, g) in self.layout.groups.iter().enumerate() {
            if gi % 2 == 1 {
                dl.rect(RoundedRect::new(
                    Rect::new(0.0, g.top, w, g.h),
                    0.0,
                    palette.band,
                ));
            }
            dl.rect(RoundedRect::new(
                Rect::new(0.0, g.top + g.h - 1.0, w, 1.0),
                0.0,
                palette.grid,
            ));
        }
        dl.pop_camera();
        dl.pop_clip();

        let ticks = ticks_in(self.semantic.from, self.semantic.to, self.scale, clock);
        dl.push_clip(lanes);
        // Tick lines, the future's hatching and the host's lines: they pan, they never scroll.
        dl.push_camera(Follow::X);
        for t in &ticks {
            let color = if t.day {
                palette.grid.lerp(palette.muted, 0.35)
            } else {
                palette.grid
            };
            dl.rect(RoundedRect::new(
                Rect::new(self.x(t.t), axis, 1.0, h),
                0.0,
                color,
            ));
        }
        if let Future::Hatched(color) = chrome.future {
            self.emit_hatch(&mut dl, color, axis, h);
        }
        for l in &self.lines {
            let x = self.x(l.at);
            dl.rect(RoundedRect::new(
                Rect::new(x - 0.5, axis, 1.0, h),
                0.0,
                l.color,
            ));
            if !l.label.is_empty() {
                dl.text(TextRun::new(
                    l.label.to_string(),
                    Point::new(x + 4.0, axis + 3.0),
                    10.0,
                    l.color,
                ));
            }
        }
        dl.pop_camera();

        dl.push_camera(Follow::BOTH);
        self.emit_bands(&mut dl, palette);
        self.emit_bins(&mut dl, palette);
        self.emit_rails(&mut dl, palette, clock);
        // Under the items: a link runs between bars, never over one.
        self.emit_links(&mut dl);
        // The x camera's stretch at this build: a bar's text split by ink is placed for it.
        let sx = (view.scale / self.scale) as f32;
        for &ii in &self.paint_order {
            let it = self.items[ii];
            if let Ok(i) = self.overlay.moved.binary_search_by_key(&ii, |m| m.item) {
                let mv = &self.overlay.moved[i];
                self.emit_moved(&mut dl, &it, mv, palette, text, sx);
                continue;
            }
            self.emit_item(&mut dl, &it, palette, text, sx);
            if Some(ii) == self.selected {
                self.emit_selection(&mut dl, &it, palette);
            }
        }
        dl.pop_camera();
        self.emit_overlay(&mut dl, w, palette, text, sx);

        // Now and the playhead: they pan, they never scroll.
        dl.push_camera(Follow::X);
        dl.rect(RoundedRect::new(
            Rect::new(self.x(self.now) - 0.5, axis, 1.0, h),
            0.0,
            palette.ok.with_alpha(0.7),
        ));
        if let Some(t) = self.playhead {
            dl.rect(RoundedRect::new(
                Rect::new(self.x(t) - 1.0, axis, 2.0, h),
                0.0,
                palette.accent,
            ));
        }
        dl.pop_camera();
        dl.pop_clip();

        // The axis strip.
        if chrome.axis {
            dl.push_clip(Rect::new(label_w, 0.0, (w - label_w).max(0.0), axis));
            dl.push_camera(Follow::X);
            for t in &ticks {
                let x = self.x(t.t);
                dl.rect(RoundedRect::new(
                    Rect::new(x, axis - 6.0, 1.0, 6.0),
                    0.0,
                    palette.muted,
                ));
                let run = TextRun::new(
                    t.label.clone(),
                    Point::new(x + 4.0, 8.0),
                    10.5,
                    palette.muted,
                );
                dl.text(if t.day {
                    run.weight(Weight::Semibold)
                } else {
                    run
                });
            }
            if let Some(t) = self.playhead {
                dl.rect(
                    RoundedRect::new(
                        Rect::new(self.x(t) - 4.0, axis - 8.0, 8.0, 8.0),
                        2.0,
                        palette.accent,
                    )
                    .pinned(),
                );
            }
            dl.pop_camera();
            dl.pop_clip();
        }

        if label_w <= 0.0 || chrome.host_labels {
            return dl;
        }
        // The label column: it scrolls, it never pans.
        dl.push_clip(Rect::new(0.0, axis, label_w, (h - axis).max(0.0)));
        dl.push_camera(Follow::Y);
        for g in &self.layout.groups {
            dl.text(
                TextRun::new(
                    g.label.to_string(),
                    Point::new(10.0, g.top + 6.0 * k),
                    11.0 * k,
                    palette.foreground,
                )
                .weight(Weight::Semibold)
                .max_width(label_w - 16.0),
            );
            for r in &self.layout.rows[g.rows.clone()] {
                if r.label.is_empty() {
                    continue;
                }
                let (glyph, x) = match r.tint {
                    Some(tint) => (Some(tint), 22.0),
                    None => (None, 14.0),
                };
                if let Some(tint) = glyph {
                    dl.rect(RoundedRect::new(
                        Rect::new(12.0, r.label_y - 3.5 * k, 7.0 * k, 7.0 * k),
                        2.0 * k,
                        tint,
                    ));
                }
                dl.text(
                    TextRun::new(
                        r.label.to_string(),
                        Point::new(x, r.label_y - 7.0 * k),
                        11.0 * k,
                        palette.muted,
                    )
                    .max_width(label_w - x - 6.0),
                );
            }
        }
        dl.pop_camera();
        dl.pop_clip();

        // The zoom, in the corner.
        if chrome.axis {
            dl.text(
                TextRun::new(
                    clock.words.span(view.span()),
                    Point::new(10.0, 8.0),
                    10.5,
                    palette.muted,
                )
                .max_width(label_w - 14.0),
            );
        }
        dl
    }

    /// The time after now as diagonal strokes over every lane, clipped by arithmetic to
    /// `[now, the window's end] × [top, bottom]` in the x camera's world. Their phase is fixed
    /// in time, so a rebuild inside a level redraws the same strokes.
    fn emit_hatch(&self, dl: &mut DisplayList, color: Rgba, top: f32, bottom: f32) {
        let x0 = self.x(self.now).max(self.x(self.semantic.from));
        let x1 = self.x(self.semantic.to);
        if x1 <= x0 || bottom <= top {
            return;
        }
        let gap = f64::from(HATCH_GAP);
        // Strokes run up and right: x + y = c, c on a grid fixed in absolute time.
        let phase = (self.origin * self.scale).rem_euclid(gap) as f32;
        let first = ((f64::from(x0 + top + phase)) / gap).floor() as i64;
        let last = ((f64::from(x1 + bottom + phase)) / gap).ceil() as i64;
        let mut path = Path::new();
        for n in first..=last {
            let c = n as f32 * HATCH_GAP - phase;
            let lo = x0.max(c - bottom);
            let hi = x1.min(c - top);
            if lo < hi {
                path.move_to(Point::new(lo, c - lo))
                    .line_to(Point::new(hi, c - hi));
            }
        }
        if !path.is_empty() {
            dl.path(PathOp::stroke(Arc::new(path), Stroke::new(HATCH_W, color)));
        }
    }

    fn emit_bands(&self, dl: &mut DisplayList, p: &Palette) {
        for b in &self.bands {
            let Some((top, gh)) = self.band_span(b) else {
                continue;
            };
            let x0 = self.x(b.from);
            let x1 = self.x(b.to.unwrap_or(self.now));
            let r = Rect::new(
                x0,
                top + BAND_INSET,
                (x1 - x0).max(1.0),
                gh - 2.0 * BAND_INSET,
            );
            dl.rect(
                RoundedRect::new(r, 3.0, b.color.with_alpha(0.14))
                    .border(1.0, b.color.with_alpha(0.45)),
            );
            if !b.label.is_empty() {
                dl.text(
                    TextRun::new(
                        b.label.to_string(),
                        Point::new(x0 + 4.0, top + BAND_INSET + 2.0),
                        10.0,
                        p.foreground,
                    )
                    .max_width((x1 - x0 - 8.0).max(0.0)),
                );
            }
        }
    }

    fn emit_bins(&self, dl: &mut DisplayList, p: &Palette) {
        let alpha = self.aggregation;
        if alpha <= 0.0 {
            return;
        }
        let k = self.layout.k;
        for b in &self.bins {
            let Some(&ri) = self.layout.by_key.get(&b.row) else {
                continue;
            };
            let row = &self.layout.rows[ri];
            let x0 = self.x(b.from);
            let x1 = self.x(b.from + b.width);
            let max = (row.h - 4.0 * k).max(3.0);
            let hgt = (b.count as f32 * b.grow * k).clamp(3.0 * k, max);
            let r = Rect::new(x0 + 0.5, row.y - hgt / 2.0, (x1 - x0 - 1.0).max(1.0), hgt);
            let fill = if b.scheduled { None } else { Some(b.color) };
            match fill {
                Some(c) => dl.rect(RoundedRect::new(r, 1.5, c.with_alpha(c.a * alpha))),
                None => dl.rect(
                    RoundedRect::new(r, 1.5, Rgba::TRANSPARENT)
                        .border(1.0, b.color.with_alpha(alpha)),
                ),
            }
            if b.failures > 0 && b.count > 0 {
                let fh = hgt * (b.failures as f32 / b.count as f32);
                dl.rect(RoundedRect::new(
                    Rect::new(r.x, r.max_y() - fh, r.w, fh),
                    1.5,
                    p.danger.with_alpha(alpha),
                ));
            }
        }
    }

    fn emit_rails(&self, dl: &mut DisplayList, p: &Palette, clock: &Clock) {
        for r in &self.rails {
            let Some(&ri) = self.layout.by_key.get(&r.row) else {
                continue;
            };
            let y = self.layout.rows[ri].y;
            let mut line = Path::new();
            line.move_to(Point::new(self.x(r.from), y))
                .line_to(Point::new(self.x(self.until), y));
            let color = self
                .schedules
                .get(r.members[0])
                .map_or(p.muted, |s| s.color);
            dl.path(PathOp::stroke(
                Arc::new(line),
                Stroke::new(2.0, color.with_alpha(0.8)).dash(Dash {
                    on: 4.0,
                    off: 3.0,
                    phase: 0.0,
                    speed: 0.0,
                }),
            ));
            let names: Vec<String> = r
                .members
                .iter()
                .filter_map(|&m| self.schedules.get(m))
                .map(|s| format!("{} · {}", s.name, clock.words.every(s.period)))
                .collect();
            dl.text(TextRun::new(
                names.join(", "),
                Point::new(self.x(r.from) + 6.0, y - 14.0),
                10.0,
                p.muted,
            ));
        }
    }

    fn emit_item(
        &self,
        dl: &mut DisplayList,
        it: &Item,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let k = self.layout.k;
        match it.what {
            ItemRef::Cluster(ci) => {
                let c = &self.clusters[ci];
                let w = it.hw * 2.0;
                let x = self.x(c.at);
                let tone = if c.scheduled {
                    p.muted.with_alpha(0.6)
                } else {
                    p.data.with_alpha(0.85)
                };
                let r = Rect::new(x - w / 2.0, it.y - it.hh, w, it.hh * 2.0);
                let pill =
                    RoundedRect::new(r, it.hh, if c.scheduled { Rgba::TRANSPARENT } else { tone });
                dl.rect(
                    if c.scheduled {
                        pill.border(1.0, tone)
                    } else {
                        pill
                    }
                    .pinned(),
                );
                dl.text(
                    TextRun::new(
                        c.count.to_string(),
                        Point::new(x - w / 2.0, it.y - 5.5 * k),
                        8.5 * k,
                        p.background,
                    )
                    .weight(Weight::Semibold)
                    .max_width(w)
                    .align(Align::Center),
                );
            }
            ItemRef::Mark(mi) => {
                let m = &self.marks[mi];
                match &m.paint.span {
                    Some(span) => self.emit_span(dl, it, m, span, p, text, sx),
                    None => self.emit_point(dl, it, m, p),
                }
            }
        }
        let _ = k;
    }

    fn emit_point(&self, dl: &mut DisplayList, it: &Item, m: &Mark, p: &Palette) {
        let k = self.layout.k;
        let paint = &m.paint;
        let x = self.x(m.start);
        let (w, h) = (paint.w * k, paint.h * k);
        let r = Rect::new(x - w / 2.0, it.y - h / 2.0, w, h);
        let fill = paint.fill.unwrap_or(Rgba::TRANSPARENT);
        match paint.shape {
            Shape::Circle | Shape::Rect => {
                let radius = if paint.shape == Shape::Circle {
                    w.min(h) / 2.0
                } else {
                    paint.r * k
                };
                let mut rr = RoundedRect::new(r, radius, fill).pinned();
                if let Some(inset) = paint.inset {
                    rr = rr.border(inset.width * k, inset.color);
                } else if paint.fill.is_none() {
                    rr = rr.border(1.5 * k, p.foreground.with_alpha(0.6));
                }
                dl.rect(rr);
            }
            Shape::Diamond => {
                let mut d = Path::new();
                d.move_to(Point::new(x, it.y - h / 2.0))
                    .line_to(Point::new(x + w / 2.0, it.y))
                    .line_to(Point::new(x, it.y + h / 2.0))
                    .line_to(Point::new(x - w / 2.0, it.y))
                    .close();
                let mut op = PathOp::fill(Arc::new(d), fill);
                if let Some(inset) = paint.inset {
                    op.stroke = Some(Stroke::new(inset.width * k, inset.color).round());
                }
                dl.path(op);
            }
        }
        if let Some(ring) = paint.ring {
            let rr = Rect::new(r.x - 3.0 * k, r.y - 3.0 * k, r.w + 6.0 * k, r.h + 6.0 * k);
            dl.rect(
                RoundedRect::new(rr, rr.w / 2.0, Rgba::TRANSPARENT)
                    .border(1.0, ring)
                    .pinned(),
            );
        }
        if let Some((glyph, color)) = &paint.glyph {
            dl.text(
                TextRun::new(
                    glyph.to_string(),
                    Point::new(r.x, it.y - 5.0 * k),
                    9.0 * k,
                    *color,
                )
                .max_width(r.w)
                .align(Align::Center),
            );
        }
        if let Some(above) = &paint.above
            && crate::geometry::level_scale(self.semantic.level) * crate::time::HOUR_MS >= 36.0
        {
            dl.text(
                TextRun::new(
                    above.to_string(),
                    Point::new(x - 30.0, r.y - 13.0 * k),
                    9.5 * k,
                    p.muted,
                )
                .max_width(60.0)
                .align(Align::Center),
            );
        }
        if let Some(beside) = &paint.beside {
            let size = BESIDE_SIZE * k;
            dl.text(TextRun::new(
                beside.to_string(),
                Point::new(x + w / 2.0 + BESIDE_GAP * k, it.y - size * 0.625),
                size,
                p.foreground,
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_span(
        &self,
        dl: &mut DisplayList,
        it: &Item,
        m: &Mark,
        span: &Span,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let k = self.layout.k;
        let paint = &m.paint;
        let thick = it.hh * 2.0;
        let x_start = self.x(m.start);
        let run_x = span.run.map(|run| self.x(run));
        let lead_end = run_x.unwrap_or_else(|| self.x(self.now));
        // The wait: a thin line, or a faint band once the bar is thick enough.
        if lead_end > x_start {
            if thick >= LABEL_MIN_H {
                let band = Rect::new(x_start, it.y - it.hh, lead_end - x_start, thick);
                dl.rect(RoundedRect::new(band, 2.0 * k, span.lead.with_alpha(0.16)));
                if let Some(wait) = &span.wait {
                    self.fit_label(dl, text, std::slice::from_ref(wait), band, p.muted, thick);
                }
            } else {
                dl.rect(RoundedRect::new(
                    Rect::new(x_start, it.y - 0.75, lead_end - x_start, 1.5),
                    0.0,
                    span.lead,
                ));
            }
        }
        let Some(x0) = run_x else {
            return;
        };
        if !span.stretches.is_empty() {
            self.emit_stretches(dl, it, m, span, x0, p, text, sx);
            return;
        }
        let end = span.end.unwrap_or(self.now);
        let x1 = self.x(end).max(x0 + paint.w * k);
        let bar = Rect::new(x0, it.y - it.hh, x1 - x0, thick);
        let radius = (paint.r * k).min(it.hh);
        let mut rr = RoundedRect::new(bar, radius, paint.fill.unwrap_or(Rgba::TRANSPARENT));
        if let Some(inset) = paint.inset {
            rr = rr.border(inset.width * k, inset.color);
        }
        dl.rect(rr);
        if let (Some(core), Some(_)) = (span.core, paint.fill) {
            let ch = thick * core.clamp(0.0, 1.0);
            dl.rect(RoundedRect::new(
                Rect::new(x0, bar.max_y() - ch, x1 - x0, ch),
                radius,
                Rgba::BLACK.with_alpha(0.18),
            ));
        }
        if thick >= LABEL_MIN_H {
            self.fit_label(dl, text, &span.text, self.title_room(bar), span.ink, thick);
        }
        if let Some(live) = paint.live {
            let d = (thick + 4.0 * k).min(12.0 * k);
            dl.rect(
                RoundedRect::new(
                    Rect::new(x1 - d / 2.0, it.y - d / 2.0, d, d),
                    d / 2.0,
                    Rgba::TRANSPARENT,
                )
                .border(2.0 * k, live)
                .pinned(),
            );
        }
    }

    /// A bar made of consecutive coloured stretches from `x0`: each stretch its colour, a gap
    /// between two a thin lead line, the bar's two ends (and a run's ends at a gap) rounded, an
    /// end cap last; its label inside where it fits, each glyph run in whichever of the palette's
    /// ink and ground reads on what lies under it ([`Scene::fit_label_on`]).
    #[allow(clippy::too_many_arguments)]
    fn emit_stretches(
        &self,
        dl: &mut DisplayList,
        it: &Item,
        m: &Mark,
        span: &Span,
        x0: f32,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let k = self.layout.k;
        let thick = it.hh * 2.0;
        let top = it.y - it.hh;
        let radius = (m.paint.r * k).min(it.hh);
        let n = span.stretches.len();
        let open = span.end.is_none();
        let to = |i: usize| {
            let s = &span.stretches[i];
            if open && i + 1 == n {
                self.now.max(s.from)
            } else {
                s.to
            }
        };
        let min_end = x0 + m.paint.w * k;
        let lead = |dl: &mut DisplayList, a: f32, b: f32| {
            if b > a {
                dl.rect(RoundedRect::new(
                    Rect::new(a, it.y - 0.75, b - a, 1.5),
                    0.0,
                    span.lead,
                ));
            }
        };
        let mut last: Option<(Ms, f32)> = None;
        // What lies under the label: each stretch and the cap, x0 to x1 in world points.
        let mut under: Vec<(f32, f32, Rgba)> = Vec::with_capacity(n + 1);
        for (i, s) in span.stretches.iter().enumerate() {
            let a = self.x(s.from);
            let mut b = self.x(to(i));
            if i + 1 == n && span.cap.is_none() {
                b = b.max(min_end);
            }
            let joined_left = last.is_some_and(|(t, _)| s.from <= t);
            if let Some((_, end_x)) = last
                && !joined_left
            {
                lead(dl, end_x, a);
            }
            let joined_right = i + 1 < n && span.stretches[i + 1].from <= to(i);
            segment(
                dl,
                Rect::new(a, top, (b - a).max(0.0), thick),
                s.color,
                radius,
                !joined_left,
                !joined_right,
            );
            under.push((a, b, s.color));
            last = Some((to(i), b));
        }
        let Some((last_t, mut end_x)) = last else {
            return;
        };
        if let Some(cap) = span.cap {
            let xc = self.x(cap.at).max(min_end);
            let w = CAP_W * k;
            let alone = cap.at > last_t;
            if alone {
                lead(dl, end_x, xc - w);
            }
            segment(
                dl,
                Rect::new(xc - w, top, w, thick),
                cap.color,
                radius,
                alone,
                true,
            );
            under.push((xc - w, xc, cap.color));
            end_x = end_x.max(xc);
        }
        if thick >= LABEL_MIN_H {
            let bar = Rect::new(x0, top, end_x - x0, thick);
            self.fit_label_on(
                dl,
                text,
                &span.text,
                self.title_room(bar),
                &under,
                p,
                thick,
                sx,
            );
        }
    }

    /// [`Scene::fit_label`] over a bar of several colours: each run of glyphs in the ink that reads
    /// on what lies under it (`under`: world x0, x1 and colour; the ground elsewhere), a glyph
    /// cluster by its centre. One ink is one run, as on a bar of one colour. A run's pen is
    /// placed for the x camera's stretch `sx` at this build, where its glyphs sit: a pinch inside
    /// the level moves the runs apart or together until the view rests ([`Timeline::refit`]).
    ///
    /// [`Timeline::refit`]: crate::Timeline::refit
    #[allow(clippy::too_many_arguments)]
    fn fit_label_on(
        &self,
        dl: &mut DisplayList,
        text: &mut TextSystem,
        labels: &[Arc<str>],
        r: Rect,
        under: &[(f32, f32, Rgba)],
        p: &Palette,
        thick: f32,
        sx: f32,
    ) {
        let size = (thick - 6.0).clamp(8.0, 11.0);
        let spec = FontSpec::ui(size);
        let Some(label) = labels
            .iter()
            .rev()
            .find(|l| text.shape(l, spec).width <= r.w - 8.0)
        else {
            return;
        };
        let pen = Point::new(r.x + 4.0, r.y + (r.h - size * 1.25) / 2.0);
        let ground = ink_on(p.background, p);
        let ink_at = |x: f32| {
            // The cap is painted over the last stretch: the last region holding x.
            under
                .iter()
                .rev()
                .find(|(a, b, _)| x >= *a && x < *b)
                .map_or(ground, |(_, _, c)| ink_on(*c, p))
        };
        let shaped = text.shape(label, spec);
        let carets = &shaped.carets;
        let sx = if sx.is_finite() && sx > 0.0 { sx } else { 1.0 };
        let runs = ink_runs(label, carets, |c| ink_at(pen.x + c / sx));
        for (i, &(byte, ch, ink)) in runs.iter().enumerate() {
            let to = runs.get(i + 1).map_or(label.len(), |r| r.0);
            let x = pen.x + carets.get(ch).copied().unwrap_or(0.0) / sx;
            dl.text(TextRun::new(
                label[byte..to].to_string(),
                Point::new(x, pen.y),
                size,
                ink,
            ));
        }
    }

    /// Where a bar's title may sit: the bar, or with titles pinned and the bar starting left of
    /// the lanes' visible edge, the part of it right of that edge.
    fn title_room(&self, bar: Rect) -> Rect {
        match self.title_left {
            Some(left) if bar.x < left && bar.max_x() > left => {
                Rect::new(left, bar.y, bar.max_x() - left, bar.h)
            }
            _ => bar,
        }
    }

    /// The longest of `labels` (shortest first) that fits inside `r`, in `ink`.
    fn fit_label(
        &self,
        dl: &mut DisplayList,
        text: &mut TextSystem,
        labels: &[Arc<str>],
        r: Rect,
        ink: Rgba,
        thick: f32,
    ) {
        let size = (thick - 6.0).clamp(8.0, 11.0);
        let room = r.w - 8.0;
        let spec = FontSpec::ui(size);
        let fit = labels
            .iter()
            .rev()
            .find(|l| text.shape(l, spec).width <= room);
        if let Some(label) = fit {
            dl.text(TextRun::new(
                label.to_string(),
                Point::new(r.x + 4.0, r.y + (r.h - size * 1.25) / 2.0),
                size,
                ink,
            ));
        }
    }

    fn emit_selection(&self, dl: &mut DisplayList, it: &Item, p: &Palette) {
        let pad = 3.0;
        match it.what {
            ItemRef::Mark(mi) if self.marks[mi].paint.span.is_some() => {
                let m = &self.marks[mi];
                let x0 = self.x(m.start);
                let x1 = self.x(it.t1.unwrap_or(self.now)).max(x0 + it.hw * 2.0);
                let r = Rect::new(
                    x0 - pad,
                    it.y - it.hh - pad,
                    x1 - x0 + 2.0 * pad,
                    it.hh * 2.0 + 2.0 * pad,
                );
                dl.rect(RoundedRect::new(r, 4.0, Rgba::TRANSPARENT).border(1.5, p.accent));
            }
            _ => {
                let x = self.x(it.t);
                let r = Rect::new(
                    x - it.hw - pad,
                    it.y - it.hh - pad,
                    2.0 * (it.hw + pad),
                    2.0 * (it.hh + pad),
                );
                dl.rect(
                    RoundedRect::new(r, it.hh + pad, Rgba::TRANSPARENT)
                        .border(1.5, p.accent)
                        .pinned(),
                );
            }
        }
    }
}

/// The overlay ([`Overlay`]): drawn only while something moves, so a still scene emits what it
/// always did.
impl Scene {
    /// Resolves the plan's links to this scene's items; a link whose end is not drawn as an item
    /// of its own (folded into a cluster, not in the plan) is left out.
    pub fn link(&mut self, links: &[Link]) {
        let mut at: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for (ii, it) in self.items.iter().enumerate() {
            if let ItemRef::Mark(mi) = it.what {
                at.insert(&self.marks[mi].id, ii);
            }
        }
        self.links = links
            .iter()
            .filter_map(|l| {
                let (&from, &to) = (at.get(&*l.from)?, at.get(&*l.to)?);
                Some(SceneLink {
                    from,
                    to,
                    color: l.color,
                })
            })
            .collect();
    }

    /// Item `ii`'s world box as drawn at this emission (its left and right x, centre y and half
    /// height), moved by a glide or carried by a drag, so a link follows its ends.
    /// `lifted` is the dragged copy, found once per emission ([`Scene::emit_links`]).
    fn drawn_box(&self, ii: usize, lifted: Option<&Ghost>) -> (f32, f32, f32, f32) {
        let it = self.items[ii];
        let (mut dt, mut dt1, mut dy) = (0.0, 0.0, 0.0);
        if let Ok(i) = self.overlay.moved.binary_search_by_key(&ii, |m| m.item) {
            let m = &self.overlay.moved[i];
            (dt, dt1, dy) = (m.dt, m.dt1, m.dy);
        }
        if let Some(g) = lifted.filter(|g| g.item == it) {
            (dt, dt1, dy) = (g.dt, g.dt1, g.dy);
        }
        self.box_at(ii, dt, dt1, dy)
    }

    /// Item `ii`'s world box `dt` later (its end `dt1` later) and `dy` points lower: its left and
    /// right x, centre y and half height.
    fn box_at(&self, ii: usize, dt: Ms, dt1: Ms, dy: f32) -> (f32, f32, f32, f32) {
        let it = self.items[ii];
        let span = matches!(it.what, ItemRef::Mark(mi) if self.marks[mi].paint.span.is_some());
        let x0 = self.x(it.t + dt);
        let (left, right) = if span {
            // An open bar runs to now wherever it is carried: its last stretch is drawn to now,
            // or to its moved start when that is later.
            let end = match it.t1 {
                Some(t1) => self.x(t1 + dt1),
                None => self.x(self.now.max(it.t + dt)),
            };
            (x0, end.max(x0 + 2.0 * it.hw))
        } else {
            (x0 - it.hw, x0 + it.hw)
        };
        (left, right, it.y + dy, it.hh)
    }

    /// The links, each routed from where its ends are drawn now (vitrinka's Roadmap arrows):
    /// out of the blocker's end, into the blocked item's start, a head at its tip.
    fn emit_links(&self, dl: &mut DisplayList) {
        let k = self.layout.k;
        let lifted = self.overlay.ghosts.iter().find(|g| g.lifted);
        for l in &self.links {
            let (_, end, y1, h1) = self.drawn_box(l.from, lifted);
            let (start, _, y0, h0) = self.drawn_box(l.to, lifted);
            let detour = if (y0 - y1).abs() < 0.5 {
                y1 + h1 + LINK_GAP * k / 2.0
            } else if y0 > y1 {
                (y1 + h1 + y0 - h0) / 2.0
            } else {
                (y1 - h1 + y0 + h0) / 2.0
            };
            let tip = Point::new(start - 1.0, y0);
            let pts = route(Point::new(end + 1.0, y1), tip, LINK_GAP * k, detour);
            let mut line = Path::new();
            line.move_to(pts[0]);
            for &q in &pts[1..pts.len() - 1] {
                line.line_to(q);
            }
            // The line stops at the head's base; the head fills the rest.
            line.line_to(Point::new(tip.x - LINK_HEAD * k, tip.y));
            dl.path(PathOp::stroke(
                Arc::new(line),
                Stroke::new(LINK_W * k, l.color),
            ));
            let [a, b, c] = head(tip, LINK_HEAD * k);
            let mut arrow = Path::new();
            arrow.move_to(a).line_to(b).line_to(c).close();
            dl.path(PathOp::fill(Arc::new(arrow), l.color));
        }
    }

    /// A mark drawn as `it` moved by `mv` (time, centre, alpha); its selection ring waits until
    /// it lands.
    fn emit_moved(
        &self,
        dl: &mut DisplayList,
        it: &Item,
        mv: &Moved,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let ItemRef::Mark(mi) = it.what else {
            return;
        };
        self.emit_ghost(
            dl,
            &self.marks[mi],
            it,
            (mv.dt, mv.dt1),
            mv.dy,
            mv.alpha,
            p,
            text,
            sx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_ghost(
        &self,
        dl: &mut DisplayList,
        m: &Mark,
        it: &Item,
        (dt, dt1): (Ms, Ms),
        dy: f32,
        alpha: f32,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let m = m.resized(dt, dt1).faded(alpha);
        let mut it = *it;
        it.t += dt;
        it.t1 = it.t1.map(|t| t + dt1);
        it.y += dy;
        let p = if alpha < 1.0 { p.faded(alpha) } else { *p };
        match &m.paint.span {
            Some(span) => self.emit_span(dl, &it, &m, span, &p, text, sx),
            None => self.emit_point(dl, &it, &m, &p),
        }
    }

    /// The lane a drag would land in (a tint across it), then every ghost, the lifted ones ringed.
    fn emit_overlay(
        &self,
        dl: &mut DisplayList,
        w: f32,
        p: &Palette,
        text: &mut TextSystem,
        sx: f32,
    ) {
        let o = &self.overlay;
        if let Some(g) = o.target.and_then(|g| self.layout.groups.get(g)) {
            dl.push_camera(Follow::Y);
            dl.rect(
                RoundedRect::new(
                    Rect::new(0.0, g.top + 1.0, w, (g.h - 2.0).max(0.0)),
                    3.0,
                    p.accent.with_alpha(0.10),
                )
                .border(1.5, p.accent.with_alpha(0.7)),
            );
            dl.pop_camera();
        }
        if let Some(sn) = &o.snap {
            // The landing, dashed, its dates above it: the day a drop lands on.
            let (l, r, y, hh) = self.box_at(sn.item, sn.dt, sn.dt1, sn.dy);
            let pad = 3.0 * self.layout.k;
            let (top, bottom) = (y - hh - pad, y + hh + pad);
            let mut outline = Path::new();
            outline
                .move_to(Point::new(l - pad, top))
                .line_to(Point::new(r + pad, top))
                .line_to(Point::new(r + pad, bottom))
                .line_to(Point::new(l - pad, bottom))
                .close();
            dl.push_camera(Follow::BOTH);
            dl.path(PathOp::stroke(
                Arc::new(outline),
                Stroke::new(1.0, p.accent).dash(Dash {
                    on: 4.0,
                    off: 3.0,
                    phase: 0.0,
                    speed: 0.0,
                }),
            ));
            dl.text(
                TextRun::new(
                    sn.label.clone(),
                    Point::new(l - pad, top - 14.0),
                    10.5,
                    p.accent,
                )
                .weight(Weight::Semibold),
            );
            dl.pop_camera();
        }
        if o.ghosts.is_empty() {
            return;
        }
        dl.push_camera(Follow::BOTH);
        for g in &o.ghosts {
            self.emit_ghost(
                dl,
                &g.mark,
                &g.item,
                (g.dt, g.dt1),
                g.dy,
                g.alpha,
                p,
                text,
                sx,
            );
            if g.lifted {
                self.emit_lifted(dl, &g.mark.resized(g.dt, g.dt1), &g.item, g.dy, p);
            }
        }
        dl.pop_camera();
    }

    /// The accent ring around a dragged copy.
    fn emit_lifted(&self, dl: &mut DisplayList, m: &Mark, it: &Item, dy: f32, p: &Palette) {
        let pad = 3.0;
        let y = it.y + dy;
        let ring = match &m.paint.span {
            Some(_) => {
                let x0 = self.x(m.start);
                let x1 = self.x(m.end.unwrap_or(self.now)).max(x0 + it.hw * 2.0);
                RoundedRect::new(
                    Rect::new(
                        x0 - pad,
                        y - it.hh - pad,
                        x1 - x0 + 2.0 * pad,
                        2.0 * (it.hh + pad),
                    ),
                    4.0,
                    Rgba::TRANSPARENT,
                )
            }
            None => RoundedRect::new(
                Rect::new(
                    self.x(m.start) - it.hw - pad,
                    y - it.hh - pad,
                    2.0 * (it.hw + pad),
                    2.0 * (it.hh + pad),
                ),
                it.hh + pad,
                Rgba::TRANSPARENT,
            )
            .pinned(),
        };
        dl.rect(ring.border(1.5, p.accent));
    }
}

/// A cluster pill's width for its count, base points.
fn pill_width(count: u64) -> f32 {
    let digits = count.to_string().len() as f32;
    (digits * 5.2 + 8.0).max(PILL_H)
}

/// A stretch of a bar: rounded at the ends that are the bar's (or a run's) ends, square where it
/// meets its neighbour.
fn segment(dl: &mut DisplayList, r: Rect, color: Rgba, radius: f32, left: bool, right: bool) {
    match (left, right) {
        (true, true) => dl.rect(RoundedRect::new(r, radius, color)),
        (false, false) => dl.rect(RoundedRect::new(r, 0.0, color)),
        (true, false) => {
            dl.rect(RoundedRect::new(r, radius, color));
            let w = (r.w - radius).max(0.0);
            dl.rect(RoundedRect::new(
                Rect::new(r.max_x() - w, r.y, w, r.h),
                0.0,
                color,
            ));
        }
        (false, true) => {
            dl.rect(RoundedRect::new(r, radius, color));
            dl.rect(RoundedRect::new(
                Rect::new(r.x, r.y, (r.w - radius).max(0.0), r.h),
                0.0,
                color,
            ));
        }
    }
}

/// `label` in runs by ink: `(first byte, first char, ink)` per run of consecutive grapheme
/// clusters whose centre (from `carets`, one per char boundary, measured from the pen) lies on
/// one ink (`ink_at`, given that offset). Text that is not plainly left to right (a right-to-left
/// character, or carets that do not climb) is one run in the ink under its start: each run is
/// laid out on its own, so pieces of bidirectional text would come out in the wrong order, and a
/// browser's carets (prefix widths) climb whatever the direction.
fn ink_runs(
    label: &str,
    carets: &[f32],
    ink_at: impl Fn(f32) -> Rgba,
) -> Vec<(usize, usize, Rgba)> {
    let split = carets.windows(2).all(|w| w[0] <= w[1]) && !label.chars().any(right_to_left);
    let mut runs: Vec<(usize, usize, Rgba)> = Vec::new();
    let mut chars = 0;
    for (byte, g) in label.grapheme_indices(true) {
        let end = chars + g.chars().count();
        let ink = match (carets.get(chars), carets.get(end)) {
            (Some(a), Some(b)) if split => ink_at((a + b) / 2.0),
            _ => runs.first().map_or_else(|| ink_at(0.0), |r| r.2),
        };
        if runs.last().is_none_or(|r| r.2 != ink) {
            runs.push((byte, chars, ink));
        }
        chars = end;
    }
    runs
}

/// A character of a right-to-left script, or a mark or control that sets text right to left
/// (the blocks Unicode assigns to such scripts; generous on purpose: a false hit only keeps a
/// label in one ink).
fn right_to_left(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{08FF}'
            | '\u{200F}'
            | '\u{202B}'
            | '\u{202E}'
            | '\u{2067}'
            | '\u{FB1D}'..='\u{FDFF}'
            | '\u{FE70}'..='\u{FEFF}'
            | '\u{10800}'..='\u{10FFF}'
            | '\u{1E800}'..='\u{1EFFF}'
    )
}

/// Whichever of the palette's ink and ground reads better on `fill` (by relative luminance).
pub fn ink_on(fill: Rgba, p: &Palette) -> Rgba {
    let lum = |c: Rgba| 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    let l = lum(fill);
    if (lum(p.foreground) - l).abs() >= (lum(p.background) - l).abs() {
        p.foreground
    } else {
        p.background
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PALE: Rgba = Rgba::new(1.0, 1.0, 1.0, 1.0);
    const DARK: Rgba = Rgba::new(0.0, 0.0, 0.0, 1.0);

    /// Carets one per char, 6 pt apart, climbing (a browser's prefix widths climb whatever the
    /// direction); ink pale before `edge`, dark after.
    fn split(label: &str, edge: f32) -> Vec<(usize, usize, Rgba)> {
        let carets: Vec<f32> = (0..=label.chars().count())
            .map(|i| i as f32 * 6.0)
            .collect();
        ink_runs(label, &carets, |x| if x < edge { PALE } else { DARK })
    }

    #[test]
    fn a_left_to_right_title_splits_where_the_ink_changes() {
        assert_eq!(split("abcd", 13.0), vec![(0, 0, PALE), (2, 2, DARK)]);
        assert_eq!(split("abcd", 100.0), vec![(0, 0, PALE)], "one ink, one run");
        assert_eq!(split("", 13.0), vec![]);
    }

    #[test]
    fn a_cluster_takes_one_ink_by_its_centre() {
        // "e" and its accent are one cluster (chars 1..3, centre 12): it is never split.
        assert_eq!(split("ae\u{301}b", 10.0), vec![(0, 0, PALE), (1, 1, DARK)]);
        assert_eq!(split("ae\u{301}b", 13.0), vec![(0, 0, PALE), (4, 3, DARK)]);
    }

    #[test]
    fn right_to_left_text_stays_one_run_even_where_its_carets_climb() {
        // Each run is laid out on its own: "של" left of "ום" reads "ום של", not "שלום".
        assert_eq!(split("שלום", 13.0), vec![(0, 0, PALE)]);
        assert_eq!(split("Sprint שלום", 13.0), vec![(0, 0, PALE)]);
        assert_eq!(split("مرحبا", 13.0), vec![(0, 0, PALE)]);
        // Carets that do not climb (a platform that places them right to left): one run.
        let falling = [18.0, 12.0, 6.0, 0.0];
        assert_eq!(
            ink_runs("abc", &falling, |x| if x < 9.0 { PALE } else { DARK }).len(),
            1
        );
    }
}
