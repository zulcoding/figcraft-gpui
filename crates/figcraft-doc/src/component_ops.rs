//! Component lifecycle + master-edit operations (RFC 0002 §9, PR31).
//!
//! Every operation here is transactional: it either commits a fully
//! validated, resolved document or leaves `self` byte-identical
//! (including allocators), so the app records exactly one undo step
//! per committed operation and none for a no-op/refusal. Master edits
//! mutate the definition and re-expand instances through the normal
//! resolve pass, so canvas instances update immediately.

use std::collections::{HashMap, HashSet};

use crate::components::{
    authored_by_key, find_component, find_variant, override_eligible, override_value_domain,
    resolve_override, validate_component_document, Expander, MAX_REF_DEPTH,
};
use crate::edit::reorder_siblings;
use crate::{
    Align, ApproxTextMeasurer, AutoLayout, AxisSizing, Color, ComponentDef, Distribute, Document,
    LayoutSizing, Node, NodeKind, Override, OverrideKind, OverrideSegment, OverrideValue, Point,
    Rect, RectAxis, SizeMode, TextMeasurer, Variant, VariantAxis, ZOrder,
};

/// Outcome of [`Document::rename_component`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RenameComponentOutcome {
    Renamed,
    Unchanged,
    /// Another component already carries the name (§9.2: explicit
    /// rename collision is rejected, never suffixed).
    Collision,
    /// Empty/over-long/control-character name.
    Invalid,
    NotFound,
    /// Caps/validation refused the tentative document.
    Refused,
}

/// Outcome of [`Document::delete_component`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeleteComponentOutcome {
    Deleted {
        detached: usize,
        pruned: usize,
    },
    /// Instances exist and the caller did not choose detach-all
    /// (RFC D5: detach-all-or-cancel, never dangling references).
    NeedsChoice {
        instances: usize,
    },
    NotFound,
    Refused,
}

/// Outcome of a master-edit operation. `Changed` carries the number
/// of overrides pruned by §7.4 revalidation inside the transaction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MasterEditOutcome {
    Changed { pruned: usize },
    Unchanged,
    Refused,
    /// Paste into a master would close a component dependency
    /// cycle (RFC 0002 §11); document unchanged.
    Cycle,
}

impl MasterEditOutcome {
    pub fn is_changed(&self) -> bool {
        matches!(self, MasterEditOutcome::Changed { .. })
    }
}

/// Editor-local master preview (§9.1): the variant root tree with
/// nested instances expanded, solved to resolved geometry, root at
/// the origin. Authored nodes keep their document ids (selection
/// identity); expansion cache nodes carry id 0 and no instance/key
/// payload, so previewing consumes no `next_id`, mutates no document
/// bytes, and works at allocator exhaustion. `instance_ids` are the
/// authored nested-instance node ids inside the preview.
#[derive(Clone, Debug)]
pub struct MasterPreview {
    pub root: Node,
    pub instance_ids: Vec<u64>,
}

// ---------------------------------------------------------------------------
// Authored-tree helpers (traversal stops at instance boundaries: their
// stored children are cache/empty, never authored intent).
// ---------------------------------------------------------------------------

fn find_tree(node: &Node, id: u64) -> Option<&Node> {
    if node.id == id {
        return Some(node);
    }
    if node.instance.is_some() {
        return None;
    }
    node.children.iter().find_map(|c| find_tree(c, id))
}

fn find_tree_mut(node: &mut Node, id: u64) -> Option<&mut Node> {
    if node.id == id {
        return Some(node);
    }
    if node.instance.is_some() {
        return None;
    }
    node.children.iter_mut().find_map(|c| find_tree_mut(c, id))
}

fn parent_tree(node: &Node, id: u64) -> Option<&Node> {
    if node.instance.is_some() {
        return None;
    }
    for child in &node.children {
        if child.id == id {
            return Some(node);
        }
        if let Some(found) = parent_tree(child, id) {
            return Some(found);
        }
    }
    None
}

fn remove_tree(node: &mut Node, id: u64) -> Option<Node> {
    if node.instance.is_some() {
        return None;
    }
    if let Some(pos) = node.children.iter().position(|c| c.id == id) {
        return Some(node.children.remove(pos));
    }
    node.children.iter_mut().find_map(|c| remove_tree(c, id))
}

fn shift_subtree(node: &mut Node, dx: f32, dy: f32) {
    node.x += dx;
    node.y += dy;
    for child in &mut node.children {
        shift_subtree(child, dx, dy);
    }
}

fn alloc_id(next_id: &mut u64) -> Option<u64> {
    if *next_id == 0 || *next_id == u64::MAX {
        return None;
    }
    let id = *next_id;
    *next_id += 1;
    Some(id)
}

fn alloc_key(next_key: &mut u64) -> Option<u64> {
    if *next_key == 0 {
        return None;
    }
    let key = *next_key;
    *next_key = next_key.checked_add(1)?;
    Some(key)
}

/// Authored instance node ids of `component` in a canvas forest
/// (cache descendants are expansion, not authored instances).
fn canvas_instances(nodes: &[Node], component: u64, out: &mut Vec<u64>) {
    for node in nodes {
        match &node.instance {
            Some(inst) => {
                if inst.component == component {
                    out.push(node.id);
                }
            }
            None => canvas_instances(&node.children, component, out),
        }
    }
}

/// Authored instance node ids of `component` in one master tree.
fn master_instances(root: &Node, component: u64, out: &mut Vec<u64>) {
    match &root.instance {
        Some(inst) => {
            if inst.component == component {
                out.push(root.id);
            }
        }
        None => {
            for child in &root.children {
                master_instances(child, component, out);
            }
        }
    }
}

impl Document {
    /// Total authored instances of a component: canvas plus inside
    /// every master (§9.2 delete choice counts both).
    pub fn component_instance_count(&self, component: u64) -> usize {
        let mut out = Vec::new();
        canvas_instances(&self.nodes, component, &mut out);
        for def in &self.components {
            for variant in &def.variants {
                master_instances(&variant.root, component, &mut out);
            }
        }
        out.len()
    }

    /// Rename a component definition (§9.2): definition name only,
    /// instance names untouched, collision rejected. Transactional
    /// against the §6.2 caps (a name is growth).
    pub fn rename_component(&mut self, component: u64, name: &str) -> RenameComponentOutcome {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 200 || name.chars().any(|c| c.is_control()) {
            return RenameComponentOutcome::Invalid;
        }
        let Some(def) = find_component(&self.components, component) else {
            return RenameComponentOutcome::NotFound;
        };
        if def.name == name {
            return RenameComponentOutcome::Unchanged;
        }
        if self
            .components
            .iter()
            .any(|c| c.id != component && c.name == name)
        {
            return RenameComponentOutcome::Collision;
        }
        let backup = self.clone();
        if let Some(def) = self.components.iter_mut().find(|c| c.id == component) {
            def.name = name.to_string();
        }
        if validate_component_document(self).is_err() {
            *self = backup;
            return RenameComponentOutcome::Refused;
        }
        self.invalidate_authored_revision();
        RenameComponentOutcome::Renamed
    }
}

impl Document {
    /// Solved master preview with the approximate measurer.
    pub fn master_preview(&self, component: u64, variant: u64) -> Option<MasterPreview> {
        self.master_preview_with(component, variant, &ApproxTextMeasurer)
    }

    /// Solved master preview (§9.1 preview identity is editor-local):
    /// nested instances expanded with their stored overrides, root
    /// normalized to the origin, geometry solved in a throwaway
    /// plain document. `self` is never mutated and no allocator is
    /// consumed. Returns `None` for an unknown target or a document
    /// that fails component validation (expansion assumes validity).
    pub fn master_preview_with(
        &self,
        component: u64,
        variant: u64,
        measurer: &dyn TextMeasurer,
    ) -> Option<MasterPreview> {
        let def = find_component(&self.components, component)?;
        let variant_ref = find_variant(def, variant)?;
        validate_component_document(self).ok()?;
        let expander = Expander {
            components: &self.components,
            measurer,
        };
        let mut instance_ids = Vec::new();
        fn build(node: &Node, expander: &Expander, instance_ids: &mut Vec<u64>) -> Node {
            let mut out = node.clone();
            out.key = 0;
            if let Some(inst) = &node.instance {
                instance_ids.push(node.id);
                let (mut children, fill, layout) =
                    expander.expand_instance(inst, &inst.overrides, &[]);
                fn strip_cache(nodes: &mut [Node]) {
                    for n in nodes {
                        n.id = 0;
                        n.key = 0;
                        n.instance = None;
                        strip_cache(&mut n.children);
                    }
                }
                strip_cache(&mut children);
                out.children = children;
                out.fill = fill;
                out.layout = layout;
                out.text = String::new();
                out.font_size = 16.0;
                out.instance = None;
                // Non-auto root Hug extent (§8.2), materialized
                // before the solver sees the node, exactly as
                // canvas expansion does.
                if out.layout.is_none() {
                    let (w, h) = expander.hug_extent(&out.children, out.sizing);
                    if let Some(w) = w {
                        out.w = w;
                    }
                    if let Some(h) = h {
                        out.h = h;
                    }
                }
            } else {
                out.children = node
                    .children
                    .iter()
                    .map(|c| build(c, expander, instance_ids))
                    .collect();
            }
            out
        }
        let mut root = build(&variant_ref.root, &expander, &mut instance_ids);
        root.x = 0.0;
        root.y = 0.0;
        root.offset = None;
        if root.layout.is_none() {
            let (w, h) = expander.hug_extent(&root.children, root.sizing);
            if let Some(w) = w {
                root.w = w;
            }
            if let Some(h) = h {
                root.h = h;
            }
        }
        // Solve geometry in a throwaway plain document (instance/key
        // payload already stripped, so this is the plain solver).
        let mut temp = Document::new();
        temp.nodes = vec![root];
        temp.relayout_with(measurer);
        let root = temp.nodes.into_iter().next()?;
        Some(MasterPreview { root, instance_ids })
    }

    /// Authored master node clone (intent, not resolved geometry).
    pub fn master_node(&self, component: u64, variant: u64, id: u64) -> Option<Node> {
        self.master_node_ref(component, variant, id).cloned()
    }

    /// Authored master node, borrowed (Sol PR32): read-only
    /// callers (the Properties panel) must not clone the whole
    /// authored subtree just to display one node's fields.
    pub fn master_node_ref(&self, component: u64, variant: u64, id: u64) -> Option<&Node> {
        let def = find_component(&self.components, component)?;
        let variant = find_variant(def, variant)?;
        find_tree(&variant.root, id)
    }

    /// Resolved preview rects by authored id (approximate measurer;
    /// internal intent-capture for sizing/layout transitions).
    fn master_preview_rects_with(
        &self,
        component: u64,
        variant: u64,
        measurer: &dyn TextMeasurer,
    ) -> HashMap<u64, Rect> {
        let mut map = HashMap::new();
        if let Some(preview) = self.master_preview_with(component, variant, measurer) {
            fn walk(node: &Node, map: &mut HashMap<u64, Rect>) {
                if node.id != 0 {
                    map.insert(node.id, (node.x, node.y, node.w, node.h));
                }
                for child in &node.children {
                    walk(child, map);
                }
            }
            walk(&preview.root, &mut map);
        }
        map
    }

    /// Transactional master mutation: `edit` receives the variant
    /// root plus the family key allocator and document id allocator.
    /// `None` = refused, `Some(false)` = unchanged; both restore the
    /// exact prior document. A changed edit prunes invalid overrides
    /// (§7.4), validates caps, and resolves so instances update in
    /// the same transaction; any failure rolls everything back.
    fn master_edit(
        &mut self,
        component: u64,
        variant: u64,
        edit: impl FnOnce(&mut Node, &mut u64, &mut u64) -> Option<bool>,
    ) -> MasterEditOutcome {
        let Some(di) = self.components.iter().position(|c| c.id == component) else {
            return MasterEditOutcome::Refused;
        };
        let Some(vi) = self.components[di]
            .variants
            .iter()
            .position(|v| v.id == variant)
        else {
            return MasterEditOutcome::Refused;
        };
        let backup = self.clone();
        let changed = {
            let def = &mut self.components[di];
            let next_key = &mut def.next_key;
            let root = &mut def.variants[vi].root;
            edit(root, next_key, &mut self.next_id)
        };
        match changed {
            Some(true) => {
                let pruned = self.revalidate_overrides();
                if validate_component_document(self).is_ok() && self.resolve() {
                    self.invalidate_authored_revision();
                    MasterEditOutcome::Changed { pruned }
                } else {
                    *self = backup;
                    MasterEditOutcome::Refused
                }
            }
            Some(false) => {
                *self = backup;
                MasterEditOutcome::Unchanged
            }
            None => {
                *self = backup;
                MasterEditOutcome::Refused
            }
        }
    }

    pub fn master_set_name(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        name: &str,
    ) -> MasterEditOutcome {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 200 || name.chars().any(|c| c.is_control()) {
            return MasterEditOutcome::Refused;
        }
        let name = name.to_string();
        self.master_edit(component, variant, |root, _, _| {
            let node = find_tree_mut(root, id)?;
            if node.name == name {
                return Some(false);
            }
            node.name = name;
            Some(true)
        })
    }

    pub fn master_set_text(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        text: &str,
    ) -> MasterEditOutcome {
        let text = text.to_string();
        self.master_edit(component, variant, |root, _, _| {
            let node = find_tree_mut(root, id)?;
            if node.kind != NodeKind::Text || node.instance.is_some() {
                return None;
            }
            if node.text == text {
                return Some(false);
            }
            node.text = text;
            Some(true)
        })
    }

    pub fn master_set_fill(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        fill: Color,
    ) -> MasterEditOutcome {
        self.master_edit(component, variant, |root, _, _| {
            let node = find_tree_mut(root, id)?;
            // Nested-instance fill is root projection, not intent.
            if node.instance.is_some() {
                return None;
            }
            if node.fill == fill {
                return Some(false);
            }
            node.fill = fill;
            Some(true)
        })
    }
}

impl Document {
    /// Properties rect-axis edit on a master node, mirroring canvas
    /// intent rules: root origin is fixed, managed x/y is layout
    /// owned, w/h only on effectively-Fixed axes. `value` is in
    /// master-preview coordinates (root at origin).
    pub fn master_set_rect_axis(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        axis: RectAxis,
        value: f32,
    ) -> MasterEditOutcome {
        self.master_set_rect_axis_with(component, variant, id, axis, value, &ApproxTextMeasurer)
    }

    /// Same as `master_set_rect_axis` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    pub fn master_set_rect_axis_with(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        axis: RectAxis,
        value: f32,
        measurer: &dyn TextMeasurer,
    ) -> MasterEditOutcome {
        if !value.is_finite() {
            return MasterEditOutcome::Refused;
        }
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let Some(node) = self.master_node(component, variant, id) else {
            return MasterEditOutcome::Refused;
        };
        let def = find_component(&self.components, component);
        let root_id = def
            .and_then(|d| find_variant(d, variant))
            .map(|v| v.root.id);
        let parent = def
            .and_then(|d| find_variant(d, variant))
            .and_then(|v| parent_tree(&v.root, id))
            .map(|p| (p.id, p.layout.is_some()));
        self.master_edit(component, variant, |root, _, _| {
            let node_mut = find_tree_mut(root, id)?;
            match axis {
                RectAxis::X | RectAxis::Y => {
                    if Some(id) == root_id {
                        // Master root sits at the origin; only a
                        // no-op edit is accepted.
                        return if value == 0.0 { Some(false) } else { None };
                    }
                    let (parent_id, parent_auto) = parent?;
                    if parent_auto {
                        return None; // managed: layout owns position
                    }
                    let parent_rect = rects.get(&parent_id).copied()?;
                    let derived = f64::from(value)
                        - f64::from(if axis == RectAxis::X {
                            parent_rect.0
                        } else {
                            parent_rect.1
                        });
                    if derived.abs() > 2e6 || value.abs() > 2e6 {
                        return None;
                    }
                    let mut offset = node_mut.offset.unwrap_or(Point {
                        x: node_mut.x - parent_rect.0,
                        y: node_mut.y - parent_rect.1,
                    });
                    let slot = if axis == RectAxis::X {
                        &mut offset.x
                    } else {
                        &mut offset.y
                    };
                    if *slot == derived as f32 {
                        return Some(false);
                    }
                    let delta = derived as f32 - *slot;
                    *slot = derived as f32;
                    node_mut.offset = Some(offset);
                    if axis == RectAxis::X {
                        shift_subtree(node_mut, delta, 0.0);
                    } else {
                        shift_subtree(node_mut, 0.0, delta);
                    }
                    Some(true)
                }
                RectAxis::W | RectAxis::H => {
                    if !(1.0..=1e6).contains(&value) {
                        return None;
                    }
                    let hug_supported = (node.kind == NodeKind::Frame && node.layout.is_some())
                        || node.kind == NodeKind::Text
                        || node.instance.is_some()
                        || Some(id) == root_id;
                    let mode = if axis == RectAxis::W {
                        node.sizing.width.mode
                    } else {
                        node.sizing.height.mode
                    };
                    if mode != SizeMode::Fixed && !(mode == SizeMode::Hug && !hug_supported) {
                        return None;
                    }
                    let slot = if axis == RectAxis::W {
                        &mut node_mut.w
                    } else {
                        &mut node_mut.h
                    };
                    if *slot == value {
                        return Some(false);
                    }
                    *slot = value;
                    Some(true)
                }
            }
        })
    }

    /// Move a freeform master child to an absolute offset (drag
    /// commit/preview). Root and managed children are refused.
    pub fn master_move_node_to(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        offset: Point,
    ) -> MasterEditOutcome {
        if !offset.x.is_finite()
            || !offset.y.is_finite()
            || offset.x.abs() > 2e6
            || offset.y.abs() > 2e6
        {
            return MasterEditOutcome::Refused;
        }
        let parent_auto = find_component(&self.components, component)
            .and_then(|d| find_variant(d, variant))
            .and_then(|v| parent_tree(&v.root, id))
            .map(|p| p.layout.is_some());
        self.master_edit(component, variant, |root, _, _| {
            if root.id == id {
                return None;
            }
            match parent_auto {
                Some(false) => {}
                _ => return None,
            }
            let node = find_tree_mut(root, id)?;
            let old = node.offset?;
            if old == offset {
                return Some(false);
            }
            let (dx, dy) = (offset.x - old.x, offset.y - old.y);
            node.offset = Some(offset);
            shift_subtree(node, dx, dy);
            Some(true)
        })
    }

    /// Handle-drag resize on a master node, mirroring canvas intent
    /// translation: a changed axis converts Hug/Fill to Fixed at the
    /// dragged size, returning to the original size restores the
    /// original sizing, freeform position follows the dragged origin,
    /// managed/root position is not intent. Rects are in
    /// master-preview coordinates.
    #[allow(clippy::too_many_arguments)] // mirrors canvas resize_node intent args
    pub fn master_resize_node(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        orig: Rect,
        target: Rect,
        orig_offset: Option<Point>,
        orig_sizing: LayoutSizing,
    ) -> MasterEditOutcome {
        let (x, y, w, h) = target;
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || !(1.0..=1e6).contains(&w)
            || !(1.0..=1e6).contains(&h)
        {
            return MasterEditOutcome::Refused;
        }
        // Zero-delta handle click / drag back to origin: no-op, and
        // never rewrite authored x/y with preview coordinates.
        if target == orig {
            return MasterEditOutcome::Unchanged;
        }
        let parent_auto = find_component(&self.components, component)
            .and_then(|d| find_variant(d, variant))
            .and_then(|v| parent_tree(&v.root, id))
            .map(|p| p.layout.is_some());
        self.master_edit(component, variant, |root, _, _| {
            let is_root = root.id == id;
            let node = find_tree_mut(root, id)?;
            if w == orig.2 {
                node.sizing.width = orig_sizing.width;
                if node.sizing.width.mode == SizeMode::Fixed {
                    node.w = w;
                }
            } else {
                node.sizing.width = AxisSizing::fixed();
                node.w = w;
            }
            if h == orig.3 {
                node.sizing.height = orig_sizing.height;
                if node.sizing.height.mode == SizeMode::Fixed {
                    node.h = h;
                }
            } else {
                node.sizing.height = AxisSizing::fixed();
                node.h = h;
            }
            if !is_root && parent_auto == Some(false) {
                let base = orig_offset?;
                let derived = Point {
                    x: base.x + (x - orig.0),
                    y: base.y + (y - orig.1),
                };
                if derived.x.abs() > 2e6 || derived.y.abs() > 2e6 {
                    return None;
                }
                node.offset = Some(derived);
            }
            node.x = x;
            node.y = y;
            Some(true)
        })
    }

    /// Sizing-selector transition on a master node. Entering Fill
    /// captures basis = resolved preview size; Hug/Fill -> Fixed
    /// makes the resolved size the Fixed intent.
    pub fn master_set_sizing(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        width_axis: bool,
        mode: SizeMode,
    ) -> MasterEditOutcome {
        self.master_set_sizing_with(
            component,
            variant,
            id,
            width_axis,
            mode,
            &ApproxTextMeasurer,
        )
    }

    /// Same as `master_set_sizing` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    pub fn master_set_sizing_with(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        width_axis: bool,
        mode: SizeMode,
        measurer: &dyn TextMeasurer,
    ) -> MasterEditOutcome {
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let root_id = find_component(&self.components, component)
            .and_then(|d| find_variant(d, variant))
            .map(|v| v.root.id);
        self.master_edit(component, variant, |root, _, _| {
            let node = find_tree_mut(root, id)?;
            if mode == SizeMode::Hug
                && !(node.kind == NodeKind::Frame && node.layout.is_some())
                && node.kind != NodeKind::Text
                && node.instance.is_none()
                && Some(id) != root_id
            {
                return None;
            }
            let resolved = rects
                .get(&id)
                .map(|r| if width_axis { r.2 } else { r.3 })
                .unwrap_or(if width_axis { node.w } else { node.h });
            let axis = if width_axis {
                &mut node.sizing.width
            } else {
                &mut node.sizing.height
            };
            if axis.mode == mode {
                return Some(false);
            }
            *axis = match mode {
                SizeMode::Fixed => AxisSizing::fixed(),
                SizeMode::Hug => AxisSizing::hug(),
                SizeMode::Fill => AxisSizing::fill(resolved.clamp(1.0, 1e6)),
            };
            if mode == SizeMode::Fixed {
                if width_axis {
                    node.w = resolved.clamp(1.0, 1e6);
                } else {
                    node.h = resolved.clamp(1.0, 1e6);
                }
            }
            Some(true)
        })
    }

    /// Enable/update/disable auto-layout on a master frame (never a
    /// nested instance: its layout is the nested root projection).
    /// Disabling preserves resolved preview geometry as child offset
    /// intent, mirroring canvas disable transitions.
    pub fn master_set_layout(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        layout: Option<AutoLayout>,
    ) -> MasterEditOutcome {
        self.master_set_layout_with(component, variant, id, layout, &ApproxTextMeasurer)
    }

    /// Same as `master_set_layout` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    pub fn master_set_layout_with(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        layout: Option<AutoLayout>,
        measurer: &dyn TextMeasurer,
    ) -> MasterEditOutcome {
        if let Some(l) = layout {
            let values = [
                l.gap,
                l.padding.left,
                l.padding.right,
                l.padding.top,
                l.padding.bottom,
            ];
            if values
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1e6).contains(v))
            {
                return MasterEditOutcome::Refused;
            }
        }
        let rects = self.master_preview_rects_with(component, variant, measurer);
        self.master_edit(component, variant, |root, _, _| {
            let node = find_tree_mut(root, id)?;
            if node.kind != NodeKind::Frame || node.instance.is_some() {
                return None;
            }
            match layout {
                Some(l) => {
                    if node.layout == Some(l) {
                        return Some(false);
                    }
                    let enabling = node.layout.is_none();
                    node.layout = Some(l);
                    if enabling {
                        for child in &mut node.children {
                            child.offset = None;
                        }
                    }
                    Some(true)
                }
                None => {
                    if node.layout.is_none() {
                        return Some(false);
                    }
                    let frame_rect = rects.get(&id).copied()?;
                    // Preflight derived offsets before mutating.
                    for child in &node.children {
                        let r = rects.get(&child.id).copied()?;
                        if (r.0 - frame_rect.0).abs() > 2e6 || (r.1 - frame_rect.1).abs() > 2e6 {
                            return None;
                        }
                    }
                    for (axis, size) in [
                        (&mut node.sizing.width, frame_rect.2),
                        (&mut node.sizing.height, frame_rect.3),
                    ] {
                        match axis.mode {
                            SizeMode::Hug => *axis = AxisSizing::fixed(),
                            SizeMode::Fill => axis.basis = size.clamp(1.0, 1e6),
                            SizeMode::Fixed => axis.basis = 0.0,
                        }
                    }
                    if node.sizing.width.mode == SizeMode::Fixed {
                        node.w = frame_rect.2.clamp(1.0, 1e6);
                    }
                    if node.sizing.height.mode == SizeMode::Fixed {
                        node.h = frame_rect.3.clamp(1.0, 1e6);
                    }
                    for child in &mut node.children {
                        let r = rects.get(&child.id).copied()?;
                        child.offset = Some(Point {
                            x: r.0 - frame_rect.0,
                            y: r.1 - frame_rect.1,
                        });
                        let hug_supported = (child.kind == NodeKind::Frame
                            && child.layout.is_some())
                            || child.kind == NodeKind::Text
                            || child.instance.is_some();
                        for (axis, _size) in [
                            (&mut child.sizing.width, r.2),
                            (&mut child.sizing.height, r.3),
                        ] {
                            match axis.mode {
                                SizeMode::Fill => {
                                    *axis = AxisSizing::fixed();
                                }
                                SizeMode::Hug if !hug_supported => {
                                    *axis = AxisSizing::fixed();
                                }
                                _ => axis.basis = 0.0,
                            }
                        }
                        if child.sizing.width.mode == SizeMode::Fixed {
                            child.w = r.2.clamp(1.0, 1e6);
                        }
                        if child.sizing.height.mode == SizeMode::Fixed {
                            child.h = r.3.clamp(1.0, 1e6);
                        }
                    }
                    node.layout = None;
                    Some(true)
                }
            }
        })
    }
}

