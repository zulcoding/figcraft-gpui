//! Structural edit operations: deep-clone, duplicate, copy/paste,
//! sibling z-order, and reparenting.
//!
//! Coordinates in this model are world-absolute (frame children store
//! world x/y and move with their frame), so reparenting preserves a
//! node's world position by leaving its coordinates untouched and
//! changing only where it sits in the tree.
//!
//! These operations mutate the document only; undo/redo is the
//! caller's job (snapshot via `History` before calling, one entry
//! per operation — see the app's state handlers).

use serde::{Deserialize, Serialize};

use crate::{
    ApproxTextMeasurer, Axis, AxisSizing, ComponentDef, Document, Node, NodeKind, Point, SizeMode,
    TextMeasurer,
};

/// Offset applied to duplicated / pasted nodes, in world points.
pub const DUPLICATE_OFFSET: f32 = 16.0;

/// Internal clipboard payload (RFC 0002 §11): detached cloned
/// subtrees plus the transitive closure of component definitions
/// they reference, captured at copy time. Original ids are retained
/// in the payload; paste reuses a definition only when it is
/// deep-equal in the target (dependencies included) and otherwise
/// imports it with fresh ids, preserving template keys/`next_key`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Clipboard {
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentDef>,
}

impl Clipboard {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Clipboard closure (RFC 0002 §11)
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};

/// Instance refs + override-segment families in an authored subtree.
/// Traversal stops at instance boundaries (children are cache).
fn authored_refs(node: &Node, refs: &mut Vec<(u64, u64)>, families: &mut Vec<u64>) {
    if let Some(inst) = &node.instance {
        refs.push((inst.component, inst.variant));
        for o in &inst.overrides {
            for seg in &o.path {
                families.push(seg.component);
            }
        }
        return;
    }
    for child in &node.children {
        authored_refs(child, refs, families);
    }
}

fn def_dependencies(def: &ComponentDef) -> Vec<u64> {
    let mut refs = Vec::new();
    let mut families = Vec::new();
    for variant in &def.variants {
        authored_refs(&variant.root, &mut refs, &mut families);
    }
    let mut out: Vec<u64> = Vec::new();
    for id in refs.iter().map(|r| r.0).chain(families) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Dependency-first order over `ids` within `components`.
/// `None` on a missing definition or a dependency cycle
/// (self-reference included).
fn topo_order(components: &[ComponentDef], ids: &[u64]) -> Option<Vec<u64>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    let mut marks: HashMap<u64, Mark> = HashMap::new();
    let mut order = Vec::new();
    for &start in ids {
        if marks.get(&start) == Some(&Mark::Done) {
            continue;
        }
        // Iterative DFS: (id, expanded?)
        let mut stack = vec![(start, false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                marks.insert(id, Mark::Done);
                order.push(id);
                continue;
            }
            match marks.get(&id) {
                Some(Mark::Done) => continue,
                Some(Mark::Visiting) => return None,
                None => {}
            }
            let def = components.iter().find(|c| c.id == id)?;
            marks.insert(id, Mark::Visiting);
            stack.push((id, true));
            for dep in def_dependencies(def) {
                match marks.get(&dep) {
                    Some(Mark::Done) => {}
                    Some(Mark::Visiting) => return None,
                    None => stack.push((dep, false)),
                }
            }
        }
    }
    Some(order)
}

/// Transitive definition closure for copied `nodes`, dependency
/// first. `None` when a referenced definition is missing or the
/// source registry contains a cycle: copy refuses rather than
/// carrying a dangling reference.
pub(crate) fn closure_components(
    components: &[ComponentDef],
    nodes: &[Node],
) -> Option<Vec<ComponentDef>> {
    let mut refs = Vec::new();
    let mut families = Vec::new();
    for node in nodes {
        authored_refs(node, &mut refs, &mut families);
    }
    let mut roots: Vec<u64> = Vec::new();
    for id in refs.iter().map(|r| r.0).chain(families) {
        if !roots.contains(&id) {
            roots.push(id);
        }
    }
    let order = topo_order(components, &roots)?;
    Some(
        order
            .iter()
            .filter_map(|id| components.iter().find(|c| c.id == *id).cloned())
            .collect(),
    )
}

/// Authored form of a definition: nested-instance caches stripped
/// (§5.1). `None` when a variant root is itself an instance.
fn normalized_def(def: &ComponentDef) -> Option<ComponentDef> {
    fn strip(node: &mut Node) {
        if node.instance.is_some() {
            node.children.clear();
            return;
        }
        for child in &mut node.children {
            strip(child);
        }
    }
    let mut def = def.clone();
    for variant in &mut def.variants {
        if variant.root.instance.is_some() {
            return None;
        }
        strip(&mut variant.root);
    }
    Some(def)
}

/// Remap every instance ref / override segment in a subtree
/// (authored nodes and cache descendants alike). False when a
/// referenced family/variant is not in the mapping.
pub(crate) fn remap_refs(
    node: &mut Node,
    comp_map: &HashMap<u64, u64>,
    variant_map: &HashMap<(u64, u64), u64>,
) -> bool {
    if let Some(inst) = &mut node.instance {
        let Some(&component) = comp_map.get(&inst.component) else {
            return false;
        };
        let Some(&variant) = variant_map.get(&(inst.component, inst.variant)) else {
            return false;
        };
        for o in &mut inst.overrides {
            for seg in &mut o.path {
                let Some(&family) = comp_map.get(&seg.component) else {
                    return false;
                };
                seg.component = family;
            }
        }
        inst.component = component;
        inst.variant = variant;
    }
    node.children
        .iter_mut()
        .all(|c| remap_refs(c, comp_map, variant_map))
}

pub(crate) fn authored_node_count(node: &Node) -> u64 {
    if node.instance.is_some() {
        return 1;
    }
    node.children
        .iter()
        .fold(1u64, |acc, c| acc.saturating_add(authored_node_count(c)))
}

fn def_import_id_count(def: &ComponentDef) -> u64 {
    // Component id + variant ids + authored node ids.
    def.variants
        .iter()
        .fold(1u64.saturating_add(def.variants.len() as u64), |acc, v| {
            acc.saturating_add(authored_node_count(&v.root))
        })
}

/// Paste plan against a target registry: which clipboard
/// definitions are reused vs imported, dependency first (§11).
pub(crate) struct PastePlan {
    order: Vec<u64>,
    reuse: HashSet<u64>,
    pub(crate) import_id_count: u64,
}

pub(crate) fn plan_paste(target: &[ComponentDef], clipboard: &Clipboard) -> Option<PastePlan> {
    // Clipboard-internal integrity: unique definitions/variants,
    // every reference resolvable inside the closure. A payload
    // instance without its definition is dangling and refused.
    let mut seen_defs = HashSet::new();
    for def in &clipboard.components {
        if !seen_defs.insert(def.id) || def.variants.is_empty() {
            return None;
        }
        let mut seen_variants = HashSet::new();
        for variant in &def.variants {
            if !seen_variants.insert(variant.id) {
                return None;
            }
        }
        if !def.variants.iter().any(|v| v.id == def.default_variant) {
            return None;
        }
        normalized_def(def)?;
    }
    let check_refs = |nodes: &[Node]| -> bool {
        let mut refs = Vec::new();
        let mut families = Vec::new();
        for node in nodes {
            authored_refs(node, &mut refs, &mut families);
        }
        refs.iter().all(|&(component, variant)| {
            clipboard
                .components
                .iter()
                .find(|c| c.id == component)
                .map(|c| c.variants.iter().any(|v| v.id == variant))
                .unwrap_or(false)
        }) && families
            .iter()
            .all(|f| clipboard.components.iter().any(|c| c.id == *f))
    };
    if !check_refs(&clipboard.nodes) {
        return None;
    }
    for def in &clipboard.components {
        for variant in &def.variants {
            if !check_refs(std::slice::from_ref(&variant.root)) {
                return None;
            }
        }
    }
    let all_ids: Vec<u64> = clipboard.components.iter().map(|c| c.id).collect();
    let order = topo_order(&clipboard.components, &all_ids)?;

    // Bottom-up reuse decision. Imported dependencies map to 0,
    // which no valid target id can equal, so a dependent whose
    // dependency changed can never compare deep-equal to its
    // target counterpart (§11).
    let mut comp_map: HashMap<u64, u64> = HashMap::new();
    let mut variant_map: HashMap<(u64, u64), u64> = HashMap::new();
    let mut reuse = HashSet::new();
    let mut import_id_count = 0u64;
    for &id in &order {
        let def = clipboard.components.iter().find(|c| c.id == id)?;
        let normalized = normalized_def(def)?;
        // Tentative self-mapping for the equality probe.
        comp_map.insert(id, id);
        for variant in &def.variants {
            variant_map.insert((id, variant.id), variant.id);
        }
        let mut probe = normalized.clone();
        let mut probe_ok = true;
        for variant in &mut probe.variants {
            probe_ok &= remap_refs(&mut variant.root, &comp_map, &variant_map);
        }
        let reusable = probe_ok
            && target
                .iter()
                .find(|c| c.id == id)
                .map(|existing| *existing == probe)
                .unwrap_or(false);
        if reusable {
            reuse.insert(id);
        } else {
            comp_map.insert(id, 0);
            for variant in &def.variants {
                variant_map.insert((id, variant.id), 0);
            }
            import_id_count = import_id_count.saturating_add(def_import_id_count(&normalized));
        }
    }
    Some(PastePlan {
        order,
        reuse,
        import_id_count,
    })
}

