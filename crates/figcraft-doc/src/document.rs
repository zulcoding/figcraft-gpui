use serde::{Deserialize, Serialize};

use crate::{AxisSizing, Color, LayoutSizing, Node, NodeKind, Point, SizeMode};

fn legacy_schema_version() -> u32 {
    1
}
fn is_legacy_schema_version(v: &u32) -> bool {
    *v == 1
}
pub const MAX_SCHEMA_VERSION: u32 = 2;

/// One rect axis edited from Properties (axis-specific intent edit).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RectAxis {
    X,
    Y,
    W,
    H,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RectEdit {
    Changed,
    Unchanged,
    Rejected,
}

/// The document: a tree of nodes. Top-level nodes are in `nodes`;
/// frames hold their own `children`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub nodes: Vec<Node>,
    /// Monotonic id counter; always greater than every id in the tree.
    pub next_id: u64,
    /// Derived from content (RFC 0001 §8.1); absent/omitted = 1.
    #[serde(
        default = "legacy_schema_version",
        skip_serializing_if = "is_legacy_schema_version"
    )]
    pub schema_version: u32,
}
impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            next_id: 1,
            schema_version: 1,
        }
    }

    pub(crate) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn default_name(&self, kind: NodeKind) -> String {
        let count = self.flatten().iter().filter(|n| n.kind == kind).count() + 1;
        format!("{} {}", kind.label(), count)
    }

    /// Create a top-level node and return its id.
    pub fn create(&mut self, kind: NodeKind, x: f32, y: f32, w: f32, h: f32) -> u64 {
        let name = self.default_name(kind);
        let id = self.alloc_id();
        self.nodes.push(Node::new(id, kind, name, x, y, w, h));
        id
    }

    /// Create a child node inside the frame `parent_id`. Returns the new
    /// id, or `None` if the parent does not exist or is not a frame.
    pub fn create_child(
        &mut self,
        parent_id: u64,
        kind: NodeKind,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> Option<u64> {
        let name = self.default_name(kind);
        let id = self.alloc_id();
        let parent = self.find_mut(parent_id)?;
        if parent.kind != NodeKind::Frame {
            return None;
        }
        let mut node = Node::new(id, kind, name, x, y, w, h);
        if parent.layout.is_none() {
            node.offset = Some(Point {
                x: x - parent.x,
                y: y - parent.y,
            });
        }
        parent.children.push(node);
        Some(id)
    }

    /// Depth-first list of all nodes (parents before children).
    pub fn flatten(&self) -> Vec<&Node> {
        let mut out = Vec::new();
        fn walk<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
            for n in nodes {
                out.push(n);
                walk(&n.children, out);
            }
        }
        walk(&self.nodes, &mut out);
        out
    }

    pub fn node_count(&self) -> usize {
        self.flatten().len()
    }

    pub fn find(&self, id: u64) -> Option<&Node> {
        fn walk(nodes: &[Node], id: u64) -> Option<&Node> {
            for n in nodes {
                if n.id == id {
                    return Some(n);
                }
                if let Some(found) = walk(&n.children, id) {
                    return Some(found);
                }
            }
            None
        }
        walk(&self.nodes, id)
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut Node> {
        fn walk(nodes: &mut [Node], id: u64) -> Option<&mut Node> {
            for n in nodes {
                if n.id == id {
                    return Some(n);
                }
                if let Some(found) = walk(&mut n.children, id) {
                    return Some(found);
                }
            }
            None
        }
        walk(&mut self.nodes, id)
    }

    /// Remove a node (and its subtree) from the document.
    pub fn remove(&mut self, id: u64) -> Option<Node> {
        fn walk(nodes: &mut Vec<Node>, id: u64) -> Option<Node> {
            let mut i = 0;
            while i < nodes.len() {
                if nodes[i].id == id {
                    return Some(nodes.remove(i));
                }
                if let Some(found) = walk(&mut nodes[i].children, id) {
                    return Some(found);
                }
                i += 1;
            }
            None
        }
        walk(&mut self.nodes, id)
    }

    /// Move a free node by a delta, updating position *intent*
    /// (top-level x/y or freeform-child offset, RFC §5.4) plus the
    /// resolved cache of its subtree. Managed children are owned by
    /// their parent layout: rejected (false, no mutation).
    pub fn move_node(&mut self, id: u64, dx: f32, dy: f32) -> bool {
        if !dx.is_finite() || !dy.is_finite() || self.is_managed(id) {
            return false;
        }
        let parent = self
            .parent_id(id)
            .and_then(|pid| self.find(pid))
            .map(|p| (p.x, p.y));
        let Some(n) = self.find_mut(id) else {
            return false;
        };
        match parent {
            Some((px, py)) => {
                let mut offset = n.offset.unwrap_or(Point {
                    x: n.x - px,
                    y: n.y - py,
                });
                offset.x += dx;
                offset.y += dy;
                if offset.x.abs() > 2e6 || offset.y.abs() > 2e6 {
                    return false;
                }
                n.offset = Some(offset);
            }
            None => {
                if (n.x + dx).abs() > 1e6 || (n.y + dy).abs() > 1e6 {
                    return false;
                }
            }
        }
        Self::move_subtree(n, dx, dy);
        true
    }

    /// Move many free subtrees in ONE tree walk (align/distribute
    /// hot path), updating position intent for each delta root.
    /// Managed roots are skipped (align/distribute reject earlier).
    pub fn move_nodes(&mut self, deltas: &std::collections::HashMap<u64, (f32, f32)>) -> bool {
        if deltas.is_empty() {
            return false;
        }
        // Parent layout/origin index for intent updates.
        let mut parents: std::collections::HashMap<u64, Option<(bool, f32, f32)>> =
            Default::default();
        fn index(
            nodes: &[Node],
            parent: Option<(bool, f32, f32)>,
            m: &mut std::collections::HashMap<u64, Option<(bool, f32, f32)>>,
        ) {
            for n in nodes {
                m.insert(n.id, parent);
                index(&n.children, Some((n.layout.is_some(), n.x, n.y)), m);
            }
        }
        index(&self.nodes, None, &mut parents);
        // Domain preflight for every delta before any mutation
        // (Astra PR24 P2-05): same rules as move_node.
        for (&id, &(dx, dy)) in deltas {
            if !dx.is_finite() || !dy.is_finite() {
                return false;
            }
            let Some(node) = self.find(id) else {
                return false;
            };
            match parents.get(&id).copied().flatten() {
                Some((true, _, _)) => return false, // managed
                Some((false, px, py)) => {
                    let offset = node.offset.unwrap_or(Point {
                        x: node.x - px,
                        y: node.y - py,
                    });
                    if (offset.x + dx).abs() > 2e6 || (offset.y + dy).abs() > 2e6 {
                        return false;
                    }
                }
                None => {
                    if (node.x + dx).abs() > 1e6 || (node.y + dy).abs() > 1e6 {
                        return false;
                    }
                }
            }
        }
        fn walk(
            nodes: &mut [Node],
            d: &std::collections::HashMap<u64, (f32, f32)>,
            parents: &std::collections::HashMap<u64, Option<(bool, f32, f32)>>,
            inherited: (f32, f32),
        ) {
            for n in nodes {
                let mut own = d.get(&n.id).copied().unwrap_or((0.0, 0.0));
                if own != (0.0, 0.0) {
                    match parents.get(&n.id).copied().flatten() {
                        Some((true, _, _)) => own = (0.0, 0.0), // managed
                        Some((false, px, py)) => {
                            let mut offset = n.offset.unwrap_or(Point {
                                x: n.x - px,
                                y: n.y - py,
                            });
                            offset.x += own.0;
                            offset.y += own.1;
                            n.offset = Some(offset);
                        }
                        None => {}
                    }
                }
                let total = (inherited.0 + own.0, inherited.1 + own.1);
                n.x += total.0;
                n.y += total.1;
                walk(&mut n.children, d, parents, total);
            }
        }
        walk(&mut self.nodes, deltas, &parents, (0.0, 0.0));
        true
    }
    fn move_subtree(n: &mut Node, dx: f32, dy: f32) {
        n.x += dx;
        n.y += dy;
        for c in &mut n.children {
            Self::move_subtree(c, dx, dy);
        }
    }

    /// Set a node's rect (position + size), clamped to a minimum of 1pt.
    pub fn set_rect(&mut self, id: u64, x: f32, y: f32, w: f32, h: f32) {
        if let Some(n) = self.find_mut(id) {
            n.x = x;
            n.y = y;
            n.w = w.max(1.0);
            n.h = h.max(1.0);
        }
    }

    /// Handle-drag resize translated into intent (RFC §9): each
    /// axis whose size changed converts Hug/Fill -> Fixed at the
    /// dragged size (other axis untouched); position intent follows
    /// the dragged origin for free nodes and is layout-owned for
    /// managed children. `orig_offset` is the freeform-child offset
    /// captured at gesture start so repeated calls are absolute, not
    /// accumulating. Domain-preflighted atomically.
    pub fn resize_node(
        &mut self,
        id: u64,
        orig: (f32, f32, f32, f32),
        target: (f32, f32, f32, f32),
        orig_offset: Option<Point>,
        orig_sizing: LayoutSizing,
    ) -> bool {
        let (x, y, w, h) = target;
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || !(1.0..=1e6).contains(&w)
            || !(1.0..=1e6).contains(&h)
        {
            return false;
        }
        let managed = self.is_managed(id);
        let parent = self
            .parent_id(id)
            .and_then(|pid| self.find(pid))
            .map(|p| (p.x, p.y));
        if !managed {
            match parent {
                Some(_) => {
                    let base = orig_offset.unwrap_or(Point {
                        x: orig.0 - parent.unwrap().0,
                        y: orig.1 - parent.unwrap().1,
                    });
                    let derived = (base.x + (x - orig.0), base.y + (y - orig.1));
                    if derived.0.abs() > 2e6 || derived.1.abs() > 2e6 {
                        return false;
                    }
                }
                None => {
                    if x.abs() > 1e6 || y.abs() > 1e6 {
                        return false;
                    }
                }
            }
        }
        let Some(n) = self.find_mut(id) else {
            return false;
        };
        // Sizing intent derives from gesture start: returning to
        // the original dimension restores Hug/Fill exactly
        // (Astra PR24 P2-02), no spurious history.
        if w == orig.2 {
            n.sizing.width = orig_sizing.width;
            if n.sizing.width.mode == SizeMode::Fixed {
                n.w = w;
            }
        } else {
            n.sizing.width = AxisSizing::fixed();
            n.w = w;
        }
        if h == orig.3 {
            n.sizing.height = orig_sizing.height;
            if n.sizing.height.mode == SizeMode::Fixed {
                n.h = h;
            }
        } else {
            n.sizing.height = AxisSizing::fixed();
            n.h = h;
        }
        if !managed {
            match parent {
                Some((px, py)) => {
                    let base = orig_offset.unwrap_or(Point {
                        x: orig.0 - px,
                        y: orig.1 - py,
                    });
                    n.offset = Some(Point {
                        x: base.x + (x - orig.0),
                        y: base.y + (y - orig.1),
                    });
                    n.x = x;
                    n.y = y;
                }
                None => {
                    n.x = x;
                    n.y = y;
                }
            }
        }
        true
    }

    /// Axis-specific Properties rect edit translated into intent
    /// (RFC §4.2/§9, Astra PR23 P2): only the edited axis changes,
    /// untouched offset components are preserved exactly (never
    /// reconstructed from saturated cache), and derived intent is
    /// domain-preflighted atomically. Managed x/y is layout-owned;
    /// w/h only change on effectively-Fixed axes.
    pub fn set_rect_axis_intent(&mut self, id: u64, axis: RectAxis, value: f32) -> RectEdit {
        if !value.is_finite() {
            return RectEdit::Rejected;
        }
        let parent = self
            .parent_id(id)
            .and_then(|pid| self.find(pid))
            .map(|p| (p.layout.is_some(), p.x, p.y));
        let Some(n) = self.find_mut(id) else {
            return RectEdit::Rejected;
        };
        match axis {
            RectAxis::X | RectAxis::Y => match parent {
                Some((true, _, _)) => RectEdit::Rejected, // managed cache
                Some((false, px, py)) => {
                    let derived =
                        f64::from(value) - f64::from(if axis == RectAxis::X { px } else { py });
                    if derived.abs() > 2e6 {
                        return RectEdit::Rejected;
                    }
                    let mut offset = n.offset.unwrap_or(Point {
                        x: n.x - px,
                        y: n.y - py,
                    });
                    let slot = if axis == RectAxis::X {
                        &mut offset.x
                    } else {
                        &mut offset.y
                    };
                    if *slot == derived as f32 {
                        return RectEdit::Unchanged;
                    }
                    *slot = derived as f32;
                    n.offset = Some(offset);
                    if axis == RectAxis::X {
                        n.x = value;
                    } else {
                        n.y = value;
                    }
                    RectEdit::Changed
                }
                None => {
                    if value.abs() > 1e6 {
                        return RectEdit::Rejected;
                    }
                    let slot = if axis == RectAxis::X {
                        &mut n.x
                    } else {
                        &mut n.y
                    };
                    if *slot == value {
                        return RectEdit::Unchanged;
                    }
                    *slot = value;
                    RectEdit::Changed
                }
            },
            RectAxis::W | RectAxis::H => {
                if !(1.0..=1e6).contains(&value) {
                    return RectEdit::Rejected;
                }
                let hug_supported =
                    (n.kind == NodeKind::Frame && n.layout.is_some()) || n.kind == NodeKind::Text;
                let mode = if axis == RectAxis::W {
                    n.sizing.width.mode
                } else {
                    n.sizing.height.mode
                };
                if mode != SizeMode::Fixed && !(mode == SizeMode::Hug && !hug_supported) {
                    return RectEdit::Rejected;
                }
                let slot = if axis == RectAxis::W {
                    &mut n.w
                } else {
                    &mut n.h
                };
                if *slot == value {
                    return RectEdit::Unchanged;
                }
                *slot = value;
                RectEdit::Changed
            }
        }
    }

    pub fn set_fill(&mut self, id: u64, fill: Color) {
        if let Some(n) = self.find_mut(id) {
            n.fill = fill;
        }
    }

    pub fn set_name(&mut self, id: u64, name: &str) {
        if let Some(n) = self.find_mut(id) {
            n.name = name.to_string();
        }
    }

    pub fn set_text(&mut self, id: u64, text: &str) {
        if let Some(n) = self.find_mut(id) {
            n.text = text.to_string();
        }
    }

    /// Topmost node at a document-space point, or `None`.
    /// Later siblings are on top; children are on top of their frame.
    /// Hit-testing respects frame clipping: a child spilling outside an
    /// ancestor frame is not hit on its clipped (invisible) part.
    pub fn hit_test(&self, px: f32, py: f32) -> Option<u64> {
        fn in_clip(clip: Option<(f32, f32, f32, f32)>, px: f32, py: f32) -> bool {
            match clip {
                None => true,
                Some((x, y, w, h)) => px >= x && px <= x + w && py >= y && py <= y + h,
            }
        }
        fn walk(
            nodes: &[Node],
            px: f32,
            py: f32,
            clip: Option<(f32, f32, f32, f32)>,
        ) -> Option<u64> {
            if !in_clip(clip, px, py) {
                return None;
            }
            for n in nodes.iter().rev() {
                let child_clip = if n.kind == NodeKind::Frame {
                    crate::combine_clip(clip, (n.x, n.y, n.w, n.h))
                } else {
                    clip
                };
                // combine_clip returns None both for "unclipped" input
                // handling and for empty intersection; a frame always
                // produces Some unless the intersection is empty, in
                // which case children are fully clipped out.
                let children_visible = n.kind != NodeKind::Frame || child_clip.is_some();
                if children_visible {
                    if let Some(hit) = walk(&n.children, px, py, child_clip) {
                        return Some(hit);
                    }
                }
                if n.contains(px, py) {
                    return Some(n.id);
                }
            }
            None
        }
        walk(&self.nodes, px, py, None)
    }

    /// Parent id of a node, or `None` for top-level nodes / unknown ids.
    pub fn parent_id(&self, id: u64) -> Option<u64> {
        fn walk(nodes: &[Node], id: u64, parent: Option<u64>) -> Option<u64> {
            for n in nodes {
                if n.id == id {
                    return parent;
                }
                if let Some(found) = walk(&n.children, id, Some(n.id)) {
                    return Some(found);
                }
            }
            None
        }
        walk(&self.nodes, id, None)
    }

    /// Bounding box of all nodes, or `None` for an empty document.
    pub fn content_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for n in self.flatten() {
            min_x = min_x.min(n.x);
            min_y = min_y.min(n.y);
            max_x = max_x.max(n.right());
            max_y = max_y.max(n.bottom());
        }
        if min_x == f32::MAX {
            None
        } else {
            Some((min_x, min_y, max_x, max_y))
        }
    }

    /// Serialize to pretty JSON. Canonicalizes a clone first (offset
    /// sync from current geometry, basis cleanup, derived schema
    /// version) so stale offsets can never be written (RFC §8.1).
    pub fn to_json(&self) -> Result<String, String> {
        let mut doc = self.clone();
        doc.canonicalize();
        // Never write a document that cannot reopen (Astra B1).
        crate::validate::validate_and_migrate(&mut doc)?;
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
    }

    pub fn from_json(s: &str) -> Result<Self, String> {
        let mut doc: Self = serde_json::from_str(s).map_err(|e| e.to_string())?;
        crate::validate::validate_and_migrate(&mut doc)?;
        let max = doc.flatten().iter().map(|n| n.id).max().unwrap_or(0);
        doc.next_id = doc.next_id.max(max + 1);
        Ok(doc)
    }

    /// Sync derived state with current geometry/intent: freeform-child
    /// offsets from x/y, clear offsets elsewhere, clear non-Fill basis,
    /// derive schema_version from content.
    pub fn canonicalize(&mut self) {
        fn walk(nodes: &mut [Node], parent: Option<(bool, f64, f64)>) {
            for n in nodes {
                match parent {
                    None => n.offset = None,
                    Some((true, px, py)) => {
                        // Preserve per axis (Astra B2): f32 cache cannot
                        // represent small offsets at large origins.
                        fn sync(origin: f64, cached: f32, old: Option<f32>) -> f32 {
                            match old {
                                Some(o) if (origin + f64::from(o)) as f32 == cached => o,
                                _ => (f64::from(cached) - origin) as f32,
                            }
                        }
                        n.offset = Some(Point {
                            x: sync(px, n.x, n.offset.map(|o| o.x)),
                            y: sync(py, n.y, n.offset.map(|o| o.y)),
                        });
                    }
                    Some((false, _, _)) => n.offset = None,
                }
                for axis in [&mut n.sizing.width, &mut n.sizing.height] {
                    if axis.mode != SizeMode::Fill {
                        axis.basis = 0.0;
                    }
                }
                let freeform = n.layout.is_none();
                let (wx, wy) = match (parent, n.offset) {
                    (Some((true, px, py)), Some(o)) => (px + f64::from(o.x), py + f64::from(o.y)),
                    _ => (f64::from(n.x), f64::from(n.y)),
                };
                walk(&mut n.children, Some((freeform, wx, wy)));
            }
        }
        walk(&mut self.nodes, None);
        self.schema_version = if self.has_layout_payload() { 2 } else { 1 };
    }

    pub fn has_layout_payload(&self) -> bool {
        self.flatten()
            .iter()
            .any(|n| n.layout.is_some() || !n.sizing.is_default() || n.offset.is_some())
    }

    pub fn save(&self, path: &std::path::Path) -> Result<(), std::io::Error> {
        let json = self.to_json().map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, std::io::Error> {
        let s = std::fs::read_to_string(path)?;
        Self::from_json(&s).map_err(std::io::Error::other)
    }

    /// SVG export (see `svg.rs`).
    pub fn to_svg(&self) -> String {
        crate::svg::to_svg(self)
    }
    pub fn to_svg_selection(&self, ids: &[u64]) -> Option<String> {
        crate::svg::to_svg_selection(self, ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NodeKind;

    #[test]
    fn create_find_remove() {
        let mut doc = Document::new();
        let a = doc.create(NodeKind::Rectangle, 0.0, 0.0, 100.0, 50.0);
        let b = doc.create(NodeKind::Ellipse, 200.0, 0.0, 80.0, 80.0);
        assert_eq!(doc.node_count(), 2);
        assert_eq!(doc.find(a).unwrap().name, "Rectangle 1");
        assert_eq!(doc.find(b).unwrap().kind, NodeKind::Ellipse);
        assert!(doc.remove(a).is_some());
        assert_eq!(doc.node_count(), 1);
        assert!(doc.find(a).is_none());
        assert!(doc.remove(9999).is_none());
    }

    #[test]
    fn frame_children_move_together() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 10.0, 10.0, 50.0, 50.0)
            .unwrap();
        doc.move_node(frame, 100.0, 50.0);
        let c = doc.find(child).unwrap();
        assert_eq!((c.x, c.y), (110.0, 60.0));
        assert_eq!(doc.find(frame).unwrap().x, 100.0);
    }

    #[test]
    fn hit_test_topmost_wins() {
        let mut doc = Document::new();
        let _bottom = doc.create(NodeKind::Rectangle, 0.0, 0.0, 100.0, 100.0);
        let top = doc.create(NodeKind::Rectangle, 50.0, 50.0, 100.0, 100.0);
        assert_eq!(doc.hit_test(75.0, 75.0), Some(top));
        assert_eq!(doc.hit_test(25.0, 25.0), Some(_bottom));
        assert_eq!(doc.hit_test(500.0, 500.0), None);
    }

    #[test]
    fn hit_test_prefers_child_over_frame() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 10.0, 10.0, 50.0, 50.0)
            .unwrap();
        assert_eq!(doc.hit_test(20.0, 20.0), Some(child));
        assert_eq!(doc.hit_test(200.0, 200.0), Some(frame));
    }

    #[test]
    fn hit_test_respects_frame_clipping() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        // Child spills past the frame's right/bottom edges.
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 350.0, 250.0, 200.0, 200.0)
            .unwrap();
        // Inside frame, over child: hit.
        assert_eq!(doc.hit_test(375.0, 275.0), Some(child));
        // Outside frame, over the clipped spill: no hit (not child, not frame).
        assert_eq!(doc.hit_test(450.0, 275.0), None);
        assert_eq!(doc.hit_test(375.0, 350.0), None);
        // Nested frame: inner child clipped by both frames.
        let inner = doc
            .create_child(frame, NodeKind::Frame, 300.0, 200.0, 200.0, 200.0)
            .unwrap();
        let inner_child = doc
            .create_child(inner, NodeKind::Rectangle, 350.0, 250.0, 200.0, 200.0)
            .unwrap();
        assert_eq!(doc.hit_test(390.0, 290.0), Some(inner_child));
        assert_eq!(doc.hit_test(450.0, 290.0), None);
    }

    #[test]
    fn json_round_trip() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        doc.create_child(frame, NodeKind::Text, 10.0, 10.0, 120.0, 32.0)
            .unwrap();
        doc.create(NodeKind::Ellipse, 500.0, 10.0, 60.0, 60.0);
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.node_count(), 3);
        assert_eq!(back.to_json().unwrap(), json);
        // Ids keep increasing after load.
        let mut back = back;
        let id = back.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        assert!(id > 3);
    }

    #[test]
    fn svg_export_contains_shapes() {
        let mut doc = Document::new();
        doc.create(NodeKind::Rectangle, 10.0, 20.0, 100.0, 50.0);
        doc.create(NodeKind::Ellipse, 200.0, 20.0, 60.0, 40.0);
        let text = doc.create(NodeKind::Text, 10.0, 100.0, 120.0, 32.0);
        doc.set_text(text, "Hello <world> & friends");
        let svg = doc.to_svg();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("<rect"));
        assert!(svg.contains("<ellipse"));
        assert!(svg.contains("Hello &lt;world&gt; &amp; friends"));
    }

    #[test]
    fn svg_export_does_not_duplicate_frame_children() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        doc.create_child(frame, NodeKind::Rectangle, 10.0, 10.0, 50.0, 50.0)
            .unwrap();
        let svg = doc.to_svg();
        // The child rect must appear exactly once (nested under its frame).
        assert_eq!(svg.matches("<rect x=\"10.0\"").count(), 1);
        // frame rect + clipPath rect + one child rect.
        assert_eq!(svg.matches("<rect").count(), 3);
    }

    #[test]
    fn svg_export_clips_frame_children() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 300.0);
        doc.create_child(frame, NodeKind::Rectangle, 350.0, 250.0, 200.0, 200.0)
            .unwrap();
        let svg = doc.to_svg();
        assert!(svg.contains(&format!("<clipPath id=\"clip-{frame}\">")));
        assert!(svg.contains(&format!("clip-path=\"url(#clip-{frame})\"")));
    }
    #[test]
    fn shipped_example_fixture_loads_without_loss() {
        // examples/welcome.craft.json doubles as the legacy-format fixture:
        // it must load and round-trip byte-semantically (same nodes/ids).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/welcome.craft.json"
        );
        let doc = Document::load(std::path::Path::new(path)).expect("example loads");
        assert_eq!(doc.node_count(), 4);
        assert_eq!(doc.next_id, 5);
        let again = Document::from_json(&doc.to_json().unwrap()).expect("round-trip");
        assert_eq!(doc, again);
    }
}