impl Document {
    /// Add a child node inside a master frame (root or plain frame;
    /// never inside a nested instance). Position is in
    /// master-preview coordinates; freeform parents store offset
    /// intent, auto-layout parents append to the flow. Fresh id and
    /// fresh template key from the family allocator (§6.1).
    #[allow(clippy::too_many_arguments)] // placement + kind, mirrors create_child
    pub fn master_add_child(
        &mut self,
        component: u64,
        variant: u64,
        parent_id: u64,
        kind: NodeKind,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> (MasterEditOutcome, Option<u64>) {
        self.master_add_child_with(
            component,
            variant,
            parent_id,
            kind,
            x,
            y,
            w,
            h,
            &ApproxTextMeasurer,
        )
    }

    /// Same as `master_add_child` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    #[allow(clippy::too_many_arguments)] // placement + kind + measurer
    pub fn master_add_child_with(
        &mut self,
        component: u64,
        variant: u64,
        parent_id: u64,
        kind: NodeKind,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        measurer: &dyn TextMeasurer,
    ) -> (MasterEditOutcome, Option<u64>) {
        if ![x, y, w, h].iter().all(|v| v.is_finite())
            || !(1.0..=1e6).contains(&w)
            || !(1.0..=1e6).contains(&h)
        {
            return (MasterEditOutcome::Refused, None);
        }
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let mut created = None;
        let outcome = self.master_edit(component, variant, |root, next_key, next_id| {
            // Default name counted over the authored tree.
            fn count_kind(node: &Node, kind: NodeKind) -> usize {
                (node.kind == kind) as usize
                    + if node.instance.is_some() {
                        0
                    } else {
                        node.children.iter().map(|c| count_kind(c, kind)).sum()
                    }
            }
            let name = format!("{} {}", kind.label(), count_kind(root, kind) + 1);
            let parent = find_tree_mut(root, parent_id)?;
            if parent.kind != NodeKind::Frame || parent.instance.is_some() {
                return None;
            }
            let parent_rect = rects.get(&parent_id).copied()?;
            let offset = if parent.layout.is_none() {
                let o = Point {
                    x: x - parent_rect.0,
                    y: y - parent_rect.1,
                };
                if o.x.abs() > 2e6 || o.y.abs() > 2e6 {
                    return None;
                }
                Some(o)
            } else {
                None
            };
            let id = alloc_id(next_id)?;
            let key = alloc_key(next_key)?;
            let mut node = Node::new(id, kind, name, x, y, w, h);
            node.key = key;
            node.offset = offset;
            parent.children.push(node);
            created = Some(id);
            Some(true)
        });
        if outcome.is_changed() {
            (outcome, created)
        } else {
            (outcome, None)
        }
    }

    /// Delete master nodes (never the root; exiting with an empty
    /// root is allowed, §9.1). Overrides targeting deleted nodes
    /// are pruned inside the transaction and counted.
    pub fn master_delete_nodes(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
    ) -> MasterEditOutcome {
        let ids: Vec<u64> = ids.to_vec();
        self.master_edit(component, variant, |root, _, _| {
            // Top-level within the tree: drop ids with a selected
            // ancestor, the root, and unknown ids.
            fn is_descendant(node: &Node, id: u64) -> bool {
                node.instance.is_none()
                    && node
                        .children
                        .iter()
                        .any(|c| c.id == id || is_descendant(c, id))
            }
            let roots: Vec<u64> = ids
                .iter()
                .copied()
                .filter(|&id| {
                    id != root.id
                        && find_tree(root, id).is_some()
                        && !ids.iter().any(|&other| {
                            other != id
                                && find_tree(root, other)
                                    .map(|n| is_descendant(n, id))
                                    .unwrap_or(false)
                        })
                })
                .collect();
            if roots.is_empty() {
                return Some(false);
            }
            let mut removed = 0;
            for id in roots {
                if remove_tree(root, id).is_some() {
                    removed += 1;
                }
            }
            Some(removed > 0)
        })
    }

    /// Sibling z-order inside the master tree, grouped by parent.
    pub fn master_z_order(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
        op: ZOrder,
    ) -> MasterEditOutcome {
        let ids: Vec<u64> = ids.to_vec();
        self.master_edit(component, variant, |root, _, _| {
            let mut parents: Vec<u64> = Vec::new();
            for &id in &ids {
                if let Some(parent) = parent_tree(root, id) {
                    if !parents.contains(&parent.id) {
                        parents.push(parent.id);
                    }
                }
            }
            if parents.is_empty() {
                return Some(false);
            }
            let mut changed = false;
            for parent_id in parents {
                let selected: Vec<u64> = ids
                    .iter()
                    .copied()
                    .filter(|&id| parent_tree(root, id).map(|p| p.id) == Some(parent_id))
                    .collect();
                if let Some(parent) = find_tree_mut(root, parent_id) {
                    changed |= reorder_siblings(&mut parent.children, &selected, op);
                }
            }
            Some(changed)
        })
    }

    /// Duplicate a master subtree: fresh ids and fresh template
    /// keys throughout, nested instances keep their refs/overrides.
    /// Freeform clones offset (+16,+16) on top; managed clones land
    /// immediately after the source.
    pub fn master_duplicate_node(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
    ) -> (MasterEditOutcome, Option<u64>) {
        let mut created = None;
        let outcome = self.master_edit(component, variant, |root, next_key, next_id| {
            if root.id == id {
                return None;
            }
            let parent = parent_tree(root, id)?;
            let (parent_id, parent_auto) = (parent.id, parent.layout.is_some());
            let source = find_tree(root, id)?.clone();
            if !parent_auto {
                let o = source.offset?;
                if (o.x + 16.0).abs() > 2e6 || (o.y + 16.0).abs() > 2e6 {
                    return None;
                }
            }
            let mut clone = source;
            fn rekey(node: &mut Node, next_key: &mut u64, next_id: &mut u64) -> Option<()> {
                node.id = alloc_id(next_id)?;
                node.key = alloc_key(next_key)?;
                if node.instance.is_none() {
                    for child in &mut node.children {
                        rekey(child, next_key, next_id)?;
                    }
                }
                Some(())
            }
            rekey(&mut clone, next_key, next_id)?;
            if parent_auto {
                clone.offset = None;
            } else {
                shift_subtree(&mut clone, 16.0, 16.0);
                if let Some(offset) = &mut clone.offset {
                    offset.x += 16.0;
                    offset.y += 16.0;
                }
            }
            let clone_id = clone.id;
            let parent = find_tree_mut(root, parent_id)?;
            if parent_auto {
                let at = parent
                    .children
                    .iter()
                    .position(|n| n.id == id)
                    .map(|i| i + 1)
                    .unwrap_or(parent.children.len());
                parent.children.insert(at, clone);
            } else {
                parent.children.push(clone);
            }
            created = Some(clone_id);
            Some(true)
        });
        if outcome.is_changed() {
            (outcome, created)
        } else {
            (outcome, None)
        }
    }

    /// Paste a clipboard payload into a master variant under
    /// authored frame `parent_id` (RFC 0002 §11): definition
    /// closure is reused/imported exactly as canvas paste, pasted
    /// authored nodes get fresh ids and fresh template keys from
    /// the destination family allocator (never reused), nested
    /// instances keep remapped refs/overrides with caches stripped.
    /// Rejected atomically when the paste would create a
    /// dependency cycle — including pasting an instance of A into
    /// master B while A depends on B, and direct self-reference —
    /// or break a §6.2 cap. One transaction / one undo step.
    pub fn paste_into_master(
        &mut self,
        component: u64,
        variant: u64,
        clipboard: &crate::Clipboard,
        parent_id: u64,
    ) -> (MasterEditOutcome, Vec<u64>) {
        self.paste_into_master_with(
            component,
            variant,
            clipboard,
            parent_id,
            &ApproxTextMeasurer,
        )
    }

    /// [`Document::paste_into_master`] with the caller's measurer
    /// for preview geometry and the closing resolve.
    pub fn paste_into_master_with(
        &mut self,
        component: u64,
        variant: u64,
        clipboard: &crate::Clipboard,
        parent_id: u64,
        measurer: &dyn TextMeasurer,
    ) -> (MasterEditOutcome, Vec<u64>) {
        if clipboard.is_empty() {
            return (MasterEditOutcome::Refused, Vec::new());
        }
        let Some(plan) = crate::edit::plan_paste(&self.components, clipboard) else {
            return (MasterEditOutcome::Refused, Vec::new());
        };
        let Some(di) = self.components.iter().position(|c| c.id == component) else {
            return (MasterEditOutcome::Refused, Vec::new());
        };
        let Some(vi) = self.components[di]
            .variants
            .iter()
            .position(|v| v.id == variant)
        else {
            return (MasterEditOutcome::Refused, Vec::new());
        };
        let parent_auto = {
            let root = &self.components[di].variants[vi].root;
            match find_tree(root, parent_id) {
                Some(parent) if parent.kind == NodeKind::Frame && parent.instance.is_none() => {
                    parent.layout.is_some()
                }
                _ => return (MasterEditOutcome::Refused, Vec::new()),
            }
        };
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let Some(parent_rect) = rects.get(&parent_id).copied() else {
            return (MasterEditOutcome::Refused, Vec::new());
        };
        let authored: u64 = clipboard
            .nodes
            .iter()
            .map(crate::edit::authored_node_count)
            .fold(0u64, |acc, n| acc.saturating_add(n));
        let count = authored.saturating_add(plan.import_id_count);
        let Some((start, end)) = self.id_reservation(count) else {
            return (MasterEditOutcome::Refused, Vec::new());
        };
        let backup = self.clone();
        self.next_id = end;
        let mut cursor = start;
        let Some((comp_map, variant_map)) =
            crate::edit::apply_imports(self, clipboard, &plan, &mut cursor)
        else {
            *self = backup;
            return (MasterEditOutcome::Refused, Vec::new());
        };
        // Prepare clones: remapped refs, stripped caches, fresh
        // ids + fresh destination-family keys.
        let mut clones = clipboard.nodes.clone();
        let mut new_ids = Vec::new();
        let mut prepared = true;
        for clone in &mut clones {
            if !crate::edit::remap_refs(clone, &comp_map, &variant_map) {
                prepared = false;
                break;
            }
            fn strip(node: &mut Node) {
                if node.instance.is_some() {
                    node.children.clear();
                    return;
                }
                for child in &mut node.children {
                    strip(child);
                }
            }
            strip(clone);
            fn rekey(
                node: &mut Node,
                next_key: &mut u64,
                cursor: &mut u64,
            ) -> Option<()> {
                node.id = *cursor;
                *cursor += 1;
                node.key = alloc_key(next_key)?;
                if node.instance.is_none() {
                    for child in &mut node.children {
                        rekey(child, next_key, cursor)?;
                    }
                }
                Some(())
            }
            let next_key = &mut self.components[di].next_key;
            if rekey(clone, next_key, &mut cursor).is_none() {
                prepared = false;
                break;
            }
            new_ids.push(clone.id);
        }
        if !prepared {
            *self = backup;
            return (MasterEditOutcome::Refused, Vec::new());
        }
        // Placement: auto parent appends to flow; freeform parent
        // lands the payload bbox at parent + (16,16) in preview
        // coordinates, offset intent recomputed.
        if parent_auto {
            for clone in &mut clones {
                clone.offset = None;
            }
        } else {
            let min_x = clones.iter().map(|n| n.x).fold(f32::MAX, f32::min);
            let min_y = clones.iter().map(|n| n.y).fold(f32::MAX, f32::min);
            let dx = parent_rect.0 + 16.0 - min_x;
            let dy = parent_rect.1 + 16.0 - min_y;
            for clone in &mut clones {
                shift_subtree(clone, dx, dy);
                let offset = Point {
                    x: clone.x - parent_rect.0,
                    y: clone.y - parent_rect.1,
                };
                if !offset.x.is_finite()
                    || !offset.y.is_finite()
                    || offset.x.abs() > 2e6
                    || offset.y.abs() > 2e6
                {
                    *self = backup;
                    return (MasterEditOutcome::Refused, Vec::new());
                }
                clone.offset = Some(offset);
                let (kind, has_layout) = (clone.kind, clone.layout.is_some());
                crate::edit::convert_sizing_for_freeform(clone, kind, has_layout);
            }
        }
        {
            let root = &mut self.components[di].variants[vi].root;
            let Some(parent) = find_tree_mut(root, parent_id) else {
                *self = backup;
                return (MasterEditOutcome::Refused, Vec::new());
            };
            parent.children.extend(clones);
        }
        let pruned = self.revalidate_overrides();
        match validate_component_document(self) {
            Ok(_) if self.resolve_with(measurer) => {
                self.invalidate_authored_revision();
                (MasterEditOutcome::Changed { pruned }, new_ids)
            }
            Err(e) if e.contains("cycle") => {
                *self = backup;
                (MasterEditOutcome::Cycle, Vec::new())
            }
            _ => {
                *self = backup;
                (MasterEditOutcome::Refused, Vec::new())
            }
        }
    }

    /// Reparent a master node under another master frame (`None` =
    /// the variant root), preserving preview position in freeform
    /// destinations and appending to flow in auto destinations.
    /// Never into a nested instance, itself, or its own subtree.
    pub fn master_reparent_node(
        &mut self,
        component: u64,
        variant: u64,
        id: u64,
        new_parent: Option<u64>,
    ) -> MasterEditOutcome {
        self.master_reparent_nodes_with(
            component,
            variant,
            &[(id, new_parent)],
            &ApproxTextMeasurer,
        )
        .0
    }

    /// Batch reparent (Dot PR31 P2): all source/destination rects
    /// are captured once, solved with the caller's measurer, before
    /// any node moves — moving siblings out of an auto stack cannot
    /// reflow the source and shift later siblings' baked positions.
    /// One transaction; returns (outcome, nodes actually moved).
    /// A refused move rejects the whole batch (rollback).
    pub fn master_reparent_nodes_with(
        &mut self,
        component: u64,
        variant: u64,
        moves: &[(u64, Option<u64>)],
        measurer: &dyn TextMeasurer,
    ) -> (MasterEditOutcome, usize) {
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let moves: Vec<(u64, Option<u64>)> = moves.to_vec();
        let mut moved = 0usize;
        let outcome = self.master_edit(component, variant, |root, _, _| {
            let mut any = false;
            for &(id, new_parent) in &moves {
                match reparent_in_tree(root, id, new_parent, &rects) {
                    Some(true) => {
                        any = true;
                        moved += 1;
                    }
                    Some(false) => {}
                    None => return None,
                }
            }
            Some(any)
        });
        if outcome.is_changed() {
            (outcome, moved)
        } else {
            (outcome, 0)
        }
    }

    /// Align freeform master nodes (selection bbox for 2+, parent
    /// frame for a single node), mirroring canvas align. Managed
    /// children or the root reject the whole operation.
    pub fn master_align(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
        align: Align,
    ) -> MasterEditOutcome {
        self.master_align_with(component, variant, ids, align, &ApproxTextMeasurer)
    }

    /// Same as `master_align` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    pub fn master_align_with(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
        align: Align,
        measurer: &dyn TextMeasurer,
    ) -> MasterEditOutcome {
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let ids: Vec<u64> = ids.to_vec();
        self.master_edit(component, variant, |root, _, _| {
            let roots = master_top_level(root, &ids);
            if roots.is_empty()
                || roots.iter().any(|&id| {
                    id == root.id
                        || parent_tree(root, id)
                            .map(|p| p.layout.is_some())
                            .unwrap_or(true)
                })
            {
                return None;
            }
            let reference = if roots.len() >= 2 {
                let rs: Vec<Rect> = roots
                    .iter()
                    .filter_map(|id| rects.get(id).copied())
                    .collect();
                crate::selection_bbox(&rs)
            } else {
                parent_tree(root, roots[0]).and_then(|p| rects.get(&p.id).copied())
            }?;
            let mut changed = false;
            for id in roots {
                let (x, y, w, h) = rects.get(&id).copied()?;
                let (dx, dy) = match align {
                    Align::Left => (reference.0 - x, 0.0),
                    Align::CenterX => (reference.0 + reference.2 / 2.0 - (x + w / 2.0), 0.0),
                    Align::Right => (reference.0 + reference.2 - (x + w), 0.0),
                    Align::Top => (0.0, reference.1 - y),
                    Align::CenterY => (0.0, reference.1 + reference.3 / 2.0 - (y + h / 2.0)),
                    Align::Bottom => (0.0, reference.1 + reference.3 - (y + h)),
                };
                if dx != 0.0 || dy != 0.0 {
                    let node = find_tree_mut(root, id)?;
                    let offset = node.offset?;
                    let new_offset = Point {
                        x: offset.x + dx,
                        y: offset.y + dy,
                    };
                    if new_offset.x.abs() > 2e6 || new_offset.y.abs() > 2e6 {
                        return None;
                    }
                    node.offset = Some(new_offset);
                    shift_subtree(node, dx, dy);
                    changed = true;
                }
            }
            Some(changed)
        })
    }

    /// Distribute 3+ freeform master nodes, mirroring canvas rules.
    pub fn master_distribute(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
        dir: Distribute,
    ) -> MasterEditOutcome {
        self.master_distribute_with(component, variant, ids, dir, &ApproxTextMeasurer)
    }

    /// Same as `master_distribute` but solved geometry uses the caller's
    /// text measurer (the app's paint measurer), so baked
    /// coordinates match what the user sees (Dot PR31 P2).
    pub fn master_distribute_with(
        &mut self,
        component: u64,
        variant: u64,
        ids: &[u64],
        dir: Distribute,
        measurer: &dyn TextMeasurer,
    ) -> MasterEditOutcome {
        let rects = self.master_preview_rects_with(component, variant, measurer);
        let ids: Vec<u64> = ids.to_vec();
        self.master_edit(component, variant, |root, _, _| {
            let roots = master_top_level(root, &ids);
            if roots.len() < 3
                || roots.iter().any(|&id| {
                    id == root.id
                        || parent_tree(root, id)
                            .map(|p| p.layout.is_some())
                            .unwrap_or(true)
                })
            {
                return None;
            }
            let horiz = dir == Distribute::Horizontal;
            let start = |r: &Rect| if horiz { r.0 } else { r.1 };
            let size = |r: &Rect| if horiz { r.2 } else { r.3 };
            let mut items: Vec<(u64, Rect)> = roots
                .iter()
                .filter_map(|&id| rects.get(&id).map(|r| (id, *r)))
                .collect();
            if items.len() < 3 {
                return None;
            }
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
            let mut changed = false;
            for (id, r) in items {
                let delta = cursor - start(&r);
                if delta != 0.0 {
                    let node = find_tree_mut(root, id)?;
                    let offset = node.offset?;
                    let new_offset = if horiz {
                        Point {
                            x: offset.x + delta,
                            y: offset.y,
                        }
                    } else {
                        Point {
                            x: offset.x,
                            y: offset.y + delta,
                        }
                    };
                    if new_offset.x.abs() > 2e6 || new_offset.y.abs() > 2e6 {
                        return None;
                    }
                    node.offset = Some(new_offset);
                    if horiz {
                        shift_subtree(node, delta, 0.0);
                    } else {
                        shift_subtree(node, 0.0, delta);
                    }
                    changed = true;
                }
                cursor += size(&r) + gap;
            }
            Some(changed)
        })
    }
}

/// Selected ids present in the tree, de-duplicated, with no selected
/// ancestor (so a frame + its child move only once).
/// One reparent against pre-captured preview rects (batch snapshot).
fn reparent_in_tree(
    root: &mut Node,
    id: u64,
    new_parent: Option<u64>,
    rects: &HashMap<u64, Rect>,
) -> Option<bool> {
    if root.id == id {
        return None;
    }
    let dest_id = new_parent.unwrap_or(root.id);
    if dest_id == id {
        return None;
    }
    let node_rect = rects.get(&id).copied()?;
    let dest_rect = rects.get(&dest_id).copied()?;
    // Destination must be a plain frame outside the subtree.
    fn is_descendant(node: &Node, id: u64) -> bool {
        node.instance.is_none()
            && node
                .children
                .iter()
                .any(|c| c.id == id || is_descendant(c, id))
    }
    let source = find_tree(root, id)?;
    if is_descendant(source, dest_id) {
        return None;
    }
    let dest = find_tree(root, dest_id)?;
    if dest.kind != NodeKind::Frame || dest.instance.is_some() {
        return None;
    }
    let dest_auto = dest.layout.is_some();
    if parent_tree(root, id).map(|p| p.id) == Some(dest_id)
        && (!dest_auto || dest.children.last().map(|c| c.id) == Some(id))
    {
        return Some(false);
    }
    let mut node = remove_tree(root, id)?;
    if dest_auto {
        node.offset = None;
    } else {
        let o = Point {
            x: node_rect.0 - dest_rect.0,
            y: node_rect.1 - dest_rect.1,
        };
        if o.x.abs() > 2e6 || o.y.abs() > 2e6 {
            return None;
        }
        node.offset = Some(o);
        // Fill -> Fixed at resolved size, unsupported Hug
        // -> Fixed, mirroring canvas freeform conversion.
        let hug_supported = (node.kind == NodeKind::Frame && node.layout.is_some())
            || node.kind == NodeKind::Text
            || node.instance.is_some();
        for (axis, size) in [
            (&mut node.sizing.width, node_rect.2),
            (&mut node.sizing.height, node_rect.3),
        ] {
            match axis.mode {
                SizeMode::Fill => *axis = AxisSizing::fixed(),
                SizeMode::Hug if !hug_supported => *axis = AxisSizing::fixed(),
                _ => axis.basis = 0.0,
            }
            let _ = size;
        }
        if node.sizing.width.mode == SizeMode::Fixed {
            node.w = node_rect.2.clamp(1.0, 1e6);
        }
        if node.sizing.height.mode == SizeMode::Fixed {
            node.h = node_rect.3.clamp(1.0, 1e6);
        }
    }
    let dest = find_tree_mut(root, dest_id)?;
    dest.children.push(node);
    Some(true)
}

fn master_top_level(root: &Node, ids: &[u64]) -> Vec<u64> {
    fn is_descendant(node: &Node, id: u64) -> bool {
        node.instance.is_none()
            && node
                .children
                .iter()
                .any(|c| c.id == id || is_descendant(c, id))
    }
    let mut out: Vec<u64> = Vec::new();
    for &id in ids {
        if out.contains(&id) || find_tree(root, id).is_none() {
            continue;
        }
        if ids.iter().any(|&other| {
            other != id
                && find_tree(root, other)
                    .map(|n| is_descendant(n, id))
                    .unwrap_or(false)
        }) {
            continue;
        }
        out.push(id);
    }
    out
}

impl Document {
    /// Detach one canvas instance into a plain frame (§9.3) with
    /// the approximate measurer; see
    /// [`Document::detach_instance_with`] for the measured form
    /// the app commits through.
    pub fn detach_instance(&mut self, id: u64) -> bool {
        self.detach_instance_with(id, &ApproxTextMeasurer)
    }

    /// [`Document::detach_instance`] baked with the caller's text
    /// measurer (the app's paint measurer, Dot PR32): the
    /// pre-bake resolve, the bake itself, and the closing
    /// resolve all measure with it, so a non-auto Hug instance's
    /// painted extent is what freezes into the detached plain
    /// frame's Fixed size — never the approximate measurer's
    /// extent, which the next measured relayout would contradict
    /// (child overflowing / root snapping). Appearance,
    /// placement, offset, name and sizing preserved; cache
    /// children become authored children with fresh ids and
    /// cleared keys; nested instances stay linked with their
    /// effective (outer-override-merged) overrides.
    /// Transactional: refusal mutates nothing, allocator
    /// included, so the caller records history only on `true`.
    pub fn detach_instance_with(&mut self, id: u64, measurer: &dyn TextMeasurer) -> bool {
        self.detach_instance_with_snapshot(id, measurer).0
    }

    /// [`Document::detach_instance_with`] returning the ONE
    /// transaction snapshot (Dot PR32, mirroring
    /// [`Document::set_override_with_snapshot`]): the pre-detach
    /// clone rollback would restore, handed to the caller on
    /// success as its history entry (and restore point if the
    /// caller's measured relayout then refuses) instead of the
    /// caller cloning the expanded document a second time.
    /// Refusal returns `None` — the snapshot was the rollback.
    pub fn detach_instance_with_snapshot(
        &mut self,
        id: u64,
        measurer: &dyn TextMeasurer,
    ) -> (bool, Option<Document>) {
        if self.is_cache_descendant(id) || !self.is_instance(id) {
            return (false, None);
        }
        let backup = self.clone();
        if self.detach_canvas_instance(id, measurer)
            && validate_component_document(self).is_ok()
            && self.resolve_with(measurer)
        {
            // The owner no longer expands a cache (Sol PR32):
            // a retained target window for it must not serve.
            self.invalidate_authored_revision();
            (true, Some(backup))
        } else {
            *self = backup;
            (false, None)
        }
    }

    /// Canvas detach without the outer transaction (delete flow
    /// batches several detaches into one undo step). Assumes a
    /// validated document; resolves first — with the caller's
    /// measurer, so the cache being baked carries the painted
    /// bounds — so the cache being baked is current.
    fn detach_canvas_instance(&mut self, id: u64, measurer: &dyn TextMeasurer) -> bool {
        if !self.resolve_with(measurer) {
            return false;
        }
        let Some(node) = self.find(id) else {
            return false;
        };
        if node.instance.is_none() {
            return false;
        }
        // Reserve exactly the ids authoring below will hand out
        // (Dot PR32): a still-linked nested instance is authored
        // itself but its cache descendants keep their ids, so
        // counting past that boundary over-reserves and refuses
        // detach near allocator exhaustion for ids never used.
        fn count(node: &Node) -> u64 {
            node.children
                .iter()
                .map(|c| {
                    if c.instance.is_some() {
                        1
                    } else {
                        1 + count(c)
                    }
                })
                .sum::<u64>()
        }
        let fresh = count(node);
        let mut cursor = if fresh == 0 {
            self.next_id
        } else {
            let Some((start, end)) = self.id_reservation(fresh) else {
                return false;
            };
            self.next_id = end;
            start
        };
        fn author_canvas(node: &mut Node, parent: (f32, f32), parent_auto: bool, cursor: &mut u64) {
            node.id = *cursor;
            *cursor += 1;
            node.key = 0;
            // Freeform children in a component (v2) document require
            // offset intent; cache x/y are absolute, so store the
            // parent-relative offset the validator/solver expect.
            node.offset = if parent_auto {
                None // managed child: flow position is intent
            } else {
                Some(Point {
                    x: (node.x - parent.0).clamp(-2e6, 2e6),
                    y: (node.y - parent.1).clamp(-2e6, 2e6),
                })
            };
            // A still-linked nested instance keeps its cache as-is;
            // resolve reuses those ids instead of churning fresh ones.
            if node.instance.is_some() {
                return;
            }
            let pos = (node.x, node.y);
            let auto = node.layout.is_some();
            for child in &mut node.children {
                author_canvas(child, pos, auto, cursor);
            }
        }
        let Some(node) = self.find_mut(id) else {
            return false;
        };
        let pos = (node.x, node.y);
        let auto = node.layout.is_some();
        for child in &mut node.children {
            author_canvas(child, pos, auto, &mut cursor);
        }
        node.instance = None;
        node.key = 0;
        // fill/layout already carry the root projection; text and
        // font_size were reset by resolve. Sizing is instance
        // intent and stays exactly as-is (§9.3) — except Hug on a
        // plain non-auto frame, which relayout cannot hug: keep
        // the resolved size and convert the axis to Fixed so the
        // detached frame does not snap to a stale authored size.
        if node.layout.is_none() {
            for axis in [&mut node.sizing.width, &mut node.sizing.height] {
                if axis.mode == SizeMode::Hug {
                    *axis = AxisSizing::fixed();
                }
            }
            node.w = node.w.clamp(1.0, 1e6);
            node.h = node.h.clamp(1.0, 1e6);
        }
        true
    }

    /// Authored detach (§9.2): replace a nested instance inside a
    /// master with its expanded tree as authored nodes — fresh keys
    /// from the containing family, fresh ids, deeper instances stay
    /// linked — and rewrite transitive outer overrides
    /// boundary-locally: the detached boundary segment is removed,
    /// the next segment is remapped to its fresh key in the
    /// containing family, deeper suffixes are preserved verbatim.
    /// Returns false with no mutation on allocator exhaustion.
    fn detach_authored_instance(
        &mut self,
        containing: u64,
        containing_variant: u64,
        node_id: u64,
        measurer: &dyn TextMeasurer,
    ) -> bool {
        // Gather the instance and expand it before mutating.
        let Some(def) = find_component(&self.components, containing) else {
            return false;
        };
        let Some(variant) = find_variant(def, containing_variant) else {
            return false;
        };
        let Some(node) = find_tree(&variant.root, node_id) else {
            return false;
        };
        let Some(inst) = node.instance.clone() else {
            return false;
        };
        let detached_key = node.key;
        let frame_pos = (node.x, node.y);
        let detached_sizing = node.sizing;
        let deleted = inst.component;
        // Measured expansion (Dot PR32): the baked children and
        // the materialized Hug extent carry the caller's
        // (paint) metrics, like the canvas detach bake.
        let expander = Expander {
            components: &self.components,
            measurer,
        };
        let (children, fill, layout) = expander.expand_instance(&inst, &inst.overrides, &[]);
        // A Hug instance of a non-auto root sizes from the expanded
        // children extent, not its stale authored w/h; materialize
        // that extent on detach (plain non-auto frames cannot hug).
        let hug_extent = if layout.is_none() {
            expander.hug_extent(&children, detached_sizing)
        } else {
            (None, None)
        };
        // Author-ize on clones with local allocator cursors; commit
        // the counters only once the whole tree is built.
        let mut next_id = self.next_id;
        let mut next_key = def.next_key;
        let mut key_map: HashMap<u64, u64> = HashMap::new();
        fn author_master(
            node: &Node,
            frame_pos: (f32, f32),
            next_id: &mut u64,
            next_key: &mut u64,
            key_map: &mut HashMap<u64, u64>,
        ) -> Option<Node> {
            let mut out = node.clone();
            out.id = alloc_id(next_id)?;
            let fresh_key = alloc_key(next_key)?;
            key_map.insert(node.key, fresh_key);
            out.key = fresh_key;
            // Cache x/y are master-local; rebase the authored cache
            // onto the detached frame (offsets are authoritative and
            // already relative to the frame).
            out.x = (frame_pos.0 + node.offset.map(|o| o.x).unwrap_or(node.x)).clamp(-2e6, 2e6);
            out.y = (frame_pos.1 + node.offset.map(|o| o.y).unwrap_or(node.y)).clamp(-2e6, 2e6);
            if out.instance.is_some() {
                // Deeper instance stays linked; its stored overrides
                // are already the effective merged set from
                // expansion (outer wins), and its cache is stripped.
                out.children = Vec::new();
            } else {
                let mut authored = Vec::new();
                for child in &node.children {
                    authored.push(author_master(child, frame_pos, next_id, next_key, key_map)?);
                }
                out.children = authored;
            }
            Some(out)
        }
        let mut authored_children = Vec::new();
        for child in &children {
            let Some(authored) =
                author_master(child, frame_pos, &mut next_id, &mut next_key, &mut key_map)
            else {
                return false;
            };
            authored_children.push(authored);
        }
        // Commit: replace the instance node in place, keeping its
        // authored identity (id/key/name/placement/sizing/offset).
        let Some(def_mut) = self.components.iter_mut().find(|c| c.id == containing) else {
            return false;
        };
        def_mut.next_key = next_key;
        let Some(variant_mut) = def_mut
            .variants
            .iter_mut()
            .find(|v| v.id == containing_variant)
        else {
            return false;
        };
        let Some(node_mut) = find_tree_mut(&mut variant_mut.root, node_id) else {
            return false;
        };
        node_mut.instance = None;
        node_mut.fill = fill;
        node_mut.layout = layout;
        if layout.is_none() {
            if node_mut.sizing.width.mode == SizeMode::Hug {
                node_mut.sizing.width = AxisSizing::fixed();
                if let Some(w) = hug_extent.0 {
                    node_mut.w = w;
                }
            }
            if node_mut.sizing.height.mode == SizeMode::Hug {
                node_mut.sizing.height = AxisSizing::fixed();
                if let Some(h) = hug_extent.1 {
                    node_mut.h = h;
                }
            }
            node_mut.w = node_mut.w.clamp(1.0, 1e6);
            node_mut.h = node_mut.h.clamp(1.0, 1e6);
        }
        node_mut.text = String::new();
        node_mut.font_size = 16.0;
        node_mut.children = authored_children;
        self.next_id = next_id;
        // Boundary-local override rewriting over every owner (canvas
        // + masters, except the deleted definition itself). Path
        // resolution is simulated against a registry snapshot so the
        // containing variant is matched exactly: the same key in a
        // sibling variant is a different boundary.
        let registry = self.components.clone();
        #[allow(clippy::too_many_arguments)] // boundary context threaded through owners
        fn rewrite(
            registry: &[crate::ComponentDef],
            owner_component: u64,
            owner_variant: u64,
            overrides: &mut [crate::Override],
            containing: u64,
            containing_variant: u64,
            detached_key: u64,
            deleted: u64,
            key_map: &HashMap<u64, u64>,
        ) {
            for ov in overrides.iter_mut() {
                let (mut family, mut variant_id) = (owner_component, owner_variant);
                for i in 0..ov.path.len() {
                    let segment = ov.path[i];
                    if family == containing
                        && variant_id == containing_variant
                        && segment.key == detached_key
                    {
                        if i + 1 < ov.path.len() {
                            let next = ov.path[i + 1];
                            if next.component == deleted {
                                if let Some(&fresh) = key_map.get(&next.key) {
                                    let mut path: Vec<OverrideSegment> = ov.path[..i].to_vec();
                                    path.push(OverrideSegment {
                                        key: fresh,
                                        component: containing,
                                    });
                                    path.extend_from_slice(&ov.path[i + 2..]);
                                    ov.path = path;
                                }
                            }
                        }
                        break;
                    }
                    if segment.component != family {
                        break;
                    }
                    let Some(def) = find_component(registry, family) else {
                        break;
                    };
                    let Some(variant) = find_variant(def, variant_id) else {
                        break;
                    };
                    let Some(node) = authored_by_key(variant, segment.key) else {
                        break;
                    };
                    match &node.instance {
                        Some(nested) => {
                            family = nested.component;
                            variant_id = nested.variant;
                        }
                        None => break,
                    }
                }
            }
        }
        fn walk_canvas(
            registry: &[crate::ComponentDef],
            nodes: &mut [Node],
            containing: u64,
            containing_variant: u64,
            detached_key: u64,
            deleted: u64,
            key_map: &HashMap<u64, u64>,
        ) {
            for node in nodes {
                match &mut node.instance {
                    Some(inst) => rewrite(
                        registry,
                        inst.component,
                        inst.variant,
                        &mut inst.overrides,
                        containing,
                        containing_variant,
                        detached_key,
                        deleted,
                        key_map,
                    ),
                    None => walk_canvas(
                        registry,
                        &mut node.children,
                        containing,
                        containing_variant,
                        detached_key,
                        deleted,
                        key_map,
                    ),
                }
            }
        }
        walk_canvas(
            &registry,
            &mut self.nodes,
            containing,
            containing_variant,
            detached_key,
            deleted,
            &key_map,
        );
        for def in &mut self.components {
            if def.id == deleted {
                continue;
            }
            for variant in &mut def.variants {
                fn walk_master(
                    registry: &[crate::ComponentDef],
                    node: &mut Node,
                    containing: u64,
                    containing_variant: u64,
                    detached_key: u64,
                    deleted: u64,
                    key_map: &HashMap<u64, u64>,
                ) {
                    match &mut node.instance {
                        Some(inst) => rewrite(
                            registry,
                            inst.component,
                            inst.variant,
                            &mut inst.overrides,
                            containing,
                            containing_variant,
                            detached_key,
                            deleted,
                            key_map,
                        ),
                        None => {
                            for child in &mut node.children {
                                walk_master(
                                    registry,
                                    child,
                                    containing,
                                    containing_variant,
                                    detached_key,
                                    deleted,
                                    key_map,
                                );
                            }
                        }
                    }
                }
                walk_master(
                    &registry,
                    &mut variant.root,
                    containing,
                    containing_variant,
                    detached_key,
                    deleted,
                    &key_map,
                );
            }
        }
        true
    }