/// Clipboard component id -> document component id.
type ComponentMap = HashMap<u64, u64>;
/// (clipboard component id, clipboard variant id) -> document variant id.
type VariantMap = HashMap<(u64, u64), u64>;

/// Apply a paste plan to `doc`: append imported definitions with
/// fresh component/variant/authored-node ids from `cursor`
/// (keys and `next_key` preserved, name collisions suffixed),
/// returning the actual component/variant mapping. Reused
/// definitions map to themselves. Caller reserved
/// `plan.import_id_count` ids and validates the result.
pub(crate) fn apply_imports(
    doc: &mut Document,
    clipboard: &Clipboard,
    plan: &PastePlan,
    cursor: &mut u64,
) -> Option<(ComponentMap, VariantMap)> {
    let mut comp_map: HashMap<u64, u64> = HashMap::new();
    let mut variant_map: HashMap<(u64, u64), u64> = HashMap::new();
    for &id in &plan.order {
        let def = clipboard.components.iter().find(|c| c.id == id)?;
        if plan.reuse.contains(&id) {
            comp_map.insert(id, id);
            for variant in &def.variants {
                variant_map.insert((id, variant.id), variant.id);
            }
            continue;
        }
        let mut imported = normalized_def(def)?;
        imported.id = *cursor;
        *cursor += 1;
        comp_map.insert(id, imported.id);
        for variant in &mut imported.variants {
            let fresh = *cursor;
            *cursor += 1;
            variant_map.insert((id, variant.id), fresh);
            if imported.default_variant == variant.id {
                imported.default_variant = fresh;
            }
            variant.id = fresh;
        }
        // Fresh authored node ids; template keys travel (§11).
        fn fresh_authored(node: &mut Node, cursor: &mut u64) {
            node.id = *cursor;
            *cursor += 1;
            if node.instance.is_none() {
                for child in &mut node.children {
                    fresh_authored(child, cursor);
                }
            }
        }
        for variant in &mut imported.variants {
            fresh_authored(&mut variant.root, cursor);
            if !remap_refs(&mut variant.root, &comp_map, &variant_map) {
                return None;
            }
        }
        // Name collision gets a numeric suffix (§9.2/§11).
        if doc.components.iter().any(|c| c.name == imported.name) {
            let base = imported.name.clone();
            let mut n = 2u64;
            loop {
                let candidate = format!("{base} {n}");
                if !doc.components.iter().any(|c| c.name == candidate) {
                    imported.name = candidate;
                    break;
                }
                n += 1;
            }
        }
        doc.components.push(imported);
    }
    if !plan.reuse.is_empty() || plan.order.len() > plan.reuse.len() {
        doc.schema_version = 2;
        doc.invalidate_authored_revision();
    }
    Some((comp_map, variant_map))
}

/// Clear template keys on authored nodes landing on the canvas
/// (keys belong to masters; cache annotations are kept).
fn clear_authored_keys(node: &mut Node, inside_cache: bool) {
    if !inside_cache {
        node.key = 0;
    }
    let child_inside = inside_cache || node.instance.is_some();
    for child in &mut node.children {
        clear_authored_keys(child, child_inside);
    }
}

/// Sibling z-order operation. Later siblings render on top, so
/// "forward" moves a node later in its parent's child list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ZOrder {
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
}

impl Document {
    /// Selected ids that exist, de-duplicated, with no selected
    /// ancestor (so a frame + its child clone/move only once).
    /// Input order is preserved.
    pub fn top_level_ids(&self, ids: &[u64]) -> Vec<u64> {
        // One indexed pass (id -> parent) instead of a tree walk per
        // id: align of 1000 frames was O(frames x nodes), 58ms (PR15).
        let mut parent: std::collections::HashMap<u64, Option<u64>> = Default::default();
        fn index(
            nodes: &[crate::Node],
            p: Option<u64>,
            m: &mut std::collections::HashMap<u64, Option<u64>>,
        ) {
            for n in nodes {
                m.insert(n.id, p);
                index(&n.children, Some(n.id), m);
            }
        }
        index(&self.nodes, None, &mut parent);
        let id_set: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let mut seen: std::collections::HashSet<u64> = Default::default();
        let mut out: Vec<u64> = Vec::new();
        for &id in ids {
            if !seen.insert(id) || !parent.contains_key(&id) {
                continue;
            }
            let mut cur = id;
            let mut has_selected_ancestor = false;
            while let Some(Some(parent_id)) = parent.get(&cur) {
                let parent = *parent_id;
                if id_set.contains(&parent) {
                    has_selected_ancestor = true;
                    break;
                }
                cur = parent;
            }
            if !has_selected_ancestor {
                out.push(id);
            }
        }
        out
    }

    /// True if `id` is inside the subtree rooted at `ancestor`
    /// (strictly below it).
    pub fn is_descendant(&self, ancestor: u64, id: u64) -> bool {
        fn walk(node: &Node, id: u64) -> bool {
            node.children.iter().any(|c| c.id == id || walk(c, id))
        }
        match self.find(ancestor) {
            Some(node) => walk(node, id),
            None => false,
        }
    }

    fn siblings_mut(&mut self, parent: Option<u64>) -> Option<&mut Vec<Node>> {
        match parent {
            None => Some(&mut self.nodes),
            Some(parent_id) => {
                let parent = self.find_mut(parent_id)?;
                if parent.kind != NodeKind::Frame {
                    return None;
                }
                Some(&mut parent.children)
            }
        }
    }

    /// Assign ids from a range already reserved by
    /// `Document::apply_growth` (checked: every id handed out is
    /// `< u64::MAX`, so the cursor increment cannot overflow).
    fn fresh_ids(node: &mut Node, cursor: &mut u64) {
        node.id = *cursor;
        *cursor += 1;
        for child in &mut node.children {
            Self::fresh_ids(child, cursor);
        }
    }

    fn offset_subtree(node: &mut Node, dx: f32, dy: f32) {
        node.x += dx;
        node.y += dy;
        for child in &mut node.children {
            Self::offset_subtree(child, dx, dy);
        }
    }

    /// True when a subtree contains an instance (authored or in
    /// cache).
    fn subtree_has_instance(node: &Node) -> bool {
        node.instance.is_some() || node.children.iter().any(Self::subtree_has_instance)
    }

    /// Template keys are component payload: a clone/paste carrying
    /// one into a component-free document must still go through
    /// component validation (which rejects stray keys) instead of
    /// silently creating a component-payload document.
    fn subtree_has_key(node: &Node) -> bool {
        node.key != 0 || node.children.iter().any(Self::subtree_has_key)
    }

