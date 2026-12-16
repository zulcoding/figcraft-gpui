//! Alignment, distribution and smart-guide snapping (pure geometry).
//!
//! Reference rules (documented, consistent):
//! - Align with >=2 top-level nodes: reference is the selection bbox.
//! - Align a single node: reference is its parent frame, if any.
//! - Distribute >=3 nodes: outermost edges stay fixed, gaps equalise.
//! - Snap: moving rect anchors (left/center/right, top/center/bottom)
//!   snap to target anchors within a world-space threshold (the app
//!   passes `screen_px / zoom`, so the feel is zoom-independent).
//!   Ties break deterministically: smallest |delta|, then smallest
//!   guide position, then anchor order. No locked/hidden fields exist
//!   in the model yet, so those exclusions are N/A.

use crate::{Document, Rect};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Distribute {
    Horizontal,
    Vertical,
}

/// A smart guide line in world coords. `vertical` guides run along Y
/// at x=`pos`, spanning y in [start, end] (and vice versa).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SnapGuide {
    pub vertical: bool,
    pub pos: f32,
    pub start: f32,
    pub end: f32,
}

pub fn selection_bbox(rects: &[Rect]) -> Option<Rect> {
    let first = *rects.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.0, first.1, first.0 + first.2, first.1 + first.3);
    for r in &rects[1..] {
        x0 = x0.min(r.0);
        y0 = y0.min(r.1);
        x1 = x1.max(r.0 + r.2);
        y1 = y1.max(r.1 + r.3);
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

impl Document {
    /// Align top-level `ids`. Returns true if anything moved.
    pub fn align(&mut self, ids: &[u64], align: Align) -> bool {
        let roots = self.top_level_ids(ids);
        // RFC §9: selection containing a managed child is rejected
        // as a whole, never partially applied to the free subset.
        if roots
            .iter()
            .any(|&id| self.is_managed(id) || self.is_cache_descendant(id))
        {
            return false;
        }
        let rect_index: std::collections::HashMap<u64, Rect> = self
            .flatten()
            .iter()
            .map(|n| (n.id, (n.x, n.y, n.w, n.h)))
            .collect();
        let reference = if roots.len() >= 2 {
            let rects: Vec<Rect> = roots
                .iter()
                .filter_map(|id| rect_index.get(id).copied())
                .collect();
            selection_bbox(&rects)
        } else if roots.len() == 1 {
            self.parent_id(roots[0])
                .and_then(|p| rect_index.get(&p).copied())
        } else {
            None
        };
        let Some((rx, ry, rw, rh)) = reference else {
            return false;
        };
        let mut deltas = std::collections::HashMap::new();
        for id in roots {
            let Some((x, y, w, h)) = rect_index.get(&id).copied() else {
                continue;
            };
            let (dx, dy) = match align {
                Align::Left => (rx - x, 0.0),
                Align::CenterX => (rx + rw / 2.0 - (x + w / 2.0), 0.0),
                Align::Right => (rx + rw - (x + w), 0.0),
                Align::Top => (0.0, ry - y),
                Align::CenterY => (0.0, ry + rh / 2.0 - (y + h / 2.0)),
                Align::Bottom => (0.0, ry + rh - (y + h)),
            };
            if dx != 0.0 || dy != 0.0 {
                deltas.insert(id, (dx, dy));
            }
        }
        !deltas.is_empty() && self.move_nodes(&deltas)
    }

    /// Equalise gaps between >=3 top-level nodes; outer edges fixed.
    pub fn distribute(&mut self, ids: &[u64], dir: Distribute) -> bool {
        let roots = self.top_level_ids(ids);
        if roots
            .iter()
            .any(|&id| self.is_managed(id) || self.is_cache_descendant(id))
        {
            return false;
        }
        if roots.len() < 3 {
            return false;
        }
        let rect_index: std::collections::HashMap<u64, Rect> = self
            .flatten()
            .iter()
            .map(|n| (n.id, (n.x, n.y, n.w, n.h)))
            .collect();
        let mut items: Vec<(u64, Rect)> = roots
            .iter()
            .filter_map(|&id| rect_index.get(&id).map(|r| (id, *r)))
            .collect();
        if items.len() < 3 {
            return false;
        }
        let horiz = dir == Distribute::Horizontal;
        let start = |r: &Rect| if horiz { r.0 } else { r.1 };
        let size = |r: &Rect| if horiz { r.2 } else { r.3 };
        items.sort_by(|a, b| {
            (start(&a.1) + size(&a.1) / 2.0)
                .partial_cmp(&(start(&b.1) + size(&b.1) / 2.0))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        let span_start = items.iter().map(|(_, r)| start(r)).fold(f32::MAX, f32::min);
        let span_end = items
            .iter()
            .map(|(_, r)| start(r) + size(r))
            .fold(f32::MIN, f32::max);
        let total_size: f32 = items.iter().map(|(_, r)| size(r)).sum();
        let gap = (span_end - span_start - total_size) / (items.len() - 1) as f32;
        let mut cursor = span_start;
        let mut deltas = std::collections::HashMap::new();
        for (id, r) in items {
            let delta = cursor - start(&r);
            if delta != 0.0 {
                deltas.insert(id, if horiz { (delta, 0.0) } else { (0.0, delta) });
            }
            cursor += size(&r) + gap;
        }
        !deltas.is_empty() && self.move_nodes(&deltas)
    }
}

/// Snap a moving rect to target rects. Returns correction (dx, dy)
/// to add to the proposed position, plus guides to draw.
pub fn snap_move(moving: Rect, targets: &[Rect], threshold: f32) -> (f32, f32, Vec<SnapGuide>) {
    let anchors_x = [moving.0, moving.0 + moving.2 / 2.0, moving.0 + moving.2];
    let anchors_y = [moving.1, moving.1 + moving.3 / 2.0, moving.1 + moving.3];
    // (abs_delta, guide_pos, anchor_idx, delta, target_rect)
    let mut best_x: Option<(f32, f32, usize, f32, Rect)> = None;
    let mut best_y: Option<(f32, f32, usize, f32, Rect)> = None;
    for t in targets {
        let tx = [t.0, t.0 + t.2 / 2.0, t.0 + t.2];
        let ty = [t.1, t.1 + t.3 / 2.0, t.1 + t.3];
        for (ai, a) in anchors_x.iter().enumerate() {
            for g in tx {
                let delta = g - a;
                if delta.abs() <= threshold {
                    let cand = (delta.abs(), g, ai, delta, *t);
                    if best_x.is_none_or(|b| (cand.0, cand.1, cand.2) < (b.0, b.1, b.2)) {
                        best_x = Some(cand);
                    }
                }
            }
        }
        for (ai, a) in anchors_y.iter().enumerate() {
            for g in ty {
                let delta = g - a;
                if delta.abs() <= threshold {
                    let cand = (delta.abs(), g, ai, delta, *t);
                    if best_y.is_none_or(|b| (cand.0, cand.1, cand.2) < (b.0, b.1, b.2)) {
                        best_y = Some(cand);
                    }
                }
            }
        }
    }
    let mut guides = Vec::new();
    let dx = best_x.map_or(0.0, |b| b.3);
    let dy = best_y.map_or(0.0, |b| b.3);
    if let Some((_, pos, _, _, t)) = best_x {
        guides.push(SnapGuide {
            vertical: true,
            pos,
            start: moving.1.min(t.1) - 8.0,
            end: (moving.1 + moving.3).max(t.1 + t.3) + 8.0,
        });
    }
    if let Some((_, pos, _, _, t)) = best_y {
        guides.push(SnapGuide {
            vertical: false,
            pos,
            start: moving.0.min(t.0) - 8.0,
            end: (moving.0 + moving.2).max(t.0 + t.2) + 8.0,
        });
    }
    (dx, dy, guides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;

    fn doc3() -> (Document, Vec<u64>) {
        let mut d = Document::new();
        let a = d.create(NodeKind::Rectangle, 0.0, 0.0, 100.0, 50.0);
        let b = d.create(NodeKind::Rectangle, 200.0, 80.0, 60.0, 40.0);
        let c = d.create(NodeKind::Rectangle, 400.0, 20.0, 80.0, 60.0);
        (d, vec![a, b, c])
    }

    #[test]
    fn align_selection_bbox_all_directions() {
        let (mut d, ids) = doc3();
        assert!(d.align(&ids, Align::Left));
        for id in &ids {
            assert_eq!(d.find(*id).unwrap().x, 0.0);
        }
        assert!(d.align(&ids, Align::Right));
        for id in &ids {
            assert_eq!(d.find(*id).unwrap().right(), 100.0);
        }
        assert!(d.align(&ids, Align::CenterY));
        for id in &ids {
            assert_eq!(d.find(*id).unwrap().center_y(), 60.0);
        }
        // Already aligned: no move reported.
        assert!(!d.align(&ids, Align::CenterY));
        // Sizes unchanged.
        assert_eq!(d.find(ids[1]).unwrap().w, 60.0);
    }

    #[test]
    fn align_single_to_parent_frame() {
        let mut d = Document::new();
        let f = d.create(NodeKind::Frame, 100.0, 80.0, 640.0, 480.0);
        let a = d
            .create_child(f, NodeKind::Rectangle, 140.0, 120.0, 200.0, 140.0)
            .unwrap();
        assert!(d.align(&[a], Align::CenterX));
        assert_eq!(d.find(a).unwrap().center_x(), 420.0);
        assert!(d.align(&[a], Align::Bottom));
        assert_eq!(d.find(a).unwrap().bottom(), 560.0);
        // Single root node: no reference, no-op.
        assert!(!d.align(&[f], Align::Left));
    }

    #[test]
    fn distribute_equal_gaps_outer_fixed() {
        let (mut d, ids) = doc3();
        assert!(d.distribute(&ids, Distribute::Horizontal));
        let xs: Vec<(f32, f32)> = ids
            .iter()
            .map(|id| {
                let n = d.find(*id).unwrap();
                (n.x, n.right())
            })
            .collect();
        assert_eq!(xs[0].0, 0.0);
        assert_eq!(xs[2].1, 480.0);
        let gap1 = xs[1].0 - xs[0].1;
        let gap2 = xs[2].0 - xs[1].1;
        assert!((gap1 - gap2).abs() < 0.001, "{gap1} vs {gap2}");
        assert!(!d.distribute(&ids[..2], Distribute::Horizontal));
    }

    #[test]
    fn snap_edges_centers_threshold_and_tiebreak() {
        let target = (100.0, 100.0, 200.0, 100.0);
        // Moving left edge 5 left of target center (200): snap +5.
        let (dx, dy, guides) = snap_move((195.0, 300.0, 50.0, 50.0), &[target], 6.0);
        assert_eq!((dx, dy), (5.0, 0.0));
        assert_eq!(guides.len(), 1);
        assert!(guides[0].vertical && guides[0].pos == 200.0);
        // Beyond threshold: no snap.
        let (dx, _, g) = snap_move((160.0, 300.0, 50.0, 50.0), &[target], 6.0);
        assert_eq!(dx, 0.0);
        assert!(g.is_empty());
        // Zoom conversion: 6 screen px at zoom 2 = 3 world; delta 5 no snap.
        let (dx, _, _) = snap_move((195.0, 300.0, 50.0, 50.0), &[target], 6.0 / 2.0);
        assert_eq!(dx, 0.0);
        // Deterministic tie: two targets equidistant, smaller pos wins.
        let t2 = (90.0, 100.0, 20.0, 100.0); // right edge 110
        let t3 = (130.0, 100.0, 20.0, 100.0); // left edge 130, right anchor 125 is +5
        let (dx, _, g) = snap_move((115.0, 300.0, 10.0, 10.0), &[t3, t2], 6.0);
        assert_eq!(dx, -5.0);
        assert_eq!(g[0].pos, 110.0);
    }

    #[test]
    fn snap_1000_targets_fast_enough_shape() {
        // Synthetic 1000-node target set: candidate scan is linear and
        // allocation-free per target (timing measured in CI logs only).
        let targets: Vec<Rect> = (0..1000)
            .map(|i| (i as f32 * 10.0, 0.0, 8.0, 8.0))
            .collect();
        let (dx, _, _) = snap_move((5003.0, 100.0, 20.0, 20.0), &targets, 6.0);
        assert_eq!(dx, 1.0); // left 5003 -> center 5004 of target at 5000
    }
    #[test]
    fn align_many_frames_indexed_moves_children_once() {
        let mut doc = Document::new();
        let mut ids = Vec::new();
        for i in 0..200 {
            let f = doc.create(NodeKind::Frame, i as f32 * 10.0, 0.0, 100.0, 80.0);
            doc.create_child(
                f,
                NodeKind::Rectangle,
                i as f32 * 10.0 + 5.0,
                5.0,
                20.0,
                20.0,
            );
            ids.push(f);
        }
        assert!(doc.align(&ids, Align::Left));
        for &id in &ids {
            let n = doc.find(id).unwrap();
            assert_eq!(n.x, 0.0);
            assert_eq!(n.children[0].x, 5.0, "child moved once with frame");
        }
    }
}