    /// Delete a component definition (§9.2/D5) with the
    /// approximate measurer; see
    /// [`Document::delete_component_with`] for the measured form
    /// the app commits through.
    pub fn delete_component(&mut self, component: u64, detach_all: bool) -> DeleteComponentOutcome {
        self.delete_component_with(component, detach_all, &ApproxTextMeasurer)
    }

    /// [`Document::delete_component`] with every detach-all bake
    /// (authored and canvas) and the closing resolve measured by
    /// the caller's text measurer (Dot PR32, same rule as
    /// [`Document::detach_instance_with`]). With instances
    /// anywhere (canvas or inside other masters) and
    /// `detach_all == false`, returns `NeedsChoice` and mutates
    /// nothing. With detach-all, every authored instance is detached
    /// (authored detach inside masters with override remapping,
    /// canvas detach on the canvas), the definition is removed, and
    /// overrides are revalidated — all in one transaction.
    pub fn delete_component_with(
        &mut self,
        component: u64,
        detach_all: bool,
        measurer: &dyn TextMeasurer,
    ) -> DeleteComponentOutcome {
        if find_component(&self.components, component).is_none() {
            return DeleteComponentOutcome::NotFound;
        }
        let instances = self.component_instance_count(component);
        if instances > 0 && !detach_all {
            return DeleteComponentOutcome::NeedsChoice { instances };
        }
        if validate_component_document(self).is_err() {
            return DeleteComponentOutcome::Refused;
        }
        let backup = self.clone();
        let mut detached = 0usize;
        // Detach inside masters first: canvas instances of the
        // containing components carry overrides that the authored
        // detach rewrites; detaching canvas instances of the deleted
        // component afterwards cannot disturb those paths.
        loop {
            let mut target: Option<(u64, u64, u64)> = None;
            for def in &self.components {
                if def.id == component {
                    continue;
                }
                for variant in &def.variants {
                    let mut ids = Vec::new();
                    master_instances(&variant.root, component, &mut ids);
                    if let Some(&node_id) = ids.first() {
                        target = Some((def.id, variant.id, node_id));
                        break;
                    }
                }
                if target.is_some() {
                    break;
                }
            }
            let Some((containing, variant, node_id)) = target else {
                break;
            };
            if !self.detach_authored_instance(containing, variant, node_id, measurer) {
                *self = backup;
                return DeleteComponentOutcome::Refused;
            }
            detached += 1;
        }
        loop {
            let mut ids = Vec::new();
            canvas_instances(&self.nodes, component, &mut ids);
            let Some(&node_id) = ids.first() else {
                break;
            };
            if !self.detach_canvas_instance(node_id, measurer) {
                *self = backup;
                return DeleteComponentOutcome::Refused;
            }
            detached += 1;
        }
        self.components.retain(|c| c.id != component);
        let pruned = self.revalidate_overrides();
        let valid = if self.has_components() {
            validate_component_document(self).is_ok()
        } else {
            true
        };
        if valid && self.resolve_with(measurer) {
            self.invalidate_authored_revision();
            DeleteComponentOutcome::Deleted { detached, pruned }
        } else {
            *self = backup;
            DeleteComponentOutcome::Refused
        }
    }
}

// ---------------------------------------------------------------------------
// Overrides + swap (RFC 0002 §7, §9, PR32).
//
// Path construction (§6.2/§6.3): expansion copies each authored
// node's template `key` onto its cache node, so the override path
// for a cache node is derived by walking from the outermost canvas
// instance down to it, collecting one family-qualified segment per
// instance boundary crossed plus the target's own segment. Plain
// frames between boundaries contribute no segment. The family of a
// segment is the component in which that key was authored: the
// outermost instance's component for its direct cache children,
// then each nested instance's referenced component for the level
// below it. This is exactly the identity the expander's cache-id
// index already uses, so path derivation and id preservation can
// never disagree about which node an override addresses.
//
// Every mutation here is transactional in the same shape as the
// master ops: preflight against the §6.2 resolver/eligibility/
// domain rules, mutate, then validate the whole document against
// the §6.2 caps (aggregate authored/expanded/serialized byte
// budgets included — an override text is growth) and resolve; any
// refusal restores the exact prior document, allocators included,
// so the app records one undo step per committed op and none for a
// refusal or no-op.
// ---------------------------------------------------------------------------

/// Outcome of [`Document::set_override`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetOverrideOutcome {
    /// Stored (replacing any existing override for the same
    /// `(path, kind)`, §7.2). An override equal to the current
    /// master value is still stored: it pins the field against
    /// future master changes (§7.2), and reset is how you unpin.
    Set,
    /// The instance already carries exactly this value for the
    /// `(path, kind)`; nothing mutated, no undo step.
    Unchanged,
    /// Not a canvas instance, path does not resolve, kind not
    /// eligible for the target (§7.1), value out of domain, or the
    /// §6.2 caps refused the tentative document. Nothing mutated.
    Refused,
}

/// Outcome of [`Document::swap_component`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SwapComponentOutcome {
    /// Instance now references the new component's default variant;
    /// `dropped` overrides were discarded (§7.5: cross-component
    /// swap drops all overrides — numeric key coincidence across
    /// families is not correspondence).
    Swapped { dropped: usize },
    /// Already an instance of that component; nothing mutated.
    Unchanged,
    /// Not a canvas instance, unknown component, or caps refused.
    /// Nothing mutated.
    Refused,
}

/// One overridable descendant of a canvas instance (§7.1), as
/// listed by [`Document::override_targets`] for the Properties
/// panel: ONLY the lightweight metadata the panel displays — the
/// cache node the user sees, the override path that addresses
/// it, kind, name, and depth (Sol PR32). Authored master values
/// are deliberately NOT projected here: with many nested
/// instances of one component, cloning the master text per
/// expanded target amplifies a single authored string by the
/// instance count on every panel rebuild, for values the panel
/// never shows. Fetch them for one target, only when needed,
/// via [`Document::override_target_master`].
#[derive(Clone, Debug, PartialEq)]
pub struct OverrideTarget {
    /// Cache node id (selection identity, §6.3).
    pub cache_id: u64,
    /// Boundary path from the owning instance (§6.2).
    pub path: Vec<OverrideSegment>,
    pub kind: NodeKind,
    pub name: String,
    /// Nesting depth in override segments (1 = direct descendant);
    /// for panel indentation.
    pub depth: usize,
}

/// Authored master values for ONE override target, fetched
/// lazily by [`Document::override_target_master`] (Sol PR32):
/// what a reset would return to, before any nested instance's
/// own stored override (which an outer reset reveals rather
/// than removes). Cloning `text` here is one copy for the one
/// target the caller asked about — never per expanded target.
#[derive(Clone, Debug, PartialEq)]
pub struct OverrideTargetMaster {
    /// Authored master text (Text targets only).
    pub text: String,
    pub fill: Color,
    pub font_size: f32,
    /// Authored master layout; `Some` iff Layout-overridable.
    pub layout: Option<AutoLayout>,
}

/// What target enumeration needs to know about one authored
/// node, by template key (Sol PR32): whether it is the variant
/// root (never an override endpoint) and, for an authored
/// nested instance, its `(component, variant)` lineage. Plain
/// non-root nodes are the eligible endpoints.
#[derive(Clone, Copy)]
struct AuthoredRef {
    root: bool,
    lineage: Option<(u64, u64)>,
}

/// Incremental authored lookup for one `(family, variant)`
/// (Sol PR32): an owned preorder cursor plus the keys memoized
/// so far, retained across renders in an
/// [`OverrideTargetIndex`] instead of rebuilt per fetch. The
/// cursor is a stack of `(path to parent, next child index)`
/// frames — child-index paths into the authored tree, never
/// borrowed nodes — advancing ONE child at a time, so reaching
/// the first child of a 60,000-child flat master costs O(1)
/// scheduling and a repeated last-page fetch schedules/visits
/// nothing new. Instance boundaries are leaves, exactly like
/// `authored_by_key`; first preorder match per key wins.
struct FamilyLookup {
    /// Registry positions of this family/variant, resolved once
    /// at creation and revalidated by id on every lookup (the
    /// authored revision already guarantees they cannot move
    /// under a retained index; the check keeps direct registry
    /// writes from aliasing another family).
    def_idx: usize,
    var_idx: usize,
    by_key: HashMap<u64, AuthoredRef>,
    stack: Vec<(Vec<usize>, usize)>,
    started: bool,
}

impl FamilyLookup {
    /// Schedule and return the next preorder authored node as
    /// `(key, authored ref, path, descend)`, touching at most
    /// one new child. `descend` is true for a plain node with
    /// children; the caller pushes its frame only after
    /// consuming it, so no child is scheduled past the node a
    /// lookup asked for.
    fn advance(
        &mut self,
        root: &Node,
        work: &mut usize,
    ) -> Option<(u64, AuthoredRef, Vec<usize>, bool)> {
        fn authored_ref(node: &Node, root: bool) -> AuthoredRef {
            AuthoredRef {
                root,
                lineage: node
                    .instance
                    .as_ref()
                    .map(|inst| (inst.component, inst.variant)),
            }
        }
        if !self.started {
            self.started = true;
            *work += 1; // scheduling the root
            return Some((
                root.key,
                authored_ref(root, true),
                Vec::new(),
                root.instance.is_none() && !root.children.is_empty(),
            ));
        }
        loop {
            let (path, next) = self.stack.last_mut()?;
            let mut parent = root;
            for &idx in path.iter() {
                parent = parent.children.get(idx)?;
            }
            if *next < parent.children.len() {
                let idx = *next;
                *next += 1;
                *work += 1; // scheduling this child
                let child = &parent.children[idx];
                let mut child_path = path.clone();
                child_path.push(idx);
                return Some((
                    child.key,
                    authored_ref(child, false),
                    child_path,
                    child.instance.is_none() && !child.children.is_empty(),
                ));
            }
            self.stack.pop();
        }
    }
}

/// Retained authored index for override-target enumeration
/// (Sol PR32): one incremental [`FamilyLookup`] per
/// `(family, variant)` the enumeration actually reaches,
/// keyed by the document's authored revision. The Properties
/// panel keeps one across renders, so paging to the last page
/// of a near-cap instance advances each family's cursor once
/// and repeated renders of that page reuse the memoized keys
/// instead of re-traversing ~60,000 authored nodes to display
/// 50 rows. Any registry mutation through the document API
/// takes a fresh revision stamp and the next fetch rebuilds;
/// canvas, cache, and override edits leave the revision (and
/// the index) untouched. Registry positions are indexed the
/// same way (Sol PR32): one `(family, variant) -> (def,
/// variant)` position map built in a single registry pass per
/// authored revision, so an owner nesting thousands of
/// distinct tiny families resolves each family in O(1)
/// instead of rescanning the registry with `.position()` per
/// family (quadratic in the family count). The position map
/// is keyed by revision, not owner: dropping the family
/// lookups on an owner switch keeps it. Semantics match
/// `resolve_override` exactly: first preorder match per key,
/// first registry match per family/variant id, roots/instance
/// nodes are never endpoints, boundary lineage comes from the
/// authored nested ref, stale cache is skipped, and paths
/// past `MAX_REF_DEPTH` never resolve.
///
/// The index also retains the most recent bounded target
/// WINDOWS (Sol PR32): memoizing authored keys alone still
/// left every render of a late page walking ~offset cache
/// entries (and their lookups, plus temporary boundary
/// paths) to recount past them. A repeated fetch of the same
/// `(owner, offset, limit)` at the same authored revision is
/// now served from the retained window with ZERO cache
/// visits — the owner search included — so late-page render
/// cost is page-bounded, not offset-bounded. Invalidation is
/// explicit and total: a revision change (registry mutation,
/// swap/detach/remove, a resolve that changes cache identity
/// such as materializing a stale cache, load/deserialize,
/// undo/redo to another stamped state) clears every
/// window before the fetch, and `clear_families` (owner/context switch) drops
/// them too. Override/canvas edits do not move the revision
/// and cannot change a window's rows: cache ids are preserved
/// by semantic identity across resolve, and override kinds
/// never rename/rekind a target. Direct writes to instance
/// refs or cache bypass the API and must call
/// [`Document::invalidate_authored_revision`], exactly like
/// direct registry writes. Only bounded windows are retained
/// (see `MAX_RETAINED_WINDOW_LIMIT`), at most
/// `MAX_RETAINED_WINDOWS` of them — enough for the panel's
/// stranded-page fetch plus its clamped refetch, and for
/// Prev/Next stepping, without retaining a near-cap list.
pub struct OverrideTargetIndex {
    revision: u64,
    families: HashMap<(u64, u64), Option<FamilyLookup>>,
    /// Registry positions for `revision`; `None` until the
    /// first lookup of that revision builds them in one pass.
    positions: Option<HashMap<(u64, u64), (usize, usize)>>,
    /// Cumulative work spent building this index since the
    /// last reset — authored schedule+visit plus registry
    /// position building/probing — so callers/tests can prove
    /// a repeated fetch reused it (delta zero) instead of
    /// rebuilding, and a wide-family fetch stays linear.
    work: usize,
    /// Most-recent retained windows for `revision`, oldest
    /// first (Sol PR32); see the struct documentation.
    windows: Vec<RetainedWindow>,
    /// Cumulative cache nodes examined by fetches through
    /// this index since the last reset — the owner search and
    /// the enumeration walk, counted honestly — so tests can
    /// prove a repeated late-page fetch visits no cache at
    /// all instead of recounting past ~offset entries.
    cache_visits: usize,
}

/// One retained override-target window (Sol PR32): the exact
/// `(targets, seen)` a fetch returned, keyed by owner and
/// window geometry. The authored revision is the index's own
/// (a revision change clears all windows), so it is not
/// repeated here.
struct RetainedWindow {
    owner: u64,
    offset: usize,
    limit: usize,
    targets: Vec<OverrideTarget>,
    seen: usize,
}

/// Largest fetch limit whose window is retained (Sol PR32):
/// the panel fetches one page plus a probe (51); a
/// whole-instance enumeration must never pin a near-cap
/// target list in the retained index.
const MAX_RETAINED_WINDOW_LIMIT: usize = 512;
/// Retained windows kept (Sol PR32): the current page, its
/// stranded/clamped pair, and a Prev/Next neighbour or two.
const MAX_RETAINED_WINDOWS: usize = 4;

impl Default for OverrideTargetIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl OverrideTargetIndex {
    pub fn new() -> Self {
        Self {
            revision: 0,
            families: HashMap::new(),
            positions: None,
            work: 0,
            windows: Vec::new(),
            cache_visits: 0,
        }
    }

    /// Drop the whole index, registry positions included; the
    /// next fetch rebuilds from the current authored revision.
    /// Used when the revision changed, so no position from the
    /// previous registry state can alias the new one.
    pub fn clear(&mut self) {
        self.revision = 0;
        self.families.clear();
        self.positions = None;
        self.work = 0;
        self.windows.clear();
        self.cache_visits = 0;
    }

    /// Drop only the retained family lookups (Sol PR32): the
    /// panel calls this when the selected owner changes, so a
    /// near-cap master index is not retained indefinitely,
    /// while the registry position map — keyed by authored
    /// revision, one small entry per variant — survives and
    /// the next owner's fetch does not rescan the registry.
    /// A revision change still resets everything via
    /// [`Self::clear`] inside the fetch.
    pub fn clear_families(&mut self) {
        self.families.clear();
        // Retained windows belong to the previous owner's
        // page context (Sol PR32).
        self.windows.clear();
    }

    /// Cumulative work spent building this index since
    /// creation/`clear` (Sol PR32) — authored schedule+visit
    /// plus registry position building/probing: unchanged
    /// across a repeated fetch at the same authored revision.
    pub fn authored_work(&self) -> usize {
        self.work
    }

    /// Cumulative cache nodes examined by fetches through
    /// this index since creation/`clear` (Sol PR32): owner
    /// search plus enumeration walk. Unchanged across a
    /// repeated fetch of a retained window — that delta-zero
    /// is what proves a late page no longer recounts past
    /// ~offset cache entries per render, which
    /// [`Self::authored_work`] alone could not show.
    pub fn cache_visits(&self) -> usize {
        self.cache_visits
    }

    /// Build the registry position map for the current
    /// revision in ONE pass, if not built yet (Sol PR32).
    /// `work` counts every definition and variant examined,
    /// so a test can prove the pass is linear in the registry
    /// and happens once per revision, not once per family.
    /// First match wins per family/variant id, exactly like
    /// the `.position()` scans this replaces: a duplicate
    /// family definition's variants are unreachable and are
    /// not indexed (its definition is still counted as
    /// examined).
    fn ensure_positions(&mut self, components: &[ComponentDef], work: &mut usize) {
        if self.positions.is_some() {
            return;
        }
        let mut positions: HashMap<(u64, u64), (usize, usize)> = HashMap::new();
        let mut seen_families: HashSet<u64> = HashSet::new();
        for (def_idx, def) in components.iter().enumerate() {
            *work += 1; // examining this definition
            if !seen_families.insert(def.id) {
                continue;
            }
            for (var_idx, variant) in def.variants.iter().enumerate() {
                *work += 1; // examining this variant
                positions
                    .entry((def.id, variant.id))
                    .or_insert((def_idx, var_idx));
            }
        }
        self.positions = Some(positions);
    }

    /// Authored ref for `key` in `(family, variant)`, advancing
    /// that family's retained cursor only until the key is
    /// found (a key that never resolves exhausts the scan once,
    /// after which every later lookup is memoized). `work`
    /// counts authored nodes scheduled plus visited by THIS
    /// call, plus registry work: building the position map
    /// (once per revision) and one probe per newly reached
    /// family. A fully memoized lookup adds zero.
    fn lookup(
        &mut self,
        components: &[ComponentDef],
        family: u64,
        variant: u64,
        key: u64,
        work: &mut usize,
    ) -> Option<AuthoredRef> {
        if !self.families.contains_key(&(family, variant)) {
            // O(1) registry resolution through the retained
            // position map (Sol PR32), never a `.position()`
            // scan per distinct family.
            self.ensure_positions(components, work);
            *work += 1; // probing the position map
            let lookup = self
                .positions
                .as_ref()
                .and_then(|positions| positions.get(&(family, variant)).copied())
                .map(|(def_idx, var_idx)| FamilyLookup {
                    def_idx,
                    var_idx,
                    by_key: HashMap::new(),
                    stack: Vec::new(),
                    started: false,
                });
            self.families.insert((family, variant), lookup);
        }
        let lookup = self.families.get_mut(&(family, variant))?.as_mut()?;
        let root = components
            .get(lookup.def_idx)
            .filter(|def| def.id == family)?
            .variants
            .get(lookup.var_idx)
            .filter(|v| v.id == variant)
            .map(|v| &v.root)?;
        loop {
            if let Some(found) = lookup.by_key.get(&key) {
                return Some(*found);
            }
            let (node_key, authored, path, descend) = lookup.advance(root, work)?;
            *work += 1; // visiting
                        // First preorder match wins.
            lookup.by_key.entry(node_key).or_insert(authored);
            if descend {
                lookup.stack.push((path, 0));
            }
            if node_key == key {
                return Some(authored);
            }
        }
    }
}

impl Document {
    /// Semantic identity of a cache node (§6.3): the outermost
    /// authored canvas instance that owns it and the override path
    /// addressing it, derived from the template keys expansion
    /// copied onto the cache (see module note above). `None` when
    /// `id` is not inside any instance's cache. A nested instance
    /// node itself yields a path ending at that instance node,
    /// which override operations reject as an endpoint (§6.2).
    pub fn cache_override_path(&self, id: u64) -> Option<(u64, Vec<OverrideSegment>)> {
        self.cache_override_path_counted(id, &mut 0, &mut 0)
    }