    /// Deep-clone the top-level selected subtrees plus the
    /// transitive closure of definitions they reference, captured
    /// at copy time (RFC 0002 §11). Cache descendants normalize to
    /// their outermost instance (§9: copy copies the instance,
    /// never a cache subtree as plain nodes). A selection whose
    /// definitions are missing/cyclic copies nothing.
    pub fn copy(&self, ids: &[u64]) -> Clipboard {
        let normalized: Vec<u64> = ids
            .iter()
            .map(|&id| self.outermost_instance_ancestor(id).unwrap_or(id))
            .collect();
        let nodes: Vec<Node> = self
            .top_level_ids(&normalized)
            .iter()
            .filter_map(|&id| self.find(id).cloned())
            .collect();
        if nodes.is_empty() {
            return Clipboard::default();
        }
        match closure_components(&self.components, &nodes) {
            Some(components) => Clipboard { nodes, components },
            None => Clipboard::default(),
        }
    }

    /// Copy authored nodes out of a master variant, with closure
    /// (approximate measurer; see [`Document::copy_from_master_with`]).
    pub fn copy_from_master(&self, component: u64, variant: u64, ids: &[u64]) -> Clipboard {
        self.copy_from_master_with(component, variant, ids, &ApproxTextMeasurer)
    }

    /// Copy authored nodes out of a master variant, with closure.
    /// Nested instances keep refs/overrides; their stored children
    /// are already empty in authored form. Unknown component/
    /// variant or a missing/cyclic definition copies nothing.
    ///
    /// Payload geometry is the *solved preview* rect, not raw
    /// authored coordinates: managed siblings in an auto-layout
    /// master share authored x/y (intent only), so copying raw
    /// values would paste them overlapping at one point and a
    /// Fill child would keep its stale authored size instead of
    /// the resolved one. Refs, keys, overrides and sizing intent
    /// stay authored; only x/y/w/h (and nested offset intent,
    /// derived from the solved parent) are captured. The source
    /// document is never mutated.
    pub fn copy_from_master_with(
        &self,
        component: u64,
        variant: u64,
        ids: &[u64],
        measurer: &dyn TextMeasurer,
    ) -> Clipboard {
        let Some(root) = self
            .components
            .iter()
            .find(|c| c.id == component)
            .and_then(|d| d.variants.iter().find(|v| v.id == variant))
            .map(|v| &v.root)
        else {
            return Clipboard::default();
        };
        fn find_authored(node: &Node, id: u64) -> Option<&Node> {
            if node.id == id {
                return Some(node);
            }
            if node.instance.is_some() {
                return None;
            }
            node.children.iter().find_map(|c| find_authored(c, id))
        }
        fn is_descendant(node: &Node, id: u64) -> bool {
            node.instance.is_none()
                && node
                    .children
                    .iter()
                    .any(|c| c.id == id || is_descendant(c, id))
        }
        let mut seen = std::collections::HashSet::new();
        let mut nodes: Vec<Node> = ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .filter(|&id| {
                id != root.id
                    && find_authored(root, id).is_some()
                    && !ids.iter().any(|&other| {
                        other != id
                            && find_authored(root, other)
                                .map(|n| is_descendant(n, id))
                                .unwrap_or(false)
                    })
            })
            .filter_map(|id| find_authored(root, id).cloned())
            .collect();
        if nodes.is_empty() {
            return Clipboard::default();
        }
        // Capture solved preview geometry by authored id. Preview
        // expansion strips cache ids to 0, so authored ids match
        // exactly and instance cache can never be stamped.
        let rects = self.master_preview_rects_with(component, variant, measurer);
        fn apply_rects(
            node: &mut Node,
            rects: &HashMap<u64, (f32, f32, f32, f32)>,
            parent: Option<(f32, f32)>,
        ) {
            if let Some(&(x, y, w, h)) = rects.get(&node.id) {
                node.x = x;
                node.y = y;
                node.w = w;
                node.h = h;
                if let (Some(offset), Some((px, py))) = (&mut node.offset, parent) {
                    offset.x = x - px;
                    offset.y = y - py;
                }
            }
            if node.instance.is_some() {
                return;
            }
            let origin = (node.x, node.y);
            for child in &mut node.children {
                apply_rects(child, rects, Some(origin));
            }
        }
        for node in &mut nodes {
            apply_rects(node, &rects, None);
        }
        match closure_components(&self.components, &nodes) {
            Some(components) => Clipboard { nodes, components },
            None => Clipboard::default(),
        }
    }

    /// Duplicate the top-level selected nodes. Free nodes clone
    /// offset (+16,+16) appended on top; managed children clone
    /// immediately after their source with sizing/layout intent
    /// copied deep and no offset (RFC §9). Fresh ids throughout.
    pub fn duplicate(&mut self, ids: &[u64]) -> Vec<u64> {
        let roots = self.top_level_ids(ids);
        // RFC 0002 §9: an instance duplicates as a new instance of
        // the same component/variant with overrides copied (fresh
        // cache ids); cache descendants themselves never duplicate.
        // Same-document duplicate needs no closure import: the
        // definition already lives here.
        if roots.iter().any(|&id| self.is_cache_descendant(id)) {
            return Vec::new();
        }
        // Atomic destination preflight before ID allocation
        // (Astra PR24 P2-06).
        for &id in &roots {
            if self.is_managed(id) {
                continue;
            }
            let Some(n) = self.find(id) else { continue };
            let ok = match self.parent_id(id) {
                Some(_) => n
                    .offset
                    .map(|o| {
                        (o.x + DUPLICATE_OFFSET).abs() <= 2e6
                            && (o.y + DUPLICATE_OFFSET).abs() <= 2e6
                    })
                    .unwrap_or(true),
                None => {
                    (n.x + DUPLICATE_OFFSET).abs() <= 1e6 && (n.y + DUPLICATE_OFFSET).abs() <= 1e6
                }
            };
            if !ok {
                return Vec::new();
            }
        }
        // Destination siblings must be insertable for every root
        // before any mutation (a child of a non-frame in a
        // hand-built document would otherwise fail mid-clone).
        for &id in &roots {
            if let Some(parent) = self.parent_id(id) {
                if self.find(parent).map(|p| p.kind) != Some(NodeKind::Frame) {
                    return Vec::new();
                }
            }
        }
        // Transactional growth (Dot PR29 P2): checked id
        // reservation for the whole clone set, and on a component
        // document the tentative result must pass the §6.2 caps
        // before anything commits. Refusal is an empty vec with
        // the document (and `next_id`) untouched.
        let roots_len = roots.len();
        let count: u64 = roots
            .iter()
            .filter_map(|&id| self.find(id))
            .map(|n| count_nodes(std::slice::from_ref(n)))
            .fold(0u64, |acc, n| acc.saturating_add(n));
        let force_validate = roots
            .iter()
            .any(|&id| self.find(id).map(Self::subtree_has_key).unwrap_or(false));
        self.apply_growth(count, force_validate, |doc, start| {
            let mut cursor = start;
            let mut new_ids = Vec::new();
            for id in roots {
                let parent = doc.parent_id(id);
                let managed = doc.is_managed(id);
                let Some(mut clone) = doc.find(id).cloned() else {
                    continue;
                };
                Self::fresh_ids(&mut clone, &mut cursor);
                if managed {
                    clone.offset = None;
                } else {
                    Self::offset_subtree(&mut clone, DUPLICATE_OFFSET, DUPLICATE_OFFSET);
                    if let Some(offset) = &mut clone.offset {
                        offset.x += DUPLICATE_OFFSET;
                        offset.y += DUPLICATE_OFFSET;
                    }
                }
                let clone_id = clone.id;
                if let Some(siblings) = doc.siblings_mut(parent) {
                    if managed {
                        let at = siblings
                            .iter()
                            .position(|n| n.id == id)
                            .map(|i| i + 1)
                            .unwrap_or(siblings.len());
                        siblings.insert(at, clone);
                    } else {
                        siblings.push(clone);
                    }
                    new_ids.push(clone_id);
                }
            }
            // Preflight makes this unreachable; if it ever
            // triggers, the candidate path discards the clone.
            (new_ids.len() == roots_len).then_some(new_ids)
        })
        .unwrap_or_default()
    }

