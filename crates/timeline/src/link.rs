//! Dependency arrows (vitrinka's Roadmap, VIT-3323): a link from the item that blocks to the one
//! it blocks, drawn from the blocker's end into the blocked one's start. The host flags a
//! conflict (the blocked one starting before its blocker ends) by the colour it hands in; the
//! engine never prevents one. A link is no item: it is never hit, focused or listed, and it is
//! routed again on every emission from where its ends are drawn, so it follows a glide or a drag.

use canvas_draw::{Point, Rgba};
use std::sync::Arc;

/// A plan's dependency, by item id.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    /// The item that blocks.
    pub from: Arc<str>,
    /// The item it blocks.
    pub to: Arc<str>,
    pub color: Rgba,
}

/// How far a route leaves its blocker before it turns, and enters its blocked item after its
/// last turn, points.
pub const LINK_GAP: f32 = 8.0;
/// The arrowhead's length (and its base's width), points.
pub const LINK_HEAD: f32 = 6.0;
/// The stroke's width, points.
pub const LINK_W: f32 = 1.25;

/// The route from a blocker's end `from` to a blocked item's start `to`, as polyline points
/// (the last one the head's tip). Forward (the blocked one starts at least two gaps after): out
/// along the blocker's row, one turn at `from.x + gap`, along the blocked one's row into it.
/// Backward (it starts before, or too close to turn): out, then along `detour` (a y between the
/// rows, or beside the row when both share it) back to `to.x − gap`, then into it, so the line
/// never runs through either bar's length.
pub fn route(from: Point, to: Point, gap: f32, detour: f32) -> Vec<Point> {
    if (from.y - to.y).abs() < 0.5 && to.x >= from.x {
        return vec![from, to];
    }
    let out = from.x + gap;
    if to.x - from.x >= 2.0 * gap {
        return vec![from, Point::new(out, from.y), Point::new(out, to.y), to];
    }
    let back = to.x - gap;
    vec![
        from,
        Point::new(out, from.y),
        Point::new(out, detour),
        Point::new(back, detour),
        Point::new(back, to.y),
        to,
    ]
}

/// The arrowhead's three corners for a route ending at `tip`, pointing along +x (every route
/// enters its blocked item from the left).
pub fn head(tip: Point, size: f32) -> [Point; 3] {
    [
        Point::new(tip.x - size, tip.y - size / 2.0),
        tip,
        Point::new(tip.x - size, tip.y + size / 2.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn forward_turns_once_after_the_blocker() {
        let r = route(p(100.0, 10.0), p(200.0, 40.0), LINK_GAP, 25.0);
        assert_eq!(
            r,
            vec![
                p(100.0, 10.0),
                p(108.0, 10.0),
                p(108.0, 40.0),
                p(200.0, 40.0)
            ]
        );
    }

    #[test]
    fn one_row_forward_is_a_straight_line() {
        assert_eq!(
            route(p(100.0, 10.0), p(130.0, 10.0), LINK_GAP, 30.0),
            vec![p(100.0, 10.0), p(130.0, 10.0)]
        );
    }

    #[test]
    fn backward_detours_between_the_rows_and_enters_from_the_left() {
        // The blocked one starts before its blocker ends: a conflict's shape.
        let r = route(p(200.0, 10.0), p(150.0, 40.0), LINK_GAP, 25.0);
        assert_eq!(
            r,
            vec![
                p(200.0, 10.0),
                p(208.0, 10.0),
                p(208.0, 25.0),
                p(142.0, 25.0),
                p(142.0, 40.0),
                p(150.0, 40.0)
            ]
        );
        // Too close to turn forward takes the same detour.
        assert_eq!(
            route(p(100.0, 10.0), p(110.0, 40.0), LINK_GAP, 25.0).len(),
            6
        );
        // Backward on one row goes round beside it, never along it.
        let same = route(p(200.0, 10.0), p(150.0, 10.0), LINK_GAP, 22.0);
        assert!(same.iter().any(|q| q.y == 22.0) && same.len() == 6);
    }

    #[test]
    fn the_head_points_into_its_item() {
        let [a, tip, b] = head(p(50.0, 20.0), LINK_HEAD);
        assert_eq!((a, tip, b), (p(44.0, 17.0), p(50.0, 20.0), p(44.0, 23.0)));
    }
}