    /// [`Document::cache_override_path`] plus the work it did,
    /// so tests can bound it when the selected node sits around
    /// a large subtree (Sol PR32):
    ///
    /// - `prefix_work`: boundary segments pushed onto the shared
    ///   prefix plus segments copied into the returned path.
    ///   The walk must not clone the prefix per visited node:
    ///   one prefix vec is reused push/pop across the whole
    ///   traversal, plain nodes change neither it nor the
    ///   `(owner, family)` context, and leaves are never
    ///   recursed into. Prefix work is therefore O(boundaries
    ///   entered + path length), independent of how many flat
    ///   cache children precede the selected node.
    /// - `visited`: nodes examined. Finding the target must stop
    ///   the walk wherever it is — in particular a found
    ///   AUTHORED node (no cache owner) is a definitive answer,
    ///   not "keep searching": conflating the two made selecting
    ///   a plain node placed before a huge instance cache scan
    ///   that whole cache on every Properties render, which the
    ///   prefix counter alone could not detect.
    fn cache_override_path_counted(
        &self,
        id: u64,
        prefix_work: &mut usize,
        visited: &mut usize,
    ) -> Option<(u64, Vec<OverrideSegment>)> {
        // Outer `Some` = target found (inner `None` = found
        // authored, no owner path); outer `None` = not in this
        // subtree, keep searching.
        fn walk(
            nodes: &[Node],
            ctx: &mut Option<(u64, u64)>,
            prefix: &mut Vec<OverrideSegment>,
            id: u64,
            prefix_work: &mut usize,
            visited: &mut usize,
        ) -> Option<Option<(u64, Vec<OverrideSegment>)>> {
            for node in nodes {
                *visited += 1;
                if node.id == id {
                    let Some((owner, family)) = *ctx else {
                        return Some(None);
                    };
                    // The one copy: the returned path itself.
                    *prefix_work += prefix.len() + 1;
                    let mut path = prefix.clone();
                    path.push(OverrideSegment {
                        key: node.key,
                        component: family,
                    });
                    return Some(Some((owner, path)));
                }
                if node.children.is_empty() {
                    continue;
                }
                let saved = *ctx;
                let pushed = match &node.instance {
                    Some(inst) => match saved {
                        // Outermost authored instance: owner of every
                        // override addressed into its cache (§9.1).
                        None => {
                            *ctx = Some((node.id, inst.component));
                            false
                        }
                        Some((owner, family)) => {
                            prefix.push(OverrideSegment {
                                key: node.key,
                                component: family,
                            });
                            *prefix_work += 1;
                            *ctx = Some((owner, inst.component));
                            true
                        }
                    },
                    None => false,
                };
                let found = walk(&node.children, ctx, prefix, id, prefix_work, visited);
                if pushed {
                    prefix.pop();
                }
                *ctx = saved;
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        walk(
            &self.nodes,
            &mut None,
            &mut Vec::new(),
            id,
            prefix_work,
            visited,
        )
        .flatten()
    }

    /// Borrowed stored override for `(path, kind)` on a canvas
    /// instance, if any — the one lookup behind
    /// [`Document::override_value`] and
    /// [`Document::has_override`], so presence checks never
    /// clone the payload (Sol PR32).
    fn override_ref(
        &self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
    ) -> Option<&OverrideValue> {
        let inst = self.find(instance_id)?.instance.as_ref()?;
        inst.overrides
            .iter()
            .find(|ov| ov.path == path && ov.value.kind() == kind)
            .map(|ov| &ov.value)
    }

    /// Whether `(path, kind)` carries a stored override on a
    /// canvas instance (Sol PR32): borrowed predicate for
    /// presence-only checks (Properties reset markers, reset
    /// existence), which previously cloned the whole value —
    /// up to the 1 MiB Text cap — on every render just to call
    /// `.is_some()`.
    pub fn has_override(
        &self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
    ) -> bool {
        self.override_ref(instance_id, path, kind).is_some()
    }

    /// Stored override value for `(path, kind)` on a canvas
    /// instance, if any.
    pub fn override_value(
        &self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
    ) -> Option<OverrideValue> {
        self.override_ref(instance_id, path, kind).cloned()
    }

    /// Every overridable descendant of a canvas instance (§7.1),
    /// preorder over the expanded cache: plain cache nodes only —
    /// nested instance nodes are boundaries, never endpoints, but
    /// their cache descendants are listed with the longer path.
    /// Empty for a non-instance or cache-descendant id.
    pub fn override_targets(&self, instance_id: u64) -> Vec<OverrideTarget> {
        self.override_targets_limited(instance_id, usize::MAX)
    }

    /// First `limit` override targets, in the same order as
    /// [`Document::override_targets`] (Sol PR32): the Properties
    /// panel pages through a near-cap instance, so enumeration
    /// stops once the page (plus its has-more probe) is full
    /// instead of cloning a name/path per expanded target on
    /// every render. Fetching `limit + 1` tells the caller
    /// whether another page exists.
    pub fn override_targets_limited(&self, instance_id: u64, limit: usize) -> Vec<OverrideTarget> {
        self.override_targets_range(instance_id, 0, limit)
    }

    /// The `limit` override targets starting at `offset`, in
    /// [`Document::override_targets`] order (Sol PR32): the
    /// Properties panel renders ONE bounded page window
    /// (Prev/Next), so targets before the window are counted
    /// past without cloning their name/path, and enumeration
    /// stops once the window (plus its has-more probe) is full.
    /// Earlier pages are never retained or re-cloned to show a
    /// later one.
    pub fn override_targets_range(
        &self,
        instance_id: u64,
        offset: usize,
        limit: usize,
    ) -> Vec<OverrideTarget> {
        self.override_targets_range_counted(instance_id, offset, limit, &mut 0)
            .0
    }

    /// [`Document::override_targets_range`] plus the exact
    /// target total, but ONLY when enumeration exhausted the
    /// targets before filling `limit` (Sol PR32): a full
    /// window stops early and reports `None` rather than
    /// counting the whole instance on every render, while a
    /// short/empty window necessarily counted every target
    /// past `offset`, so its total is already known for free.
    /// The Properties pager uses that total to clamp a page
    /// stranded past the end by a shrink (e.g. undoing a
    /// master edit) straight to the last valid page, instead
    /// of stepping back one empty page per Prev click.
    pub fn override_targets_range_with_total(
        &self,
        instance_id: u64,
        offset: usize,
        limit: usize,
    ) -> (Vec<OverrideTarget>, Option<usize>) {
        let (out, seen) = self.override_targets_range_counted(instance_id, offset, limit, &mut 0);
        let total = (out.len() < limit).then_some(seen);
        (out, total)
    }

    /// [`Document::override_targets_range_with_total`] through
    /// a retained [`OverrideTargetIndex`] (Sol PR32): the
    /// panel keeps the index across renders of the same
    /// authored revision, so a repeated fetch of a deep page
    /// reuses the memoized authored keys instead of rebuilding
    /// a near-full master index to display one page. A changed
    /// revision (master edit, create/delete/rename component,
    /// undo/redo to another registry state, load) resets the
    /// index before the fetch.
    pub fn override_targets_range_with_total_indexed(
        &self,
        index: &mut OverrideTargetIndex,
        instance_id: u64,
        offset: usize,
        limit: usize,
    ) -> (Vec<OverrideTarget>, Option<usize>) {
        let (out, seen) =
            self.override_targets_range_counted_indexed(index, instance_id, offset, limit, &mut 0);
        let total = (out.len() < limit).then_some(seen);
        (out, total)
    }

    /// [`Document::override_targets_range`] plus the work the
    /// lookup did — authored nodes scheduled (one child at a
    /// time) plus visited, and registry position
    /// building/probing — so tests can bound the work a page
    /// render does against a near-cap master or a wide
    /// registry (Sol PR32) instead of only checking returned
    /// rows. Counting scheduling is what catches a cursor
    /// that queues every sibling up front, and counting
    /// registry work catches a per-family registry rescan.
    /// The second return
    /// is the targets counted past or returned (`seen`): the
    /// exact total iff the window came back short of `limit`.
    /// One-shot form: a fresh index is built and discarded.
    fn override_targets_range_counted(
        &self,
        instance_id: u64,
        offset: usize,
        limit: usize,
        authored_work: &mut usize,
    ) -> (Vec<OverrideTarget>, usize) {
        self.override_targets_range_counted_indexed(
            &mut OverrideTargetIndex::new(),
            instance_id,
            offset,
            limit,
            authored_work,
        )
    }

    /// [`Document::override_targets_range_counted`] through a
    /// retained index: work is only the cursor advance (and
    /// any not-yet-built registry positions) this fetch
    /// actually needed, and a repeated fetch of a retained
    /// window (Sol PR32) costs zero authored work AND zero
    /// cache visits however deep the page is — it neither
    /// recounts past ~offset cache entries nor re-searches
    /// for the owner. A first fetch of a window still walks
    /// the cache up to the window's end, counting every node
    /// examined in `index.cache_visits`.
    fn override_targets_range_counted_indexed(
        &self,
        index: &mut OverrideTargetIndex,
        instance_id: u64,
        offset: usize,
        limit: usize,
        authored_work: &mut usize,
    ) -> (Vec<OverrideTarget>, usize) {
        if index.revision != self.authored_revision() {
            index.clear();
            index.revision = self.authored_revision();
        }
        // Retained-window hit (Sol PR32): same owner/window at
        // the same authored revision. Serve the exact rows
        // without touching the cache at all — no owner search,
        // no recount past the offset, no boundary paths. The
        // revision key is the invalidation: every API mutation
        // that could change these rows takes a fresh stamp
        // (see the index documentation).
        if let Some(pos) = index
            .windows
            .iter()
            .position(|w| w.owner == instance_id && w.offset == offset && w.limit == limit)
        {
            // Most-recently-used last, so the stranded/clamped
            // pair and Prev/Next neighbours survive eviction.
            let window = index.windows.remove(pos);
            let result = (window.targets.clone(), window.seen);
            index.windows.push(window);
            *authored_work = 0;
            return result;
        }
        let mut out = Vec::new();
        // One counted owner search with early exit (Sol PR32),
        // replacing `find` + `is_cache_descendant` — the latter
        // walked the owner's whole cache on EVERY fetch, which
        // alone made a late page scale with the instance size.
        fn find_owner<'a>(
            nodes: &'a [Node],
            id: u64,
            inside_cache: bool,
            visits: &mut usize,
        ) -> Option<(&'a Node, bool)> {
            for node in nodes {
                *visits += 1;
                if node.id == id {
                    return Some((node, inside_cache));
                }
                if let Some(found) = find_owner(
                    &node.children,
                    id,
                    inside_cache || node.instance.is_some(),
                    visits,
                ) {
                    return Some(found);
                }
            }
            None
        }
        let mut visits = 0usize;
        let Some((node, inside_cache)) = find_owner(&self.nodes, instance_id, false, &mut visits)
        else {
            index.cache_visits += visits;
            *authored_work = 0;
            return (out, 0);
        };
        let Some(inst) = &node.instance else {
            index.cache_visits += visits;
            *authored_work = 0;
            return (out, 0);
        };
        if inside_cache {
            index.cache_visits += visits;
            *authored_work = 0;
            return (out, 0);
        }
        let (owner_component, owner_variant) = (inst.component, inst.variant);
        #[allow(clippy::too_many_arguments)]
        fn walk(
            lookup: &mut dyn FnMut(u64, u64, u64) -> Option<AuthoredRef>,
            nodes: &[Node],
            family: u64,
            variant: u64,
            prefix: &[OverrideSegment],
            out: &mut Vec<OverrideTarget>,
            offset: usize,
            seen: &mut usize,
            limit: usize,
            visits: &mut usize,
        ) {
            if out.len() >= limit || prefix.len() as u32 >= MAX_REF_DEPTH {
                return;
            }
            for node in nodes {
                if out.len() >= limit {
                    return;
                }
                *visits += 1; // examining this cache node
                match &node.instance {
                    Some(nested) => {
                        // Boundary: the authored nested ref is the
                        // lineage authority (family AND variant for
                        // master lookup, as in resolve_override).
                        // A cache boundary whose authored
                        // counterpart is missing, plain, or in
                        // another component family is stale — every
                        // path below it would fail resolve_override
                        // on segment lineage, so skip the subtree.
                        let authored_ref =
                            lookup(family, variant, node.key).and_then(|r| r.lineage);
                        let Some((next_family, next_variant)) = authored_ref else {
                            continue;
                        };
                        if next_family != nested.component {
                            continue;
                        }
                        let mut path = prefix.to_vec();
                        path.push(OverrideSegment {
                            key: node.key,
                            component: family,
                        });
                        walk(
                            lookup,
                            &node.children,
                            next_family,
                            next_variant,
                            &path,
                            out,
                            offset,
                            seen,
                            limit,
                            visits,
                        );
                    }
                    None => {
                        // Eligibility from the authored tree, not
                        // the cache (which already has overrides
                        // applied). A key that no longer resolves
                        // (missing, root, or now an instance) is
                        // stale cache; skip the endpoint rather
                        // than offer an edit set_override would
                        // refuse — plain descendants keep their
                        // own single-segment paths, so still walk.
                        // Existence only (Sol PR32): the authored
                        // ref carries no text/values, so
                        // enumerating N nested instances of one
                        // component costs no per-target copy of
                        // the master text.
                        let resolves = lookup(family, variant, node.key)
                            .is_some_and(|r| !r.root && r.lineage.is_none());
                        if resolves {
                            // Count past targets before the
                            // window without cloning their
                            // name/path (Sol PR32 bounded page).
                            if *seen >= offset {
                                let mut path = prefix.to_vec();
                                path.push(OverrideSegment {
                                    key: node.key,
                                    component: family,
                                });
                                out.push(OverrideTarget {
                                    cache_id: node.id,
                                    depth: path.len(),
                                    path,
                                    kind: node.kind,
                                    name: node.name.clone(),
                                });
                            }
                            *seen += 1;
                        }
                        walk(
                            lookup,
                            &node.children,
                            family,
                            variant,
                            prefix,
                            out,
                            offset,
                            seen,
                            limit,
                            visits,
                        );
                    }
                }
            }
        }
        let components = &self.components;
        let mut work = 0usize;
        let mut seen = 0usize;
        {
            let mut lookup = |family: u64, variant: u64, key: u64| {
                index.lookup(components, family, variant, key, &mut work)
            };
            walk(
                &mut lookup,
                &node.children,
                owner_component,
                owner_variant,
                &[],
                &mut out,
                offset,
                &mut seen,
                limit,
                &mut visits,
            );
        }
        index.work += work;
        index.cache_visits += visits;
        // Retain this bounded window (Sol PR32) so the next
        // render of the same page is served with zero cache
        // visits. Unbounded enumerations are never retained.
        if limit <= MAX_RETAINED_WINDOW_LIMIT {
            index
                .windows
                .retain(|w| !(w.owner == instance_id && w.offset == offset && w.limit == limit));
            index.windows.push(RetainedWindow {
                owner: instance_id,
                offset,
                limit,
                targets: out.clone(),
                seen,
            });
            while index.windows.len() > MAX_RETAINED_WINDOWS {
                index.windows.remove(0);
            }
        }
        *authored_work = work;
        (out, seen)
    }

    /// Authored name of ONE override target, borrowed (Sol
    /// PR32): labels a shown override row without enumerating
    /// every target to build a name index. `None` exactly where
    /// [`Document::override_target_master`] is `None`.
    pub fn override_target_name(&self, instance_id: u64, path: &[OverrideSegment]) -> Option<&str> {
        self.override_target_names(instance_id, &[path])
            .into_iter()
            .next()
            .flatten()
    }

    /// Authored names for a BATCH of override paths, borrowed
    /// (Sol PR32): one result per input path, in input order,
    /// `None` exactly where [`Document::override_target_name`]
    /// is `None`. The Properties panel labels a whole page of
    /// stored overrides through this instead of one linear
    /// authored-tree scan per row: pending lookups are grouped
    /// by `(family, variant)` at each path depth, and each
    /// group is resolved by ONE shared authored traversal that
    /// collects only the keys the batch actually needs (first
    /// preorder match per key, stopping at instance boundaries
    /// and as soon as every needed key is found — the same
    /// semantics as `resolve_override`). A page of 50 rows
    /// against a 20,000-node master therefore costs at most one
    /// master traversal per family/depth, never 50.
    pub fn override_target_names<'a>(
        &'a self,
        instance_id: u64,
        paths: &[&[OverrideSegment]],
    ) -> Vec<Option<&'a str>> {
        let mut out: Vec<Option<&'a str>> = vec![None; paths.len()];
        if paths.is_empty() || self.is_cache_descendant(instance_id) {
            return out;
        }
        let Some(inst) = self.find(instance_id).and_then(|n| n.instance.as_ref()) else {
            return out;
        };
        // One in-flight path resolution: `pos` is the segment
        // being looked up in `(family, variant)`.
        struct Pending {
            idx: usize,
            pos: usize,
            family: u64,
            variant: u64,
        }
        let mut pending: Vec<Pending> = paths
            .iter()
            .enumerate()
            .filter(|(_, path)| !path.is_empty() && path.len() as u32 <= MAX_REF_DEPTH)
            .map(|(idx, _)| Pending {
                idx,
                pos: 0,
                family: inst.component,
                variant: inst.variant,
            })
            .collect();
        while !pending.is_empty() {
            // Group this depth's lookups by family/variant so
            // each authored tree is traversed once for the whole
            // batch, however many rows point into it.
            pending.sort_by_key(|p| (p.family, p.variant));
            let mut next: Vec<Pending> = Vec::new();
            let mut start = 0;
            while start < pending.len() {
                let (family, variant_id) = (pending[start].family, pending[start].variant);
                let mut end = start + 1;
                while end < pending.len()
                    && (pending[end].family, pending[end].variant) == (family, variant_id)
                {
                    end += 1;
                }
                let group = &pending[start..end];
                start = end;
                let Some(variant) = find_component(&self.components, family)
                    .and_then(|def| find_variant(def, variant_id))
                else {
                    continue;
                };
                // Keys this group needs from this authored tree.
                // A segment from another family never resolves
                // (lineage is identity), so it is not collected.
                let wanted: std::collections::HashSet<u64> = group
                    .iter()
                    .map(|p| paths[p.idx][p.pos])
                    .filter(|segment| segment.component == family)
                    .map(|segment| segment.key)
                    .collect();
                if wanted.is_empty() {
                    continue;
                }
                // The one shared traversal for this group:
                // first preorder match per wanted key, instance
                // nodes are leaves, stop when all keys are found.
                let mut found: HashMap<u64, &'a Node> = HashMap::new();
                fn collect<'a>(
                    node: &'a Node,
                    wanted: &std::collections::HashSet<u64>,
                    found: &mut HashMap<u64, &'a Node>,
                ) {
                    if wanted.contains(&node.key) {
                        found.entry(node.key).or_insert(node);
                        if found.len() == wanted.len() {
                            return;
                        }
                    }
                    if node.instance.is_some() {
                        return;
                    }
                    for child in &node.children {
                        collect(child, wanted, found);
                        if found.len() == wanted.len() {
                            return;
                        }
                    }
                }
                collect(&variant.root, &wanted, &mut found);
                for p in group {
                    let segment = paths[p.idx][p.pos];
                    if segment.component != family {
                        continue;
                    }
                    let Some(node) = found.get(&segment.key).copied() else {
                        continue;
                    };
                    if p.pos + 1 == paths[p.idx].len() {
                        // Roots and instance nodes are never
                        // override endpoints.
                        if node.key != variant.root.key && node.instance.is_none() {
                            out[p.idx] = Some(node.name.as_str());
                        }
                    } else if let Some(nested) = &node.instance {
                        next.push(Pending {
                            idx: p.idx,
                            pos: p.pos + 1,
                            family: nested.component,
                            variant: nested.variant,
                        });
                    }
                }
            }
            pending = next;
        }
        out
    }

    /// Authored master values for ONE override target of a
    /// canvas instance, fetched lazily (Sol PR32): the single
    /// place master text is cloned, once, for the target the
    /// caller actually needs (e.g. previewing a reset) — the
    /// [`Document::override_targets`] enumeration the Properties
    /// panel rebuilds carries no master values at all. `None`
    /// for a non-instance / cache-descendant owner or a path
    /// that does not resolve to an eligible endpoint, exactly
    /// the targets enumeration would not list.
    pub fn override_target_master(
        &self,
        instance_id: u64,
        path: &[OverrideSegment],
    ) -> Option<OverrideTargetMaster> {
        if self.is_cache_descendant(instance_id) {
            return None;
        }
        let inst = self.find(instance_id)?.instance.as_ref()?;
        let (authored, _, _) =
            resolve_override(&self.components, inst.component, inst.variant, path)?;
        Some(OverrideTargetMaster {
            text: authored.text.clone(),
            fill: authored.fill,
            font_size: authored.font_size,
            layout: authored.layout,
        })
    }

    /// Set (or replace) one override on a canvas instance (§7.1,
    /// §7.2) with the approximate measurer; see
    /// [`Document::set_override_with`] for the measured form the
    /// app commits through.
    pub fn set_override(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        value: OverrideValue,
    ) -> SetOverrideOutcome {
        self.set_override_with(instance_id, path, value, &ApproxTextMeasurer)
    }

    /// [`Document::set_override`] resolved with the caller's text
    /// measurer (the app's paint measurer), so committed Hug /
    /// auto-layout bounds are the rendered bounds, not the
    /// approximate measurer's (Sol PR32). Transactional:
    /// eligibility, domain, and the §6.2 caps are all checked and
    /// the measured resolve must succeed before commit; refusal
    /// mutates nothing (cache ids and allocator included), so the
    /// caller records history / closes its editor only on `Set`.
    /// The cache re-expands in the same transaction, so the new
    /// value is visible immediately.
    pub fn set_override_with(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        value: OverrideValue,
        measurer: &dyn TextMeasurer,
    ) -> SetOverrideOutcome {
        self.set_override_with_snapshot(instance_id, path, value, measurer)
            .0
    }

    /// [`Document::set_override_with`] returning the ONE
    /// transaction snapshot (Sol PR32): the pre-edit document
    /// clone that rollback would restore, handed to the caller
    /// on `Set` so it becomes the history entry instead of the
    /// caller cloning the expanded document a second time
    /// before the aggregate caps are even checked. `Unchanged`
    /// and `Refused` return `None` — no snapshot is retained,
    /// and a refused edit has already consumed its snapshot as
    /// the rollback, so retries pay for one copy, never two.
    pub fn set_override_with_snapshot(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        value: OverrideValue,
        measurer: &dyn TextMeasurer,
    ) -> (SetOverrideOutcome, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (SetOverrideOutcome::Refused, None);
        }
        // Borrowed scalars + unchanged probe only: cloning the
        // InstanceRef would copy every stored override.
        let Some((component, variant, unchanged)) = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| {
                (
                    inst.component,
                    inst.variant,
                    inst.overrides
                        .iter()
                        .any(|ov| ov.path == path && ov.value == value),
                )
            })
        else {
            return (SetOverrideOutcome::Refused, None);
        };
        if override_value_domain(&value).is_err() {
            return (SetOverrideOutcome::Refused, None);
        }
        let Some((target, _, _)) = resolve_override(&self.components, component, variant, path)
        else {
            return (SetOverrideOutcome::Refused, None);
        };
        if !override_eligible(target, &value) {
            return (SetOverrideOutcome::Refused, None);
        }
        if unchanged {
            return (SetOverrideOutcome::Unchanged, None);
        }
        let backup = self.clone();
        if let Some(node) = self.find_mut(instance_id) {
            if let Some(inst) = &mut node.instance {
                if let Some(existing) = inst
                    .overrides
                    .iter_mut()
                    .find(|ov| ov.path == path && ov.value.kind() == value.kind())
                {
                    existing.value = value;
                } else {
                    inst.overrides.push(Override {
                        path: path.to_vec(),
                        value,
                    });
                }
            }
        }
        if validate_component_document(self).is_ok() && self.resolve_with(measurer) {
            (SetOverrideOutcome::Set, Some(backup))
        } else {
            *self = backup;
            (SetOverrideOutcome::Refused, None)
        }
    }

    /// Remove one override (`path` + `kind`) from a canvas
    /// instance, returning the field to master tracking (§7.4),
    /// with the approximate measurer; see
    /// [`Document::reset_override_with`].
    pub fn reset_override(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
    ) -> bool {
        self.reset_override_with(instance_id, path, kind, &ApproxTextMeasurer)
    }

    /// [`Document::reset_override`] resolved with the caller's
    /// text measurer (Sol PR32): the reset commits only when the
    /// measured resolve succeeds, so the caller records history
    /// after measured bounds exist. `false` (no mutation, cache
    /// ids and allocator included) when there is no such override,
    /// the id is not a canvas instance, or the transaction
    /// refuses.
    pub fn reset_override_with(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
        measurer: &dyn TextMeasurer,
    ) -> bool {
        self.reset_override_with_snapshot(instance_id, path, kind, measurer)
            .0
    }

    /// [`Document::reset_override_with`] returning the ONE
    /// transaction snapshot on success (Sol PR32), for the
    /// caller's history entry — see
    /// [`Document::set_override_with_snapshot`]. `None` when
    /// nothing was reset (the snapshot, if taken, was the
    /// rollback).
    pub fn reset_override_with_snapshot(
        &mut self,
        instance_id: u64,
        path: &[OverrideSegment],
        kind: OverrideKind,
        measurer: &dyn TextMeasurer,
    ) -> (bool, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (false, None);
        }
        let present = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| {
                inst.overrides
                    .iter()
                    .any(|ov| ov.path == path && ov.value.kind() == kind)
            })
            .unwrap_or(false);
        if !present {
            return (false, None);
        }
        let backup = self.clone();
        if let Some(node) = self.find_mut(instance_id) {
            if let Some(inst) = &mut node.instance {
                inst.overrides
                    .retain(|ov| !(ov.path == path && ov.value.kind() == kind));
            }
        }
        // Shrinking cannot break the caps, but resolve can still
        // refuse at allocator exhaustion if cache ids churn; roll
        // back rather than leave stale cache (§6.3).
        if validate_component_document(self).is_ok() && self.resolve_with(measurer) {
            (true, Some(backup))
        } else {
            *self = backup;
            (false, None)
        }
    }

    /// Remove every override from a canvas instance (§13 Reset
    /// overrides) with the approximate measurer; see
    /// [`Document::reset_all_overrides_with`].
    pub fn reset_all_overrides(&mut self, instance_id: u64) -> usize {
        self.reset_all_overrides_with(instance_id, &ApproxTextMeasurer)
    }

    /// [`Document::reset_all_overrides`] resolved with the
    /// caller's text measurer (Sol PR32): returns how many were
    /// dropped, committing only when the measured resolve
    /// succeeds. Zero means no mutation (already pure master
    /// tracking, not an instance, or the transaction refused).
    pub fn reset_all_overrides_with(
        &mut self,
        instance_id: u64,
        measurer: &dyn TextMeasurer,
    ) -> usize {
        self.reset_all_overrides_with_snapshot(instance_id, measurer)
            .0
    }

    /// [`Document::reset_all_overrides_with`] returning the
    /// ONE transaction snapshot when overrides were dropped
    /// (Sol PR32), for the caller's history entry — see
    /// [`Document::set_override_with_snapshot`]. Zero dropped
    /// returns `None` and, when there was nothing to drop,
    /// never clones at all.
    pub fn reset_all_overrides_with_snapshot(
        &mut self,
        instance_id: u64,
        measurer: &dyn TextMeasurer,
    ) -> (usize, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (0, None);
        }
        let count = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| inst.overrides.len())
            .unwrap_or(0);
        if count == 0 {
            return (0, None);
        }
        let backup = self.clone();
        if let Some(node) = self.find_mut(instance_id) {
            if let Some(inst) = &mut node.instance {
                inst.overrides.clear();
            }
        }
        if validate_component_document(self).is_ok() && self.resolve_with(measurer) {
            (count, Some(backup))
        } else {
            *self = backup;
            (0, None)
        }
    }

    /// Swap a canvas instance to a different component's default
    /// variant (§7.5): all overrides drop (count returned), the
    /// instance keeps its id, name, placement, and offset, and its
    /// sizing follows the insert-instance rule (D6) for the new
    /// root — Hug per axis when the new root is auto-layout/hug on
    /// that axis, else Fixed at the new root size — so the swapped
    /// instance is sized like a freshly inserted one rather than
    /// inheriting geometry intent meant for the old master.
    /// Transactional against the §6.2 caps (the new expansion may
    /// be far larger); refusal mutates nothing. Swapping a canvas
    /// instance cannot close a component cycle (the definition
    /// graph is untouched); authored instances inside masters are
    /// not addressable here and keep the master-edit guards.
    pub fn swap_component(&mut self, instance_id: u64, new_component: u64) -> SwapComponentOutcome {
        self.swap_component_with_snapshot(instance_id, new_component)
            .0
    }

    /// [`Document::swap_component`] returning the ONE
    /// transaction snapshot (Sol PR32), like
    /// [`Document::set_override_with_snapshot`]: the pre-swap
    /// clone that rollback would restore, handed to the caller
    /// on `Swapped` so it becomes the history entry (and the
    /// restore point if the caller's measured relayout then
    /// refuses) instead of the caller cloning the expanded
    /// document a second time before the caps are checked.
    /// `Unchanged`/`Refused` return `None` — a cap-refused
    /// swap has consumed its snapshot as the rollback, so it
    /// pays for one full copy, never two live at once.
    pub fn swap_component_with_snapshot(
        &mut self,
        instance_id: u64,
        new_component: u64,
    ) -> (SwapComponentOutcome, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (SwapComponentOutcome::Refused, None);
        }
        // Borrowed scalars only: cloning the InstanceRef would
        // copy every stored override just to count them.
        let Some((component, dropped)) = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| (inst.component, inst.overrides.len()))
        else {
            return (SwapComponentOutcome::Refused, None);
        };
        if component == new_component {
            return (SwapComponentOutcome::Unchanged, None);
        }
        let Some(def) = find_component(&self.components, new_component) else {
            return (SwapComponentOutcome::Refused, None);
        };
        let Some(variant) = find_variant(def, def.default_variant) else {
            return (SwapComponentOutcome::Refused, None);
        };
        let root = &variant.root;
        let hug = |mode: SizeMode| {
            if root.layout.is_some() || mode == SizeMode::Hug {
                AxisSizing::hug()
            } else {
                AxisSizing::fixed()
            }
        };
        let (variant_id, w, h, fill, layout, sizing) = (
            variant.id,
            root.w,
            root.h,
            root.fill,
            root.layout,
            LayoutSizing {
                width: hug(root.sizing.width.mode),
                height: hug(root.sizing.height.mode),
            },
        );
        let backup = self.clone();
        if let Some(node) = self.find_mut(instance_id) {
            node.instance = Some(crate::InstanceRef {
                component: new_component,
                variant: variant_id,
                overrides: Vec::new(),
            });
            node.children.clear();
            node.w = w;
            node.h = h;
            node.fill = fill;
            node.layout = layout;
            node.sizing = sizing;
            node.key = 0;
        }
        if validate_component_document(self).is_ok() && self.resolve() {
            // The owner now expands a different cache (Sol
            // PR32): retained target windows keyed by the old
            // stamp must not serve, even after swapping back.
            // The snapshot keeps the old stamp, so undoing to
            // it is a revision change too.
            self.invalidate_authored_revision();
            (SwapComponentOutcome::Swapped { dropped }, Some(backup))
        } else {
            *self = backup;
            (SwapComponentOutcome::Refused, None)
        }
    }
}

// ---------------------------------------------------------------------------
// Variants: axes, duplicate, switch, remove (RFC 0002 §7.5, §9.2, PR33).
//
// Same transactional shape as overrides/swap: preflight without
// cloning, mutate against ONE backup snapshot, validate the whole
// document against the §6.2 caps and resolve; refusal restores the
// exact prior document (allocators included) and retains no
// snapshot, commit hands the snapshot to the caller as its history
// entry. Combination identity is order-independent: `props` are
// canonicalized sorted by axis declaration order before comparison
// or storage (§9.2).
// ---------------------------------------------------------------------------

/// Outcome of [`Document::add_axis`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AddAxisOutcome {
    /// Axis appended; every existing variant carries its first
    /// value (§9.2).
    Added,
    /// An axis with this name already exists on the component.
    Collision,
    /// Empty/over-long/control-character name or value, no values,
    /// or duplicate values.
    Invalid,
    NotFound,
    /// Caps/validation refused the tentative document.
    Refused,
}

/// Outcome of [`Document::add_axis_value`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AddAxisValueOutcome {
    /// Value appended to the axis; no variants are created by
    /// itself (§9.2) — the new combination exists only once a
    /// variant is duplicated under it.
    Added,
    /// The axis already carries this value; nothing mutated.
    Duplicate,
    /// Empty/over-long/control-character value.
    Invalid,
    /// Unknown component or axis.
    NotFound,
    Refused,
}

/// Outcome of [`Document::duplicate_variant`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DuplicateVariantOutcome {
    /// New variant appended with this id: tree copied, template
    /// keys preserved, fresh node ids (§6.1/§9.2). The default
    /// variant is unchanged.
    Duplicated {
        variant: u64,
    },
    /// A variant already carries this prop combination
    /// (order-independent, §9.2); nothing mutated.
    DuplicateCombo,
    /// Props do not name exactly one known value per axis.
    Invalid,
    /// Unknown component or source variant.
    NotFound,
    Refused,
}

/// Outcome of [`Document::switch_variant`] /
/// [`Document::switch_variant_axis`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SwitchVariantOutcome {
    /// Instance now references the target variant; `dropped`
    /// overrides whose path no longer resolves, or whose value
    /// kind is invalid for the target there, were discarded
    /// (§7.5). Instance placement, name, and sizing intent are
    /// preserved — a Fixed instance stays its size, a Hug
    /// instance re-hugs to the new variant.
    Switched { dropped: usize },
    /// Already on that variant / axis value; nothing mutated.
    Unchanged,
    /// Axis change resolves to a prop combination with no
    /// existing variant: a no-op (§7.5 — v1 never synthesizes a
    /// missing variant or nearest-matches). Nothing mutated;
    /// every existing variant stays reachable via the direct
    /// variant list.
    MissingCombo,
    /// Not a canvas instance, unknown variant/axis/value, a
    /// variant of another component, or caps refused.
    Refused,
}

/// Outcome of [`Document::remove_variant`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RemoveVariantOutcome {
    /// Variant removed in one transaction: `reassigned`
    /// authored instances (canvas plus inside other masters)
    /// that referenced it now reference the earliest remaining
    /// variant, with override filtering per §7.5 (`dropped`
    /// overrides pruned by the §7.4 closure, transitive outer
    /// overrides included). If the removed variant was the
    /// default, that earliest remaining variant became the
    /// default before reassignment (§9.2), so reassigned
    /// instances land on the new default; `default_variant` is
    /// the component's default after removal.
    Removed {
        reassigned: usize,
        dropped: usize,
        default_variant: u64,
    },
    /// The component's only variant: rejected (§9.2 — delete the
    /// component instead). Nothing mutated.
    LastVariant,
    NotFound,
    Refused,
}

/// Axis name/value domain, shared with component rename: trimmed,
/// non-empty, at most 200 chars, no control characters.
fn valid_variant_label(label: &str) -> Option<String> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 200 || label.chars().any(|c| c.is_control()) {
        None
    } else {
        Some(label.to_string())
    }
}

/// Canonical form of a prop combination (§9.2): exactly one entry
/// per axis, every value known on its axis, sorted by axis
/// declaration order. `None` for a missing/duplicated/unknown
/// axis or an unknown value. Two combinations are the same
/// combination iff their canonical forms are equal, however the
/// caller ordered the input.
fn canonical_props(
    axes: &[VariantAxis],
    props: &[(String, String)],
) -> Option<Vec<(String, String)>> {
    if props.len() != axes.len() {
        return None;
    }
    let mut canonical = Vec::with_capacity(axes.len());
    for axis in axes {
        let mut entries = props.iter().filter(|(name, _)| name == &axis.name);
        let (_, value) = entries.next()?;
        if entries.next().is_some() || !axis.values.contains(value) {
            return None;
        }
        canonical.push((axis.name.clone(), value.clone()));
    }
    Some(canonical)
}

/// Fresh node ids for a duplicated variant tree, preorder,
/// template keys and instance refs preserved (§6.1). Every node
/// in the cloned tree is renumbered, nested instance nodes
/// included; their stored children are empty by invariant, so
/// this never renumbers expansion cache as authored intent.
/// `false` at allocator exhaustion (caller rolls back).
fn fresh_tree_ids(node: &mut Node, next_id: &mut u64) -> bool {
    let Some(id) = alloc_id(next_id) else {
        return false;
    };
    node.id = id;
    node.children
        .iter_mut()
        .all(|child| fresh_tree_ids(child, next_id))
}

/// Reassign authored canvas instances of `(component, from)` to
/// variant `to`, returning how many moved. Cache descendants are
/// expansion, never authored references, so traversal stops at
/// instance boundaries.
fn reassign_canvas_variant(nodes: &mut [Node], component: u64, from: u64, to: u64) -> usize {
    let mut moved = 0;
    for node in nodes {
        match &mut node.instance {
            Some(inst) => {
                if inst.component == component && inst.variant == from {
                    inst.variant = to;
                    moved += 1;
                }
            }
            None => moved += reassign_canvas_variant(&mut node.children, component, from, to),
        }
    }
    moved
}

/// [`reassign_canvas_variant`] for one authored master tree.
fn reassign_authored_variant(root: &mut Node, component: u64, from: u64, to: u64) -> usize {
    match &mut root.instance {
        Some(inst) => {
            if inst.component == component && inst.variant == from {
                inst.variant = to;
                1
            } else {
                0
            }
        }
        None => root
            .children
            .iter_mut()
            .map(|child| reassign_authored_variant(child, component, from, to))
            .sum(),
    }
}

impl Document {
    /// Finish a variant transaction: validate + resolve the
    /// mutated document, handing the ONE backup snapshot to the
    /// caller on commit (its history entry, and the restore
    /// point if the caller's measured relayout then refuses —
    /// the swap pattern), or restore it exactly on refusal.
    /// The authored revision is invalidated on commit: variant
    /// identity/labels changed under any retained override
    /// window, even when the edited variant is not selected.
    fn finish_variant_transaction<T>(
        &mut self,
        backup: Document,
        committed: T,
        refused: T,
    ) -> (T, Option<Document>) {
        if validate_component_document(self).is_ok() && self.resolve() {
            self.invalidate_authored_revision();
            (committed, Some(backup))
        } else {
            *self = backup;
            (refused, None)
        }
    }

    /// Add a variant axis (§9.2): every existing variant gains
    /// the axis's first value, props re-canonicalized in axis
    /// order. Names/values are trimmed and validated like a
    /// component rename; a duplicate axis name is a collision,
    /// never suffixed.
    pub fn add_axis(&mut self, component: u64, name: &str, values: &[String]) -> AddAxisOutcome {
        self.add_axis_with_snapshot(component, name, values).0
    }

    /// [`Document::add_axis`] returning the ONE transaction
    /// snapshot on `Added` (see
    /// [`Document::swap_component_with_snapshot`]).
    pub fn add_axis_with_snapshot(
        &mut self,
        component: u64,
        name: &str,
        values: &[String],
    ) -> (AddAxisOutcome, Option<Document>) {
        let Some(name) = valid_variant_label(name) else {
            return (AddAxisOutcome::Invalid, None);
        };
        let mut clean_values: Vec<String> = Vec::with_capacity(values.len());
        for value in values {
            let Some(value) = valid_variant_label(value) else {
                return (AddAxisOutcome::Invalid, None);
            };
            if clean_values.contains(&value) {
                return (AddAxisOutcome::Invalid, None);
            }
            clean_values.push(value);
        }
        if clean_values.is_empty() {
            return (AddAxisOutcome::Invalid, None);
        }
        let Some(def) = find_component(&self.components, component) else {
            return (AddAxisOutcome::NotFound, None);
        };
        if def.axes.iter().any(|axis| axis.name == name) {
            return (AddAxisOutcome::Collision, None);
        }
        let first = clean_values[0].clone();
        let backup = self.clone();
        if let Some(def) = self.components.iter_mut().find(|c| c.id == component) {
            def.axes.push(VariantAxis {
                name: name.clone(),
                values: clean_values,
            });
            let axes = def.axes.clone();
            for variant in &mut def.variants {
                variant.props.push((name.clone(), first.clone()));
                // Re-canonicalize in axis order; a variant whose
                // props were already invalid stays as-is and the
                // transaction validation refuses below.
                if let Some(canonical) = canonical_props(&axes, &variant.props) {
                    variant.props = canonical;
                }
            }
        }
        self.finish_variant_transaction(backup, AddAxisOutcome::Added, AddAxisOutcome::Refused)
    }

    /// Add one value to an existing axis (§9.2): creates no
    /// variants by itself, so existing combinations — and every
    /// instance — are untouched until a variant is duplicated
    /// under a combination using the new value.
    pub fn add_axis_value(
        &mut self,
        component: u64,
        axis: &str,
        value: &str,
    ) -> AddAxisValueOutcome {
        self.add_axis_value_with_snapshot(component, axis, value).0
    }

    /// [`Document::add_axis_value`] returning the ONE
    /// transaction snapshot on `Added`.
    pub fn add_axis_value_with_snapshot(
        &mut self,
        component: u64,
        axis: &str,
        value: &str,
    ) -> (AddAxisValueOutcome, Option<Document>) {
        let Some(value) = valid_variant_label(value) else {
            return (AddAxisValueOutcome::Invalid, None);
        };
        let Some(def) = find_component(&self.components, component) else {
            return (AddAxisValueOutcome::NotFound, None);
        };
        let axis = axis.trim();
        let Some(existing) = def.axes.iter().find(|a| a.name == axis) else {
            return (AddAxisValueOutcome::NotFound, None);
        };
        if existing.values.contains(&value) {
            return (AddAxisValueOutcome::Duplicate, None);
        }
        let backup = self.clone();
        if let Some(def) = self.components.iter_mut().find(|c| c.id == component) {
            if let Some(existing) = def.axes.iter_mut().find(|a| a.name == axis) {
                existing.values.push(value);
            }
        }
        self.finish_variant_transaction(
            backup,
            AddAxisValueOutcome::Added,
            AddAxisValueOutcome::Refused,
        )
    }