    /// Paste a clipboard payload with fresh ids on every paste.
    ///
    /// - Auto-layout frame target: appended at end of flow, intent
    ///   copied deep, no translation (RFC §9).
    /// - Freeform frame target: bbox lands at frame + (16,16),
    ///   offset intent recomputed.
    /// - Non-frame target: siblings of the target, offset (+16,+16)
    ///   (managed sibling parent => end of flow, no translation).
    /// - `None` / unknown: root, offset (+16,+16).
    pub fn paste(&mut self, clipboard: &Clipboard, target: Option<u64>) -> Vec<u64> {
        if clipboard.is_empty() {
            return Vec::new();
        }
        // Never paste into an instance/cache (§9). Instance
        // payloads carry their definition closure (§11); a payload
        // whose closure is missing/cyclic refuses in plan_paste.
        if target
            .map(|id| self.is_instance(id) || self.is_cache_descendant(id))
            .unwrap_or(false)
        {
            return Vec::new();
        }
        let Some(plan) = plan_paste(&self.components, clipboard) else {
            return Vec::new();
        };
        enum Dest {
            Auto(u64),
            FreeFrame(u64, f32, f32),
            Sibling(Option<u64>),
            Root,
        }
        let dest = match target.and_then(|id| {
            self.find(id)
                .map(|n| (id, n.kind, n.layout.is_some(), n.x, n.y))
        }) {
            Some((fid, NodeKind::Frame, true, _, _)) => Dest::Auto(fid),
            Some((fid, NodeKind::Frame, false, fx, fy)) => Dest::FreeFrame(fid, fx, fy),
            Some((id, _, _, _, _)) => {
                let parent = self.parent_id(id);
                match parent
                    .and_then(|pid| self.find(pid))
                    .map(|p| p.layout.is_some())
                {
                    Some(true) => Dest::Auto(parent.unwrap()),
                    _ => Dest::Sibling(parent),
                }
            }
            None => Dest::Root,
        };
        let (parent, dx, dy) = match dest {
            Dest::Auto(fid) => (Some(fid), 0.0, 0.0),
            Dest::FreeFrame(fid, fx, fy) => {
                let (min_x, min_y) = payload_min(&clipboard.nodes);
                (
                    Some(fid),
                    fx + DUPLICATE_OFFSET - min_x,
                    fy + DUPLICATE_OFFSET - min_y,
                )
            }
            Dest::Sibling(parent) => (parent, DUPLICATE_OFFSET, DUPLICATE_OFFSET),
            Dest::Root => (None, DUPLICATE_OFFSET, DUPLICATE_OFFSET),
        };
        let parent_info = parent
            .and_then(|pid| self.find(pid))
            .map(|p| (p.layout.is_some(), p.x, p.y));
        // Atomic preflight of translated clone intent before ID
        // allocation (Astra PR24 P2-06).
        for node in &clipboard.nodes {
            let (nx, ny) = (node.x + dx, node.y + dy);
            let ok = match parent_info {
                Some((true, _, _)) => true,
                Some((false, px, py)) => (nx - px).abs() <= 2e6 && (ny - py).abs() <= 2e6,
                None => nx.abs() <= 1e6 && ny.abs() <= 1e6,
            };
            if !ok || !nx.is_finite() || !ny.is_finite() {
                return Vec::new();
            }
        }
        // Transactional growth (Dot PR29 P2), same contract as
        // `duplicate`: checked reservation for every payload node
        // plus every imported definition id, §6.2 cap validation
        // of the tentative document (component payloads always
        // validate, including import into a legacy document), and
        // an empty-vec refusal with no mutation at all. Copy-time
        // semantics (§11): reuse only deep-equal definitions,
        // otherwise import — one undo step for the whole paste.
        let count = count_nodes(&clipboard.nodes).saturating_add(plan.import_id_count);
        let force_validate = !clipboard.components.is_empty()
            || clipboard.nodes.iter().any(Self::subtree_has_instance)
            || clipboard.nodes.iter().any(Self::subtree_has_key);
        self.apply_growth(count, force_validate, |doc, start| {
            let mut cursor = start;
            let (comp_map, variant_map) = apply_imports(doc, clipboard, &plan, &mut cursor)?;
            let mut clones = clipboard.nodes.clone();
            for clone in &mut clones {
                if !remap_refs(clone, &comp_map, &variant_map) {
                    return None;
                }
                clear_authored_keys(clone, false);
                Self::fresh_ids(clone, &mut cursor);
                Self::offset_subtree(clone, dx, dy);
                // Root-of-clone offset intent follows the destination.
                clone.offset = match parent_info {
                    Some((true, _, _)) => None,
                    Some((false, px, py)) => Some(Point {
                        x: clone.x - px,
                        y: clone.y - py,
                    }),
                    None => None,
                };
                if !matches!(parent_info, Some((true, _, _))) {
                    let (kind, has_layout) = (clone.kind, clone.layout.is_some());
                    convert_sizing_for_freeform(clone, kind, has_layout);
                }
            }
            let new_ids: Vec<u64> = clones.iter().map(|n| n.id).collect();
            match doc.siblings_mut(parent) {
                Some(siblings) => {
                    siblings.extend(clones);
                    Some(new_ids)
                }
                None => None,
            }
        })
        .unwrap_or_default()
    }

    /// Apply a sibling z-order operation to the top-level selected
    /// nodes, grouped by parent. Returns true if anything moved;
    /// boundary and empty selections are safe no-ops.
    pub fn z_order(&mut self, ids: &[u64], op: ZOrder) -> bool {
        let roots = self.top_level_ids(ids);
        if roots.is_empty() || roots.iter().any(|&id| self.is_cache_descendant(id)) {
            return false;
        }
        // Group by parent, preserving first-seen parent order.
        let mut parents: Vec<Option<u64>> = Vec::new();
        for &id in &roots {
            let parent = self.parent_id(id);
            if !parents.contains(&parent) {
                parents.push(parent);
            }
        }
        let mut changed = false;
        for parent in parents {
            let selected: Vec<u64> = roots
                .iter()
                .copied()
                .filter(|&id| self.parent_id(id) == parent)
                .collect();
            if let Some(siblings) = self.siblings_mut(parent) {
                changed |= reorder_siblings(siblings, &selected, op);
            }
        }
        changed
    }

