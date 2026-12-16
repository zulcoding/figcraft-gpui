use serde::{Deserialize, Serialize};

use crate::{
    ApproxTextMeasurer, AxisSizing, Color, ComponentDef, LayoutSizing, Node, NodeKind, Point,
    SizeMode, TextMeasurer,
};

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
    /// Component definition registry (RFC 0002 §5); omitted when
    /// empty so component-free documents serialize byte-identically
    /// to pre-PR29 output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentDef>,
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
            components: Vec::new(),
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
        // RFC 0002 §9: structure inside an instance is the master's.
        if self.is_instance(parent_id) || self.is_cache_descendant(parent_id) {
            return None;
        }
        if self.find(parent_id).map(|p| p.kind) != Some(NodeKind::Frame) {
            return None;
        }
        let name = self.default_name(kind);
        let id = self.alloc_id();
        let parent = self.find_mut(parent_id)?;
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

    /// Remove a node (and its subtree) from the document. Cache
    /// descendants are not removable (RFC 0002 §9); instances are.
    pub fn remove(&mut self, id: u64) -> Option<Node> {
        if self.is_cache_descendant(id) {
            return None;
        }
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
        if !dx.is_finite() || !dy.is_finite() || self.is_managed(id) || self.is_cache_descendant(id)
        {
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
        if deltas.is_empty() || deltas.keys().any(|&id| self.is_cache_descendant(id)) {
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
        if self.is_cache_descendant(id) {
            return;
        }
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
        if self.is_cache_descendant(id) {
            return false;
        }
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
        if !value.is_finite() || self.is_cache_descendant(id) {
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
                let hug_supported = (n.kind == NodeKind::Frame && n.layout.is_some())
                    || n.kind == NodeKind::Text
                    || n.instance.is_some();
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

    /// Fill is master intent on instances (root projection) and
    /// cache nodes (RFC 0002 §7.3/§9): rejected there.
    pub fn set_fill(&mut self, id: u64, fill: Color) {
        if self.is_instance(id) || self.is_cache_descendant(id) {
            return;
        }
        if let Some(n) = self.find_mut(id) {
            n.fill = fill;
        }
    }

    pub fn set_name(&mut self, id: u64, name: &str) {
        if self.is_cache_descendant(id) {
            return;
        }
        if let Some(n) = self.find_mut(id) {
            n.name = name.to_string();
        }
    }

    pub fn set_text(&mut self, id: u64, text: &str) {
        if self.is_instance(id) || self.is_cache_descendant(id) {
            return;
        }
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
    /// version, and for component documents the complete resolve
    /// pass, RFC 0002 §10.1) so stale cache can never be written.
    /// Geometry is resolved with the approximate measurer; see
    /// [`Document::to_json_with`] for the app's shaped measurer.
    /// Byte-stable round-trip is qualified to the same measurement
    /// environment (§6.2).
    pub fn to_json(&self) -> Result<String, String> {
        self.to_json_with(&ApproxTextMeasurer)
    }

    pub fn to_json_with(&self, measurer: &dyn TextMeasurer) -> Result<String, String> {
        let mut doc = self.clone();
        doc.canonicalize_with(measurer);
        // Never write a document that cannot reopen (Astra B1).
        // Validation only here: canonicalize already resolved with
        // the caller's measurer, rebuilding would overwrite it.
        crate::validate::validate_only(&mut doc)?;
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())
    }

    pub fn from_json(s: &str) -> Result<Self, String> {
        // Serialized ingestion cap (§6.2): reject before parsing so
        // cache payload is counted before any expansion allocation.
        if s.len() as u64 > crate::components::MAX_SERIALIZED_BYTES {
            return Err("serialized document exceeds 512 MiB ingestion cap".into());
        }
        let mut doc: Self = serde_json::from_str(s).map_err(|e| e.to_string())?;
        crate::validate::validate_and_migrate(&mut doc)?;
        let max = doc.flatten().iter().map(|n| n.id).max().unwrap_or(0);
        doc.next_id = doc.next_id.max(max.saturating_add(1));
        Ok(doc)
    }

    /// Sync derived state with current geometry/intent: freeform-child
    /// offsets from x/y, clear offsets elsewhere, clear non-Fill basis,
    /// derive schema_version from content. Component documents also
    /// refresh root projections, strip definition caches, sort
    /// variant props, and run the complete resolve pass (§10.1) —
    /// but only after cap validation, so canonicalize never expands
    /// an invalid document.
    pub fn canonicalize(&mut self) {
        self.canonicalize_with(&ApproxTextMeasurer);
    }

    pub fn canonicalize_with(&mut self, measurer: &dyn TextMeasurer) {
        fn walk(nodes: &mut [Node], parent: Option<(bool, f64, f64)>, in_cache: bool) {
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
                if !in_cache {
                    // Keys live only in variant trees and cache
                    // annotations (§10.1).
                    n.key = 0;
                }
                if n.instance.is_some() && !in_cache {
                    n.text = String::new();
                    n.font_size = 16.0;
                }
                let freeform = n.layout.is_none();
                let (wx, wy) = match (parent, n.offset) {
                    (Some((true, px, py)), Some(o)) => (px + f64::from(o.x), py + f64::from(o.y)),
                    _ => (f64::from(n.x), f64::from(n.y)),
                };
                let child_in_cache = in_cache || n.instance.is_some();
                walk(&mut n.children, Some((freeform, wx, wy)), child_in_cache);
            }
        }
        walk(&mut self.nodes, None, false);
        if self.has_components() {
            self.canonicalize_definitions();
            // Resolve only a cap-valid document (§6.2); an invalid
            // one is left untouched for validate to reject loudly.
            if crate::components::validate_component_document(self).is_ok() {
                self.resolve_with(measurer);
                // Resolve rewrote cache geometry; offsets inside the
                // cache follow the same sync rules as authored nodes.
                walk(&mut self.nodes, None, false);
            }
        }
        self.schema_version = if self.has_layout_payload() || self.has_components() {
            2
        } else {
            1
        };
    }

    /// Definition-side canonicalization (§10.1): props sorted by axis
    /// declaration order, nested-instance caches stripped and root
    /// projections refreshed, authored offsets synced.
    fn canonicalize_definitions(&mut self) {
        // Root projections need the registry; snapshot (fill, layout)
        // per (component, variant) first.
        let projections: std::collections::HashMap<(u64, u64), (Color, Option<crate::AutoLayout>)> =
            self.components
                .iter()
                .flat_map(|def| {
                    def.variants
                        .iter()
                        .map(move |v| ((def.id, v.id), (v.root.fill, v.root.layout)))
                })
                .collect();
        fn walk(
            node: &mut Node,
            parent: Option<(bool, f64, f64)>,
            projections: &std::collections::HashMap<(u64, u64), (Color, Option<crate::AutoLayout>)>,
        ) {
            match parent {
                None => node.offset = None,
                Some((true, px, py)) => {
                    fn sync(origin: f64, cached: f32, old: Option<f32>) -> f32 {
                        match old {
                            Some(o) if (origin + f64::from(o)) as f32 == cached => o,
                            _ => (f64::from(cached) - origin) as f32,
                        }
                    }
                    node.offset = Some(Point {
                        x: sync(px, node.x, node.offset.map(|o| o.x)),
                        y: sync(py, node.y, node.offset.map(|o| o.y)),
                    });
                }
                Some((false, _, _)) => node.offset = None,
            }
            for axis in [&mut node.sizing.width, &mut node.sizing.height] {
                if axis.mode != SizeMode::Fill {
                    axis.basis = 0.0;
                }
            }
            if let Some(inst) = &node.instance {
                if let Some((fill, layout)) = projections.get(&(inst.component, inst.variant)) {
                    node.fill = *fill;
                    node.layout = *layout;
                }
                node.children.clear();
                node.text = String::new();
                node.font_size = 16.0;
                return;
            }
            let freeform = node.layout.is_none();
            let (wx, wy) = match (parent, node.offset) {
                (Some((true, px, py)), Some(o)) => (px + f64::from(o.x), py + f64::from(o.y)),
                _ => (f64::from(node.x), f64::from(node.y)),
            };
            for child in &mut node.children {
                walk(child, Some((freeform, wx, wy)), projections);
            }
        }
        for def in &mut self.components {
            let axis_order: Vec<String> = def.axes.iter().map(|a| a.name.clone()).collect();
            for variant in &mut def.variants {
                variant.props.sort_by_key(|(name, _)| {
                    axis_order
                        .iter()
                        .position(|a| a == name)
                        .unwrap_or(usize::MAX)
                });
                walk(&mut variant.root, None, &projections);
            }
        }
    }

    /// Layout payload in authored state (canvas authored nodes and
    /// definition trees; cache projections do not count on their
    /// own). Schema version is derived from this or component
    /// payload (§10.1).
    pub fn has_layout_payload(&self) -> bool {
        fn authored(nodes: &[Node]) -> bool {
            nodes.iter().any(|n| {
                n.layout.is_some()
                    || !n.sizing.is_default()
                    || n.offset.is_some()
                    || (n.instance.is_none() && authored(&n.children))
            })
        }
        if authored(&self.nodes) {
            return true;
        }
        self.components.iter().any(|def| {
            def.variants.iter().any(|variant| {
                fn walk(n: &Node) -> bool {
                    n.layout.is_some()
                        || !n.sizing.is_default()
                        || n.offset.is_some()
                        || (n.instance.is_none() && n.children.iter().any(walk))
                }
                walk(&variant.root)
            })
        })
    }

    pub fn save(&self, path: &std::path::Path) -> Result<(), std::io::Error> {
        self.save_with(path, &ApproxTextMeasurer)
    }

    pub fn save_with(
        &self,
        path: &std::path::Path,
        measurer: &dyn TextMeasurer,
    ) -> Result<(), std::io::Error> {
        let json = self.to_json_with(measurer).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, std::io::Error> {
        // Ingestion cap before reading the file into memory (§6.2).
        let len = std::fs::metadata(path)?.len();
        if len > crate::components::MAX_SERIALIZED_BYTES {
            return Err(std::io::Error::other(
                "serialized document exceeds 512 MiB ingestion cap",
            ));
        }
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