    /// Duplicate a variant under a new prop combination (§9.2):
    /// the tree is copied with template keys preserved and fresh
    /// node ids, so overrides authored against the source keep
    /// their meaning on the copy (§6.1) and a later switch
    /// between the two drops nothing. `props` may be spelled in
    /// any order; it is canonicalized by axis declaration order
    /// and a combination another variant already carries is
    /// rejected. The new variant is appended; the default is
    /// unchanged and no instance moves.
    pub fn duplicate_variant(
        &mut self,
        component: u64,
        source_variant: u64,
        props: &[(String, String)],
    ) -> DuplicateVariantOutcome {
        self.duplicate_variant_with_snapshot(component, source_variant, props)
            .0
    }

    /// [`Document::duplicate_variant`] returning the ONE
    /// transaction snapshot on `Duplicated`.
    pub fn duplicate_variant_with_snapshot(
        &mut self,
        component: u64,
        source_variant: u64,
        props: &[(String, String)],
    ) -> (DuplicateVariantOutcome, Option<Document>) {
        let Some(def) = find_component(&self.components, component) else {
            return (DuplicateVariantOutcome::NotFound, None);
        };
        if find_variant(def, source_variant).is_none() {
            return (DuplicateVariantOutcome::NotFound, None);
        }
        let Some(canonical) = canonical_props(&def.axes, props) else {
            return (DuplicateVariantOutcome::Invalid, None);
        };
        if def
            .variants
            .iter()
            .any(|v| canonical_props(&def.axes, &v.props).as_ref() == Some(&canonical))
        {
            return (DuplicateVariantOutcome::DuplicateCombo, None);
        }
        let backup = self.clone();
        let Some(variant_id) = alloc_id(&mut self.next_id) else {
            *self = backup;
            return (DuplicateVariantOutcome::Refused, None);
        };
        let mut root = match self
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|def| find_variant(def, source_variant))
        {
            Some(source) => source.root.clone(),
            None => {
                *self = backup;
                return (DuplicateVariantOutcome::Refused, None);
            }
        };
        if !fresh_tree_ids(&mut root, &mut self.next_id) {
            *self = backup;
            return (DuplicateVariantOutcome::Refused, None);
        }
        if let Some(def) = self.components.iter_mut().find(|c| c.id == component) {
            def.variants.push(Variant {
                id: variant_id,
                props: canonical,
                root,
            });
        }
        self.finish_variant_transaction(
            backup,
            DuplicateVariantOutcome::Duplicated {
                variant: variant_id,
            },
            DuplicateVariantOutcome::Refused,
        )
    }

    /// Switch a canvas instance to another variant of the same
    /// component (§7.5), with the approximate measurer; the app
    /// relayouts measured afterwards and restores the snapshot
    /// if that refuses, exactly like swap.
    pub fn switch_variant(&mut self, instance_id: u64, variant: u64) -> SwitchVariantOutcome {
        self.switch_variant_with_snapshot(instance_id, variant).0
    }

    /// [`Document::switch_variant`] returning the ONE
    /// transaction snapshot on `Switched`, like
    /// [`Document::swap_component_with_snapshot`]:
    /// `Unchanged`/`MissingCombo`/`Refused` retain no snapshot
    /// and mutate nothing.
    pub fn switch_variant_with_snapshot(
        &mut self,
        instance_id: u64,
        variant: u64,
    ) -> (SwitchVariantOutcome, Option<Document>) {
        self.switch_variant_to(instance_id, variant)
    }

    /// Switch a canvas instance by changing one axis value
    /// (§7.5): the exact resulting combination is resolved
    /// against the existing variants; if none carries it the
    /// change is a `MissingCombo` no-op — never a synthesized
    /// variant, never a nearest match.
    pub fn switch_variant_axis(
        &mut self,
        instance_id: u64,
        axis: &str,
        value: &str,
    ) -> SwitchVariantOutcome {
        self.switch_variant_axis_with_snapshot(instance_id, axis, value)
            .0
    }

    /// [`Document::switch_variant_axis`] returning the ONE
    /// transaction snapshot on `Switched`.
    pub fn switch_variant_axis_with_snapshot(
        &mut self,
        instance_id: u64,
        axis: &str,
        value: &str,
    ) -> (SwitchVariantOutcome, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (SwitchVariantOutcome::Refused, None);
        }
        let Some((component, current)) = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| (inst.component, inst.variant))
        else {
            return (SwitchVariantOutcome::Refused, None);
        };
        let Some(def) = find_component(&self.components, component) else {
            return (SwitchVariantOutcome::Refused, None);
        };
        let axis = axis.trim();
        let Some(axis_def) = def.axes.iter().find(|a| a.name == axis) else {
            return (SwitchVariantOutcome::Refused, None);
        };
        if !axis_def.values.iter().any(|v| v == value) {
            return (SwitchVariantOutcome::Refused, None);
        }
        let Some(current_variant) = find_variant(def, current) else {
            return (SwitchVariantOutcome::Refused, None);
        };
        let Some(mut candidate) = canonical_props(&def.axes, &current_variant.props) else {
            return (SwitchVariantOutcome::Refused, None);
        };
        for (name, entry) in &mut candidate {
            if name == axis {
                if entry == value {
                    return (SwitchVariantOutcome::Unchanged, None);
                }
                *entry = value.to_string();
            }
        }
        let Some(target) = def
            .variants
            .iter()
            .find(|v| canonical_props(&def.axes, &v.props).as_ref() == Some(&candidate))
            .map(|v| v.id)
        else {
            return (SwitchVariantOutcome::MissingCombo, None);
        };
        self.switch_variant_to(instance_id, target)
    }

    /// Shared switch transaction. Override keep/drop is decided
    /// against the target variant before any mutation (§7.5):
    /// a path that resolves there with a value kind valid for
    /// its target is kept untouched, the rest are dropped and
    /// counted. Only this instance's overrides can be affected
    /// — no other owner's path crosses a canvas instance — so
    /// no whole-document revalidation is needed here (contrast
    /// [`Document::remove_variant`], where authored nested
    /// references move under outer overrides). The cache is
    /// NOT cleared before resolve (contrast swap): same-family
    /// keys are correspondence, so cache ids survive by key
    /// identity (§6.3) for nodes both variants share.
    fn switch_variant_to(
        &mut self,
        instance_id: u64,
        variant: u64,
    ) -> (SwitchVariantOutcome, Option<Document>) {
        if self.is_cache_descendant(instance_id) {
            return (SwitchVariantOutcome::Refused, None);
        }
        let Some((component, current)) = self
            .find(instance_id)
            .and_then(|n| n.instance.as_ref())
            .map(|inst| (inst.component, inst.variant))
        else {
            return (SwitchVariantOutcome::Refused, None);
        };
        if current == variant {
            return (SwitchVariantOutcome::Unchanged, None);
        }
        let Some(def) = find_component(&self.components, component) else {
            return (SwitchVariantOutcome::Refused, None);
        };
        if find_variant(def, variant).is_none() {
            return (SwitchVariantOutcome::Refused, None);
        }
        // Borrowed keep flags only: cloning the InstanceRef
        // would copy every stored override payload.
        let keep: Vec<bool> = match self.find(instance_id).and_then(|n| n.instance.as_ref()) {
            Some(inst) => inst
                .overrides
                .iter()
                .map(|ov| {
                    resolve_override(&self.components, component, variant, &ov.path)
                        .map(|(target, _, _)| override_eligible(target, &ov.value))
                        .unwrap_or(false)
                })
                .collect(),
            None => return (SwitchVariantOutcome::Refused, None),
        };
        let dropped = keep.iter().filter(|kept| !**kept).count();
        let backup = self.clone();
        if let Some(node) = self.find_mut(instance_id) {
            if let Some(inst) = &mut node.instance {
                inst.variant = variant;
                let mut index = 0;
                inst.overrides.retain(|_| {
                    let kept = keep[index];
                    index += 1;
                    kept
                });
            }
        }
        self.finish_variant_transaction(
            backup,
            SwitchVariantOutcome::Switched { dropped },
            SwitchVariantOutcome::Refused,
        )
    }

    /// Remove a variant (§9.2): authored instances referencing
    /// it — canvas and inside other masters — are reassigned
    /// to the earliest remaining variant in the same
    /// transaction, overrides filtered per §7.5 through the
    /// §7.4 closure (outer overrides crossing a reassigned
    /// nested instance are revalidated against its new variant
    /// too). Removing the last variant is rejected.
    pub fn remove_variant(&mut self, component: u64, variant: u64) -> RemoveVariantOutcome {
        self.remove_variant_with_snapshot(component, variant).0
    }

    /// [`Document::remove_variant`] returning the ONE
    /// transaction snapshot on `Removed`.
    pub fn remove_variant_with_snapshot(
        &mut self,
        component: u64,
        variant: u64,
    ) -> (RemoveVariantOutcome, Option<Document>) {
        let Some(def) = find_component(&self.components, component) else {
            return (RemoveVariantOutcome::NotFound, None);
        };
        if find_variant(def, variant).is_none() {
            return (RemoveVariantOutcome::NotFound, None);
        }
        if def.variants.len() <= 1 {
            return (RemoveVariantOutcome::LastVariant, None);
        }
        let Some(target) = def.variants.iter().find(|v| v.id != variant).map(|v| v.id) else {
            return (RemoveVariantOutcome::LastVariant, None);
        };
        let was_default = def.default_variant == variant;
        let backup = self.clone();
        // Reassign before removal, skipping the removed tree
        // itself (its nested references die with it, uncounted).
        let mut reassigned = reassign_canvas_variant(&mut self.nodes, component, variant, target);
        for def in &mut self.components {
            for authored in &mut def.variants {
                if def.id == component && authored.id == variant {
                    continue;
                }
                reassigned +=
                    reassign_authored_variant(&mut authored.root, component, variant, target);
            }
        }
        let mut default_variant = target;
        if let Some(def) = self.components.iter_mut().find(|c| c.id == component) {
            def.variants.retain(|v| v.id != variant);
            if was_default {
                def.default_variant = target;
            }
            default_variant = def.default_variant;
        }
        // §7.4 closure: reassigned owners and every outer
        // override crossing them revalidate against the new
        // variant in this same transaction; the pruned count
        // is the surfaced dropped count.
        let dropped = self.revalidate_overrides();
        self.finish_variant_transaction(
            backup,
            RemoveVariantOutcome::Removed {
                reassigned,
                dropped,
                default_variant,
            },
            RemoveVariantOutcome::Refused,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AxisSizing, ComponentDef, History, InstanceRef, LayoutSizing, Override, OverrideValue,
        Variant,
    };

    pub(super) fn authored(
        id: u64,
        kind: NodeKind,
        name: &str,
        w: f32,
        h: f32,
        key: u64,
        offset: Option<Point>,
    ) -> Node {
        let mut n = Node::new(id, kind, name.into(), 0.0, 0.0, w, h);
        n.key = key;
        n.offset = offset;
        if let Some(o) = offset {
            n.x = o.x;
            n.y = o.y;
        }
        n
    }

    pub(super) fn def(
        id: u64,
        name: &str,
        variant: u64,
        root: Node,
        next_key: u64,
    ) -> ComponentDef {
        ComponentDef {
            id,
            name: name.into(),
            axes: Vec::new(),
            variants: vec![Variant {
                id: variant,
                props: Vec::new(),
                root,
            }],
            default_variant: variant,
            next_key,
        }
    }

    pub(super) fn nested_instance(
        id: u64,
        name: &str,
        key: u64,
        offset: Point,
        component: u64,
        variant: u64,
    ) -> Node {
        let mut n = authored(id, NodeKind::Frame, name, 120.0, 40.0, key, Some(offset));
        n.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        n.instance = Some(InstanceRef {
            component,
            variant,
            overrides: Vec::new(),
        });
        n
    }

    /// D -> A -> B -> C -> Text, every boundary node key 2 in its own
    /// family (lineage is identity, §6.2). Two canvas D instances
    /// carry different deep text overrides.
    fn multilevel_doc() -> Document {
        let mut c_root = authored(310, NodeKind::Frame, "C", 120.0, 40.0, 1, None);
        let mut c_text = authored(
            311,
            NodeKind::Text,
            "Label",
            80.0,
            20.0,
            2,
            Some(Point { x: 8.0, y: 8.0 }),
        );
        c_text.text = "C label".into();
        c_text.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        c_root.children = vec![c_text];

        let mut b_root = authored(210, NodeKind::Frame, "B", 160.0, 60.0, 1, None);
        let mut b_text = authored(
            212,
            NodeKind::Text,
            "B label",
            80.0,
            20.0,
            3,
            Some(Point { x: 8.0, y: 32.0 }),
        );
        b_text.text = "B label".into();
        b_root.children = vec![
            nested_instance(211, "C instance", 2, Point { x: 8.0, y: 8.0 }, 300, 301),
            b_text,
        ];

        let mut a_root = authored(110, NodeKind::Frame, "A", 200.0, 80.0, 1, None);
        a_root.children = vec![nested_instance(
            111,
            "B instance",
            2,
            Point { x: 10.0, y: 10.0 },
            200,
            201,
        )];

        let mut d_root = authored(410, NodeKind::Frame, "D", 240.0, 100.0, 1, None);
        d_root.children = vec![nested_instance(
            411,
            "A instance",
            2,
            Point { x: 12.0, y: 12.0 },
            100,
            101,
        )];

        let deep_override = |text: &str| Override {
            path: vec![
                OverrideSegment {
                    key: 2,
                    component: 400,
                },
                OverrideSegment {
                    key: 2,
                    component: 100,
                },
                OverrideSegment {
                    key: 2,
                    component: 200,
                },
                OverrideSegment {
                    key: 2,
                    component: 300,
                },
            ],
            value: OverrideValue::Text(text.into()),
        };
        let canvas_instance = |id: u64, x: f32, text: &str| {
            let mut n = Node::new(
                id,
                NodeKind::Frame,
                "D instance".into(),
                x,
                0.0,
                240.0,
                100.0,
            );
            n.instance = Some(InstanceRef {
                component: 400,
                variant: 401,
                overrides: vec![deep_override(text)],
            });
            n
        };
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![
            def(100, "A", 101, a_root, 3),
            def(200, "B", 201, b_root, 4),
            def(300, "C", 301, c_root, 3),
            def(400, "D", 401, d_root, 3),
        ];
        doc.nodes = vec![
            canvas_instance(1, 0.0, "Deep"),
            canvas_instance(2, 300.0, "Other"),
        ];
        doc.next_id = 1000;
        assert!(doc.resolve(), "multilevel fixture resolves");
        doc
    }

    pub(super) fn cache_texts(doc: &Document, instance: u64) -> Vec<String> {
        fn walk(node: &Node, out: &mut Vec<String>) {
            if node.kind == NodeKind::Text {
                out.push(node.text.clone());
            }
            for child in &node.children {
                walk(child, out);
            }
        }
        let mut out = Vec::new();
        walk(doc.find(instance).unwrap(), &mut out);
        out
    }

    #[test]
    fn rename_component_rules() {
        let mut doc = multilevel_doc();
        let before = doc.clone();
        assert_eq!(
            doc.rename_component(100, "B"),
            RenameComponentOutcome::Collision
        );
        assert_eq!(doc, before, "collision mutates nothing");
        assert_eq!(
            doc.rename_component(100, "  "),
            RenameComponentOutcome::Invalid
        );
        assert_eq!(
            doc.rename_component(999, "X"),
            RenameComponentOutcome::NotFound
        );
        assert_eq!(
            doc.rename_component(100, "A"),
            RenameComponentOutcome::Unchanged
        );
        assert_eq!(doc, before, "no-op mutates nothing");
        assert_eq!(
            doc.rename_component(100, " Alpha "),
            RenameComponentOutcome::Renamed
        );
        assert_eq!(doc.components[0].name, "Alpha");
        // Instance names untouched.
        assert_eq!(doc.find(1).unwrap().name, "D instance");
    }

    #[test]
    fn delete_component_detach_all_multilevel_override_remap() {
        let mut doc = multilevel_doc();
        assert_eq!(doc.component_instance_count(200), 1);
        assert!(cache_texts(&doc, 1).contains(&"Deep".to_string()));
        assert!(cache_texts(&doc, 2).contains(&"Other".to_string()));

        // D5: without detach-all the choice is required, no mutation.
        let before = doc.clone();
        assert_eq!(
            doc.delete_component(200, false),
            DeleteComponentOutcome::NeedsChoice { instances: 1 }
        );
        assert_eq!(doc, before);

        let mut history = History::new();
        history.commit(&doc);
        assert_eq!(
            doc.delete_component(200, true),
            DeleteComponentOutcome::Deleted {
                detached: 1,
                pruned: 0
            }
        );
        assert!(doc.components.iter().all(|c| c.id != 200));
        // A now authors the former B tree: plain frame whose children
        // are the C instance (fresh key 3 in A) and B label (key 4).
        let a_root = &doc.components[0].variants[0].root;
        let detached = &a_root.children[0];
        assert!(detached.instance.is_none());
        assert_eq!(detached.children.len(), 2);
        let c_instance = &detached.children[0];
        assert_eq!(c_instance.instance.as_ref().unwrap().component, 300);
        assert_eq!(c_instance.key, 3, "fresh key from containing family");
        assert_eq!(detached.children[1].key, 4);
        assert_eq!(detached.children[1].text, "B label");
        // Boundary-local rewrite: [a,b,c,t] -> [a,c',t].
        let path = &doc.find(1).unwrap().instance.as_ref().unwrap().overrides[0].path;
        assert_eq!(
            path,
            &vec![
                OverrideSegment {
                    key: 2,
                    component: 400
                },
                OverrideSegment {
                    key: 3,
                    component: 100
                },
                OverrideSegment {
                    key: 2,
                    component: 300
                },
            ]
        );
        // Both instances keep their different values after resolve.
        assert!(cache_texts(&doc, 1).contains(&"Deep".to_string()));
        assert!(cache_texts(&doc, 2).contains(&"Other".to_string()));
        // One undo step restores the exact prior document.
        assert!(history.undo(&mut doc));
        assert_eq!(doc, before);
        assert!(history.redo(&mut doc));
        assert!(doc.components.iter().all(|c| c.id != 200));

        // Deleting C next detaches inside A and rewrites again.
        assert_eq!(
            doc.delete_component(300, true),
            DeleteComponentOutcome::Deleted {
                detached: 1,
                pruned: 0
            }
        );
        assert!(cache_texts(&doc, 1).contains(&"Deep".to_string()));
        assert!(cache_texts(&doc, 2).contains(&"Other".to_string()));
        let path = &doc.find(1).unwrap().instance.as_ref().unwrap().overrides[0].path;
        assert_eq!(path.len(), 2);
        assert_eq!(path[0].component, 400);
        assert_eq!(path[1].component, 100);
        // Round-trips through serialization.
        let json = doc.to_json().unwrap();
        assert_eq!(Document::from_json(&json).unwrap().to_json().unwrap(), json);
    }

    #[test]
    fn detach_hug_non_auto_materializes_extent() {
        // Gemini P2: B instance inside A is Hug with stale authored
        // 120x40; B root is non-auto. Deleting B detach-all must
        // materialize the hugged extent as Fixed, not snap back.
        let mut doc = multilevel_doc();
        assert!(matches!(
            doc.delete_component(200, true),
            DeleteComponentOutcome::Deleted { .. }
        ));
        let a_root = &doc
            .components
            .iter()
            .find(|c| c.id == 100)
            .unwrap()
            .variants[0]
            .root;
        let detached = &a_root.children[0];
        assert!(detached.instance.is_none());
        assert_eq!(detached.sizing.width.mode, SizeMode::Fixed);
        assert_eq!(detached.sizing.height.mode, SizeMode::Fixed);
        // Expanded children extent: C instance hugs its label
        // (8+80 wide), B label 32+20 tall.
        assert_eq!((detached.w, detached.h), (88.0, 52.0));
        // Stable across resolve (no snap to stale 120x40).
        assert!(doc.resolve());
        let a_root = &doc
            .components
            .iter()
            .find(|c| c.id == 100)
            .unwrap()
            .variants[0]
            .root;
        assert_eq!((a_root.children[0].w, a_root.children[0].h), (88.0, 52.0));
    }

    #[test]
    fn delete_unused_and_canvas_detach_preserves_sizing() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
        doc.find_mut(frame).unwrap().name = "Card".into();
        let label = doc
            .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
            .unwrap();
        doc.set_text(label, "Hello");
        let comp = doc.create_component_from_frame(frame).unwrap();
        // Fixed 240px instance of the master (§9.3 proof shape).
        doc.find_mut(frame).unwrap().sizing = LayoutSizing {
            width: AxisSizing::fixed(),
            height: AxisSizing::fixed(),
        };
        doc.find_mut(frame).unwrap().w = 240.0;
        assert!(doc.resolve());
        assert_eq!(doc.find(frame).unwrap().w, 240.0);

        // Needs choice, then detach-all: plain frame, sizing kept,
        // children authored with cleared keys and fresh ids.
        assert_eq!(
            doc.delete_component(comp, false),
            DeleteComponentOutcome::NeedsChoice { instances: 1 }
        );
        let cache_id = doc.find(frame).unwrap().children[0].id;
        assert_eq!(
            doc.delete_component(comp, true),
            DeleteComponentOutcome::Deleted {
                detached: 1,
                pruned: 0
            }
        );
        assert!(doc.components.is_empty());
        let node = doc.find(frame).unwrap();
        assert!(node.instance.is_none());
        assert_eq!(node.w, 240.0);
        assert_eq!(node.children[0].text, "Hello");
        assert_eq!(node.children[0].key, 0);
        assert_ne!(node.children[0].id, cache_id);
        assert!(doc.resolve());
        assert_eq!(doc.find(frame).unwrap().w, 240.0, "still 240 after resolve");

        // Unused component deletes with no detach choice needed.
        let frame2 = doc.create(NodeKind::Frame, 0.0, 200.0, 80.0, 40.0);
        let comp2 = doc.create_component_from_frame(frame2).unwrap();
        doc.remove(frame2);
        assert_eq!(doc.component_instance_count(comp2), 0);
        assert_eq!(
            doc.delete_component(comp2, false),
            DeleteComponentOutcome::Deleted {
                detached: 0,
                pruned: 0
            }
        );
        assert_eq!(
            doc.delete_component(comp2, false),
            DeleteComponentOutcome::NotFound
        );
    }
}

#[cfg(test)]
mod master_tests {
    use super::tests::{authored, cache_texts, def, nested_instance};
    use super::*;
    use crate::{Axis, History, Insets, InstanceRef, Override, OverrideValue};

    /// Freeform Card master (root > icon rect + label text) with one
    /// canvas instance. Returns (doc, component, variant, instance,
    /// root_id, icon_id, label_id).
    fn card_doc() -> (Document, u64, u64, u64, u64, u64, u64) {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
        doc.find_mut(frame).unwrap().name = "Card".into();
        let _icon = doc
            .create_child(frame, NodeKind::Rectangle, 112.0, 92.0, 16.0, 16.0)
            .unwrap();
        let label = doc
            .create_child(frame, NodeKind::Text, 136.0, 92.0, 80.0, 20.0)
            .unwrap();
        doc.set_text(label, "Hello");
        let comp = doc.create_component_from_frame(frame).unwrap();
        let variant = doc.components[0].default_variant;
        let root = doc.components[0].variants[0].root.clone();
        let icon_id = root.children[0].id;
        let label_id = root.children[1].id;
        (doc, comp, variant, frame, root.id, icon_id, label_id)
    }