    pub fn bring_forward(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::BringForward)
    }

    pub fn send_backward(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::SendBackward)
    }

    pub fn bring_to_front(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::BringToFront)
    }

    pub fn send_to_back(&mut self, ids: &[u64]) -> bool {
        self.z_order(ids, ZOrder::SendToBack)
    }

    /// Move `id` under `new_parent` (`None` = root) at
    /// `insert_index` (clamped; `None` = append), translating
    /// intent per RFC §9 destination rules. Auto destination:
    /// insertion index + destination layout own geometry, sizing
    /// preserved, offset cleared. Freeform/root: visual rect
    /// preserved (offset derived from the destination's
    /// post-removal resolved origin, Astra PR24 P2-04), Fill/Hug
    /// conversions applied. Transactional: any domain rejection
    /// restores the exact prior document.
    pub fn reparent_node(
        &mut self,
        id: u64,
        new_parent: Option<u64>,
        insert_index: Option<usize>,
    ) -> bool {
        // Cache nodes never reparent, and nothing reparents into an
        // instance/cache (§9). Instances reparent like frames, with
        // §6.2 caps revalidated transactionally below.
        if self.is_cache_descendant(id)
            || new_parent
                .map(|pid| self.is_instance(pid) || self.is_cache_descendant(pid))
                .unwrap_or(false)
        {
            return false;
        }
        let Some(node) = self.find(id) else {
            return false;
        };
        let (nx, ny, nw, nh, nkind, nlayout) = (
            node.x,
            node.y,
            node.w,
            node.h,
            node.kind,
            node.layout.is_some(),
        );
        if ![nx, ny, nw, nh].iter().all(|v| v.is_finite()) {
            return false;
        }
        let dest_auto = match new_parent {
            Some(pid) => match self.find(pid) {
                Some(p) if p.kind == NodeKind::Frame => Some(p.layout.is_some()),
                _ => return false,
            },
            None => None,
        };
        if let Some(pid) = new_parent {
            if pid == id || self.is_descendant(id, pid) {
                return false;
            }
        }
        let old_parent = self.parent_id(id);
        let old_index = {
            let siblings = match old_parent {
                None => &self.nodes,
                Some(p) => self.find(p).map(|n| &n.children).unwrap_or(&EMPTY),
            };
            siblings.iter().position(|n| n.id == id)
        };
        let Some(old_index) = old_index else {
            return false;
        };
        if old_parent == new_parent {
            let len = match old_parent {
                None => self.nodes.len(),
                Some(p) => self.find(p).map(|n| n.children.len()).unwrap_or(0),
            };
            let target = insert_index.map(|i| i.min(len - 1)).unwrap_or(len - 1);
            if target == old_index {
                return false;
            }
        } else if dest_auto != Some(true)
            && (!(1.0..=1e6).contains(&nw) || !(1.0..=1e6).contains(&nh))
        {
            return false;
        }
        let backup = self.clone();
        let Some(mut node) = self.remove(id) else {
            return false;
        };
        if old_parent != new_parent {
            // Destination may reflow once the node leaves its old
            // parent; resolve before deriving offset intent. A
            // refused resolve (caps/allocator) aborts the whole
            // insertion instead of deriving intent from stale
            // geometry and reporting success.
            if (self.has_layout() || self.has_components()) && !self.resolve() {
                *self = backup;
                return false;
            }
            match dest_auto {
                Some(true) => node.offset = None,
                Some(false) => {
                    let pid = new_parent.unwrap();
                    let Some(dest) = self.find(pid) else {
                        *self = backup;
                        return false;
                    };
                    let (ox, oy) = (
                        f64::from(node.x) - f64::from(dest.x),
                        f64::from(node.y) - f64::from(dest.y),
                    );
                    if !ox.is_finite() || !oy.is_finite() || ox.abs() > 2e6 || oy.abs() > 2e6 {
                        *self = backup;
                        return false;
                    }
                    node.offset = Some(Point {
                        x: ox as f32,
                        y: oy as f32,
                    });
                    convert_sizing_for_freeform(&mut node, nkind, nlayout);
                }
                None => {
                    if node.x.abs() > 1e6 || node.y.abs() > 1e6 {
                        *self = backup;
                        return false;
                    }
                    node.offset = None;
                    convert_sizing_for_freeform(&mut node, nkind, nlayout);
                }
            }
        }
        let adjusted = match insert_index {
            Some(i) if old_parent == new_parent && i > old_index => Some(i - 1),
            other => other,
        };
        match self.siblings_mut(new_parent) {
            Some(siblings) => {
                let at = adjusted
                    .map(|i| i.min(siblings.len()))
                    .unwrap_or(siblings.len());
                siblings.insert(at, node);
                if self.has_components()
                    && crate::components::validate_component_document(self).is_err()
                {
                    *self = backup;
                    return false;
                }
                if (self.has_layout() || self.has_components()) && !self.resolve() {
                    *self = backup;
                    return false;
                }
                true
            }
            None => {
                *self = backup;
                false
            }
        }
    }

    /// Insertion index in an auto parent's flow for a pointer
    /// position: count of sibling main-axis midpoints before the
    /// pointer, excluding `exclude` (the dragged child itself).
    pub fn flow_insertion_index(&self, parent: u64, exclude: u64, px: f32, py: f32) -> usize {
        let Some(frame) = self.find(parent) else {
            return 0;
        };
        let horizontal = frame.layout.map(|l| l.axis) != Some(Axis::Vertical);
        let pointer = if horizontal { px } else { py };
        frame
            .children
            .iter()
            .filter(|c| c.id != exclude)
            .filter(|c| {
                let mid = if horizontal {
                    c.x + c.w / 2.0
                } else {
                    c.y + c.h / 2.0
                };
                pointer > mid
            })
            .count()
    }

    /// Drop destination for a dragged node at a world point
    /// (RFC §9 precedence): `Reject` when the point targets a
    /// visible descendant frame (no fall-through); otherwise the
    /// deepest, then topmost, eligible frame containing the point
    /// within its ancestor clip, or root. Clip semantics match
    /// canvas hit-testing (Astra PR24 P2-07).
    pub fn drop_destination(&self, dragged: u64, px: f32, py: f32) -> DropDestination {
        if self.is_cache_descendant(dragged) {
            return DropDestination::Reject;
        }
        type Clip = Option<(f32, f32, f32, f32)>;
        fn in_clip(clip: Clip, px: f32, py: f32) -> bool {
            match clip {
                None => true,
                Some((x, y, w, h)) => px >= x && px <= x + w && py >= y && py <= y + h,
            }
        }
        if let Some(node) = self.find(dragged) {
            fn descendant_visible(node: &Node, clip: Clip, px: f32, py: f32) -> bool {
                if !in_clip(clip, px, py) {
                    return false;
                }
                let child_clip = if node.kind == NodeKind::Frame {
                    crate::combine_clip(clip, (node.x, node.y, node.w, node.h))
                } else {
                    clip
                };
                if node.kind == NodeKind::Frame && child_clip.is_none() {
                    return false;
                }
                node.children.iter().any(|c| {
                    (c.kind == NodeKind::Frame && c.contains(px, py) && in_clip(child_clip, px, py))
                        || descendant_visible(c, child_clip, px, py)
                })
            }
            // Inherited clip from ancestors above the dragged node.
            let mut inherited: Clip = None;
            let mut clip_empty = false;
            let mut chain = Vec::new();
            let mut cur = self.parent_id(dragged);
            while let Some(pid) = cur {
                chain.push(pid);
                cur = self.parent_id(pid);
            }
            for pid in chain.iter().rev() {
                if let Some(p) = self.find(*pid) {
                    if p.kind == NodeKind::Frame {
                        inherited = crate::combine_clip(inherited, (p.x, p.y, p.w, p.h));
                        if inherited.is_none() {
                            clip_empty = true;
                            break;
                        }
                    }
                }
            }
            if !clip_empty && descendant_visible(node, inherited, px, py) {
                return DropDestination::Reject;
            }
        }
        fn walk(
            nodes: &[Node],
            dragged: u64,
            px: f32,
            py: f32,
            depth: usize,
            clip: Clip,
            best: &mut Option<(usize, u64)>,
        ) {
            if !in_clip(clip, px, py) {
                return;
            }
            for n in nodes {
                if n.id == dragged {
                    continue;
                }
                // Instances/cache are never drop targets (§9); the
                // search falls through to their authored parent.
                if n.instance.is_some() {
                    continue;
                }
                if n.kind == NodeKind::Frame
                    && n.contains(px, py)
                    && best.map(|(d, _)| depth >= d).unwrap_or(true)
                {
                    *best = Some((depth, n.id));
                }
                let child_clip = if n.kind == NodeKind::Frame {
                    crate::combine_clip(clip, (n.x, n.y, n.w, n.h))
                } else {
                    clip
                };
                if n.kind != NodeKind::Frame || child_clip.is_some() {
                    walk(&n.children, dragged, px, py, depth + 1, child_clip, best);
                }
            }
        }
        let mut best = None;
        walk(&self.nodes, dragged, px, py, 0, None, &mut best);
        match best {
            Some((_, id)) => DropDestination::Frame(id),
            None => DropDestination::Root,
        }
    }
}

/// Result of [`Document::drop_destination`] (RFC §9).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropDestination {
    Reject,
    Root,
    Frame(u64),
}

/// Sizing conversion when a node lands in freeform/root (RFC §9):
/// Fill -> Fixed at resolved size, Hug leaf -> Fixed, Hug on
/// text/auto-frame preserved.
pub(crate) fn convert_sizing_for_freeform(node: &mut Node, kind: NodeKind, has_layout: bool) {
    let hug_supported = (kind == NodeKind::Frame && has_layout)
        || kind == NodeKind::Text
        || node.instance.is_some();
    for axis in [&mut node.sizing.width, &mut node.sizing.height] {
        match axis.mode {
            SizeMode::Fill => *axis = AxisSizing::fixed(),
            SizeMode::Hug if !hug_supported => *axis = AxisSizing::fixed(),
            _ => axis.basis = 0.0,
        }
    }
}

static EMPTY: Vec<Node> = Vec::new();

