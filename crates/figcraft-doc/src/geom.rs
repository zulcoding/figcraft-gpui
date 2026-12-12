//! Pure rectangle geometry used by frame clipping and drag-commit logic.
//!
//! Rects are `(x, y, w, h)` in document (world) space with positive size,
//! unless documented otherwise. No UI dependency, so this is unit-testable
//! without a window.

/// A rect as `(x, y, w, h)`.
pub type Rect = (f32, f32, f32, f32);

/// Normalise a drag between two corners to a rect with positive size.
pub fn normalize_rect(a: (f32, f32), b: (f32, f32)) -> Rect {
    (
        a.0.min(b.0),
        a.1.min(b.1),
        (b.0 - a.0).abs(),
        (b.1 - a.1).abs(),
    )
}

/// Intersection of two rects, or `None` when they do not overlap
/// (touching edges count as no overlap: the result would have zero area).
pub fn intersect_rect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.0.max(b.0);
    let y = a.1.max(b.1);
    let right = (a.0 + a.2).min(b.0 + b.2);
    let bottom = (a.1 + a.3).min(b.1 + b.3);
    if right <= x || bottom <= y {
        None
    } else {
        Some((x, y, right - x, bottom - y))
    }
}

/// Clamp a point into a rect (inclusive edges). Used to commit a
/// create/marquee drag whose mouse-up lands outside the canvas: the drag
/// end is clamped to the canvas rect instead of dropping the drag.
pub fn clamp_point_to_rect(p: (f32, f32), r: Rect) -> (f32, f32) {
    (p.0.clamp(r.0, r.0 + r.2), p.1.clamp(r.1, r.1 + r.3))
}

/// The visible part of a frame child: the child rect intersected with its
/// frame's rect. `None` means the child is entirely outside the frame and
/// paints nothing.
pub fn clipped_child_rect(child: Rect, frame: Rect) -> Option<Rect> {
    intersect_rect(child, frame)
}

/// Combine an inherited clip with a new frame clip (nested frames).
/// `None` inherited clip means "unclipped so far".
pub fn combine_clip(inherited: Option<Rect>, frame: Rect) -> Option<Rect> {
    match inherited {
        None => Some(frame),
        Some(existing) => intersect_rect(existing, frame),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rect_any_direction() {
        assert_eq!(
            normalize_rect((10.0, 20.0), (110.0, 70.0)),
            (10.0, 20.0, 100.0, 50.0)
        );
        assert_eq!(
            normalize_rect((110.0, 70.0), (10.0, 20.0)),
            (10.0, 20.0, 100.0, 50.0)
        );
        assert_eq!(normalize_rect((5.0, 5.0), (5.0, 5.0)), (5.0, 5.0, 0.0, 0.0));
    }

    #[test]
    fn intersect_rect_overlap_and_disjoint() {
        // Partial overlap (child spilling past frame right/bottom edges).
        assert_eq!(
            intersect_rect((300.0, 200.0, 200.0, 200.0), (100.0, 80.0, 640.0, 480.0)),
            Some((300.0, 200.0, 200.0, 200.0))
        );
        assert_eq!(
            intersect_rect((600.0, 400.0, 300.0, 300.0), (100.0, 80.0, 640.0, 480.0)),
            Some((600.0, 400.0, 140.0, 160.0))
        );
        // Fully inside.
        assert_eq!(
            intersect_rect((140.0, 120.0, 200.0, 140.0), (100.0, 80.0, 640.0, 480.0)),
            Some((140.0, 120.0, 200.0, 140.0))
        );
        // Fully outside / only touching an edge.
        assert_eq!(
            intersect_rect((800.0, 0.0, 50.0, 50.0), (100.0, 80.0, 640.0, 480.0)),
            None
        );
        assert_eq!(
            intersect_rect((740.0, 80.0, 50.0, 50.0), (100.0, 80.0, 640.0, 480.0)),
            None
        );
    }

    #[test]
    fn clamp_point_to_rect_inside_and_outside() {
        let canvas = (0.0, 0.0, 800.0, 600.0);
        assert_eq!(clamp_point_to_rect((400.0, 300.0), canvas), (400.0, 300.0));
        // Mouse-up far right of the canvas (over the Properties panel).
        assert_eq!(clamp_point_to_rect((1200.0, 300.0), canvas), (800.0, 300.0));
        // Mouse-up above-left of the canvas.
        assert_eq!(clamp_point_to_rect((-50.0, -20.0), canvas), (0.0, 0.0));
    }

    #[test]
    fn create_drag_commits_with_clamped_bounds() {
        // Drag starts inside the canvas, mouse-up lands outside to the
        // right: clamped end still yields a sane, committable rect.
        let canvas_world = (-40.0, -20.0, 800.0, 600.0);
        let start = (600.0, 400.0);
        let up_outside = (1500.0, 500.0);
        let end = clamp_point_to_rect(up_outside, canvas_world);
        let (x, y, w, h) = normalize_rect(start, end);
        assert_eq!((x, y), (600.0, 400.0));
        assert_eq!((w, h), (160.0, 100.0));
        assert!(w >= 4.0 && h >= 4.0);
    }

    #[test]
    fn degenerate_create_drag_is_below_commit_threshold() {
        // 0x0 drag (click without moving, or clamped release at start):
        // app commits only when w >= 4.0 && h >= 4.0, so this commits
        // nothing; drag state is replaced with None unconditionally.
        let (x, y, w, h) = normalize_rect((100.0, 100.0), (100.0, 100.0));
        assert_eq!((x, y, w, h), (100.0, 100.0, 0.0, 0.0));
        assert!(!(w >= 4.0 && h >= 4.0));
        let (_, _, w, h) = normalize_rect((100.0, 100.0), (102.0, 200.0));
        assert!(!(w >= 4.0 && h >= 4.0));
    }

    #[test]
    fn combine_clip_nested_frames() {
        let outer = (0.0, 0.0, 400.0, 300.0);
        let inner = (300.0, 200.0, 400.0, 300.0);
        assert_eq!(combine_clip(None, outer), Some(outer));
        assert_eq!(
            combine_clip(Some(outer), inner),
            Some((300.0, 200.0, 100.0, 100.0))
        );
        assert_eq!(combine_clip(Some(outer), (500.0, 0.0, 10.0, 10.0)), None);
    }
}