    #[test]
    fn master_edit_updates_instances_one_transaction() {
        let (mut doc, comp, variant, inst, root, _icon, label) = card_doc();
        let mut history = History::new();

        // Text edit re-expands the instance in the same transaction.
        history.commit(&doc);
        assert_eq!(
            doc.master_set_text(comp, variant, label, "World"),
            MasterEditOutcome::Changed { pruned: 0 }
        );
        assert_eq!(doc.find(inst).unwrap().children[1].text, "World");
        assert!(history.undo(&mut doc));
        assert_eq!(doc.find(inst).unwrap().children[1].text, "Hello");
        assert!(history.redo(&mut doc));

        // Unchanged and refused edits mutate nothing (incl. allocators).
        let before = doc.clone();
        assert_eq!(
            doc.master_set_text(comp, variant, label, "World"),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(doc, before);
        assert_eq!(
            doc.master_set_fill(
                comp,
                variant,
                label,
                doc.master_node(comp, variant, label).unwrap().fill
            ),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(
            doc.master_set_rect_axis(comp, variant, root, RectAxis::X, 10.0),
            MasterEditOutcome::Refused,
            "root origin is fixed"
        );
        assert_eq!(
            doc.master_set_rect_axis(comp, variant, root, RectAxis::X, 0.0),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(doc, before);

        // Root fill projects to the instance; root width resizes it
        // only through sizing intent (instance here is Fixed-size
        // freeform root, so cache children follow offsets).
        assert!(doc
            .master_set_fill(comp, variant, root, Color::rgb(1, 2, 3))
            .is_changed());
        assert_eq!(doc.find(inst).unwrap().fill, Color::rgb(1, 2, 3));

        // Add a child: fresh key/id, appears in the instance cache.
        let next_key_before = doc.components[0].next_key;
        let (outcome, created) = doc.master_add_child(
            comp,
            variant,
            root,
            NodeKind::Ellipse,
            120.0,
            8.0,
            12.0,
            12.0,
        );
        assert!(outcome.is_changed());
        let created = created.unwrap();
        let node = doc.master_node(comp, variant, created).unwrap();
        assert_eq!(node.key, next_key_before);
        assert_eq!(doc.components[0].next_key, next_key_before + 1);
        assert_eq!(doc.find(inst).unwrap().children.len(), 3);
        // Adding inside a leaf is refused with no mutation.
        let before = doc.clone();
        let (outcome, created) = doc.master_add_child(
            comp,
            variant,
            label,
            NodeKind::Rectangle,
            0.0,
            0.0,
            8.0,
            8.0,
        );
        assert_eq!(outcome, MasterEditOutcome::Refused);
        assert_eq!(created, None);
        assert_eq!(doc, before);

        // Deleting the label prunes overrides targeting it (§7.4).
        let label_key = doc.master_node(comp, variant, label).unwrap().key;
        doc.find_mut(inst)
            .unwrap()
            .instance
            .as_mut()
            .unwrap()
            .overrides = vec![Override {
            path: vec![OverrideSegment {
                key: label_key,
                component: comp,
            }],
            value: OverrideValue::Text("Override".into()),
        }];
        assert!(doc.resolve());
        assert_eq!(doc.find(inst).unwrap().children[1].text, "Override");
        assert_eq!(
            doc.master_delete_nodes(comp, variant, &[label]),
            MasterEditOutcome::Changed { pruned: 1 }
        );
        assert!(doc
            .find(inst)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .overrides
            .is_empty());
        // Root itself never deletes; empty root is reachable instead.
        assert_eq!(
            doc.master_delete_nodes(comp, variant, &[root]),
            MasterEditOutcome::Unchanged
        );
    }

    #[test]
    fn master_move_resize_layout_sizing() {
        let (mut doc, comp, variant, inst, root, icon, _label) = card_doc();
        // Freeform move by absolute offset.
        assert!(doc
            .master_move_node_to(comp, variant, icon, Point { x: 20.0, y: 16.0 })
            .is_changed());
        assert_eq!(doc.find(inst).unwrap().children[0].x, 120.0);
        assert_eq!(
            doc.master_move_node_to(comp, variant, icon, Point { x: 20.0, y: 16.0 }),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(
            doc.master_move_node_to(comp, variant, root, Point { x: 1.0, y: 1.0 }),
            MasterEditOutcome::Refused
        );

        // Enable auto-layout: children become managed, move refused,
        // instance reflows.
        let layout = AutoLayout {
            axis: Axis::Horizontal,
            gap: 8.0,
            padding: Insets::uniform(12.0),
            ..Default::default()
        };
        assert!(doc
            .master_set_layout(comp, variant, root, Some(layout))
            .is_changed());
        assert_eq!(
            doc.master_move_node_to(comp, variant, icon, Point { x: 0.0, y: 0.0 }),
            MasterEditOutcome::Refused,
            "managed child position is layout-owned"
        );
        assert_eq!(doc.find(inst).unwrap().children[0].x, 112.0);
        // Hug root sizing is offered; instance inserted afterwards hugs.
        assert!(doc
            .master_set_sizing(comp, variant, root, true, SizeMode::Hug)
            .is_changed());
        let second = doc.insert_instance(comp, 400.0, 80.0).unwrap();
        assert_eq!(doc.find(second).unwrap().sizing.width.mode, SizeMode::Hug);

        // Disable layout preserves geometry as offsets.
        let icon_x_before = doc.find(inst).unwrap().children[0].x;
        assert!(doc
            .master_set_layout(comp, variant, root, None)
            .is_changed());
        assert_eq!(doc.find(inst).unwrap().children[0].x, icon_x_before);
        assert!(doc
            .master_node(comp, variant, icon)
            .unwrap()
            .offset
            .is_some());
    }

    #[test]
    fn master_preview_is_editor_local() {
        let (mut doc, comp, variant, _inst, root, _icon, _label) = card_doc();
        let before = doc.clone();
        let preview = doc.master_preview(comp, variant).unwrap();
        assert_eq!(doc, before, "preview mutates nothing");
        assert_eq!((preview.root.x, preview.root.y), (0.0, 0.0));
        assert_eq!(preview.root.id, root);
        assert!(preview.instance_ids.is_empty());
        assert_eq!(preview.root.children[1].text, "Hello");
        // Works at allocator exhaustion, consumes no next_id.
        doc.next_id = u64::MAX;
        let preview = doc.master_preview(comp, variant).unwrap();
        assert_eq!(preview.root.children.len(), 2);
        assert_eq!(doc.next_id, u64::MAX);
        assert_eq!(doc.master_preview(999, variant).map(|_| ()), None);
    }

    #[test]
    fn master_duplicate_zorder_reparent_align() {
        let (mut doc, comp, variant, inst, root, icon, label) = card_doc();
        let (outcome, clone) = doc.master_duplicate_node(comp, variant, icon);
        assert!(outcome.is_changed());
        let clone = clone.unwrap();
        let clone_node = doc.master_node(comp, variant, clone).unwrap();
        let icon_node = doc.master_node(comp, variant, icon).unwrap();
        assert_ne!(clone_node.key, icon_node.key, "fresh template key");
        assert_eq!(
            clone_node.offset.unwrap().x,
            icon_node.offset.unwrap().x + 16.0
        );
        assert_eq!(doc.find(inst).unwrap().children.len(), 3);

        // Z-order: send clone to back of the master tree.
        assert!(doc
            .master_z_order(comp, variant, &[clone], ZOrder::SendToBack)
            .is_changed());
        assert_eq!(doc.components[0].variants[0].root.children[0].id, clone);
        assert_eq!(
            doc.master_z_order(comp, variant, &[clone], ZOrder::SendToBack),
            MasterEditOutcome::Unchanged
        );

        // Align icon+label left edges in the master.
        assert!(doc
            .master_align(comp, variant, &[icon, label], Align::Left)
            .is_changed());
        let preview = doc.master_preview(comp, variant).unwrap();
        let rect_of = |id: u64| {
            preview
                .root
                .children
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.x)
                .unwrap()
        };
        assert_eq!(rect_of(icon), rect_of(label));

        // Reparent label into a new master frame, then back to root.
        let (_, frame) =
            doc.master_add_child(comp, variant, root, NodeKind::Frame, 8.0, 24.0, 120.0, 20.0);
        let frame = frame.unwrap();
        assert!(doc
            .master_reparent_node(comp, variant, label, Some(frame))
            .is_changed());
        assert!(doc
            .master_reparent_node(comp, variant, label, None)
            .is_changed());
        // Into itself / root move refused.
        assert_eq!(
            doc.master_reparent_node(comp, variant, frame, Some(frame)),
            MasterEditOutcome::Refused
        );
        assert_eq!(
            doc.master_reparent_node(comp, variant, root, Some(frame)),
            MasterEditOutcome::Refused
        );
    }

    #[test]
    fn delete_component_after_insert_and_rename() {
        let (mut doc, comp, _variant, _inst, _root, _icon, _label) = card_doc();
        assert!(doc.insert_instance(comp, 400.0, 300.0).is_some());
        assert_eq!(
            doc.rename_component(comp, "Panel"),
            RenameComponentOutcome::Renamed
        );
        assert_eq!(
            doc.delete_component(comp, true),
            DeleteComponentOutcome::Deleted {
                detached: 2,
                pruned: 0
            }
        );
        assert!(doc.components.is_empty());
    }

    #[test]
    fn master_noop_resize_and_reparent_record_no_change() {
        // Gemini pre-push P2 regressions: zero-delta resize and
        // reparenting the last child into its own auto-layout frame
        // are Unchanged with zero mutation (no spurious undo step).
        let (mut doc, comp, variant, _inst, root, icon, label) = card_doc();
        let root_node = doc.master_node(comp, variant, root).unwrap();
        let before = doc.clone();
        assert_eq!(
            doc.master_resize_node(
                comp,
                variant,
                root,
                (0.0, 0.0, root_node.w, root_node.h),
                (0.0, 0.0, root_node.w, root_node.h),
                None,
                root_node.sizing,
            ),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(doc, before, "zero-delta resize mutates nothing");

        let layout = AutoLayout {
            axis: Axis::Horizontal,
            gap: 8.0,
            padding: Insets::uniform(12.0),
            ..Default::default()
        };
        assert!(doc
            .master_set_layout(comp, variant, root, Some(layout))
            .is_changed());
        // Label is the last child: reparent into the same auto frame
        // would pop and re-append at the same index.
        let before = doc.clone();
        assert_eq!(
            doc.master_reparent_node(comp, variant, label, Some(root)),
            MasterEditOutcome::Unchanged
        );
        assert_eq!(doc, before);
        // Icon is not last: same-frame reparent moves it to the end.
        assert!(doc
            .master_reparent_node(comp, variant, icon, Some(root))
            .is_changed());
        let children = &doc.components[0].variants[0].root.children;
        assert_eq!(children.last().map(|c| c.id), Some(icon));
    }

    #[test]
    fn master_batch_reparent_snapshot_and_measurer() {
        // Dot PR31 P2s: batch moves capture rects once (sibling
        // removal cannot reflow later siblings), solved with the
        // caller's measurer (paint geometry, not Approx).
        // Fixture: freeform root, auto-layout stack (icon + Hug
        // label), fixed freeform destination frame.
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 200.0);
        let stack = doc
            .create_child(frame, NodeKind::Frame, 0.0, 0.0, 300.0, 40.0)
            .unwrap();
        let icon_c = doc
            .create_child(stack, NodeKind::Rectangle, 12.0, 12.0, 16.0, 16.0)
            .unwrap();
        let label_c = doc
            .create_child(stack, NodeKind::Text, 36.0, 12.0, 80.0, 20.0)
            .unwrap();
        doc.set_text(label_c, "Hello");
        doc.find_mut(label_c).unwrap().sizing.width.mode = SizeMode::Hug;
        let _dest_c = doc
            .create_child(frame, NodeKind::Frame, 0.0, 100.0, 200.0, 40.0)
            .unwrap();
        let comp = doc.create_component_from_frame(frame).unwrap();
        let variant = doc.components[0].default_variant;
        let root = doc.components[0].variants[0].root.clone();
        let stack_id = root.children[0].id;
        let icon = root.children[0].children[0].id;
        let label = root.children[0].children[1].id;
        let dest = root.children[1].id;
        let _ = (icon_c, label_c);

        let layout = AutoLayout {
            axis: Axis::Horizontal,
            gap: 8.0,
            padding: Insets::uniform(12.0),
            ..Default::default()
        };
        assert!(doc
            .master_set_layout(comp, variant, stack_id, Some(layout))
            .is_changed());

        let wide = |text: &str, fs: f32| (text.chars().count() as f32 * 20.0, fs * 2.0);
        let rect_of = |doc: &Document, id: u64| {
            let preview = doc.master_preview_with(comp, variant, &wide).unwrap();
            fn find(node: &Node, id: u64) -> Option<Rect> {
                if node.id == id {
                    return Some((node.x, node.y, node.w, node.h));
                }
                node.children.iter().find_map(|c| find(c, id))
            }
            find(&preview.root, id).unwrap()
        };
        let icon_before = rect_of(&doc, icon);
        let label_before = rect_of(&doc, label);
        // Wide measurer: label is 100 wide (Approx would differ).
        assert_eq!(label_before.2, 100.0);
        assert_eq!(icon_before, (12.0, 12.0, 16.0, 16.0));
        assert_eq!(label_before.0, 36.0);

        let mut history = History::new();
        history.commit(&doc);
        let (outcome, moved) = doc.master_reparent_nodes_with(
            comp,
            variant,
            &[(icon, Some(dest)), (label, Some(dest))],
            &wide,
        );
        assert!(outcome.is_changed());
        assert_eq!(moved, 2);
        // Exact original positions preserved for BOTH siblings
        // (second sibling not shifted by first removal reflow).
        assert_eq!(rect_of(&doc, icon), icon_before);
        assert_eq!(rect_of(&doc, label), label_before);
        // One transaction: one undo restores both siblings.
        assert!(history.undo(&mut doc));
        assert_eq!(rect_of(&doc, icon), icon_before);
        assert_eq!(
            doc.components[0].variants[0].root.children[0]
                .children
                .len(),
            2,
            "icon+label back in stack"
        );
    }
    /// PR32 fixture: Button (auto root > Icon rect, Label text,
    /// Stack auto frame > Dot rect), Card (freeform root > Title
    /// text), Outer (freeform root > nested Button instance).
    /// Canvas instances: 1 = Button, 2 = Card, 3 = Outer.
    fn override_doc() -> Document {
        use crate::{Axis, Insets};
        let auto = |gap: f32, pad: f32| AutoLayout {
            axis: Axis::Horizontal,
            gap,
            padding: Insets::uniform(pad),
            ..Default::default()
        };
        let mut button_root = authored(110, NodeKind::Frame, "Button", 160.0, 48.0, 1, None);
        button_root.layout = Some(auto(8.0, 12.0));
        button_root.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        let icon = authored(111, NodeKind::Rectangle, "Icon", 16.0, 16.0, 2, None);
        let mut label = authored(112, NodeKind::Text, "Label", 60.0, 20.0, 3, None);
        label.text = "Button".into();
        label.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        let mut stack = authored(113, NodeKind::Frame, "Stack", 40.0, 24.0, 4, None);
        stack.layout = Some(auto(4.0, 2.0));
        stack.children = vec![authored(114, NodeKind::Rectangle, "Dot", 8.0, 8.0, 5, None)];
        button_root.children = vec![icon, label, stack];

        let mut card_root = authored(210, NodeKind::Frame, "Card", 200.0, 120.0, 1, None);
        let mut title = authored(
            211,
            NodeKind::Text,
            "Title",
            80.0,
            20.0,
            2,
            Some(Point { x: 16.0, y: 16.0 }),
        );
        title.text = "Card title".into();
        title.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        card_root.children = vec![title];

        let mut outer_root = authored(310, NodeKind::Frame, "Outer", 220.0, 90.0, 1, None);
        outer_root.children = vec![nested_instance(
            311,
            "Button instance",
            2,
            Point { x: 12.0, y: 12.0 },
            100,
            101,
        )];

        let canvas_instance = |id: u64, name: &str, x: f32, w: f32, h: f32, comp: u64, var: u64| {
            let mut n = Node::new(id, NodeKind::Frame, name.into(), x, 0.0, w, h);
            n.instance = Some(InstanceRef {
                component: comp,
                variant: var,
                overrides: Vec::new(),
            });
            n
        };
        let mut button = canvas_instance(1, "Button instance", 0.0, 160.0, 48.0, 100, 101);
        button.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![
            def(100, "Button", 101, button_root, 6),
            def(200, "Card", 201, card_root, 3),
            def(300, "Outer", 301, outer_root, 3),
        ];
        doc.nodes = vec![
            button,
            canvas_instance(2, "Card instance", 300.0, 200.0, 120.0, 200, 201),
            canvas_instance(3, "Outer instance", 600.0, 220.0, 90.0, 300, 301),
        ];
        doc.next_id = 1000;
        assert!(doc.resolve(), "override fixture resolves");
        doc
    }

    fn seg(component: u64, key: u64) -> OverrideSegment {
        OverrideSegment { key, component }
    }

    fn label_cache(doc: &Document, instance: u64) -> Node {
        doc.find(instance).unwrap().children[1].clone()
    }

    #[test]
    fn measured_detach_non_auto_hug_exact_rects_before_after_undo() {
        // Dot PR32 P2: detach must bake with the caller's
        // measurer, not the approximate one. Card (instance 2)
        // is a non-auto root whose Hug title sits at offset
        // (16, 16); with a measurer at 1em/char + 1.5em line
        // height (approximate: 0.6em/char + 1.2em), the
        // 15-char override paints 240x24 and the Hug instance
        // extent is 256x40. The approximate bake froze
        // 160x35.2 as Fixed, so the painted child overflowed
        // the detached root on the next measured relayout.
        let measurer =
            |text: &str, font_size: f32| (text.chars().count() as f32 * font_size, font_size * 1.5);
        let rect = |node: &Node| (node.x, node.y, node.w, node.h);
        let mut doc = override_doc();
        doc.find_mut(2).unwrap().sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        assert_eq!(
            doc.set_override_with(
                2,
                &[seg(200, 2)],
                OverrideValue::Text("Detach measured".into()),
                &measurer,
            ),
            SetOverrideOutcome::Set
        );
        assert!(doc.resolve_with(&measurer));
        let root_before = rect(doc.find(2).unwrap());
        let child_before = rect(&doc.find(2).unwrap().children[0]);
        assert_eq!(root_before, (300.0, 0.0, 256.0, 40.0), "measured extent");
        assert_eq!(child_before, (316.0, 16.0, 240.0, 24.0), "measured title");

        let (detached, snapshot) = doc.detach_instance_with_snapshot(2, &measurer);
        assert!(detached, "measured detach commits");
        let snapshot = snapshot.expect("one transaction snapshot for history");
        assert_eq!(rect(snapshot.find(2).unwrap()), root_before);
        assert_eq!(
            rect(&snapshot.find(2).unwrap().children[0]),
            child_before,
            "snapshot is the exact pre-detach document"
        );
        assert!(!doc.is_instance(2), "plain frame after detach");
        let root = doc.find(2).unwrap();
        assert_eq!(rect(root), root_before, "root rect frozen as painted");
        assert_eq!(
            root.sizing.width.mode,
            SizeMode::Fixed,
            "non-auto Hug axis materializes Fixed"
        );
        assert_eq!(root.sizing.height.mode, SizeMode::Fixed);
        assert_eq!(rect(&root.children[0]), child_before, "child rect baked");
        assert_eq!(root.children[0].text, "Detach measured");
        // The render-path measured resolve must not move
        // anything: committed bounds are the painted bounds.
        assert!(doc.resolve_with(&measurer));
        assert_eq!(rect(doc.find(2).unwrap()), root_before);
        assert_eq!(rect(&doc.find(2).unwrap().children[0]), child_before);

        // Undo through the snapshot restores the instance at
        // the exact measured rects; redo re-detaches identically.
        let mut history = History::new();
        history.push_snapshot(snapshot);
        assert!(history.undo(&mut doc));
        assert!(doc.is_instance(2), "undo restores the instance");
        assert!(doc.resolve_with(&measurer));
        assert_eq!(rect(doc.find(2).unwrap()), root_before, "undo root rect");
        assert_eq!(
            rect(&doc.find(2).unwrap().children[0]),
            child_before,
            "undo child rect"
        );
        assert!(history.redo(&mut doc));
        assert!(!doc.is_instance(2), "redo detaches again");
        assert!(doc.resolve_with(&measurer));
        assert_eq!(rect(doc.find(2).unwrap()), root_before, "redo root rect");
        assert_eq!(
            rect(&doc.find(2).unwrap().children[0]),
            child_before,
            "redo child rect"
        );
    }

    #[test]
    fn detach_id_reservation_counts_authoring_boundary_only() {
        // Dot PR32 P3: Outer (instance 3) expands to one nested
        // Button instance whose cache holds 4 more nodes.
        // Authoring the detach hands out ONE fresh id (the
        // nested instance; its cache ids are kept), so with
        // exactly one allocatable id left detach must succeed.
        // Counting the nested cache descendants reserved 5 and
        // refused at this boundary.
        let mut doc = override_doc();
        let nested_cache_ids: Vec<u64> = {
            fn collect(node: &Node, out: &mut Vec<u64>) {
                for child in &node.children {
                    out.push(child.id);
                    collect(child, out);
                }
            }
            let mut out = Vec::new();
            collect(&doc.find(3).unwrap().children[0], &mut out);
            out
        };
        assert_eq!(nested_cache_ids.len(), 4, "nested cache descendants");
        doc.next_id = u64::MAX - 1;
        assert!(doc.detach_instance(3), "one authored id fits exactly");
        let nested = &doc.find(3).unwrap().children[0];
        assert_eq!(nested.id, u64::MAX - 1, "the single reserved id");
        assert!(nested.instance.is_some(), "nested instance stays linked");
        let kept: Vec<u64> = {
            fn collect(node: &Node, out: &mut Vec<u64>) {
                for child in &node.children {
                    out.push(child.id);
                    collect(child, out);
                }
            }
            let mut out = Vec::new();
            collect(nested, &mut out);
            out
        };
        assert_eq!(kept, nested_cache_ids, "nested cache ids untouched");
        assert_eq!(doc.next_id, u64::MAX, "allocator exactly exhausted");

        // One id short of the authored count still refuses
        // with no mutation at all.
        let mut doc = override_doc();
        doc.next_id = u64::MAX;
        let before = doc.clone();
        assert!(!doc.detach_instance(3), "no allocatable id refuses");
        assert_eq!(doc, before, "refused detach mutates nothing");
    }

    #[test]
    fn set_replace_reset_override_lifecycle() {
        let mut doc = override_doc();
        let label_path = vec![seg(100, 3)];
        assert_eq!(label_cache(&doc, 1).text, "Button");

        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text("Save".into())),
            SetOverrideOutcome::Set
        );
        assert_eq!(label_cache(&doc, 1).text, "Save");
        // Same value again: unchanged, no duplicate entry.
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text("Save".into())),
            SetOverrideOutcome::Unchanged
        );
        // Replace same (path, kind); a second kind coexists.
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text("Send".into())),
            SetOverrideOutcome::Set
        );
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::FontSize(20.0)),
            SetOverrideOutcome::Set
        );
        assert_eq!(
            doc.set_override(1, &[seg(100, 2)], OverrideValue::Fill(Color::rgb(1, 2, 3))),
            SetOverrideOutcome::Set
        );
        let inst = doc.find(1).unwrap().instance.as_ref().unwrap();
        assert_eq!(inst.overrides.len(), 3, "one entry per (path, kind)");
        assert_eq!(label_cache(&doc, 1).text, "Send");
        assert_eq!(label_cache(&doc, 1).font_size, 20.0);
        assert_eq!(doc.find(1).unwrap().children[0].fill, Color::rgb(1, 2, 3));
        assert_eq!(
            doc.override_value(1, &label_path, OverrideKind::Text),
            Some(OverrideValue::Text("Send".into()))
        );
        // The other Button (nested in Outer) is untouched.
        assert!(cache_texts(&doc, 3).contains(&"Button".to_string()));

        // Reset one kind: text returns to master, font size stays.
        assert!(doc.reset_override(1, &label_path, OverrideKind::Text));
        assert_eq!(label_cache(&doc, 1).text, "Button");
        assert_eq!(label_cache(&doc, 1).font_size, 20.0);
        assert!(!doc.reset_override(1, &label_path, OverrideKind::Text));
        // Empty text is a valid override (§9).
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text(String::new())),
            SetOverrideOutcome::Set
        );
        assert_eq!(label_cache(&doc, 1).text, "");
    }

    #[test]
    fn override_equal_to_master_pins_against_master_edit() {
        // §7.2: equal-to-master is stored, not dropped — it pins.
        let mut doc = override_doc();
        let label_path = vec![seg(100, 3)];
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text("Button".into())),
            SetOverrideOutcome::Set
        );
        assert_eq!(
            doc.find(1)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .overrides
                .len(),
            1
        );
        let outcome = doc.master_set_text(100, 101, 112, "Renamed master");
        assert_eq!(outcome, MasterEditOutcome::Changed { pruned: 0 });
        assert_eq!(label_cache(&doc, 1).text, "Button", "pin holds");
        assert!(doc.reset_override(1, &label_path, OverrideKind::Text));
        assert_eq!(label_cache(&doc, 1).text, "Renamed master");
    }

    #[test]
    fn master_edit_preserves_override() {
        let mut doc = override_doc();
        assert_eq!(
            doc.set_override(1, &[seg(100, 3)], OverrideValue::Text("Mine".into())),
            SetOverrideOutcome::Set
        );
        let outcome = doc.master_set_text(100, 101, 112, "New master");
        assert_eq!(outcome, MasterEditOutcome::Changed { pruned: 0 });
        assert_eq!(label_cache(&doc, 1).text, "Mine", "override survives");
        assert!(
            cache_texts(&doc, 3).contains(&"New master".to_string()),
            "non-overridden instance follows master"
        );
    }

    #[test]
    fn set_override_invalid_target_rolls_back() {
        let mut doc = override_doc();
        let before = doc.clone();
        let cases: Vec<(u64, Vec<OverrideSegment>, OverrideValue)> = vec![
            // Text/FontSize on a rectangle (§7.1).
            (1, vec![seg(100, 2)], OverrideValue::Text("x".into())),
            (1, vec![seg(100, 2)], OverrideValue::FontSize(12.0)),
            // Layout on a text node / on a frame without auto-layout.
            (
                1,
                vec![seg(100, 3)],
                OverrideValue::Layout(AutoLayout::default()),
            ),
            // Root is never an endpoint (§6.2/§7.3).
            (
                1,
                vec![seg(100, 1)],
                OverrideValue::Fill(Color::rgb(0, 0, 0)),
            ),
            // Instance node itself is never an endpoint.
            (
                3,
                vec![seg(300, 2)],
                OverrideValue::Fill(Color::rgb(0, 0, 0)),
            ),
            // Wrong family lineage: key 3 exists in Button, not Card.
            (1, vec![seg(200, 3)], OverrideValue::Text("x".into())),
            // Unknown key, empty path, out-of-domain values.
            (1, vec![seg(100, 99)], OverrideValue::Text("x".into())),
            (1, Vec::new(), OverrideValue::Text("x".into())),
            (1, vec![seg(100, 3)], OverrideValue::FontSize(0.0)),
            (1, vec![seg(100, 3)], OverrideValue::FontSize(f32::NAN)),
            // Oversized text payload (§6.2 1 MiB cap).
            (
                1,
                vec![seg(100, 3)],
                OverrideValue::Text("x".repeat(1024 * 1024 + 1)),
            ),
            // Not an instance / unknown id.
            (999, vec![seg(100, 3)], OverrideValue::Text("x".into())),
        ];
        for (instance, path, value) in cases {
            assert_eq!(
                doc.set_override(instance, &path, value),
                SetOverrideOutcome::Refused,
                "path {path:?} on {instance} must refuse"
            );
            assert_eq!(doc, before, "refusal mutates nothing");
        }
        // Cache descendant as owner is refused too.
        let cache_label = label_cache(&doc, 1).id;
        assert_eq!(
            doc.set_override(cache_label, &[seg(100, 3)], OverrideValue::Text("x".into())),
            SetOverrideOutcome::Refused
        );
        assert_eq!(doc, before);
    }

    #[test]
    fn nested_override_path_from_cache_and_set() {
        let mut doc = override_doc();
        // Outer > nested Button cache > Label cache.
        let nested_label = doc.find(3).unwrap().children[0].children[1].clone();
        let (owner, path) = doc.cache_override_path(nested_label.id).unwrap();
        assert_eq!(owner, 3, "outermost authored instance owns it");
        assert_eq!(path, vec![seg(300, 2), seg(100, 3)]);
        // Direct descendant path is a single segment.
        let direct = label_cache(&doc, 1);
        assert_eq!(
            doc.cache_override_path(direct.id),
            Some((1, vec![seg(100, 3)]))
        );
        // Instance node itself / plain canvas node: no owner path.
        assert_eq!(doc.cache_override_path(1), None);

        assert_eq!(
            doc.set_override(owner, &path, OverrideValue::Text("Nested!".into())),
            SetOverrideOutcome::Set
        );
        assert!(cache_texts(&doc, 3).contains(&"Nested!".to_string()));
        assert_eq!(label_cache(&doc, 1).text, "Button", "sibling unaffected");
        // Borrowed presence predicate (Sol PR32): exact
        // (owner, path, kind) only.
        assert!(doc.has_override(owner, &path, OverrideKind::Text));
        assert!(!doc.has_override(owner, &path, OverrideKind::Fill));
        assert!(!doc.has_override(1, &path, OverrideKind::Text));
        assert!(!doc.has_override(999, &path, OverrideKind::Text));
        // Stored on the outer canvas instance only; the authored
        // nested instance inside Outer's master is never mutated.
        let authored_nested = &doc.components[2].variants[0].root.children[0];
        assert!(authored_nested
            .instance
            .as_ref()
            .unwrap()
            .overrides
            .is_empty());
        assert!(doc.reset_override(owner, &path, OverrideKind::Text));
        assert!(cache_texts(&doc, 3).contains(&"Button".to_string()));
        assert!(!doc.has_override(owner, &path, OverrideKind::Text));
    }

    #[test]
    fn cache_override_path_prefix_work_bounded_after_large_subtree() {
        // Sol PR32: a nested instance with 60,000 flat cache
        // children sits BEFORE a second instance; resolving the
        // second instance's text child (what every Properties
        // override-marker check does) walks the earlier subtree
        // but must not clone the nonempty prefix per visited
        // leaf — neither instance has overrides, so no marker
        // work may scale with the earlier cache. Prefix work
        // counts boundary pushes + the returned-path copy; the
        // old per-node clone would count ~60,000 here.
        let rect = |id: u64, key: u64| {
            authored(
                id,
                NodeKind::Rectangle,
                "c",
                1.0,
                1.0,
                key,
                Some(Point { x: 0.0, y: 0.0 }),
            )
        };
        let instance = |id: u64, key: u64, component: u64, variant: u64| {
            let mut n = authored(id, NodeKind::Frame, "instance", 100.0, 100.0, key, None);
            n.instance = Some(InstanceRef {
                component,
                variant,
                overrides: Vec::new(),
            });
            n
        };
        let mut nested = instance(2, 2, 100, 101);
        nested.children = (0..60_000u64).map(|i| rect(10_000 + i, i + 2)).collect();
        let mut first = instance(1, 0, 300, 301);
        first.children = vec![nested];
        let mut second = instance(3, 0, 100, 101);
        let mut label = authored(
            4,
            NodeKind::Text,
            "Label",
            80.0,
            20.0,
            3,
            Some(Point { x: 8.0, y: 8.0 }),
        );
        label.text = "Second".into();
        second.children = vec![label];
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.nodes = vec![first, second];
        doc.next_id = 100_000;

        // Selected after the large subtree: the shared prefix
        // was pushed once entering the nested instance, popped
        // leaving it, and the returned path is the only copy —
        // owner/path are the SECOND instance's, unpolluted by
        // the first subtree's boundary segment.
        let mut work = 0;
        let mut visited = 0;
        assert_eq!(
            doc.cache_override_path_counted(4, &mut work, &mut visited),
            Some((3, vec![seg(100, 3)]))
        );
        assert!(
            work <= 4,
            "prefix work {work} must stay O(depth), not clone \
             the prefix for each of 60,000 earlier cache leaves"
        );

        // Selected as the LAST of the 60,000 flat children:
        // same bound, with the nested boundary segment kept.
        let mut work = 0;
        let mut visited = 0;
        assert_eq!(
            doc.cache_override_path_counted(69_999, &mut work, &mut visited),
            Some((1, vec![seg(300, 2), seg(100, 60_001)]))
        );
        assert!(
            work <= 4,
            "prefix work {work} must stay O(depth) inside the \
             large flat cache too"
        );
    }

    #[test]
    fn cache_override_path_found_authored_stops_before_large_cache() {
        // Sol PR32: a plain node placed BEFORE an instance with
        // 60,000 cache children — at top level, inside the first
        // plain frame, and the instance root itself — is a
        // definitive "found authored, no owner" answer. The walk
        // must stop there instead of treating it as "not found"
        // and scanning the unrelated cache on every Properties
        // render. The visited counter is what detects that scan;
        // prefix work stayed 0 either way.
        let rect = |id: u64, key: u64| {
            authored(
                id,
                NodeKind::Rectangle,
                "c",
                1.0,
                1.0,
                key,
                Some(Point { x: 0.0, y: 0.0 }),
            )
        };
        let mut frame = authored(2, NodeKind::Frame, "plain", 100.0, 100.0, 0, None);
        frame.children = vec![rect(3, 0)];
        let mut instance = authored(4, NodeKind::Frame, "instance", 100.0, 100.0, 0, None);
        instance.instance = Some(InstanceRef {
            component: 100,
            variant: 101,
            overrides: Vec::new(),
        });
        instance.children = (0..60_000u64).map(|i| rect(10_000 + i, i + 2)).collect();
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.nodes = vec![rect(1, 0), frame, instance];
        doc.next_id = 100_000;
        let total = 4 + 60_000;

        for (id, want_visited) in [(1, 1), (3, 3), (4, 4)] {
            let (mut work, mut visited) = (0, 0);
            assert_eq!(
                doc.cache_override_path_counted(id, &mut work, &mut visited),
                None,
                "authored node {id} has no owner path"
            );
            assert_eq!(
                visited, want_visited,
                "found authored {id} must stop the walk, not scan the 60,000-child cache after it"
            );
            assert_eq!(work, 0);
        }

        // Not found is the only case that examines everything —
        // and the counter proves it would catch the scan above.
        let (mut work, mut visited) = (0, 0);
        assert_eq!(
            doc.cache_override_path_counted(999_999, &mut work, &mut visited),
            None
        );
        assert_eq!(visited, total);

        // A cache node after the authored siblings still resolves
        // to its owner/path (found-cache is unaffected).
        let (mut work, mut visited) = (0, 0);
        assert_eq!(
            doc.cache_override_path_counted(69_999, &mut work, &mut visited),
            Some((4, vec![seg(100, 60_001)]))
        );
        assert_eq!(visited, total);
    }

    #[test]
    fn reset_all_and_swap_drops_overrides() {
        let mut doc = override_doc();
        assert_eq!(
            doc.set_override(1, &[seg(100, 3)], OverrideValue::Text("Save".into())),
            SetOverrideOutcome::Set
        );
        assert_eq!(
            doc.set_override(1, &[seg(100, 2)], OverrideValue::Fill(Color::rgb(9, 9, 9))),
            SetOverrideOutcome::Set
        );
        assert_eq!(doc.reset_all_overrides(1), 2);
        assert_eq!(doc.reset_all_overrides(1), 0, "already pure master");
        assert_eq!(label_cache(&doc, 1).text, "Button");

        assert_eq!(
            doc.set_override(1, &[seg(100, 3)], OverrideValue::Text("Save".into())),
            SetOverrideOutcome::Set
        );
        // Swap to Card: overrides drop, cache is Card's, sizing
        // follows the insert rule for the freeform root (Fixed).
        // The transaction hands back its ONE snapshot (Sol
        // PR32): the exact pre-swap document, so the app
        // records history without cloning a second time.
        let before_swap = doc.clone();
        let (outcome, snapshot) = doc.swap_component_with_snapshot(1, 200);
        assert_eq!(outcome, SwapComponentOutcome::Swapped { dropped: 1 });
        assert_eq!(snapshot.as_ref(), Some(&before_swap), "pre-swap snapshot");
        let node = doc.find(1).unwrap();
        let inst = node.instance.as_ref().unwrap();
        assert_eq!((inst.component, inst.variant), (200, 201));
        assert!(inst.overrides.is_empty());
        assert_eq!(node.children[0].text, "Card title");
        assert_eq!((node.w, node.h), (200.0, 120.0));
        assert_eq!(node.sizing.width.mode, SizeMode::Fixed);
        assert_eq!(node.name, "Button instance", "instance name is intent");
        let (outcome, snapshot) = doc.swap_component_with_snapshot(1, 200);
        assert_eq!(outcome, SwapComponentOutcome::Unchanged);
        assert!(snapshot.is_none(), "unchanged swap retains no snapshot");
        let before = doc.clone();
        let (outcome, snapshot) = doc.swap_component_with_snapshot(1, 999);
        assert_eq!(outcome, SwapComponentOutcome::Refused);
        assert!(snapshot.is_none(), "refused swap consumed its snapshot");
        assert_eq!(doc, before, "refused swap mutates nothing");
        // Swap back: no overrides resurrect.
        assert_eq!(
            doc.swap_component(1, 100),
            SwapComponentOutcome::Swapped { dropped: 0 }
        );
        assert_eq!(label_cache(&doc, 1).text, "Button");
    }

    #[test]
    fn override_targets_lists_eligible_descendants() {
        let doc = override_doc();
        let targets = doc.override_targets(1);
        let names: Vec<&str> = targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Icon", "Label", "Stack", "Dot"]);
        let label = &targets[1];
        assert_eq!(label.path, vec![seg(100, 3)]);
        assert_eq!(label.depth, 1);
        // Master values are lazy (Sol PR32): fetched per target,
        // only when asked — never projected into the enumeration.
        let master = doc.override_target_master(1, &label.path).unwrap();
        assert_eq!(master.text, "Button");
        assert!(
            doc.override_target_master(1, &targets[2].path)
                .unwrap()
                .layout
                .is_some(),
            "Stack is Layout-eligible"
        );
        assert!(doc
            .override_target_master(1, &targets[0].path)
            .unwrap()
            .layout
            .is_none());
        // Lazy fetch refuses what enumeration would not list:
        // unknown owner, cache-descendant owner, stale path.
        assert!(doc.override_target_master(999, &label.path).is_none());
        assert!(doc
            .override_target_master(label.cache_id, &label.path)
            .is_none());
        assert!(doc.override_target_master(1, &[seg(100, 999)]).is_none());
        // Nested descendants carry the boundary path; the nested
        // instance node itself is not a target.
        let outer = doc.override_targets(3);
        assert_eq!(outer.len(), 4);
        assert_eq!(outer[1].path, vec![seg(300, 2), seg(100, 3)]);
        assert_eq!(outer[1].depth, 2);
        // Non-instance and cache ids list nothing.
        assert!(doc.override_targets(999).is_empty());
        assert!(doc.override_targets(label.cache_id).is_empty());
        // Limited enumeration (Sol PR32 pagination) is an exact
        // prefix of the full list, so a page + has-more probe
        // never reorders or skips targets.
        assert_eq!(doc.override_targets_limited(1, 0), []);
        assert_eq!(doc.override_targets_limited(1, 2), targets[..2]);
        assert_eq!(doc.override_targets_limited(1, 99), targets.clone());
        assert_eq!(doc.override_target_name(1, &label.path), Some("Label"));
        assert_eq!(doc.override_target_name(1, &[seg(100, 999)]), None);
        assert_eq!(doc.override_target_name(999, &label.path), None);
        // Ranged enumeration (Sol PR32 bounded page window) is
        // an exact slice of the full list at any offset, so
        // Prev/Next renders one page without retaining earlier
        // pages; past-the-end and zero-limit windows are empty.
        assert_eq!(doc.override_targets_range(1, 1, 2), targets[1..3]);
        assert_eq!(doc.override_targets_range(1, 3, 99), targets[3..]);
        assert!(doc.override_targets_range(1, 4, 50).is_empty());
        assert!(doc.override_targets_range(1, 2, 0).is_empty());
        assert_eq!(doc.override_targets_range(3, 1, 2), outer[1..3]);
        // Total-on-exhaustion (Sol PR32): a short or empty
        // window reports the exact total it already counted
        // (the pager clamps a shrink-stranded page from it);
        // a full window reports none, never counting the
        // whole instance to fill one page.
        assert_eq!(
            doc.override_targets_range_with_total(1, 3, 99),
            (targets[3..].to_vec(), Some(4))
        );
        assert_eq!(
            doc.override_targets_range_with_total(1, 4, 50),
            (Vec::new(), Some(4)),
            "past-the-end window knows the total it counted past"
        );
        assert_eq!(
            doc.override_targets_range_with_total(1, 0, 2),
            (targets[..2].to_vec(), None),
            "full window stops early, total unknown"
        );
        assert_eq!(
            doc.override_targets_range_with_total(999, 0, 50),
            (Vec::new(), Some(0))
        );
        assert_eq!(
            doc.override_targets_range_with_total(1, 2, 0),
            (Vec::new(), None),
            "zero limit enumerates nothing, total unknown"
        );
        // Batched names (Sol PR32): one shared traversal per
        // family/depth, results in input order, semantics
        // identical to the single-path lookup — nested lineage
        // resolves, while stale keys, wrong-family segments,
        // root/instance endpoints and empty paths do not.
        let nested = [seg(300, 2), seg(100, 3)];
        assert_eq!(
            doc.override_target_names(
                3,
                &[
                    &nested,
                    &[seg(300, 999)],
                    &[seg(100, 3)],
                    &[seg(300, 2)],
                    &[],
                    &nested,
                ],
            ),
            [Some("Label"), None, None, None, None, Some("Label")]
        );
        assert_eq!(
            doc.override_target_names(1, &[&label.path, &[seg(100, 1)]]),
            [Some("Label"), None],
            "root key is never an endpoint"
        );
        assert_eq!(
            doc.override_target_names(999, &[&label.path]),
            [None],
            "unknown owner resolves nothing"
        );
        assert_eq!(
            doc.override_target_names(label.cache_id, &[&label.path]),
            [None],
            "cache-descendant owner resolves nothing"
        );
        assert!(doc.override_target_names(1, &[]).is_empty());
    }

    #[test]
    fn override_targets_bounded_lookup_skips_stale_cache() {
        // Sol PR32 P2: enumeration resolves master values through
        // a per-variant bounded lookup; stale-cache semantics
        // must stay identical to per-path resolve_override.
        // Unknown key on a plain cache frame: endpoint skipped,
        // its plain descendant (own single-segment path) remains.
        let mut doc = override_doc();
        doc.nodes[0].children[2].key = 999;
        let names: Vec<String> = doc
            .override_targets(1)
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(names, ["Icon", "Label", "Dot"]);
        // Root key / instance-authored key are never endpoints.
        let mut doc = override_doc();
        doc.nodes[0].children[0].key = 1;
        let names: Vec<String> = doc
            .override_targets(1)
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert_eq!(names, ["Label", "Stack", "Dot"]);
        // Boundary whose cache ref disagrees with the authored
        // nested ref: whole nested subtree is stale, skipped.
        let mut doc = override_doc();
        doc.nodes[2].children[0]
            .instance
            .as_mut()
            .unwrap()
            .component = 200;
        assert!(doc.override_targets(3).is_empty());
        // Boundary key unknown in the outer master: also skipped,
        // while the sibling canvas instance still enumerates
        // through the shared lookup.
        let mut doc = override_doc();
        doc.nodes[2].children[0].key = 999;
        assert!(doc.override_targets(3).is_empty());
        let targets = doc.override_targets(1);
        assert_eq!(targets.len(), 4);
        assert_eq!(
            doc.override_target_master(1, &targets[1].path)
                .unwrap()
                .text,
            "Button"
        );
        assert!(doc
            .override_target_master(1, &targets[2].path)
            .unwrap()
            .layout
            .is_some());
    }

    #[test]
    fn override_targets_first_page_work_bounded_near_cap() {
        // Sol PR32: the 51-target fetch limit must bound the
        // WORK, not just the output — rendering page one of an
        // instance of the 60,001-node flat master (the cap
        // test's Big) must not index all 60,001 authored nodes,
        // on the first render or any later one. Work counts
        // authored nodes SCHEDULED plus visited, so a cursor
        // that queues all 60,000 children before returning the
        // first target fails here even if it pops only ~51.
        let rect = |id: u64, key: u64| {
            authored(
                id,
                NodeKind::Rectangle,
                "c",
                1.0,
                1.0,
                key,
                Some(Point { x: 0.0, y: 0.0 }),
            )
        };
        let mut big_root = authored(310, NodeKind::Frame, "Big", 100.0, 100.0, 1, None);
        big_root.children = (0..60_000u64).map(|i| rect(10_000 + i, i + 2)).collect();
        let mut instance = Node::new(
            1,
            NodeKind::Frame,
            "Big instance".into(),
            0.0,
            0.0,
            100.0,
            100.0,
        );
        instance.instance = Some(InstanceRef {
            component: 300,
            variant: 301,
            overrides: Vec::new(),
        });
        // Expanded cache in authored order, as resolve leaves it.
        instance.children = (0..60_000u64).map(|i| rect(100_000 + i, i + 2)).collect();
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![def(300, "Big", 301, big_root, 60_002)];
        doc.nodes = vec![instance];
        doc.next_id = 200_000;

        for render in 0..2 {
            let mut work = 0;
            let (page, seen) = doc.override_targets_range_counted(1, 0, 51, &mut work);
            assert_eq!(seen, 51, "full window counts only offset + limit");
            assert_eq!(page.len(), 51, "page + has-more probe");
            assert_eq!(page[0].path, vec![seg(300, 2)]);
            assert_eq!(page[50].path, vec![seg(300, 52)]);
            // Root + 51 children, each scheduled once and
            // visited once = 104; scheduling all 60,000
            // siblings up front would count ~60,000 here.
            assert!(
                work <= 110,
                "render {render}: first page did {work} authored \
                 schedule+visit work, must stay page-bounded, not \
                 queue/index a 60,001-node master"
            );
        }
        // A later page's work scales with offset + page (the
        // targets counted past), still never the whole master
        // for an early page.
        let mut work = 0;
        let (page, seen) = doc.override_targets_range_counted(1, 50, 51, &mut work);
        assert_eq!(seen, 101, "full window counts only offset + limit");
        assert_eq!(page.len(), 51);
        assert_eq!(page[0].path, vec![seg(300, 52)]);
        assert!(
            work <= 220,
            "second page did {work} authored schedule+visit work, \
             must stay offset+page bounded"
        );

        // Repeated LAST page through a retained index (Sol
        // PR32): the first deep fetch necessarily advances the
        // authored cursor across the master once, but repeated
        // renders of the same page at the same authored
        // revision reuse the memoized keys — zero new authored
        // schedule+visit work to display the final 50 rows,
        // instead of rebuilding a ~60,000-key index per render.
        let mut index = OverrideTargetIndex::new();
        let mut work = 0;
        let (page, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, 59_950, 51, &mut work);
        assert_eq!(seen, 60_000, "last page exhausts the targets");
        assert_eq!(page.len(), 50, "final page rows");
        assert_eq!(page[0].path, vec![seg(300, 59_952)]);
        assert_eq!(page[49].path, vec![seg(300, 60_001)]);
        assert!(
            work > 100_000,
            "first last-page fetch advances the cursor once: {work}"
        );
        let built = index.authored_work();
        assert_eq!(built, work);
        // Cache visits (Sol PR32): the first last-page fetch
        // examined the owner plus every cache entry it
        // counted past — that is the cost a repeated render
        // must NOT pay again. `authored_work == 0` alone
        // could not prove it: memoized lookups still walked
        // ~60,000 cache entries per render before the
        // retained window.
        let visits = index.cache_visits();
        assert_eq!(visits, 60_001, "owner search + full cache walk once");
        for render in 0..3 {
            let mut work = 0;
            let (again, seen) =
                doc.override_targets_range_counted_indexed(&mut index, 1, 59_950, 51, &mut work);
            assert_eq!(seen, 60_000);
            assert_eq!(again, page, "render {render}: same last page");
            assert_eq!(
                work, 0,
                "render {render}: repeated last page reuses the \
                 retained index, no authored re-traversal"
            );
            assert_eq!(index.authored_work(), built, "no rebuild work");
            assert_eq!(
                index.cache_visits(),
                visits,
                "render {render}: retained window served with \
                 zero cache visits, not an offset recount"
            );
        }
        // Earlier pages reuse the same retained cursor too.
        // A NEW window still walks the cache up to its end
        // (owner + 51 entries), then is retained itself.
        let mut work = 0;
        let (first, _) =
            doc.override_targets_range_counted_indexed(&mut index, 1, 0, 51, &mut work);
        assert_eq!(first.len(), 51);
        assert_eq!(work, 0, "first page after last page is memoized");
        assert_eq!(index.cache_visits(), visits + 52);
        let mut work = 0;
        let (first_again, _) =
            doc.override_targets_range_counted_indexed(&mut index, 1, 0, 51, &mut work);
        assert_eq!(first_again, first);
        assert_eq!(
            index.cache_visits(),
            visits + 52,
            "repeated first page is visit-free too"
        );

        // A registry mutation takes a fresh authored revision
        // and the retained index rebuilds instead of serving
        // the previous state.
        assert_eq!(
            doc.rename_component(300, "Bih"),
            RenameComponentOutcome::Renamed
        );
        let mut work = 0;
        let (page, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, 59_950, 51, &mut work);
        assert_eq!((page.len(), seen), (50, 60_000));
        assert!(work > 100_000, "revision change rebuilds the index: {work}");
        assert_eq!(
            index.cache_visits(),
            60_001,
            "revision change dropped the retained window: \
             the cache was walked again (counter reset by clear)"
        );
    }

    #[test]
    fn direct_deserialize_gets_fresh_revision_index_not_aliased() {
        // Sol PR32: `Document::from_json` took a fresh authored
        // stamp, but DIRECT Serde deserialization left the
        // skipped field at `0` — two deserialized documents
        // with the same owner/family/variant ids aliased one
        // retained index, whose consumed cursor then served
        // stale (empty) targets for the second document.
        let build = |child_key: u64| {
            let mut root = authored(110, NodeKind::Frame, "Box", 100.0, 100.0, 1, None);
            root.children = vec![authored(
                111,
                NodeKind::Rectangle,
                "leaf",
                8.0,
                8.0,
                child_key,
                Some(Point { x: 2.0, y: 2.0 }),
            )];
            let mut instance = Node::new(
                1,
                NodeKind::Frame,
                "Box instance".into(),
                0.0,
                0.0,
                100.0,
                100.0,
            );
            instance.instance = Some(InstanceRef {
                component: 100,
                variant: 101,
                overrides: Vec::new(),
            });
            instance.children = vec![authored(
                500,
                NodeKind::Rectangle,
                "leaf",
                8.0,
                8.0,
                child_key,
                Some(Point { x: 2.0, y: 2.0 }),
            )];
            let mut doc = Document::new();
            doc.schema_version = 2;
            doc.components = vec![def(100, "Box", 101, root, 4)];
            doc.nodes = vec![instance];
            doc.next_id = 1000;
            serde_json::to_string(&doc).unwrap()
        };
        // Same owner (1), family (100), variant (101); only the
        // master/cache child key differs: 2 vs 3.
        let first: Document = serde_json::from_str(&build(2)).unwrap();
        let second: Document = serde_json::from_str(&build(3)).unwrap();
        assert_ne!(first.authored_revision(), 0, "fresh stamp, never 0");
        assert_ne!(
            first.authored_revision(),
            second.authored_revision(),
            "direct deserializations never share a stamp"
        );

        // Reuse ONE retained index across both documents: the
        // second fetch must rebuild and find key 3, not serve
        // the first document's consumed cursor/window.
        let mut index = OverrideTargetIndex::new();
        let mut work = 0;
        let (page, seen) =
            first.override_targets_range_counted_indexed(&mut index, 1, 0, 51, &mut work);
        assert_eq!(seen, 1);
        assert_eq!(page[0].path, vec![seg(100, 2)]);
        let mut work = 0;
        let (page, seen) =
            second.override_targets_range_counted_indexed(&mut index, 1, 0, 51, &mut work);
        assert_eq!(seen, 1, "second document's target is found");
        assert_eq!(
            page[0].path,
            vec![seg(100, 3)],
            "not the stale key-2 window"
        );
        assert!(work > 0, "revision change rebuilt the index");
    }

    #[test]
    fn retained_window_invalidated_by_swap_detach_and_remove() {
        // Sol PR32: a retained window is keyed by authored
        // revision, so every API mutation that changes what
        // an owner expands to — swap, detach, remove — takes
        // a fresh stamp. Without that, swapping away and back
        // would serve the pre-swap cache ids.
        let mut doc = override_doc();
        let mut index = OverrideTargetIndex::new();
        let fetch = |doc: &Document, index: &mut OverrideTargetIndex| {
            let mut work = 0;
            doc.override_targets_range_counted_indexed(index, 1, 0, 51, &mut work)
                .0
        };
        let button = fetch(&doc, &mut index);
        assert_eq!(button.len(), 4);
        let visits = index.cache_visits();
        assert_eq!(fetch(&doc, &mut index), button);
        assert_eq!(index.cache_visits(), visits, "repeat is visit-free");

        // Swap to Card: same owner/offset/limit, new rows.
        assert_eq!(
            doc.swap_component(1, 200),
            SwapComponentOutcome::Swapped { dropped: 0 }
        );
        let card = fetch(&doc, &mut index);
        assert_eq!(card.len(), 1, "Card window, not retained Button rows");
        assert_eq!(card[0].name, "Title");

        // Swap back: Button rows again, but with the NEW cache
        // ids from re-expansion, never the retained pre-swap ids.
        assert_eq!(
            doc.swap_component(1, 100),
            SwapComponentOutcome::Swapped { dropped: 0 }
        );
        let button_again = fetch(&doc, &mut index);
        assert_eq!(button_again.len(), 4);
        assert_ne!(
            button_again.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            button.iter().map(|t| t.cache_id).collect::<Vec<_>>(),
            "re-expanded cache ids, not the stale retained window"
        );

        // Stale/unmaterialized cache (Sol PR32): an empty
        // window retained before resolve must not serve after
        // resolve materializes the cache with fresh ids.
        let mut stale = override_doc();
        stale.nodes[0].children.clear();
        stale.invalidate_authored_revision();
        let mut stale_index = OverrideTargetIndex::new();
        assert!(fetch(&stale, &mut stale_index).is_empty());
        assert!(stale.resolve(), "stale cache materializes");
        assert_eq!(
            fetch(&stale, &mut stale_index).len(),
            4,
            "resolve identity change invalidated the empty window"
        );
        // Idempotent resolve keeps the stamp: repeats hit.
        let visits = stale_index.cache_visits();
        assert!(stale.resolve());
        assert_eq!(fetch(&stale, &mut stale_index).len(), 4);
        assert_eq!(
            stale_index.cache_visits(),
            visits,
            "idempotent resolve: visit-free"
        );

        // Detach: the owner is no longer an instance.
        assert!(doc.detach_instance(1));
        assert!(
            fetch(&doc, &mut index).is_empty(),
            "detached owner has no targets"
        );

        // Remove: a retained window for another owner must not
        // resurrect it after removal.
        let card_owner = fetch(&doc, &mut index);
        assert!(card_owner.is_empty(), "owner 1 stays detached");
        let mut work = 0;
        let (outer, _) =
            doc.override_targets_range_counted_indexed(&mut index, 3, 0, 51, &mut work);
        assert!(!outer.is_empty());
        assert!(doc.remove(3).is_some());
        let mut work = 0;
        let (gone, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 3, 0, 51, &mut work);
        assert!(
            gone.is_empty() && seen == 0,
            "removed owner serves no window"
        );
    }

    #[test]
    fn override_targets_wide_family_registry_work_linear() {
        // Sol PR32: a deep-page fetch on one owner nesting
        // N=2,000 instances of DISTINCT tiny families must not
        // rescan the registry per family. The old
        // `.position()`-per-family lookup did ~N^2/2 = 2,000,000
        // family-id comparisons here (uncounted); the retained
        // position map builds in one pass per authored
        // revision and each family resolves with one probe.
        // Work counts registry building/probing too, so the
        // exact linear total below fails if either the scan
        // returns or its work stops being counted:
        //   positions build: (N+1) defs + (N+1) variants
        //   position probes: N tiny families + the owner
        //   authored advance: owner root + N nested children,
        //     each scheduled+visited, plus N tiny roots and
        //     N tiny leaves, each scheduled+visited
        //   total = (2N+2) + (N+1) + (2N+2) + 4N = 9N+5.
        const N: u64 = 2_000;
        const OWNER: u64 = 900_000;
        const OWNER_VARIANT: u64 = 900_001;
        let tiny_family = |i: u64| 10_000 + i;
        let tiny_variant = |i: u64| 20_000 + i;

        let mut components: Vec<ComponentDef> = Vec::new();
        for i in 0..N {
            let mut root = authored(
                300_000 + 2 * i,
                NodeKind::Frame,
                "Tiny",
                40.0,
                20.0,
                1,
                None,
            );
            root.children = vec![authored(
                300_001 + 2 * i,
                NodeKind::Rectangle,
                "leaf",
                8.0,
                8.0,
                2,
                Some(Point { x: 2.0, y: 2.0 }),
            )];
            components.push(def(
                tiny_family(i),
                &format!("Tiny{i}"),
                tiny_variant(i),
                root,
                3,
            ));
        }
        // Owner last in the registry: its own position is the
        // farthest scan the old lookup would have paid.
        let mut owner_root = authored(400_000, NodeKind::Frame, "Wide", 400.0, 400.0, 1, None);
        owner_root.children = (0..N)
            .map(|i| {
                nested_instance(
                    500_000 + i,
                    "Tiny instance",
                    i + 2,
                    Point { x: 0.0, y: 0.0 },
                    tiny_family(i),
                    tiny_variant(i),
                )
            })
            .collect();
        components.push(def(OWNER, "Wide", OWNER_VARIANT, owner_root, N + 2));

        // Expanded cache in authored order, as resolve leaves
        // it: one nested instance per tiny family, each with
        // its single plain leaf as the only target.
        let mut instance = Node::new(
            1,
            NodeKind::Frame,
            "Wide instance".into(),
            0.0,
            0.0,
            400.0,
            400.0,
        );
        instance.instance = Some(InstanceRef {
            component: OWNER,
            variant: OWNER_VARIANT,
            overrides: Vec::new(),
        });
        instance.children = (0..N)
            .map(|i| {
                let mut nested = nested_instance(
                    600_000 + i,
                    "Tiny instance",
                    i + 2,
                    Point { x: 0.0, y: 0.0 },
                    tiny_family(i),
                    tiny_variant(i),
                );
                let mut leaf = Node::new(
                    700_000 + i,
                    NodeKind::Rectangle,
                    "leaf".into(),
                    2.0,
                    2.0,
                    8.0,
                    8.0,
                );
                leaf.key = 2;
                nested.children = vec![leaf];
                nested
            })
            .collect();
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = components;
        doc.nodes = vec![instance];
        doc.next_id = 1_000_000;

        let offset = (N - 50) as usize;
        let mut index = OverrideTargetIndex::new();
        let mut work = 0;
        let (page, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, offset, 51, &mut work);
        assert_eq!(seen, N as usize, "deep page exhausts the targets");
        assert_eq!(page.len(), 50, "final page rows");
        assert_eq!(
            page[0].path,
            vec![seg(OWNER, N - 48), seg(tiny_family(N - 50), 2)]
        );
        assert_eq!(
            page[49].path,
            vec![seg(OWNER, N + 1), seg(tiny_family(N - 1), 2)]
        );
        assert_eq!(
            work,
            9 * N as usize + 5,
            "wide-family deep page work is linear (registry \
             positions built once + one probe per family), not \
             a per-family registry rescan"
        );
        assert_eq!(index.authored_work(), work);

        // Repeated fetch at the same revision: fully memoized.
        let mut work = 0;
        let (again, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, offset, 51, &mut work);
        assert_eq!((again.len(), seen), (50, N as usize));
        assert_eq!(work, 0, "repeated deep page reuses the index");

        // Owner switch drops the family lookups but keeps the
        // revision-keyed position map: refetching pays the
        // authored advance and probes again, never the
        // registry pass.
        index.clear_families();
        let mut work = 0;
        let (again, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, offset, 51, &mut work);
        assert_eq!((again.len(), seen), (50, N as usize));
        assert_eq!(
            work,
            7 * N as usize + 3,
            "position map survives clear_families: no registry \
             rebuild after an owner switch"
        );

        // A registry mutation takes a fresh revision (the
        // near-cap test covers rename doing so) and the
        // position map rebuilds with everything else.
        doc.invalidate_authored_revision();
        let mut work = 0;
        let (again, seen) =
            doc.override_targets_range_counted_indexed(&mut index, 1, offset, 51, &mut work);
        assert_eq!((again.len(), seen), (50, N as usize));
        assert_eq!(
            work,
            9 * N as usize + 5,
            "revision change rebuilds registry positions too"
        );

        // Duplicate family id: first registry match wins, as
        // `.position()` did — the duplicate definition's
        // variant stays unreachable through the position map.
        let mut dup_root = authored(950_000, NodeKind::Frame, "Dup", 40.0, 20.0, 1, None);
        dup_root.children = vec![authored(
            950_001,
            NodeKind::Rectangle,
            "dup leaf",
            8.0,
            8.0,
            2,
            Some(Point { x: 2.0, y: 2.0 }),
        )];
        doc.components
            .push(def(tiny_family(0), "Dup", 999_999, dup_root, 3));
        doc.invalidate_authored_revision();
        let mut fresh = OverrideTargetIndex::new();
        let mut work = 0;
        assert!(
            fresh
                .lookup(
                    &doc.components,
                    tiny_family(0),
                    tiny_variant(0),
                    2,
                    &mut work
                )
                .is_some(),
            "first definition of a duplicated family resolves"
        );
        assert!(
            fresh
                .lookup(&doc.components, tiny_family(0), 999_999, 2, &mut work)
                .is_none(),
            "duplicate definition's variant is unreachable"
        );
    }

    #[test]
    fn override_targets_projection_does_not_amplify_master_text() {
        // Sol PR32 (-8): 64 nested instances of one component
        // under a selected owner, 1 MiB authored master label,
        // short nested text overrides. The Properties projection
        // must stay lightweight — bounded by target metadata,
        // never 64 MiB of cloned master text it does not display
        // — while the lazy fetch still returns the full master
        // value for the one target asked about.
        let mut doc = override_doc();
        let big = "x".repeat(1024 * 1024);
        // Button master label (component 100, root children[1]).
        doc.components[0].variants[0].root.children[1].text = big.clone();
        // Outer master (component 300): 63 more nested Button
        // instances beside the fixture's one (key 2).
        let outer_root = &mut doc.components[2].variants[0].root;
        for i in 0..63u64 {
            outer_root.children.push(nested_instance(
                320 + i,
                "Button instance",
                10 + i,
                Point {
                    x: 12.0,
                    y: 12.0 + i as f32,
                },
                100,
                101,
            ));
        }
        doc.components[2].next_key = 100;
        // Short override per nested label, stored on the canvas
        // Outer instance (id 3) before expansion.
        let keys: Vec<u64> = std::iter::once(2).chain(10..73).collect();
        let outer = doc.nodes[2].instance.as_mut().unwrap();
        for key in &keys {
            outer.overrides.push(Override {
                path: vec![seg(300, *key), seg(100, 3)],
                value: OverrideValue::Text("hi".into()),
            });
        }
        assert!(doc.resolve(), "amplification fixture resolves");

        let targets = doc.override_targets(3);
        let labels: Vec<&OverrideTarget> = targets.iter().filter(|t| t.name == "Label").collect();
        assert_eq!(labels.len(), 64, "one label target per nested instance");
        // Whole projection is metadata-sized: names + paths for
        // every target together are orders of magnitude below
        // ONE master text, let alone 64 copies of it.
        let projected: usize = targets
            .iter()
            .map(|t| t.name.len() + t.path.len() * std::mem::size_of::<OverrideSegment>())
            .sum();
        assert!(
            projected < 64 * 1024,
            "projection {projected} bytes must not scale with master text"
        );
        // Cache labels show the short override, not the master.
        assert_eq!(doc.find(labels[0].cache_id).unwrap().text, "hi");
        // Lazy fetch: full master value, one target at a time.
        let master = doc.override_target_master(3, &labels[0].path).unwrap();
        assert_eq!(master.text, big);
        let master = doc.override_target_master(3, &labels[63].path).unwrap();
        assert_eq!(master.text.len(), 1024 * 1024);
    }

    #[test]
    fn override_survives_save_load() {
        let mut doc = override_doc();
        let layout = AutoLayout {
            gap: 20.0,
            ..Default::default()
        };
        for (path, value) in [
            (vec![seg(100, 3)], OverrideValue::Text("Persisted".into())),
            (vec![seg(100, 3)], OverrideValue::FontSize(22.0)),
            (vec![seg(100, 2)], OverrideValue::Fill(Color::rgb(3, 4, 5))),
            (vec![seg(100, 4)], OverrideValue::Layout(layout)),
        ] {
            assert_eq!(doc.set_override(1, &path, value), SetOverrideOutcome::Set);
        }
        let json = doc.to_json().unwrap();
        let mut loaded = Document::from_json(&json).unwrap();
        assert!(loaded.resolve());
        let expected = doc
            .find(1)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .overrides
            .clone();
        let actual = loaded
            .find(1)
            .unwrap()
            .instance
            .as_ref()
            .unwrap()
            .overrides
            .clone();
        assert_eq!(actual, expected, "overrides round-trip exactly");
        assert_eq!(label_cache(&loaded, 1).text, "Persisted");
        assert_eq!(label_cache(&loaded, 1).font_size, 22.0);
        // Layout override applied to the Stack cache node.
        let stack = &loaded.find(1).unwrap().children[2];
        assert_eq!(stack.layout.map(|l| l.gap), Some(20.0));
    }

    #[test]
    fn override_edits_resolve_with_caller_measurer() {
        // Sol PR32: set/reset/reset-all commit measured bounds in
        // the same transaction, not the approximate measurer's.
        // Wide measurer: 20pt per char (Approx: 9.6pt at 16px), so
        // the Hug label width proves which measurer resolved.
        let mut doc = override_doc();
        let wide = |text: &str, fs: f32| (text.chars().count() as f32 * 20.0, fs * 2.0);
        let label_path = vec![seg(100, 3)];

        assert_eq!(
            doc.set_override_with(
                1,
                &label_path,
                OverrideValue::Text("Save changes".into()),
                &wide,
            ),
            SetOverrideOutcome::Set
        );
        assert_eq!(label_cache(&doc, 1).w, 240.0, "12 chars measured wide");
        assert!(
            doc.find(1).unwrap().w > 300.0,
            "auto-layout instance hugs the measured label, w={}",
            doc.find(1).unwrap().w
        );

        // Reset returns to the master text, still measured wide.
        assert!(doc.reset_override_with(1, &label_path, OverrideKind::Text, &wide));
        assert_eq!(label_cache(&doc, 1).text, "Button");
        assert_eq!(label_cache(&doc, 1).w, 120.0, "6 chars measured wide");

        // Reset-all likewise.
        assert_eq!(
            doc.set_override_with(
                1,
                &label_path,
                OverrideValue::Text("Save changes".into()),
                &wide,
            ),
            SetOverrideOutcome::Set
        );
        assert_eq!(label_cache(&doc, 1).w, 240.0);
        assert_eq!(doc.reset_all_overrides_with(1, &wide), 1);
        assert_eq!(label_cache(&doc, 1).w, 120.0);
    }

    #[test]
    fn override_commit_returns_one_transaction_snapshot() {
        // Sol PR32: the rollback clone is the history snapshot.
        // Set/reset/reset-all hand back the exact pre-edit
        // document; Unchanged/Refused/no-op return None, so the
        // app never clones the expanded document a second time
        // before the aggregate caps refuse an edit.
        let mut doc = override_doc();
        let label_path = vec![seg(100, 3)];

        let before = doc.clone();
        let (outcome, snapshot) = doc.set_override_with_snapshot(
            1,
            &label_path,
            OverrideValue::Text("Save".into()),
            &ApproxTextMeasurer,
        );
        assert_eq!(outcome, SetOverrideOutcome::Set);
        assert_eq!(snapshot.as_ref(), Some(&before), "pre-edit snapshot");
        assert_eq!(label_cache(&doc, 1).text, "Save");

        // Unchanged: no snapshot retained.
        let (outcome, snapshot) = doc.set_override_with_snapshot(
            1,
            &label_path,
            OverrideValue::Text("Save".into()),
            &ApproxTextMeasurer,
        );
        assert_eq!(outcome, SetOverrideOutcome::Unchanged);
        assert!(snapshot.is_none());

        // Refused (unknown path): snapshot consumed as rollback,
        // document exactly as before, nothing handed back.
        let before = doc.clone();
        let (outcome, snapshot) = doc.set_override_with_snapshot(
            1,
            &[seg(100, 999)],
            OverrideValue::Text("Nope".into()),
            &ApproxTextMeasurer,
        );
        assert_eq!(outcome, SetOverrideOutcome::Refused);
        assert!(snapshot.is_none());
        assert_eq!(doc, before);

        // Reset: snapshot is the with-override state.
        let before = doc.clone();
        let (reset, snapshot) = doc.reset_override_with_snapshot(
            1,
            &label_path,
            OverrideKind::Text,
            &ApproxTextMeasurer,
        );
        assert!(reset);
        assert_eq!(snapshot.as_ref(), Some(&before));
        assert_eq!(label_cache(&doc, 1).text, "Button");

        // Reset of a missing override and reset-all with none:
        // no snapshot, no clone.
        let (reset, snapshot) = doc.reset_override_with_snapshot(
            1,
            &label_path,
            OverrideKind::Text,
            &ApproxTextMeasurer,
        );
        assert!(!reset && snapshot.is_none());
        let (dropped, snapshot) = doc.reset_all_overrides_with_snapshot(1, &ApproxTextMeasurer);
        assert_eq!(dropped, 0);
        assert!(snapshot.is_none());

        // Reset-all with overrides: one snapshot for the batch.
        assert_eq!(
            doc.set_override(1, &label_path, OverrideValue::Text("Save".into())),
            SetOverrideOutcome::Set
        );
        let before = doc.clone();
        let (dropped, snapshot) = doc.reset_all_overrides_with_snapshot(1, &ApproxTextMeasurer);
        assert_eq!(dropped, 1);
        assert_eq!(snapshot.as_ref(), Some(&before));
    }

    #[test]
    fn set_override_serialized_cap_rolls_back_exactly() {
        // Sol PR32: aggregate-cap rollback after a valid tentative
        // mutation, not a pre-mutation rejection. The document is
        // valid and 1,851,528 bytes below the 512 MiB serialized
        // cap: 84 filler instances of Heavy (1 MiB control-char
        // master text, escaped 6x in canonical JSON) contribute
        // 6,294,214 serialized bytes each on top of the
        // definitions + target instance (6,305,408). An
        // individually legal 1 MiB control-char Text override on
        // the target adds 12,583,994 serialized bytes (escaped
        // cache-text delta + escaped override payload bound), so
        // only the aggregate serialized cap refuses it; expanded
        // bytes (~88 MiB) and authored bytes stay far below
        // theirs. Filler caches are left unmaterialized
        // (stale-cache state, §10.2): serialized accounting counts
        // the authoritative expansion summary, not stored cache,
        // so the test allocates no 84 MiB of cache text. The
        // target instance is resolved, so its cache ids are real.
        let mut target_root = authored(110, NodeKind::Frame, "Target", 160.0, 48.0, 1, None);
        let mut target_label = authored(
            112,
            NodeKind::Text,
            "Label",
            60.0,
            20.0,
            2,
            Some(Point { x: 12.0, y: 12.0 }),
        );
        target_label.text = "Button".into();
        target_label.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        target_root.children = vec![target_label];

        let mut heavy_root = authored(210, NodeKind::Frame, "Heavy", 160.0, 48.0, 1, None);
        let mut heavy_label = authored(
            212,
            NodeKind::Text,
            "Label",
            60.0,
            20.0,
            2,
            Some(Point { x: 12.0, y: 12.0 }),
        );
        heavy_label.text = "\u{1}".repeat(1024 * 1024);
        heavy_root.children = vec![heavy_label];

        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![
            def(100, "Target", 101, target_root, 3),
            def(200, "Heavy", 201, heavy_root, 3),
        ];
        let mut target = Node::new(
            1,
            NodeKind::Frame,
            "Target instance".into(),
            0.0,
            0.0,
            160.0,
            48.0,
        );
        target.instance = Some(InstanceRef {
            component: 100,
            variant: 101,
            overrides: Vec::new(),
        });
        doc.nodes = vec![target];
        doc.next_id = 1000;
        assert!(doc.resolve(), "target instance resolves");
        let cache_ids: Vec<u64> = doc.find(1).unwrap().children.iter().map(|n| n.id).collect();
        assert_eq!(cache_ids.len(), 1, "resolved target cache label");

        for i in 0..84u64 {
            let mut filler = Node::new(
                10_000 + i,
                NodeKind::Frame,
                "I".into(),
                (i % 10) as f32 * 170.0,
                (i / 10) as f32 * 60.0,
                160.0,
                48.0,
            );
            filler.instance = Some(InstanceRef {
                component: 200,
                variant: 201,
                overrides: Vec::new(),
            });
            doc.nodes.push(filler);
        }
        doc.next_id = 10_084;
        assert!(
            validate_component_document(&doc).is_ok(),
            "valid document just below the serialized cap"
        );

        let before = doc.clone();
        let next_id = doc.next_id;
        let value = OverrideValue::Text("\u{1}".repeat(1024 * 1024));
        assert_eq!(
            doc.set_override(1, &[seg(100, 2)], value),
            SetOverrideOutcome::Refused,
            "escaped JSON crosses the aggregate serialized cap"
        );
        assert!(doc == before, "refusal restores the exact document");
        assert_eq!(
            doc.find(1)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            cache_ids,
            "cache ids unchanged"
        );
        assert_eq!(doc.next_id, next_id, "allocator unchanged");
        assert_eq!(
            doc.override_value(1, &[seg(100, 2)], OverrideKind::Text),
            None,
            "no override stored"
        );
    }

    #[test]
    fn swap_expanded_node_cap_rolls_back_exactly() {
        // Sol PR32: swap rollback when the new expansion crosses
        // the document-wide expanded-node cap. Both definitions
        // are valid and individually materializable (Medium
        // expands to 1,001 nodes, Big to 60,001, cap 100,000);
        // 50 Medium filler instances plus the Small target expand
        // to 50,052 nodes today, but swapping the target to Big
        // would expand to 110,051. Serialized (~180 MB),
        // expanded-byte (~42 MiB), and authored-node (~61k)
        // totals stay below their caps, so expanded nodes bind.
        // Filler caches are MATERIALIZED before the swap (Sol
        // PR32): the refused transaction's one snapshot clone
        // is a full ~50,000-node expanded document, exactly
        // the peak the app must not double by cloning first.
        let mut small_root = authored(110, NodeKind::Frame, "Small", 160.0, 48.0, 1, None);
        let mut small_label = authored(
            112,
            NodeKind::Text,
            "Label",
            60.0,
            20.0,
            2,
            Some(Point { x: 12.0, y: 12.0 }),
        );
        small_label.text = "Hi".into();
        small_root.children = vec![small_label];

        let rect_children = |first_id: u64, count: u64| -> Vec<Node> {
            (0..count)
                .map(|i| {
                    authored(
                        first_id + i,
                        NodeKind::Rectangle,
                        "c",
                        1.0,
                        1.0,
                        i + 2,
                        Some(Point { x: 0.0, y: 0.0 }),
                    )
                })
                .collect()
        };
        let mut medium_root = authored(210, NodeKind::Frame, "Medium", 100.0, 100.0, 1, None);
        medium_root.children = rect_children(1_000, 1_000);
        let mut big_root = authored(310, NodeKind::Frame, "Big", 100.0, 100.0, 1, None);
        big_root.children = rect_children(10_000, 60_000);

        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![
            def(100, "Small", 101, small_root, 3),
            def(200, "Medium", 201, medium_root, 1_002),
            def(300, "Big", 301, big_root, 60_002),
        ];
        let mut target = Node::new(
            1,
            NodeKind::Frame,
            "Small instance".into(),
            0.0,
            0.0,
            160.0,
            48.0,
        );
        target.instance = Some(InstanceRef {
            component: 100,
            variant: 101,
            overrides: Vec::new(),
        });
        doc.nodes = vec![target];
        doc.next_id = 500;
        assert!(doc.resolve(), "target instance resolves");
        let cache_ids: Vec<u64> = doc.find(1).unwrap().children.iter().map(|n| n.id).collect();
        assert_eq!(cache_ids.len(), 1, "resolved target cache label");

        for i in 0..50u64 {
            let mut filler = Node::new(
                100_000 + i,
                NodeKind::Frame,
                "I".into(),
                (i % 10) as f32 * 170.0,
                (i / 10) as f32 * 60.0,
                100.0,
                100.0,
            );
            filler.instance = Some(InstanceRef {
                component: 200,
                variant: 201,
                overrides: Vec::new(),
            });
            doc.nodes.push(filler);
        }
        doc.next_id = 100_050;
        assert!(
            validate_component_document(&doc).is_ok(),
            "valid document below the expanded-node cap"
        );
        assert!(doc.resolve(), "filler caches materialize below the cap");
        assert_eq!(
            doc.find(100_000).unwrap().children.len(),
            1_000,
            "filler cache is fully expanded, not stale/empty"
        );

        let before = doc.clone();
        let next_id = doc.next_id;
        // Snapshot-returning form (Sol PR32): a cap-refused
        // swap returns no snapshot — its one clone was the
        // rollback — so the app never holds a second copy.
        let (outcome, snapshot) = doc.swap_component_with_snapshot(1, 300);
        assert_eq!(
            outcome,
            SwapComponentOutcome::Refused,
            "swap expansion crosses the document-wide expanded-node cap"
        );
        assert!(snapshot.is_none(), "cap-refused swap retains no snapshot");
        assert!(doc == before, "refusal restores the exact document");
        assert_eq!(
            doc.find(1)
                .unwrap()
                .children
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            cache_ids,
            "cache ids unchanged"
        );
        assert_eq!(doc.next_id, next_id, "allocator unchanged");
        assert_eq!(
            doc.find(1).unwrap().instance.as_ref().unwrap().component,
            100,
            "target still instances Small"
        );
    }

    /// PR33 fixture: Button with sparse variants Primary/S +
    /// Secondary/M (axes Style, Size). Primary root > Icon rect
    /// (key 2), Label text (key 3); Secondary root > Label
    /// *rectangle* (key 3, no icon) — so a Text override on key 3
    /// and any override on key 2 drop on switch, a Fill override
    /// on key 3 survives. Outer > nested Button (Primary/S).
    /// Canvas: 1 = Button Primary/S with three overrides,
    /// 2 = Button Secondary/M, 3 = Outer with a deep text
    /// override through the nested Button.
    fn variant_doc() -> Document {
        let mut primary_root = authored(110, NodeKind::Frame, "Button", 160.0, 48.0, 1, None);
        let icon = authored(
            111,
            NodeKind::Rectangle,
            "Icon",
            16.0,
            16.0,
            2,
            Some(Point { x: 8.0, y: 8.0 }),
        );
        let mut label = authored(
            112,
            NodeKind::Text,
            "Label",
            60.0,
            20.0,
            3,
            Some(Point { x: 32.0, y: 8.0 }),
        );
        label.text = "Button".into();
        label.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        primary_root.children = vec![icon, label];

        let mut secondary_root = authored(120, NodeKind::Frame, "Button", 180.0, 56.0, 1, None);
        secondary_root.fill = Color::rgb(82, 82, 91);
        secondary_root.children = vec![authored(
            121,
            NodeKind::Rectangle,
            "Label",
            60.0,
            20.0,
            3,
            Some(Point { x: 32.0, y: 8.0 }),
        )];

        let button = ComponentDef {
            id: 100,
            name: "Button".into(),
            axes: vec![
                VariantAxis {
                    name: "Style".into(),
                    values: vec!["Primary".into(), "Secondary".into()],
                },
                VariantAxis {
                    name: "Size".into(),
                    values: vec!["S".into(), "M".into()],
                },
            ],
            variants: vec![
                Variant {
                    id: 101,
                    props: vec![
                        ("Style".into(), "Primary".into()),
                        ("Size".into(), "S".into()),
                    ],
                    root: primary_root,
                },
                Variant {
                    id: 102,
                    props: vec![
                        ("Style".into(), "Secondary".into()),
                        ("Size".into(), "M".into()),
                    ],
                    root: secondary_root,
                },
            ],
            default_variant: 101,
            next_key: 4,
        };
        let mut outer_root = authored(310, NodeKind::Frame, "Outer", 220.0, 90.0, 1, None);
        outer_root.children = vec![nested_instance(
            311,
            "Button instance",
            2,
            Point { x: 12.0, y: 12.0 },
            100,
            101,
        )];

        let canvas_instance = |id: u64, name: &str, x: f32, comp: u64, var: u64| {
            let mut n = Node::new(id, NodeKind::Frame, name.into(), x, 0.0, 160.0, 48.0);
            n.instance = Some(InstanceRef {
                component: comp,
                variant: var,
                overrides: Vec::new(),
            });
            n
        };
        let mut first = canvas_instance(1, "Button instance", 0.0, 100, 101);
        first.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        first.instance.as_mut().unwrap().overrides = vec![
            Override {
                path: vec![seg(100, 3)],
                value: OverrideValue::Text("Save".into()),
            },
            Override {
                path: vec![seg(100, 3)],
                value: OverrideValue::Fill(Color::rgb(255, 0, 0)),
            },
            Override {
                path: vec![seg(100, 2)],
                value: OverrideValue::Fill(Color::rgb(0, 0, 255)),
            },
        ];
        let mut outer = canvas_instance(3, "Outer instance", 600.0, 300, 301);
        outer.instance.as_mut().unwrap().overrides = vec![Override {
            path: vec![seg(300, 2), seg(100, 3)],
            value: OverrideValue::Text("Outer save".into()),
        }];
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![button, def(300, "Outer", 301, outer_root, 3)];
        doc.nodes = vec![
            first,
            canvas_instance(2, "Button instance", 300.0, 100, 102),
            outer,
        ];
        doc.next_id = 1000;
        assert!(doc.resolve(), "variant fixture resolves");
        doc
    }

    #[test]
    fn add_axis_gives_existing_variants_first_value() {
        // §9.2: adding an axis gives every existing variant the
        // first value; adding a value creates no variants.
        let mut doc = override_doc();
        let before = doc.clone();
        let (outcome, snapshot) = doc.add_axis_with_snapshot(
            100,
            " Style ",
            &["Primary".to_string(), "Secondary".to_string()],
        );
        assert_eq!(outcome, AddAxisOutcome::Added);
        assert_eq!(snapshot.as_ref(), Some(&before), "one transaction snapshot");
        let button = &doc.components[0];
        assert_eq!(button.axes.len(), 1);
        assert_eq!(button.axes[0].name, "Style", "name trimmed");
        assert_eq!(
            button.variants[0].props,
            vec![("Style".to_string(), "Primary".to_string())],
            "existing variant gets the first value"
        );
        assert_eq!(
            doc.find(1).unwrap().instance.as_ref().unwrap().variant,
            101,
            "instances do not move"
        );

        // A second axis appends in declaration order.
        assert_eq!(
            doc.add_axis(100, "Size", &["S".to_string(), "M".to_string()]),
            AddAxisOutcome::Added
        );
        assert_eq!(
            doc.components[0].variants[0].props,
            vec![
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "S".to_string()),
            ]
        );

        // Adding a value creates no variant by itself.
        let variants_before = doc.components[0].variants.len();
        assert_eq!(
            doc.add_axis_value(100, "Style", "Tertiary"),
            AddAxisValueOutcome::Added
        );
        assert_eq!(doc.components[0].variants.len(), variants_before);
        assert_eq!(
            doc.components[0].axes[0].values,
            vec!["Primary", "Secondary", "Tertiary"]
        );

        // Refusals mutate nothing, snapshot included.
        let before = doc.clone();
        for (outcome, snapshot) in [
            doc.add_axis_with_snapshot(100, "Style", &["X".to_string()]),
            doc.add_axis_with_snapshot(999, "Tone", &["X".to_string()]),
        ] {
            assert!(matches!(
                outcome,
                AddAxisOutcome::Collision | AddAxisOutcome::NotFound
            ));
            assert!(snapshot.is_none());
        }
        assert_eq!(
            doc.add_axis(100, "  ", &["X".to_string()]),
            AddAxisOutcome::Invalid
        );
        assert_eq!(doc.add_axis(100, "Tone", &[]), AddAxisOutcome::Invalid);
        assert_eq!(
            doc.add_axis(100, "Tone", &["X".to_string(), " X ".to_string()]),
            AddAxisOutcome::Invalid,
            "duplicate values after trim"
        );
        assert_eq!(
            doc.add_axis_value(100, "Style", "Primary"),
            AddAxisValueOutcome::Duplicate
        );
        assert_eq!(
            doc.add_axis_value(100, "Nope", "X"),
            AddAxisValueOutcome::NotFound
        );
        assert_eq!(
            doc.add_axis_value(999, "Style", "X"),
            AddAxisValueOutcome::NotFound
        );
        assert_eq!(
            doc.add_axis_value(100, "Style", " "),
            AddAxisValueOutcome::Invalid
        );
        assert_eq!(doc, before, "every refusal mutates nothing");

        // Save/load round-trips the axis payload (§10).
        let json = doc.to_json().unwrap();
        assert_eq!(Document::from_json(&json).unwrap().to_json().unwrap(), json);
    }

    #[test]
    fn add_axis_canonicalizes_existing_props() {
        // Props spelled out of axis order (valid on load,
        // §10.2 order-independent) are canonicalized when an
        // axis is added, so stored combinations always read in
        // declaration order.
        let mut doc = variant_doc();
        doc.components[0].variants[0].props.reverse();
        assert_eq!(
            doc.add_axis(100, "Tone", &["Light".to_string(), "Dark".to_string()]),
            AddAxisOutcome::Added
        );
        assert_eq!(
            doc.components[0].variants[0].props,
            vec![
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "S".to_string()),
                ("Tone".to_string(), "Light".to_string()),
            ]
        );
        assert_eq!(
            doc.components[0].variants[1].props[2],
            ("Tone".to_string(), "Light".to_string()),
            "every existing variant gets the first value"
        );
    }

    #[test]
    fn duplicate_variant_preserves_keys_fresh_ids_rejects_combo() {
        let mut doc = variant_doc();
        let before = doc.clone();
        let next_id = doc.next_id;
        // Props spelled in reverse axis order: combination
        // identity is order-independent (§9.2), storage is
        // canonical.
        let (outcome, snapshot) = doc.duplicate_variant_with_snapshot(
            100,
            101,
            &[
                ("Size".to_string(), "M".to_string()),
                ("Style".to_string(), "Primary".to_string()),
            ],
        );
        let DuplicateVariantOutcome::Duplicated { variant: new_id } = outcome else {
            panic!("duplicate must commit, got {outcome:?}");
        };
        assert_eq!(snapshot.as_ref(), Some(&before), "one transaction snapshot");
        let button = &doc.components[0];
        assert_eq!(button.variants.len(), 3);
        assert_eq!(button.default_variant, 101, "default unchanged");
        let copy = button.variants.iter().find(|v| v.id == new_id).unwrap();
        assert_eq!(
            copy.props,
            vec![
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
            "props canonicalized by axis order"
        );
        // Keys preserved (same template, §6.1), node ids fresh.
        fn keys_ids(node: &Node, out: &mut Vec<(u64, u64)>) {
            out.push((node.key, node.id));
            for child in &node.children {
                keys_ids(child, out);
            }
        }
        let mut source = Vec::new();
        keys_ids(&button.variants[0].root, &mut source);
        let mut copied = Vec::new();
        keys_ids(&copy.root, &mut copied);
        assert_eq!(
            copied.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            source.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
            "template keys preserved"
        );
        let source_ids: Vec<u64> = source.iter().map(|(_, id)| *id).collect();
        for (_, id) in &copied {
            assert!(!source_ids.contains(id), "fresh node id {id}");
        }
        assert_eq!(
            doc.next_id,
            next_id + 1 + copied.len() as u64,
            "one variant id + one id per copied node"
        );
        assert_eq!(
            doc.find(1).unwrap().instance.as_ref().unwrap().variant,
            101,
            "no instance moves on duplicate"
        );

        // Same combination, either spelling, is rejected.
        let before = doc.clone();
        for props in [
            vec![
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
            vec![
                ("Size".to_string(), "M".to_string()),
                ("Style".to_string(), "Primary".to_string()),
            ],
            vec![
                ("Style".to_string(), "Secondary".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
        ] {
            let (outcome, snapshot) = doc.duplicate_variant_with_snapshot(100, 101, &props);
            assert_eq!(outcome, DuplicateVariantOutcome::DuplicateCombo);
            assert!(snapshot.is_none());
        }
        // Unknown value / missing axis / unknown axis: invalid.
        for props in [
            vec![
                ("Style".to_string(), "Nope".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
            vec![("Style".to_string(), "Primary".to_string())],
            vec![
                ("Style".to_string(), "Primary".to_string()),
                ("Tone".to_string(), "M".to_string()),
            ],
        ] {
            assert_eq!(
                doc.duplicate_variant(100, 101, &props),
                DuplicateVariantOutcome::Invalid
            );
        }
        assert_eq!(
            doc.duplicate_variant(999, 101, &[]),
            DuplicateVariantOutcome::NotFound
        );
        assert_eq!(
            doc.duplicate_variant(100, 999, &[]),
            DuplicateVariantOutcome::NotFound
        );
        assert_eq!(doc, before, "every refusal mutates nothing");

        // Allocator exhaustion refuses atomically.
        let mut doc = variant_doc();
        doc.next_id = u64::MAX - 1;
        let before = doc.clone();
        assert_eq!(
            doc.duplicate_variant(
                100,
                101,
                &[
                    ("Style".to_string(), "Primary".to_string()),
                    ("Size".to_string(), "M".to_string()),
                ],
            ),
            DuplicateVariantOutcome::Refused
        );
        assert_eq!(
            doc, before,
            "exhaustion mutates nothing, allocator included"
        );
    }

    #[test]
    fn switch_variant_keeps_resolving_overrides_drops_rest() {
        // §7.5: overrides whose path resolves in the new variant
        // with a valid value kind are kept; the rest drop and
        // the count is surfaced. One transaction snapshot.
        let mut doc = variant_doc();
        let label_cache_id = doc.find(1).unwrap().children[1].id;
        let before = doc.clone();
        let (outcome, snapshot) = doc.switch_variant_with_snapshot(1, 102);
        assert_eq!(outcome, SwitchVariantOutcome::Switched { dropped: 2 });
        assert_eq!(snapshot.as_ref(), Some(&before), "one transaction snapshot");
        let node = doc.find(1).unwrap();
        let inst = node.instance.as_ref().unwrap();
        assert_eq!((inst.component, inst.variant), (100, 102));
        assert_eq!(inst.overrides.len(), 1, "only the Fill on key 3 survives");
        assert_eq!(
            inst.overrides[0].value,
            OverrideValue::Fill(Color::rgb(255, 0, 0))
        );
        assert_eq!(node.children.len(), 1, "Secondary cache: label rect only");
        assert_eq!(node.children[0].kind, NodeKind::Rectangle);
        assert_eq!(node.children[0].key, 3);
        assert_eq!(
            node.children[0].fill,
            Color::rgb(255, 0, 0),
            "kept override applies"
        );
        assert_ne!(
            node.children[0].id, label_cache_id,
            "kind changed under the key: fresh cache identity (§6.3)"
        );
        assert_eq!(
            node.sizing.width.mode,
            SizeMode::Hug,
            "instance sizing intent preserved across switch"
        );
        assert_eq!(node.name, "Button instance", "instance name is intent");

        // Switching back does not resurrect dropped overrides.
        assert_eq!(
            doc.switch_variant(1, 101),
            SwitchVariantOutcome::Switched { dropped: 0 }
        );
        let node = doc.find(1).unwrap();
        assert_eq!(node.instance.as_ref().unwrap().overrides.len(), 1);
        assert_eq!(
            node.children[1].text, "Button",
            "master text, override dropped"
        );

        // Unchanged / refused retain no snapshot, mutate nothing.
        let before = doc.clone();
        let (outcome, snapshot) = doc.switch_variant_with_snapshot(1, 101);
        assert_eq!(outcome, SwitchVariantOutcome::Unchanged);
        assert!(snapshot.is_none());
        for (instance, variant) in [(1, 999), (1, 301), (999, 102)] {
            let (outcome, snapshot) = doc.switch_variant_with_snapshot(instance, variant);
            assert_eq!(
                outcome,
                SwitchVariantOutcome::Refused,
                "instance {instance} variant {variant}"
            );
            assert!(snapshot.is_none());
        }
        let cache_label = doc.find(1).unwrap().children[1].id;
        assert_eq!(
            doc.switch_variant(cache_label, 102),
            SwitchVariantOutcome::Refused,
            "cache descendant is not a switchable instance"
        );
        assert_eq!(doc, before, "no-op/refusal mutates nothing");
    }

    #[test]
    fn switch_variant_axis_missing_combo_is_noop_sparse_not_trap() {
        // §7.5 sparse combinations: Primary/S + Secondary/M.
        // Either single-axis change from Primary/S resolves to a
        // combination that does not exist: no-op, status
        // outcome, nothing synthesized. The direct variant
        // switch still reaches Secondary/M in one action.
        let mut doc = variant_doc();
        let before = doc.clone();
        for (axis, value) in [("Size", "M"), ("Style", "Secondary")] {
            let (outcome, snapshot) = doc.switch_variant_axis_with_snapshot(1, axis, value);
            assert_eq!(
                outcome,
                SwitchVariantOutcome::MissingCombo,
                "{axis}={value} has no variant"
            );
            assert!(snapshot.is_none());
        }
        assert_eq!(doc, before, "missing combo mutates nothing");
        assert_eq!(doc.components[0].variants.len(), 2, "nothing synthesized");

        // Same value is unchanged; unknown axis/value refuses.
        assert_eq!(
            doc.switch_variant_axis(1, "Style", "Primary"),
            SwitchVariantOutcome::Unchanged
        );
        assert_eq!(
            doc.switch_variant_axis(1, "Tone", "Light"),
            SwitchVariantOutcome::Refused
        );
        assert_eq!(
            doc.switch_variant_axis(1, "Style", "Nope"),
            SwitchVariantOutcome::Refused
        );
        assert_eq!(doc, before);

        // Direct list switch reaches the sparse variant, then
        // axis changes from there are likewise exact.
        assert_eq!(
            doc.switch_variant(1, 102),
            SwitchVariantOutcome::Switched { dropped: 2 }
        );
        assert_eq!(
            doc.switch_variant_axis(1, "Size", "S"),
            SwitchVariantOutcome::MissingCombo,
            "Secondary/S does not exist"
        );
        // Duplicate Primary/M into existence: the axis change
        // from Primary/S now resolves exactly.
        assert_eq!(
            doc.switch_variant(1, 101),
            SwitchVariantOutcome::Switched { dropped: 0 }
        );
        let DuplicateVariantOutcome::Duplicated { variant: primary_m } = doc.duplicate_variant(
            100,
            101,
            &[
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
        ) else {
            panic!("duplicate Primary/M must commit");
        };
        assert_eq!(
            doc.switch_variant_axis(1, "Size", "M"),
            SwitchVariantOutcome::Switched { dropped: 0 },
            "exact combination now exists; same tree, nothing drops"
        );
        assert_eq!(
            doc.find(1).unwrap().instance.as_ref().unwrap().variant,
            primary_m
        );
    }

    #[test]
    fn remove_variant_reassigns_instances_and_filters_overrides() {
        // §9.2: removing the default makes the earliest
        // remaining variant default before reassignment;
        // canvas + authored nested instances move in the same
        // transaction, overrides filtered per §7.5 including
        // transitive outer overrides (§7.4 closure).
        let mut doc = variant_doc();
        let before = doc.clone();
        let (outcome, snapshot) = doc.remove_variant_with_snapshot(100, 101);
        assert_eq!(
            outcome,
            RemoveVariantOutcome::Removed {
                reassigned: 2,
                dropped: 3,
                default_variant: 102,
            },
            "canvas 1 + nested in Outer move; text+icon overrides \
             on 1 and the deep text override on 3 drop"
        );
        assert_eq!(snapshot.as_ref(), Some(&before), "one transaction snapshot");
        let button = &doc.components[0];
        assert_eq!(button.variants.len(), 1);
        assert_eq!(button.default_variant, 102, "earliest remaining is default");
        let first = doc.find(1).unwrap().instance.as_ref().unwrap();
        assert_eq!(first.variant, 102);
        assert_eq!(first.overrides.len(), 1, "Fill on key 3 survives");
        let nested = &doc.components[1].variants[0].root.children[0];
        assert_eq!(
            nested.instance.as_ref().unwrap().variant,
            102,
            "authored nested instance reassigned"
        );
        assert!(
            doc.find(3)
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .overrides
                .is_empty(),
            "transitive outer override pruned against the new variant"
        );
        assert_eq!(
            doc.find(2).unwrap().instance.as_ref().unwrap().variant,
            102,
            "instances already on a remaining variant do not move"
        );

        // Last variant is rejected; unknown ids are not found.
        let before = doc.clone();
        let (outcome, snapshot) = doc.remove_variant_with_snapshot(100, 102);
        assert_eq!(outcome, RemoveVariantOutcome::LastVariant);
        assert!(snapshot.is_none());
        assert_eq!(doc.remove_variant(100, 999), RemoveVariantOutcome::NotFound);
        assert_eq!(doc.remove_variant(999, 102), RemoveVariantOutcome::NotFound);
        assert_eq!(doc, before, "refusals mutate nothing");

        // The surviving document saves and reopens (§7.4).
        let json = doc.to_json().unwrap();
        assert_eq!(Document::from_json(&json).unwrap().to_json().unwrap(), json);
    }

    #[test]
    fn remove_non_default_variant_reassigns_to_earliest_remaining() {
        // Reassignment target is the earliest remaining variant
        // in `variants` order, independent of which variant is
        // default when a non-default variant is removed.
        let mut doc = variant_doc();
        let DuplicateVariantOutcome::Duplicated { variant: primary_m } = doc.duplicate_variant(
            100,
            101,
            &[
                ("Style".to_string(), "Primary".to_string()),
                ("Size".to_string(), "M".to_string()),
            ],
        ) else {
            panic!("duplicate Primary/M must commit");
        };
        doc.components[0].default_variant = 102;
        assert_eq!(
            doc.switch_variant(2, primary_m),
            SwitchVariantOutcome::Switched { dropped: 0 }
        );
        let outcome = doc.remove_variant(100, primary_m);
        assert_eq!(
            outcome,
            RemoveVariantOutcome::Removed {
                reassigned: 1,
                dropped: 0,
                default_variant: 102,
            },
            "default untouched when a non-default variant is removed"
        );
        assert_eq!(
            doc.find(2).unwrap().instance.as_ref().unwrap().variant,
            101,
            "reassigned to earliest remaining, not the default"
        );
    }
}