/// Total nodes in a forest, iteratively (payload depth is
/// caller-controlled) and saturating.
fn count_nodes(nodes: &[Node]) -> u64 {
    let mut count = 0u64;
    let mut stack: Vec<&Node> = nodes.iter().collect();
    while let Some(node) = stack.pop() {
        count = count.saturating_add(1);
        stack.extend(node.children.iter());
    }
    count
}

fn payload_min(nodes: &[Node]) -> (f32, f32) {
    fn walk(node: &Node, min: &mut (f32, f32)) {
        min.0 = min.0.min(node.x);
        min.1 = min.1.min(node.y);
        for child in &node.children {
            walk(child, min);
        }
    }
    let mut min = (f32::MAX, f32::MAX);
    for node in nodes {
        walk(node, &mut min);
    }
    if min.0 == f32::MAX {
        (0.0, 0.0)
    } else {
        min
    }
}

pub(crate) fn reorder_siblings(siblings: &mut Vec<Node>, selected: &[u64], op: ZOrder) -> bool {
    let before: Vec<u64> = siblings.iter().map(|n| n.id).collect();
    match op {
        ZOrder::BringForward => {
            // Descending so a selected block moves as a unit.
            for i in (0..siblings.len().saturating_sub(1)).rev() {
                if selected.contains(&siblings[i].id) && !selected.contains(&siblings[i + 1].id) {
                    siblings.swap(i, i + 1);
                }
            }
        }
        ZOrder::SendBackward => {
            for i in 1..siblings.len() {
                if selected.contains(&siblings[i].id) && !selected.contains(&siblings[i - 1].id) {
                    siblings.swap(i, i - 1);
                }
            }
        }
        ZOrder::BringToFront => {
            let (mut rest, mut picked): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
            for node in siblings.drain(..) {
                if selected.contains(&node.id) {
                    picked.push(node);
                } else {
                    rest.push(node);
                }
            }
            rest.extend(picked);
            *siblings = rest;
        }
        ZOrder::SendToBack => {
            let (mut rest, mut picked): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
            for node in siblings.drain(..) {
                if selected.contains(&node.id) {
                    picked.push(node);
                } else {
                    rest.push(node);
                }
            }
            picked.extend(rest);
            *siblings = picked;
        }
    }
    siblings.iter().map(|n| n.id).collect::<Vec<_>>() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::History;

    fn frame_with_child() -> (Document, u64, u64) {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 100.0, 400.0, 300.0);
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 140.0, 140.0, 80.0, 60.0)
            .unwrap();
        (doc, frame, child)
    }

    fn child_ids(doc: &Document, parent: Option<u64>) -> Vec<u64> {
        match parent {
            None => doc.nodes.iter().map(|n| n.id).collect(),
            Some(p) => doc.find(p).unwrap().children.iter().map(|n| n.id).collect(),
        }
    }

    #[test]
    fn duplicate_deep_clone_fresh_ids_offset_and_undo() {
        let (mut doc, frame, child) = frame_with_child();
        let mut hist = History::new();
        hist.commit(&doc);
        // Parent + child both selected: clone the frame once only.
        let new = doc.duplicate(&[frame, child]);
        assert_eq!(new.len(), 1, "no double-clone of selected child");
        assert_eq!(doc.node_count(), 4);
        let clone = doc.find(new[0]).unwrap();
        assert_ne!(clone.id, frame);
        assert_eq!((clone.x, clone.y), (116.0, 116.0), "+16/+16 offset");
        assert_eq!(clone.children.len(), 1);
        let clone_child = &clone.children[0];
        assert_ne!(clone_child.id, child);
        assert_eq!((clone_child.x, clone_child.y), (156.0, 156.0));
        // All ids in the document are unique.
        let mut ids: Vec<u64> = doc.flatten().iter().map(|n| n.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4);
        // Single-step undo/redo restores exact state.
        assert!(hist.undo(&mut doc));
        assert_eq!(doc.node_count(), 2);
        assert!(hist.redo(&mut doc));
        assert_eq!(doc.node_count(), 4);
        assert_eq!(doc.find(new[0]).unwrap().x, 116.0);
    }

    #[test]
    fn duplicate_child_stays_in_parent() {
        let (mut doc, frame, child) = frame_with_child();
        let new = doc.duplicate(&[child]);
        assert_eq!(new.len(), 1);
        assert_eq!(doc.parent_id(new[0]), Some(frame));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child, new[0]]);
        assert!(doc.duplicate(&[]).is_empty());
        assert!(doc.duplicate(&[9999]).is_empty());
    }

    #[test]
    fn copy_paste_into_frame_and_sibling() {
        let (mut doc, frame, child) = frame_with_child();
        let other = doc.create(NodeKind::Frame, 600.0, 100.0, 300.0, 300.0);
        let clip = doc.copy(&[child]);
        assert_eq!(clip.nodes.len(), 1);
        // Paste into the other frame: bbox lands at frame + (16, 16).
        let pasted = doc.paste(&clip, Some(other));
        assert_eq!(pasted.len(), 1);
        assert_eq!(doc.parent_id(pasted[0]), Some(other));
        let node = doc.find(pasted[0]).unwrap();
        assert_eq!((node.x, node.y), (616.0, 116.0));
        assert_ne!(node.id, child);
        // Paste again: fresh ids every time.
        let pasted2 = doc.paste(&clip, Some(other));
        assert_ne!(pasted2[0], pasted[0]);
        // Paste with a non-frame target: sibling of the target, +16.
        let pasted3 = doc.paste(&clip, Some(child));
        assert_eq!(doc.parent_id(pasted3[0]), Some(frame));
        let node = doc.find(pasted3[0]).unwrap();
        assert_eq!((node.x, node.y), (156.0, 156.0));
        // Paste with no target: root, +16 from copied position.
        let pasted4 = doc.paste(&clip, None);
        assert_eq!(doc.parent_id(pasted4[0]), None);
        assert_eq!(doc.find(pasted4[0]).unwrap().x, 156.0);
        // Empty payload is a no-op.
        assert!(doc.paste(&Clipboard::default(), None).is_empty());
    }

    #[test]
    fn z_order_ops_boundaries_and_undo() {
        let mut doc = Document::new();
        let a = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        let b = doc.create(NodeKind::Rectangle, 20.0, 0.0, 10.0, 10.0);
        let c = doc.create(NodeKind::Rectangle, 40.0, 0.0, 10.0, 10.0);
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Boundary no-ops.
        assert!(!doc.bring_forward(&[c]));
        assert!(!doc.send_backward(&[a]));
        assert!(!doc.bring_to_front(&[c]));
        assert!(!doc.send_to_back(&[a]));
        assert!(!doc.bring_forward(&[]));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Forward / backward swap one step.
        assert!(doc.bring_forward(&[a]));
        assert_eq!(child_ids(&doc, None), vec![b, a, c]);
        assert!(doc.send_backward(&[a]));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        // Front / back with undo as a single step.
        let mut hist = History::new();
        hist.commit(&doc);
        assert!(doc.bring_to_front(&[a]));
        assert_eq!(child_ids(&doc, None), vec![b, c, a]);
        assert!(hist.undo(&mut doc));
        assert_eq!(child_ids(&doc, None), vec![a, b, c]);
        assert!(doc.send_to_back(&[c]));
        assert_eq!(child_ids(&doc, None), vec![c, a, b]);
        // Multi-select block moves as a unit, relative order kept.
        assert!(doc.bring_forward(&[c, a]));
        assert_eq!(child_ids(&doc, None), vec![b, c, a]);
    }

    #[test]
    fn z_order_inside_frame_only_touches_siblings() {
        let (mut doc, frame, child) = frame_with_child();
        let child2 = doc
            .create_child(frame, NodeKind::Ellipse, 240.0, 140.0, 60.0, 60.0)
            .unwrap();
        assert!(doc.bring_forward(&[child]));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child2, child]);
        assert_eq!(child_ids(&doc, None), vec![frame]);
    }

    #[test]
    fn reparent_preserves_world_position_and_rejects_cycles() {
        let (mut doc, frame, child) = frame_with_child();
        let other = doc.create(NodeKind::Frame, 600.0, 100.0, 300.0, 300.0);
        // Between frames: world coords unchanged.
        assert!(doc.reparent_node(child, Some(other), None));
        assert_eq!(doc.parent_id(child), Some(other));
        let node = doc.find(child).unwrap();
        assert_eq!((node.x, node.y), (140.0, 140.0), "world position kept");
        // Out to root.
        assert!(doc.reparent_node(child, None, None));
        assert_eq!(doc.parent_id(child), None);
        assert_eq!(doc.find(child).unwrap().x, 140.0);
        // Into a frame at an explicit index.
        let sibling = doc
            .create_child(frame, NodeKind::Ellipse, 200.0, 140.0, 60.0, 60.0)
            .unwrap();
        assert!(doc.reparent_node(child, Some(frame), Some(0)));
        assert_eq!(child_ids(&doc, Some(frame)), vec![child, sibling]);
        // Cycles and invalid parents are rejected, doc unchanged.
        let before = doc.clone();
        assert!(!doc.reparent_node(frame, Some(frame), None));
        assert!(
            !doc.reparent_node(frame, Some(child), None),
            "child is not a frame"
        );
        let inner = doc
            .create_child(frame, NodeKind::Frame, 120.0, 220.0, 200.0, 150.0)
            .unwrap();
        assert!(
            !doc.reparent_node(frame, Some(inner), None),
            "into own descendant"
        );
        assert!(!doc.reparent_node(9999, None, None));
        assert!(!doc.reparent_node(child, Some(9999), None));
        // (inner was created after `before`, so compare node count only
        // for the rejected moves after its creation.)
        assert_eq!(doc.node_count(), before.node_count() + 1);
        // Same-spot move is a no-op.
        assert!(!doc.reparent_node(child, Some(frame), Some(0)));
    }

    fn auto_doc() -> (Document, u64, u64, u64, u64) {
        // Auto row frame 0,0 400x200 gap 10: A 50x50, B 50x50, C 50x50.
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 400.0, 200.0);
        let a = doc
            .create_child(frame, NodeKind::Rectangle, 0.0, 0.0, 50.0, 50.0)
            .unwrap();
        let b = doc
            .create_child(frame, NodeKind::Rectangle, 60.0, 0.0, 50.0, 50.0)
            .unwrap();
        let c = doc
            .create_child(frame, NodeKind::Rectangle, 120.0, 0.0, 50.0, 50.0)
            .unwrap();
        assert!(doc.enable_auto_layout(frame));
        let mut layout = doc.find(frame).unwrap().layout.unwrap();
        layout.gap = 10.0;
        assert!(doc.set_auto_layout(frame, layout));
        doc.relayout();
        (doc, frame, a, b, c)
    }

    #[test]
    fn managed_reorder_duplicate_paste_and_guards() {
        let (mut doc, frame, a, b, c) = auto_doc();
        assert_eq!(doc.find(b).unwrap().x, 60.0);
        // Insertion index from midpoints, excluding dragged.
        assert_eq!(doc.flow_insertion_index(frame, a, 200.0, 25.0), 2);
        assert_eq!(doc.flow_insertion_index(frame, a, 10.0, 25.0), 0);
        // Reorder A to end (pre-removal target index 3).
        assert!(doc.reparent_node(a, Some(frame), Some(3)));
        doc.relayout();
        assert_eq!(child_ids(&doc, Some(frame)), vec![b, c, a]);
        assert_eq!(doc.find(a).unwrap().x, 120.0);
        // Align/distribute/nudge-path move reject managed as a whole.
        let before = doc.clone();
        assert!(!doc.align(&[a, b], crate::Align::Left));
        assert!(!doc.distribute(&[a, b, c], crate::Distribute::Horizontal));
        assert!(!doc.move_node(a, 5.0, 0.0));
        assert_eq!(doc, before);
        // Duplicate managed: immediately after source, no offset.
        let dup = doc.duplicate(&[b]);
        assert_eq!(child_ids(&doc, Some(frame)), vec![b, dup[0], c, a]);
        assert_eq!(doc.find(dup[0]).unwrap().offset, None);
        doc.relayout();
        assert_eq!(doc.find(dup[0]).unwrap().x, 60.0);
        // Paste into auto: end of flow, no translation.
        let clip = doc.copy(&[c]);
        let pasted = doc.paste(&clip, Some(frame));
        assert_eq!(doc.parent_id(pasted[0]), Some(frame));
        assert_eq!(child_ids(&doc, Some(frame)).last(), Some(&pasted[0]));
        assert_eq!(doc.find(pasted[0]).unwrap().offset, None);
    }

    #[test]
    fn reparent_destination_intent_conversions() {
        let (mut doc, frame, a, _b, _c) = auto_doc();
        // Make A Fill width, then drag out to root: Fill -> Fixed at
        // resolved size, visual rect preserved, offset cleared.
        assert!(doc.set_sizing_mode(a, true, SizeMode::Fill));
        doc.relayout();
        let resolved = (doc.find(a).unwrap().x, doc.find(a).unwrap().w);
        assert!(resolved.1 > 50.0);
        assert!(doc.reparent_node(a, None, None));
        let n = doc.find(a).unwrap();
        assert_eq!((n.x, n.w), resolved);
        assert_eq!(n.sizing.width.mode, SizeMode::Fixed);
        assert_eq!(n.offset, None);
        // Free node into auto at index 0: sizing preserved.
        assert!(doc.reparent_node(a, Some(frame), Some(0)));
        assert_eq!(child_ids(&doc, Some(frame))[0], a);
        assert_eq!(doc.find(a).unwrap().offset, None);
        // Into freeform frame: offset recomputed.
        let free = doc.create(NodeKind::Frame, 500.0, 0.0, 300.0, 300.0);
        doc.relayout();
        let ax = doc.find(a).unwrap().x;
        assert!(doc.reparent_node(a, Some(free), None));
        assert_eq!(doc.find(a).unwrap().offset.unwrap().x, ax - 500.0);
        // Destination preflight: root beyond domain rejected atomically.
        let far = doc.create(NodeKind::Rectangle, 2_000_100.0, 0.0, 10.0, 10.0);
        let holder = doc.create(NodeKind::Frame, 0.0, 500.0, 100.0, 100.0);
        assert!(!doc.reparent_node(far, Some(holder), None), "offset domain");
        assert_eq!(doc.parent_id(far), None);
    }

    #[test]
    fn resize_intent_transitions_and_nested() {
        let (mut doc, frame, a, b, _c) = auto_doc();
        // Managed Fill child resize width -> Fixed at dragged size,
        // height mode untouched; siblings reflow.
        assert!(doc.set_sizing_mode(a, true, SizeMode::Fill));
        doc.relayout();
        let orig = {
            let n = doc.find(a).unwrap();
            (n.x, n.y, n.w, n.h)
        };
        assert!(doc.resize_node(
            a,
            orig,
            (orig.0, orig.1, 80.0, orig.3),
            None,
            crate::LayoutSizing {
                width: crate::AxisSizing::fill(50.0),
                height: crate::AxisSizing::fixed()
            }
        ));
        assert_eq!(doc.find(a).unwrap().sizing.width.mode, SizeMode::Fixed);
        doc.relayout();
        assert_eq!(doc.find(a).unwrap().w, 80.0);
        assert_eq!(doc.find(b).unwrap().x, 90.0);
        // Hug container resize converts only dragged axis.
        assert!(doc.set_sizing_mode(frame, true, SizeMode::Hug));
        assert!(doc.set_sizing_mode(frame, false, SizeMode::Hug));
        doc.relayout();
        let forig = {
            let n = doc.find(frame).unwrap();
            (n.x, n.y, n.w, n.h)
        };
        assert!(doc.resize_node(
            frame,
            forig,
            (forig.0, forig.1, 500.0, forig.3),
            None,
            crate::LayoutSizing {
                width: crate::AxisSizing::hug(),
                height: crate::AxisSizing::hug()
            }
        ));
        let f = doc.find(frame).unwrap();
        assert_eq!(f.sizing.width.mode, SizeMode::Fixed);
        assert_eq!(f.sizing.height.mode, SizeMode::Hug);
        doc.relayout();
        assert_eq!(doc.find(frame).unwrap().w, 500.0);
        // Resize back to exact original size unsticks (Gemini P2).
        let orig2 = {
            let n = doc.find(b).unwrap();
            (n.x, n.y, n.w, n.h)
        };
        assert!(doc.resize_node(
            b,
            orig2,
            (orig2.0, orig2.1, 90.0, orig2.3),
            None,
            crate::LayoutSizing::default()
        ));
        assert_eq!(doc.find(b).unwrap().w, 90.0);
        assert!(doc.resize_node(b, orig2, orig2, None, crate::LayoutSizing::default()));
        assert_eq!(doc.find(b).unwrap().w, orig2.2);
        // Paste managed Fill child to root converts to Fixed (P2).
        assert!(doc.set_sizing_mode(b, true, SizeMode::Fill));
        doc.relayout();
        let clip = doc.copy(&[b]);
        let pasted = doc.paste(&clip, None);
        assert_eq!(
            doc.find(pasted[0]).unwrap().sizing.width.mode,
            SizeMode::Fixed
        );
        assert_eq!(doc.parent_id(pasted[0]), None);
        // Nested auto container managed drag reorder keeps subtree.
        let outer = doc.create(NodeKind::Frame, 0.0, 400.0, 600.0, 300.0);
        assert!(doc.reparent_node(frame, Some(outer), None));
        assert!(doc.enable_auto_layout(outer));
        let other = doc
            .create_child(outer, NodeKind::Rectangle, 0.0, 400.0, 40.0, 40.0)
            .unwrap();
        doc.relayout();
        assert!(doc.is_managed(frame));
        assert!(doc.reparent_node(frame, Some(outer), Some(2)));
        doc.relayout();
        assert_eq!(child_ids(&doc, Some(outer)), vec![other, frame]);
        assert!(doc.find(frame).unwrap().x > doc.find(other).unwrap().x);
        assert_eq!(doc.find(a).unwrap().x, doc.find(frame).unwrap().x);
    }

    #[test]
    fn astra_pr24_atomicity_regressions() {
        // Fill resize away and back restores intent exactly.
        let (mut doc, _frame, a, _b, _c) = auto_doc();
        assert!(doc.set_sizing_mode(a, true, SizeMode::Fill));
        doc.relayout();
        let orig = {
            let n = doc.find(a).unwrap();
            (n.x, n.y, n.w, n.h)
        };
        let sizing = doc.find(a).unwrap().sizing;
        assert!(doc.resize_node(a, orig, (orig.0, orig.1, 80.0, orig.3), None, sizing));
        assert_eq!(doc.find(a).unwrap().sizing.width.mode, SizeMode::Fixed);
        assert!(doc.resize_node(a, orig, orig, None, sizing));
        assert_eq!(doc.find(a).unwrap().sizing, sizing);
        // Batch move boundary rejection is atomic.
        let mut d2 = Document::new();
        let r1 = d2.create(NodeKind::Rectangle, 999_950.0, 0.0, 100.0, 10.0);
        let r2 = d2.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        let before = d2.clone();
        assert!(!d2.align(&[r2, r1], crate::Align::Right));
        assert_eq!(d2, before);
        // Duplicate/paste boundary: no mutation, no ID allocation.
        let far = d2.create(NodeKind::Rectangle, 999_990.0, 100.0, 10.0, 10.0);
        let next = d2.next_id;
        assert!(d2.duplicate(&[far]).is_empty());
        assert_eq!(d2.next_id, next);
        let clip = d2.copy(&[far]);
        assert!(d2.paste(&clip, None).is_empty());
        assert_eq!(d2.next_id, next);
        // Clipped nested frame is not a drop target in invisible part.
        let mut d3 = Document::new();
        let outer = d3.create(NodeKind::Frame, 0.0, 0.0, 200.0, 200.0);
        let inner = d3
            .create_child(outer, NodeKind::Frame, 150.0, 150.0, 200.0, 200.0)
            .unwrap();
        let dragged = d3.create(NodeKind::Rectangle, 500.0, 500.0, 10.0, 10.0);
        assert_eq!(
            d3.drop_destination(dragged, 300.0, 300.0),
            DropDestination::Root,
            "inner clipped out at 300,300"
        );
        assert_eq!(
            d3.drop_destination(dragged, 180.0, 180.0),
            DropDestination::Frame(inner)
        );
        // Descendant rejection respects inherited ancestor clip.
        let mut d5 = Document::new();
        let outer5 = d5.create(NodeKind::Frame, 0.0, 0.0, 100.0, 100.0);
        let dragged5 = d5
            .create_child(outer5, NodeKind::Frame, 80.0, 0.0, 100.0, 100.0)
            .unwrap();
        d5.create_child(dragged5, NodeKind::Frame, 120.0, 0.0, 40.0, 100.0)
            .unwrap();
        assert_ne!(
            d5.drop_destination(dragged5, 130.0, 50.0),
            DropDestination::Reject,
            "child invisible outside outer clip"
        );
        // Sibling freeform frame reflows after removal: visual kept.
        let (mut d4, frame4, a4, _b4, _c4) = auto_doc();
        let sibling = d4
            .create_child(frame4, NodeKind::Frame, 180.0, 0.0, 100.0, 100.0)
            .unwrap();
        d4.relayout();
        let sib_x = d4.find(sibling).unwrap().x;
        // Ghost at sibling_x+20; simulate app shift then reparent.
        if let Some(n) = d4.find_mut(a4) {
            n.x = sib_x + 20.0;
        }
        assert!(d4.reparent_node(a4, Some(sibling), None));
        d4.relayout();
        assert_eq!(d4.find(a4).unwrap().x, sib_x + 20.0, "visual preserved");
    }

    #[test]
    fn duplicate_paste_allocator_range_checked_atomically() {
        // Subtree of 2 needs 2 ids; only 1 allocatable id left
        // (u64::MAX - 1) must refuse the whole edit with no
        // mutation, not allocate one node and wrap on the next.
        let (mut doc, frame, _child) = frame_with_child();
        doc.next_id = u64::MAX - 1;
        let before = doc.clone();
        assert!(doc.duplicate(&[frame]).is_empty());
        assert_eq!(doc, before, "duplicate refusal mutates nothing");
        let clip = doc.copy(&[frame]);
        assert!(doc.paste(&clip, None).is_empty());
        assert_eq!(doc, before, "paste refusal mutates nothing");

        // Exactly enough range succeeds and lands on the sentinel.
        doc.next_id = u64::MAX - 2;
        let dup = doc.duplicate(&[frame]);
        assert_eq!(dup, vec![u64::MAX - 2]);
        assert_eq!(doc.find(dup[0]).unwrap().children[0].id, u64::MAX - 1);
        assert_eq!(doc.next_id, u64::MAX);
        assert!(doc.duplicate(&[frame]).is_empty(), "now exhausted");

        // Stale counter repaired above existing ids on duplicate
        // and paste instead of colliding with them.
        let (mut doc, frame, child) = frame_with_child();
        doc.next_id = 1;
        let dup = doc.duplicate(&[child]);
        assert_eq!(dup.len(), 1);
        assert!(dup[0] > child && dup[0] != frame);
        let clip = doc.copy(&[child]);
        doc.next_id = 1;
        let pasted = doc.paste(&clip, None);
        assert_eq!(pasted.len(), 1);
        let mut ids: Vec<u64> = doc.flatten().iter().map(|n| n.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), doc.node_count(), "all ids unique");
    }

    #[test]
    fn clipped_hit_test_after_duplicate_and_reparent() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 0.0, 0.0, 200.0, 200.0);
        // Child spills outside the frame; clipped part must not hit.
        let child = doc
            .create_child(frame, NodeKind::Rectangle, 150.0, 50.0, 200.0, 100.0)
            .unwrap();
        let dup = doc.duplicate(&[child]);
        assert_eq!(doc.parent_id(dup[0]), Some(frame));
        // Inside frame over the duplicate (offset +16): hit duplicate.
        assert_eq!(doc.hit_test(190.0, 80.0), Some(dup[0]));
        // Outside frame over clipped spill: no hit.
        assert_eq!(doc.hit_test(300.0, 80.0), None);
        // Reparent the original out to root: now fully hittable.
        assert!(doc.reparent_node(child, None, None));
        assert_eq!(doc.hit_test(300.0, 80.0), Some(child));
    }
}
