//! Components, instances, overrides, variants (RFC 0002 §5–§8, §10).
//!
//! PR29 scope: the document model, load validation with the §6.2
//! transactional caps, and the complete doc-level resolve pass
//! (expansion + layout solver) that canonicalize runs before writing.
//! Create/insert/master-edit/override UI landed in PR31–PR33 and
//! clipboard closure in PR35. Mutation guards in
//! `document.rs`/`edit.rs`/`solver.rs` reject operations that
//! would corrupt a component document (§9 behavior matrix).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::solver::TextMeasurer;
use crate::{ApproxTextMeasurer, AutoLayout, Color, Document, Node, NodeKind, Rect, SizeMode};

// ---------------------------------------------------------------------------
// §6.2 caps (transactional document invariant, enforced at load and
// before any expansion allocation).
// ---------------------------------------------------------------------------

pub(crate) const MAX_REF_DEPTH: u32 = 32;
pub(crate) const MAX_COMPOSED_DEPTH: u32 = 48;
pub(crate) const MAX_EXPANDED_NODES: u64 = 100_000;
pub(crate) const MAX_AUTHORED_NODES: u64 = 100_000;
pub(crate) const MAX_TEXT_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_AUTHORED_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_SERIALIZED_BYTES: u64 = 512 * 1024 * 1024;

/// Fixed per-node accounting overhead (struct + collection storage
/// slack) for the authored/expanded byte budgets. Deliberately above
/// `size_of::<Node>()` so the budgets bound real retention (§12).
const NODE_OVERHEAD: u64 = 384;
const DEF_OVERHEAD: u64 = 512;
/// Serialized-size admission bound per node before strings/indent:
/// field skeleton + maximum-width numerics (ids/keys at 20 bytes,
/// finite `f32` JSON at 32 bytes each) + layout/sizing/offset/
/// instance skeletons. Must dominate actual canonical output (§6.2).
const NODE_SERIALIZED_FIXED: u64 = 1280;
/// Pretty-JSON indentation allowance per depth level per node
/// (2 spaces × up to 32 serialized lines).
const INDENT_PER_DEPTH: u64 = 64;

// ---------------------------------------------------------------------------
// §5 data model
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentDef {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub axes: Vec<VariantAxis>,
    pub variants: Vec<Variant>,
    pub default_variant: u64,
    /// Persistent template-key allocator for the whole variant family
    /// (§6.1). Monotonic, never reused, survives save/load.
    pub next_key: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VariantAxis {
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Variant {
    pub id: u64,
    /// Axis name -> value, exactly one entry per axis; canonicalized
    /// sorted by axis declaration order (§9.2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub props: Vec<(String, String)>,
    pub root: Node,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstanceRef {
    pub component: u64,
    pub variant: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<Override>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Override {
    /// Boundary path (§6.2). Never empty; never targets a root or an
    /// instance node itself (§7.1).
    pub path: Vec<OverrideSegment>,
    pub value: OverrideValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OverrideSegment {
    pub key: u64,
    /// Component family in which `key` was authored (§6.2 lineage).
    pub component: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OverrideValue {
    Text(String),
    Fill(Color),
    FontSize(f32),
    Layout(AutoLayout),
}

/// The value-kind half of an override's `(path, kind)` identity
/// (§7.2: at most one override per pair per instance). Reset
/// operations address an override by path + kind without needing
/// to spell its current value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverrideKind {
    Text,
    Fill,
    FontSize,
    Layout,
}

impl OverrideValue {
    pub fn kind(&self) -> OverrideKind {
        match self {
            OverrideValue::Text(_) => OverrideKind::Text,
            OverrideValue::Fill(_) => OverrideKind::Fill,
            OverrideValue::FontSize(_) => OverrideKind::FontSize,
            OverrideValue::Layout(_) => OverrideKind::Layout,
        }
    }

    fn kind_tag(&self) -> u8 {
        match self {
            OverrideValue::Text(_) => 0,
            OverrideValue::Fill(_) => 1,
            OverrideValue::FontSize(_) => 2,
            OverrideValue::Layout(_) => 3,
        }
    }
}

// ---------------------------------------------------------------------------
// Lookup helpers
// ---------------------------------------------------------------------------

pub(crate) fn find_component(components: &[ComponentDef], id: u64) -> Option<&ComponentDef> {
    components.iter().find(|c| c.id == id)
}

pub(crate) fn find_variant(def: &ComponentDef, id: u64) -> Option<&Variant> {
    def.variants.iter().find(|v| v.id == id)
}

/// Authored node with `key` in a variant tree. Authored traversal
/// stops at instance nodes (their stored children are always empty).
pub(crate) fn authored_by_key(variant: &Variant, key: u64) -> Option<&Node> {
    fn walk(node: &Node, key: u64) -> Option<&Node> {
        if node.key == key {
            return Some(node);
        }
        if node.instance.is_some() {
            return None;
        }
        node.children.iter().find_map(|c| walk(c, key))
    }
    walk(&variant.root, key)
}

/// True when the document carries component payload anywhere in
/// authored state (registry, canvas instances, or stray template
/// keys). Cache annotations do not count.
pub(crate) fn has_component_payload(doc: &Document) -> bool {
    if !doc.components.is_empty() {
        return true;
    }
    fn walk(nodes: &[Node]) -> bool {
        nodes.iter().any(|n| {
            n.instance.is_some() || n.key != 0 || (n.instance.is_none() && walk(&n.children))
        })
    }
    walk(&doc.nodes)
}

// ---------------------------------------------------------------------------
// Override resolution (§6.2 normative resolver, §7.1 eligibility)
// ---------------------------------------------------------------------------

/// Resolve an override path owned by an instance of
/// (`owner_component`, `owner_variant`). Returns the target authored
/// node and its containing family/variant. Lineage is part of
/// identity: a segment whose family does not match the current
/// family never resolves, however the numeric keys coincide.
pub(crate) fn resolve_override<'a>(
    components: &'a [ComponentDef],
    owner_component: u64,
    owner_variant: u64,
    path: &[OverrideSegment],
) -> Option<(&'a Node, u64, u64)> {
    if path.is_empty() || path.len() as u32 > MAX_REF_DEPTH {
        return None;
    }
    let (mut family, mut variant_id) = (owner_component, owner_variant);
    for (i, segment) in path.iter().enumerate() {
        if segment.component != family {
            return None;
        }
        let def = find_component(components, family)?;
        let variant = find_variant(def, variant_id)?;
        let node = authored_by_key(variant, segment.key)?;
        if i + 1 == path.len() {
            // Roots and instance nodes are never override endpoints.
            if node.key == variant.root.key || node.instance.is_some() {
                return None;
            }
            return Some((node, family, variant_id));
        }
        let nested = node.instance.as_ref()?;
        family = nested.component;
        variant_id = nested.variant;
    }
    None
}

/// §7.1 value-kind eligibility for a resolved target.
pub(crate) fn override_eligible(target: &Node, value: &OverrideValue) -> bool {
    if target.instance.is_some() {
        return false;
    }
    match value {
        OverrideValue::Text(_) | OverrideValue::FontSize(_) => target.kind == NodeKind::Text,
        OverrideValue::Fill(_) => true,
        OverrideValue::Layout(_) => target.kind == NodeKind::Frame && target.layout.is_some(),
    }
}

pub(crate) fn override_value_domain(value: &OverrideValue) -> Result<(), String> {
    match value {
        OverrideValue::Text(s) => {
            if s.len() as u64 > MAX_TEXT_BYTES {
                return Err("override text exceeds 1 MiB cap".into());
            }
        }
        OverrideValue::FontSize(v) => {
            if !v.is_finite() || *v <= 0.0 || *v > 1e6 {
                return Err(format!("override font size {v} outside domain (0, 1e6]"));
            }
        }
        OverrideValue::Layout(layout) => {
            let values = [
                layout.gap,
                layout.padding.left,
                layout.padding.right,
                layout.padding.top,
                layout.padding.bottom,
            ];
            if values
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1e6).contains(v))
            {
                return Err("override layout gap/padding outside domain 0..=1e6".into());
            }
        }
        OverrideValue::Fill(_) => {}
    }
    Ok(())
}

/// Validate one instance's stored override set against its referenced
/// variant (§10.2): resolvable, eligible, in-domain, no duplicate
/// `(path, kind)`.
fn validate_overrides(
    components: &[ComponentDef],
    owner: &InstanceRef,
    what: &str,
) -> Result<(), String> {
    let mut seen: HashSet<(Vec<OverrideSegment>, u8)> = HashSet::new();
    for ov in &owner.overrides {
        if ov.path.is_empty() {
            return Err(format!("{what}: override with empty path"));
        }
        if !seen.insert((ov.path.clone(), ov.value.kind_tag())) {
            return Err(format!("{what}: duplicate override for path/kind"));
        }
        override_value_domain(&ov.value).map_err(|e| format!("{what}: {e}"))?;
        let (target, _, _) = resolve_override(components, owner.component, owner.variant, &ov.path)
            .ok_or_else(|| format!("{what}: override path does not resolve"))?;
        if !override_eligible(target, &ov.value) {
            return Err(format!("{what}: override kind invalid for target"));
        }
    }
    Ok(())
}

impl Document {
    /// §7.4 transactional revalidation closure, model-level: prune
    /// every stored override (canvas + definitions, transitive) that
    /// no longer resolves to an eligible target, returning the pruned
    /// count. Load never calls this (invalid overrides are a load
    /// error, §10.2); mutation operations that can invalidate
    /// overrides call it inside their undo transaction.
    pub fn revalidate_overrides(&mut self) -> usize {
        // Resolve against a snapshot of the registry while mutating
        // owners in place (definitions contain owners too).
        let components = self.components.clone();
        let mut pruned = 0usize;
        fn prune_list(components: &[ComponentDef], owner: &mut InstanceRef, pruned: &mut usize) {
            let mut seen: HashSet<(Vec<OverrideSegment>, u8)> = HashSet::new();
            owner.overrides.retain(|ov| {
                let keep = seen.insert((ov.path.clone(), ov.value.kind_tag()))
                    && override_value_domain(&ov.value).is_ok()
                    && resolve_override(components, owner.component, owner.variant, &ov.path)
                        .map(|(target, _, _)| override_eligible(target, &ov.value))
                        .unwrap_or(false);
                if !keep {
                    *pruned += 1;
                }
                keep
            });
        }
        fn walk_canvas(components: &[ComponentDef], nodes: &mut [Node], pruned: &mut usize) {
            for n in nodes {
                if let Some(inst) = &mut n.instance {
                    prune_list(components, inst, pruned);
                } else {
                    walk_canvas(components, &mut n.children, pruned);
                }
            }
        }
        fn walk_authored(components: &[ComponentDef], node: &mut Node, pruned: &mut usize) {
            if let Some(inst) = &mut node.instance {
                prune_list(components, inst, pruned);
                return;
            }
            for child in &mut node.children {
                walk_authored(components, child, pruned);
            }
        }
        walk_canvas(&components, &mut self.nodes, &mut pruned);
        for def in &mut self.components {
            for variant in &mut def.variants {
                walk_authored(&components, &mut variant.root, &mut pruned);
            }
        }
        pruned
    }
}

// ---------------------------------------------------------------------------
// Bounded accounting (§6.2): memoized expansion summaries per variant
// over the dependency DAG. All arithmetic saturates at cap+1 so
// counting stops at the budget and never allocates proportional to
// the excess. Override adjustments are accounted on top of the
// memoized base summary.
// ---------------------------------------------------------------------------

fn sat_add(a: u64, b: u64, cap: u64) -> u64 {
    a.saturating_add(b).min(cap + 1)
}

/// Exact JSON-escaped length of a string payload (serde_json rules:
/// quote/backslash and \b\f\n\r\t escape to 2, other control chars
/// to \u00XX = 6, everything else is raw UTF-8).
pub(crate) fn escaped_len(s: &str) -> u64 {
    let mut total = 0u64;
    for ch in s.chars() {
        total = total.saturating_add(match ch {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8() as u64,
        });
    }
    total
}

fn node_serialized_bound(name: &str, text: &str, depth: u64) -> u64 {
    NODE_SERIALIZED_FIXED
        .saturating_add(INDENT_PER_DEPTH.saturating_mul(depth))
        .saturating_add(escaped_len(name))
        .saturating_add(escaped_len(text))
}

fn override_serialized_bound(ov: &Override) -> u64 {
    let value = match &ov.value {
        OverrideValue::Text(s) => escaped_len(s).saturating_add(64),
        OverrideValue::Fill(_) => 128,
        OverrideValue::FontSize(_) => 64,
        OverrideValue::Layout(_) => 512,
    };
    512u64
        .saturating_add(512u64.saturating_mul(ov.path.len() as u64))
        .saturating_add(value)
}

fn overrides_serialized_bound(overrides: &[Override]) -> u64 {
    overrides.iter().fold(0u64, |acc, ov| {
        acc.saturating_add(override_serialized_bound(ov))
    })
}

/// Expansion cost of one materialized instance of a variant (base:
/// no outer overrides). `serialized` is relative to the instance at
/// depth 0 and excludes the instance node's own name/text/overrides
/// (the caller adds those, plus `INDENT_PER_DEPTH * depth * nodes`).
#[derive(Clone, Copy, Debug, Default)]
struct Summary {
    nodes: u64,
    bytes: u64,
    serialized: u64,
    /// Composed depth of the expanded instance tree (instance = 1).
    depth: u32,
    /// Component-reference depth (this component = 1).
    ref_depth: u32,
}

struct Accountant<'a> {
    components: &'a [ComponentDef],
    memo: HashMap<(u64, u64), Summary>,
    visiting: HashSet<(u64, u64)>,
}

impl<'a> Accountant<'a> {
    fn new(components: &'a [ComponentDef]) -> Self {
        Self {
            components,
            memo: HashMap::new(),
            visiting: HashSet::new(),
        }
    }

    /// Base summary for one variant, memoized. `ref_depth` is the
    /// reference depth of the chain reaching this variant (1 for a
    /// canvas instance); exceeding the cap or closing a cycle is an
    /// error before recursing further (bounded work on hostile DAGs).
    fn variant_summary(
        &mut self,
        component: u64,
        variant: u64,
        ref_depth: u32,
    ) -> Result<Summary, String> {
        if ref_depth > MAX_REF_DEPTH {
            return Err(format!("component reference depth exceeds {MAX_REF_DEPTH}"));
        }
        if let Some(s) = self.memo.get(&(component, variant)) {
            // A memoized summary reached through a deeper chain must
            // still respect the depth cap from this entry point.
            if ref_depth + s.ref_depth - 1 > MAX_REF_DEPTH {
                return Err(format!("component reference depth exceeds {MAX_REF_DEPTH}"));
            }
            return Ok(*s);
        }
        if !self.visiting.insert((component, variant)) {
            return Err("component dependency cycle".into());
        }
        let result = self.compute_variant_summary(component, variant, ref_depth);
        self.visiting.remove(&(component, variant));
        let summary = result?;
        // Per-variant materializability (§6.2): every variant must
        // expand within caps as a single instance, used or not.
        if summary.nodes > MAX_EXPANDED_NODES
            || summary.bytes > MAX_EXPANDED_BYTES
            || summary.serialized > MAX_SERIALIZED_BYTES
            || summary.depth > MAX_COMPOSED_DEPTH
        {
            return Err(format!(
                "variant {variant} of component {component} is not materializable within caps \
                 ({} nodes, {} bytes, depth {})",
                summary.nodes, summary.bytes, summary.depth
            ));
        }
        self.memo.insert((component, variant), summary);
        Ok(summary)
    }

    fn compute_variant_summary(
        &mut self,
        component: u64,
        variant: u64,
        ref_depth: u32,
    ) -> Result<Summary, String> {
        let def = find_component(self.components, component)
            .ok_or_else(|| format!("unknown component {component}"))?;
        let var = find_variant(def, variant)
            .ok_or_else(|| format!("unknown variant {variant} of component {component}"))?;
        // Instance node itself (name/text/overrides added by caller).
        let mut total = Summary {
            nodes: 1,
            bytes: NODE_OVERHEAD,
            serialized: node_serialized_bound("", "", 0),
            depth: 1,
            ref_depth: 1,
        };
        for child in &var.root.children {
            let part = self.authored_contribution(child, component, variant, ref_depth, 1)?;
            total.nodes = sat_add(total.nodes, part.nodes, MAX_EXPANDED_NODES);
            total.bytes = sat_add(total.bytes, part.bytes, MAX_EXPANDED_BYTES);
            total.serialized = sat_add(total.serialized, part.serialized, MAX_SERIALIZED_BYTES);
            total.depth = total.depth.max(1 + part.depth);
            total.ref_depth = total.ref_depth.max(part.ref_depth);
        }
        Ok(total)
    }

    /// Expanded contribution of one authored node inside a variant,
    /// at relative depth `rel_depth` below the instance root.
    /// `owner_*` identifies the containing variant for override
    /// adjustment of nested instances.
    fn authored_contribution(
        &mut self,
        node: &Node,
        _owner_component: u64,
        _owner_variant: u64,
        ref_depth: u32,
        rel_depth: u32,
    ) -> Result<Summary, String> {
        if rel_depth > MAX_COMPOSED_DEPTH {
            return Err(format!("composed depth exceeds {MAX_COMPOSED_DEPTH}"));
        }
        if let Some(inst) = &node.instance {
            let base = self.variant_summary(inst.component, inst.variant, ref_depth + 1)?;
            let adjusted = self.adjust(base, inst, &inst.overrides);
            return Ok(Summary {
                nodes: adjusted.nodes,
                bytes: sat_add(adjusted.bytes, node.name.len() as u64, MAX_EXPANDED_BYTES),
                serialized: sat_add(
                    sat_add(
                        adjusted.serialized,
                        INDENT_PER_DEPTH
                            .saturating_mul(rel_depth as u64)
                            .saturating_mul(adjusted.nodes),
                        MAX_SERIALIZED_BYTES,
                    ),
                    escaped_len(&node.name)
                        .saturating_add(overrides_serialized_bound(&inst.overrides)),
                    MAX_SERIALIZED_BYTES,
                ),
                depth: adjusted.depth,
                // Nested chain depth relative to the containing
                // variant: the nested instance adds one reference.
                ref_depth: 1 + adjusted.ref_depth,
            });
        }
        let mut total = Summary {
            nodes: 1,
            bytes: NODE_OVERHEAD
                .saturating_add(node.name.len() as u64)
                .saturating_add(node.text.len() as u64),
            serialized: node_serialized_bound(&node.name, &node.text, rel_depth as u64),
            depth: 1,
            ref_depth: 0,
        };
        for child in &node.children {
            let part = self.authored_contribution(
                child,
                _owner_component,
                _owner_variant,
                ref_depth,
                rel_depth + 1,
            )?;
            total.nodes = sat_add(total.nodes, part.nodes, MAX_EXPANDED_NODES);
            total.bytes = sat_add(total.bytes, part.bytes, MAX_EXPANDED_BYTES);
            total.serialized = sat_add(total.serialized, part.serialized, MAX_SERIALIZED_BYTES);
            total.depth = total.depth.max(1 + part.depth);
            total.ref_depth = total.ref_depth.max(part.ref_depth);
        }
        Ok(total)
    }

    /// Account effective overrides on top of a base summary. Only
    /// text payloads change expanded/serialized bytes; fill/font/
    /// layout replacements are inside the fixed node skeleton
    /// allowance. The override payload itself is serialized in the
    /// instance ref and counted by the caller, not here.
    fn adjust(&self, base: Summary, owner: &InstanceRef, overrides: &[Override]) -> Summary {
        let mut out = base;
        for ov in overrides {
            if let OverrideValue::Text(new_text) = &ov.value {
                let replaced = self.effective_text(owner, &ov.path);
                let (new_raw, old_raw) = (new_text.len() as i128, replaced.len() as i128);
                // Never decrement a saturated (over-cap) total: the
                // true value is unknown above the cap, so a text
                // delta must not admit it back under the cap.
                if out.bytes <= MAX_EXPANDED_BYTES {
                    out.bytes = (out.bytes as i128 + (new_raw - old_raw))
                        .clamp(0, (MAX_EXPANDED_BYTES + 1) as i128)
                        as u64;
                }
                if out.serialized <= MAX_SERIALIZED_BYTES {
                    let delta = escaped_len(new_text) as i128 - escaped_len(replaced) as i128;
                    out.serialized = (out.serialized as i128 + delta)
                        .clamp(0, (MAX_SERIALIZED_BYTES + 1) as i128)
                        as u64;
                }
            }
        }
        out
    }

    /// Text currently effective at an override path before an outer
    /// override replaces it: the innermost stored text override for
    /// the same target, else the master text. Empty when the path
    /// does not resolve (validation reports that separately).
    fn effective_text<'b>(&'b self, owner: &InstanceRef, path: &[OverrideSegment]) -> &'b str {
        let (mut family, mut variant_id) = (owner.component, owner.variant);
        // Outermost stored text override for this target wins over
        // deeper stored ones (§6.2 outer-wins), so the first suffix
        // match found while descending is the effective value.
        let mut candidate: Option<&str> = None;
        for (i, segment) in path.iter().enumerate() {
            if segment.component != family {
                return "";
            }
            let Some(def) = find_component(self.components, family) else {
                return "";
            };
            let Some(variant) = find_variant(def, variant_id) else {
                return "";
            };
            let Some(node) = authored_by_key(variant, segment.key) else {
                return "";
            };
            if i + 1 == path.len() {
                return candidate.unwrap_or(&node.text);
            }
            let Some(nested) = &node.instance else {
                return "";
            };
            if candidate.is_none() {
                for ov in &nested.overrides {
                    if ov.path.as_slice() == &path[i + 1..] {
                        if let OverrideValue::Text(s) = &ov.value {
                            candidate = Some(s);
                        }
                    }
                }
            }
            family = nested.component;
            variant_id = nested.variant;
        }
        ""
    }

    /// Summary for a canvas instance with its stored overrides.
    fn instance_summary(&mut self, inst: &InstanceRef) -> Result<Summary, String> {
        let base = self.variant_summary(inst.component, inst.variant, 1)?;
        Ok(self.adjust(base, inst, &inst.overrides))
    }
}

// ---------------------------------------------------------------------------
// Load validation (§10.2) + caps (§6.2). Pure: no mutation, bounded
// traversal, never panics on hostile input. Returns the maximum id
// in the document so the caller can raise `next_id` before rebuild.
// ---------------------------------------------------------------------------

const COORD: f32 = 1e6;
const OFFSET: f32 = 2e6;
const SIZE_MAX: f32 = 1e6;

fn check(v: f32, lo: f32, hi: f32, what: &str, id: u64) -> Result<(), String> {
    if v.is_finite() && v >= lo && v <= hi {
        Ok(())
    } else {
        Err(format!(
            "node {id}: {what} {v} outside supported domain {lo}..={hi}"
        ))
    }
}

/// Geometry/sizing/layout domain checks shared by authored canvas
/// and authored master nodes (RFC 0001 §8.2 domains).
fn check_authored_domains(n: &Node) -> Result<(), String> {
    check(n.w, 1.0, SIZE_MAX, "w", n.id)?;
    check(n.h, 1.0, SIZE_MAX, "h", n.id)?;
    // Instance text/font/layout are projection cache (§5.1/§10.2):
    // accepted as-is and overwritten by resolve, never validated.
    if n.instance.is_some() {
        for axis in [&n.sizing.width, &n.sizing.height] {
            if axis.mode == SizeMode::Fill {
                check(axis.basis, 1.0, SIZE_MAX, "fill basis", n.id)?;
            } else if axis.basis != 0.0 {
                return Err(format!("node {}: basis on non-Fill axis", n.id));
            }
        }
        if let Some(o) = n.offset {
            check(o.x, -OFFSET, OFFSET, "offset.x", n.id)?;
            check(o.y, -OFFSET, OFFSET, "offset.y", n.id)?;
        }
        return Ok(());
    }
    if n.text.len() as u64 > MAX_TEXT_BYTES {
        return Err(format!("node {}: text exceeds 1 MiB cap", n.id));
    }
    if n.kind == NodeKind::Text
        && (!n.font_size.is_finite() || n.font_size <= 0.0 || n.font_size > SIZE_MAX)
    {
        return Err(format!(
            "node {}: font_size {} outside domain (0, 1e6]",
            n.id, n.font_size
        ));
    }
    for axis in [&n.sizing.width, &n.sizing.height] {
        if axis.mode == SizeMode::Fill {
            check(axis.basis, 1.0, SIZE_MAX, "fill basis", n.id)?;
        } else if axis.basis != 0.0 {
            return Err(format!("node {}: basis on non-Fill axis", n.id));
        }
    }
    if let Some(l) = n.layout {
        check(l.gap, 0.0, SIZE_MAX, "gap", n.id)?;
        for (v, name) in [
            (l.padding.left, "padding.left"),
            (l.padding.right, "padding.right"),
            (l.padding.top, "padding.top"),
            (l.padding.bottom, "padding.bottom"),
        ] {
            check(v, 0.0, SIZE_MAX, name, n.id)?;
        }
    }
    if let Some(o) = n.offset {
        check(o.x, -OFFSET, OFFSET, "offset.x", n.id)?;
        check(o.y, -OFFSET, OFFSET, "offset.y", n.id)?;
    }
    Ok(())
}

struct Validator<'a> {
    doc: &'a Document,
    ids: HashSet<u64>,
    max_id: u64,
    authored_nodes: u64,
    authored_bytes: u64,
    serialized: u64,
}

impl<'a> Validator<'a> {
    fn register_id(&mut self, id: u64, what: &str) -> Result<(), String> {
        if id == 0 || id == u64::MAX {
            return Err(format!("{what} id {id} outside allocator domain"));
        }
        if !self.ids.insert(id) {
            return Err(format!("duplicate id {id} ({what})"));
        }
        self.max_id = self.max_id.max(id);
        Ok(())
    }

    fn add_authored(&mut self, bytes: u64) {
        self.authored_bytes = sat_add(self.authored_bytes, bytes, MAX_AUTHORED_BYTES);
    }

    fn add_serialized(&mut self, bytes: u64) {
        self.serialized = sat_add(self.serialized, bytes, MAX_SERIALIZED_BYTES);
    }

    /// Validate one authored master tree (a variant root).
    /// `depth` is authored depth (root = 1), capped so recursion is
    /// bounded regardless of in-memory tree depth.
    fn validate_master_node(
        &mut self,
        node: &Node,
        def: &ComponentDef,
        keys: &mut HashSet<u64>,
        parent_freeform: Option<bool>,
        depth: u32,
    ) -> Result<(), String> {
        if depth > MAX_COMPOSED_DEPTH {
            return Err(format!(
                "component {}: authored depth exceeds {MAX_COMPOSED_DEPTH}",
                def.id
            ));
        }
        self.register_id(node.id, "master node")?;
        self.authored_nodes = sat_add(self.authored_nodes, 1, MAX_AUTHORED_NODES);
        self.add_authored(
            NODE_OVERHEAD
                .saturating_add(node.name.len() as u64)
                .saturating_add(node.text.len() as u64),
        );
        // Serialized depth: components>def>variants>variant>root is
        // ~6 JSON levels above the authored tree.
        self.add_serialized(node_serialized_bound(
            &node.name,
            &node.text,
            depth as u64 + 6,
        ));
        if node.key == 0 {
            return Err(format!("node {}: authored master node with key 0", node.id));
        }
        if node.key >= def.next_key {
            return Err(format!(
                "node {}: key {} >= next_key {} of component {}",
                node.id, node.key, def.next_key, def.id
            ));
        }
        if !keys.insert(node.key) {
            return Err(format!(
                "component {}: duplicate template key {} in variant",
                def.id, node.key
            ));
        }
        if !node.children.is_empty() && node.kind != NodeKind::Frame {
            return Err(format!("node {}: children only valid on Frame", node.id));
        }
        if node.layout.is_some() && node.kind != NodeKind::Frame {
            return Err(format!("node {}: layout only valid on Frame", node.id));
        }
        match parent_freeform {
            None => {
                // Variant root.
                if node.kind != NodeKind::Frame {
                    return Err(format!("variant root {} is not a Frame", node.id));
                }
                if node.instance.is_some() {
                    return Err(format!("variant root {} carries an instance ref", node.id));
                }
                if node.offset.is_some() {
                    return Err(format!("variant root {} carries an offset", node.id));
                }
                check(node.x, -COORD, COORD, "x", node.id)?;
                check(node.y, -COORD, COORD, "y", node.id)?;
            }
            Some(true) => {
                check(node.x, -OFFSET, OFFSET, "cache x", node.id)?;
                check(node.y, -OFFSET, OFFSET, "cache y", node.id)?;
                if node.offset.is_none() {
                    return Err(format!(
                        "node {}: freeform child missing offset in master tree",
                        node.id
                    ));
                }
            }
            Some(false) => {
                check(node.x, -OFFSET, OFFSET, "cache x", node.id)?;
                check(node.y, -OFFSET, OFFSET, "cache y", node.id)?;
                if node.offset.is_some() {
                    return Err(format!("node {}: offset on managed child", node.id));
                }
            }
        }
        check_authored_domains(node)?;
        if let Some(inst) = &node.instance {
            if node.kind != NodeKind::Frame {
                return Err(format!("node {}: instance only valid on Frame", node.id));
            }
            if !node.children.is_empty() {
                return Err(format!(
                    "node {}: nested instance in a definition stores cache children",
                    node.id
                ));
            }
            self.validate_instance_ref(inst, &format!("node {}", node.id))?;
            self.add_authored(overrides_authored_bytes(&inst.overrides));
            self.add_serialized(overrides_serialized_bound(&inst.overrides));
            return Ok(());
        }
        let freeform = node.layout.is_none();
        for child in &node.children {
            self.validate_master_node(child, def, keys, Some(freeform), depth + 1)?;
        }
        Ok(())
    }

    fn validate_instance_ref(&self, inst: &InstanceRef, what: &str) -> Result<(), String> {
        let def = find_component(&self.doc.components, inst.component)
            .ok_or_else(|| format!("{what}: unknown component {}", inst.component))?;
        if find_variant(def, inst.variant).is_none() {
            return Err(format!(
                "{what}: unknown variant {} of component {}",
                inst.variant, inst.component
            ));
        }
        validate_overrides(&self.doc.components, inst, what)
    }

    fn validate_definitions(&mut self) -> Result<(), String> {
        let mut names: HashSet<&str> = HashSet::new();
        for def in &self.doc.components {
            self.register_id(def.id, "component")?;
            if !names.insert(def.name.as_str()) {
                return Err(format!("duplicate component name {:?}", def.name));
            }
            if def.variants.is_empty() {
                return Err(format!("component {} has no variants", def.id));
            }
            if def.next_key == 0 {
                return Err(format!("component {}: next_key is 0", def.id));
            }
            self.add_authored(
                DEF_OVERHEAD
                    .saturating_add(def.name.len() as u64)
                    .saturating_add(
                        def.axes
                            .iter()
                            .map(|a| {
                                128 + a.name.len() as u64
                                    + a.values.iter().map(|v| v.len() as u64 + 32).sum::<u64>()
                            })
                            .sum::<u64>(),
                    ),
            );
            self.add_serialized(
                1024u64
                    .saturating_add(escaped_len(&def.name))
                    .saturating_add(
                        def.axes
                            .iter()
                            .map(|a| {
                                512 + escaped_len(&a.name)
                                    + a.values.iter().map(|v| escaped_len(v) + 64).sum::<u64>()
                            })
                            .sum::<u64>(),
                    ),
            );
            // Axes: unique names, non-empty duplicate-free values.
            let mut axis_names: HashSet<&str> = HashSet::new();
            for axis in &def.axes {
                if !axis_names.insert(axis.name.as_str()) {
                    return Err(format!(
                        "component {}: duplicate axis name {:?}",
                        def.id, axis.name
                    ));
                }
                if axis.values.is_empty() {
                    return Err(format!(
                        "component {}: axis {:?} has no values",
                        def.id, axis.name
                    ));
                }
                let mut values: HashSet<&str> = HashSet::new();
                for value in &axis.values {
                    if !values.insert(value.as_str()) {
                        return Err(format!(
                            "component {}: duplicate value {:?} on axis {:?}",
                            def.id, value, axis.name
                        ));
                    }
                }
            }
            if find_variant(def, def.default_variant).is_none() {
                return Err(format!(
                    "component {}: default_variant {} not in variants",
                    def.id, def.default_variant
                ));
            }
            let mut combos: HashSet<Vec<(String, String)>> = HashSet::new();
            for variant in &def.variants {
                self.register_id(variant.id, "variant")?;
                // Props match axes exactly (order-independent).
                if variant.props.len() != def.axes.len() {
                    return Err(format!(
                        "variant {}: props do not match axes of component {}",
                        variant.id, def.id
                    ));
                }
                let mut canonical: Vec<(String, String)> = Vec::new();
                for axis in &def.axes {
                    let entries: Vec<&String> = variant
                        .props
                        .iter()
                        .filter(|(name, _)| name == &axis.name)
                        .map(|(_, value)| value)
                        .collect();
                    if entries.len() != 1 || !axis.values.contains(entries[0]) {
                        return Err(format!(
                            "variant {}: prop for axis {:?} missing, duplicated, or unknown value",
                            variant.id, axis.name
                        ));
                    }
                    canonical.push((axis.name.clone(), entries[0].clone()));
                }
                if !combos.insert(canonical) {
                    return Err(format!(
                        "component {}: duplicate variant prop combination",
                        def.id
                    ));
                }
                self.add_authored(
                    DEF_OVERHEAD.saturating_add(
                        variant
                            .props
                            .iter()
                            .map(|(k, v)| 64 + k.len() as u64 + v.len() as u64)
                            .sum::<u64>(),
                    ),
                );
                self.add_serialized(
                    512u64.saturating_add(
                        variant
                            .props
                            .iter()
                            .map(|(k, v)| 128 + escaped_len(k) + escaped_len(v))
                            .sum::<u64>(),
                    ),
                );
                let mut keys: HashSet<u64> = HashSet::new();
                self.validate_master_node(&variant.root, def, &mut keys, None, 1)?;
            }
        }
        Ok(())
    }

    /// Validate authored canvas + count document-wide expansion.
    /// Cache children get only resource/id checks (§10.2): stale
    /// cache content is discarded by the authoritative rebuild.
    fn validate_canvas(&mut self, accountant: &mut Accountant) -> Result<(), String> {
        let mut expanded_nodes = 0u64;
        let mut expanded_bytes = 0u64;
        // Iterative authored walk with parent context; cache subtrees
        // are counted with an explicit stack (bounded by caps).
        struct Frame<'a> {
            node: &'a Node,
            parent_freeform: Option<bool>,
            depth: u32,
        }
        let mut stack: Vec<Frame> = self
            .doc
            .nodes
            .iter()
            .rev()
            .map(|node| Frame {
                node,
                parent_freeform: None,
                depth: 1,
            })
            .collect();
        while let Some(frame) = stack.pop() {
            let node = frame.node;
            if frame.depth > MAX_COMPOSED_DEPTH {
                return Err(format!("composed depth exceeds {MAX_COMPOSED_DEPTH}"));
            }
            self.register_id(node.id, "canvas node")?;
            self.authored_nodes = sat_add(self.authored_nodes, 1, MAX_AUTHORED_NODES);
            self.add_authored(
                NODE_OVERHEAD
                    .saturating_add(node.name.len() as u64)
                    .saturating_add(node.text.len() as u64),
            );
            if node.key != 0 {
                return Err(format!(
                    "node {}: template key outside a variant tree",
                    node.id
                ));
            }
            if !node.children.is_empty() && node.kind != NodeKind::Frame {
                return Err(format!("node {}: children only valid on Frame", node.id));
            }
            if node.layout.is_some() && node.kind != NodeKind::Frame {
                return Err(format!("node {}: layout only valid on Frame", node.id));
            }
            match frame.parent_freeform {
                None => {
                    check(node.x, -COORD, COORD, "x", node.id)?;
                    check(node.y, -COORD, COORD, "y", node.id)?;
                    if node.offset.is_some() {
                        return Err(format!("node {}: offset on top-level node", node.id));
                    }
                }
                Some(true) => {
                    check(node.x, -OFFSET, OFFSET, "cache x", node.id)?;
                    check(node.y, -OFFSET, OFFSET, "cache y", node.id)?;
                    if node.offset.is_none() {
                        return Err(format!(
                            "node {}: freeform child missing offset in v2 document",
                            node.id
                        ));
                    }
                }
                Some(false) => {
                    check(node.x, -OFFSET, OFFSET, "cache x", node.id)?;
                    check(node.y, -OFFSET, OFFSET, "cache y", node.id)?;
                    if node.offset.is_some() {
                        return Err(format!("node {}: offset on managed child", node.id));
                    }
                }
            }
            check_authored_domains(node)?;
            if let Some(inst) = &node.instance {
                if node.kind != NodeKind::Frame {
                    return Err(format!("node {}: instance only valid on Frame", node.id));
                }
                self.validate_instance_ref(inst, &format!("node {}", node.id))?;
                self.add_authored(overrides_authored_bytes(&inst.overrides));
                // Authoritative expansion totals (not the stale cache).
                let summary = accountant.instance_summary(inst)?;
                if frame.depth + summary.depth - 1 > MAX_COMPOSED_DEPTH {
                    return Err(format!("composed depth exceeds {MAX_COMPOSED_DEPTH}"));
                }
                expanded_nodes = sat_add(expanded_nodes, summary.nodes, MAX_EXPANDED_NODES);
                expanded_bytes = sat_add(
                    expanded_bytes,
                    summary.bytes.saturating_add(node.name.len() as u64),
                    MAX_EXPANDED_BYTES,
                );
                self.add_serialized(
                    summary
                        .serialized
                        .saturating_add(
                            INDENT_PER_DEPTH
                                .saturating_mul(frame.depth as u64)
                                .saturating_mul(summary.nodes),
                        )
                        .saturating_add(escaped_len(&node.name))
                        .saturating_add(overrides_serialized_bound(&inst.overrides)),
                );
                // Stale cache: resource + id safety only.
                self.validate_cache(&node.children)?;
            } else {
                expanded_nodes = sat_add(expanded_nodes, 1, MAX_EXPANDED_NODES);
                expanded_bytes = sat_add(
                    expanded_bytes,
                    NODE_OVERHEAD
                        .saturating_add(node.name.len() as u64)
                        .saturating_add(node.text.len() as u64),
                    MAX_EXPANDED_BYTES,
                );
                self.add_serialized(node_serialized_bound(
                    &node.name,
                    &node.text,
                    frame.depth as u64,
                ));
                let freeform = node.layout.is_none();
                for child in node.children.iter().rev() {
                    stack.push(Frame {
                        node: child,
                        parent_freeform: Some(freeform),
                        depth: frame.depth + 1,
                    });
                }
            }
            if expanded_nodes > MAX_EXPANDED_NODES {
                return Err(format!("expanded node count exceeds {MAX_EXPANDED_NODES}"));
            }
            if expanded_bytes > MAX_EXPANDED_BYTES {
                return Err("expanded materialization exceeds 256 MiB cap".into());
            }
        }
        Ok(())
    }

    fn validate_cache(&mut self, roots: &[Node]) -> Result<(), String> {
        let mut count = 0u64;
        let mut bytes = 0u64;
        let mut stack: Vec<&Node> = roots.iter().collect();
        while let Some(node) = stack.pop() {
            count += 1;
            if count > MAX_EXPANDED_NODES {
                return Err("serialized cache exceeds expanded node cap".into());
            }
            bytes = bytes
                .saturating_add(NODE_OVERHEAD)
                .saturating_add(node.name.len() as u64)
                .saturating_add(node.text.len() as u64);
            if bytes > MAX_EXPANDED_BYTES {
                return Err("serialized cache exceeds expanded byte cap".into());
            }
            self.register_id(node.id, "cache node")?;
            stack.extend(node.children.iter());
        }
        Ok(())
    }
}

fn overrides_authored_bytes(overrides: &[Override]) -> u64 {
    overrides
        .iter()
        .map(|ov| {
            let value = match &ov.value {
                OverrideValue::Text(s) => s.len() as u64,
                _ => 64,
            };
            128u64
                .saturating_add(32u64.saturating_mul(ov.path.len() as u64))
                .saturating_add(value)
        })
        .sum()
}

/// Full §10.2 validation for a document with component payload.
/// Also computes every variant summary, which enforces cycles,
/// reference/composed depth, per-variant materializability, and the
/// byte budgets with memoized DAG accounting (§6.2).
pub(crate) fn validate_component_document(doc: &Document) -> Result<u64, String> {
    validate_with_bound(doc).map(|(max_id, _)| max_id)
}

/// Admission bound for canonical serialized size (§6.2); exposed
/// for the dominance regression test.
#[cfg(test)]
pub(crate) fn serialized_admission_bound(doc: &Document) -> Result<u64, String> {
    validate_with_bound(doc).map(|(_, bound)| bound)
}

fn validate_with_bound(doc: &Document) -> Result<(u64, u64), String> {
    let mut validator = Validator {
        doc,
        ids: HashSet::new(),
        max_id: 0,
        authored_nodes: 0,
        authored_bytes: 0,
        serialized: 1024, // document skeleton + next_id/schema at max width
    };
    validator.validate_definitions()?;
    let mut accountant = Accountant::new(&doc.components);
    // Every variant materializable, whether used on canvas or not.
    for def in &doc.components {
        for variant in &def.variants {
            accountant.variant_summary(def.id, variant.id, 1)?;
        }
    }
    validator.validate_canvas(&mut accountant)?;
    if validator.authored_nodes > MAX_AUTHORED_NODES {
        return Err(format!("authored node count exceeds {MAX_AUTHORED_NODES}"));
    }
    if validator.authored_bytes > MAX_AUTHORED_BYTES {
        return Err("aggregate authored payload exceeds 64 MiB cap".into());
    }
    if validator.serialized > MAX_SERIALIZED_BYTES {
        return Err("canonical serialized size exceeds 512 MiB cap".into());
    }
    Ok((validator.max_id, validator.serialized))
}

// ---------------------------------------------------------------------------
// Expansion + resolve (§8.1). Structural expansion is
// measurer-independent; geometry is the existing layout solver over
// the expanded tree. Cache ids are preserved by semantic identity
// (§6.3): same instance, same component lineage key path, same kind,
// and (for nested instance nodes) same referenced component — a
// variant switch preserves, a component swap retires.
// ---------------------------------------------------------------------------

/// Semantic identity of a cache node within one outermost instance:
/// lineage key path, kind, and referenced component for instance
/// nodes (0 for plain nodes).
type CacheIdentity = (Vec<OverrideSegment>, NodeKind, u64);

fn index_old_cache(
    children: &[Node],
    family: u64,
    prefix: &mut Vec<OverrideSegment>,
    index: &mut HashMap<CacheIdentity, u64>,
) {
    for node in children {
        prefix.push(OverrideSegment {
            key: node.key,
            component: family,
        });
        let referenced = node.instance.as_ref().map(|i| i.component).unwrap_or(0);
        // First occurrence wins; duplicate stale identities are
        // discarded with the rest of the stale cache.
        index
            .entry((prefix.clone(), node.kind, referenced))
            .or_insert(node.id);
        let child_family = node
            .instance
            .as_ref()
            .map(|i| i.component)
            .unwrap_or(family);
        index_old_cache(&node.children, child_family, prefix, index);
        prefix.pop();
    }
}

/// Merge stored overrides with outer overrides (outer wins on
/// `(path, kind)` conflict, §6.2). Order is deterministic: base
/// order, replacements in place, new outer entries appended.
fn merge_overrides(base: &[Override], outer: Vec<Override>) -> Vec<Override> {
    let mut merged: Vec<Override> = base.to_vec();
    for ov in outer {
        if let Some(existing) = merged
            .iter_mut()
            .find(|e| e.path == ov.path && e.value.kind_tag() == ov.value.kind_tag())
        {
            existing.value = ov.value;
        } else {
            merged.push(ov);
        }
    }
    merged
}

pub(crate) struct Expander<'a> {
    pub(crate) components: &'a [ComponentDef],
    pub(crate) measurer: &'a dyn TextMeasurer,
}

impl<'a> Expander<'a> {
    /// Expand one instance: build cache children from the variant
    /// root with `effective` overrides applied, and return them with
    /// the root projection (fill/layout). Built node ids are
    /// placeholders (0); the caller assigns reused/fresh ids by
    /// walking semantic identities (§6.3).
    pub(crate) fn expand_instance(
        &self,
        inst: &InstanceRef,
        effective: &[Override],
        prefix: &[OverrideSegment],
    ) -> (Vec<Node>, Color, Option<AutoLayout>) {
        let def = find_component(self.components, inst.component).expect("validated");
        let variant = find_variant(def, inst.variant).expect("validated");
        let root = &variant.root;
        let children = root
            .children
            .iter()
            .map(|child| self.expand_authored(child, inst.component, effective, prefix))
            .collect();
        (children, root.fill, root.layout)
    }

    fn expand_authored(
        &self,
        authored: &Node,
        family: u64,
        applicable: &[Override],
        prefix: &[OverrideSegment],
    ) -> Node {
        let mut node = authored.clone();
        node.id = 0; // placeholder; assigned by identity walk
        node.key = authored.key;
        let mut path: Vec<OverrideSegment> = prefix.to_vec();
        path.push(OverrideSegment {
            key: authored.key,
            component: family,
        });
        if let Some(nested) = &authored.instance {
            // Outer overrides addressed through this boundary merge
            // over the nested instance's stored overrides.
            let outer: Vec<Override> = applicable
                .iter()
                .filter(|ov| {
                    ov.path.len() > 1
                        && ov.path[0].component == family
                        && ov.path[0].key == authored.key
                })
                .map(|ov| Override {
                    path: ov.path[1..].to_vec(),
                    value: ov.value.clone(),
                })
                .collect();
            let effective = merge_overrides(&nested.overrides, outer);
            let effective_ref = InstanceRef {
                component: nested.component,
                variant: nested.variant,
                overrides: effective.clone(),
            };
            let (children, fill, layout) = self.expand_instance(&effective_ref, &effective, &path);
            node.children = children;
            node.fill = fill;
            node.layout = layout;
            node.text = String::new();
            node.font_size = 16.0;
            node.instance = Some(effective_ref);
            self.apply_hug_extent(&mut node);
        } else {
            // Direct overrides targeting this node (single-segment
            // path in this family; plain ancestors do not consume
            // segments, §6.2).
            for ov in applicable {
                if ov.path.len() == 1
                    && ov.path[0].component == family
                    && ov.path[0].key == authored.key
                {
                    match &ov.value {
                        OverrideValue::Text(s) => node.text = s.clone(),
                        OverrideValue::Fill(c) => node.fill = *c,
                        OverrideValue::FontSize(v) => node.font_size = *v,
                        OverrideValue::Layout(l) => node.layout = Some(*l),
                    }
                }
            }
            node.children = authored
                .children
                .iter()
                .map(|child| self.expand_authored(child, family, applicable, &path))
                .collect();
        }
        node
    }

    /// Hug instance of a non-auto root hugs to its cache children's
    /// extent (§8.2). The solver treats freeform-frame Hug as Fixed
    /// at stored size (RFC 0001 §5.3), so materialize the extent
    /// into `w/h` here; detach and legacy readers then reproduce it
    /// exactly. Auto roots hug through the solver's content extent.
    fn apply_hug_extent(&self, node: &mut Node) {
        if node.layout.is_some() {
            return;
        }
        let (w, h) = self.hug_extent(&node.children, node.sizing);
        if let Some(w) = w {
            node.w = w;
        }
        if let Some(h) = h {
            node.h = h;
        }
    }

    pub(crate) fn hug_extent(
        &self,
        children: &[Node],
        sizing: crate::LayoutSizing,
    ) -> (Option<f32>, Option<f32>) {
        let hug_w = sizing.width.mode == SizeMode::Hug;
        let hug_h = sizing.height.mode == SizeMode::Hug;
        if !hug_w && !hug_h {
            return (None, None);
        }
        let (mut extent_w, mut extent_h) = (1.0f64, 1.0f64);
        for child in children {
            let intrinsic = crate::solver::intrinsic_size(child, self.measurer);
            let offset = child.offset.unwrap_or_default();
            extent_w = extent_w.max(f64::from(offset.x) + intrinsic.0);
            extent_h = extent_h.max(f64::from(offset.y) + intrinsic.1);
        }
        (
            hug_w.then(|| extent_w.clamp(1.0, 1e6) as f32),
            hug_h.then(|| extent_h.clamp(1.0, 1e6) as f32),
        )
    }
}

impl Document {
    /// True when the document carries component payload (registry or
    /// canvas instances). Component-free documents keep exactly the
    /// pre-PR29 behavior and validation (§10.2 cap applicability).
    pub fn has_components(&self) -> bool {
        has_component_payload(self)
    }

    /// Cache-descendant test (§9): true when `id` sits inside an
    /// instance's expanded cache. The instance node itself is not a
    /// cache descendant.
    pub fn is_cache_descendant(&self, id: u64) -> bool {
        fn walk(nodes: &[Node], inside: bool, id: u64) -> bool {
            nodes.iter().any(|n| {
                (inside && n.id == id) || walk(&n.children, inside || n.instance.is_some(), id)
            })
        }
        walk(&self.nodes, false, id)
    }

    /// Outermost authored instance containing `id` in its cache, if
    /// any (§9: first click on cache selects the instance).
    pub fn outermost_instance_ancestor(&self, id: u64) -> Option<u64> {
        fn walk(nodes: &[Node], id: u64, current: Option<u64>) -> Option<u64> {
            for n in nodes {
                if n.id == id {
                    return current;
                }
                let next = if n.instance.is_some() && current.is_none() {
                    Some(n.id)
                } else {
                    current
                };
                if let Some(found) = walk(&n.children, id, next) {
                    return Some(found);
                }
            }
            None
        }
        walk(&self.nodes, id, None)
    }

    /// Marquee selection (§9): authored ids intersecting `rect`, in
    /// preorder hit order. One traversal carries the outermost
    /// instance owner as context — cache hits are represented by
    /// that owner, deduplicated through a `HashSet` (never a linear
    /// scan of the growing result, and no per-hit document lookup).
    /// Once an owner is represented its whole cache subtree is
    /// pruned: every descendant would map to the same id.
    pub fn marquee_selection(&self, rect: Rect) -> Vec<u64> {
        fn walk(
            nodes: &[Node],
            owner: Option<u64>,
            rect: Rect,
            seen: &mut HashSet<u64>,
            out: &mut Vec<u64>,
        ) {
            let (x, y, w, h) = rect;
            for node in nodes {
                if owner.is_some_and(|owner| seen.contains(&owner)) {
                    return;
                }
                let id = owner.unwrap_or(node.id);
                if node.x < x + w
                    && node.right() > x
                    && node.y < y + h
                    && node.bottom() > y
                    && seen.insert(id)
                {
                    out.push(id);
                }
                let child_owner = owner.or_else(|| node.instance.as_ref().map(|_| node.id));
                walk(&node.children, child_owner, rect, seen, out);
            }
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        walk(&self.nodes, None, rect, &mut seen, &mut out);
        out
    }

    /// Select-all authored ids (Ctrl+A, §9): preorder, with cache
    /// subtrees skipped entirely — an instance represents its
    /// cache, so the traversal never descends into one (no
    /// per-id cache-ancestry check).
    pub fn authored_selection_ids(&self) -> Vec<u64> {
        fn walk(nodes: &[Node], out: &mut Vec<u64>) {
            for node in nodes {
                out.push(node.id);
                if node.instance.is_none() {
                    walk(&node.children, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.nodes, &mut out);
        out
    }

    pub fn is_instance(&self, id: u64) -> bool {
        self.find(id).map(|n| n.instance.is_some()).unwrap_or(false)
    }

    /// Create a component from a plain canvas frame (RFC 0002 §9,
    /// PR30 basic wiring): the frame becomes the master root in the
    /// registry and the canvas node is replaced in place by an
    /// instance preserving id, name, placement, offset, and sizing.
    /// Authored nodes get fresh ids and template keys (nested
    /// instances keep their refs, caches stripped). Transactional:
    /// any refusal (non-frame, instance, cache descendant, caps,
    /// allocator) mutates nothing. Returns the component id.
    pub fn create_component_from_frame(&mut self, id: u64) -> Option<u64> {
        let source = self.find(id)?;
        if source.kind != NodeKind::Frame
            || source.instance.is_some()
            || self.is_cache_descendant(id)
        {
            return None;
        }
        fn authored_count(node: &Node) -> u64 {
            1 + if node.instance.is_some() {
                0
            } else {
                node.children.iter().map(authored_count).sum::<u64>()
            }
        }
        let count = authored_count(source) + 2; // component + variant ids
        let backup = self.clone();
        let component_id = self.apply_growth(count, true, |doc, start| {
            let mut next = start;
            let mut alloc = || {
                let id = next;
                next += 1;
                id
            };
            let component_id = alloc();
            let variant_id = alloc();
            // Unique component name from the frame name.
            let base = {
                let n = doc.find(id)?.name.trim().to_string();
                if n.is_empty() {
                    "Component".to_string()
                } else {
                    n
                }
            };
            let mut name = base.clone();
            let mut suffix = 2;
            while doc.components.iter().any(|c| c.name == name) {
                name = format!("{base} {suffix}");
                suffix += 1;
            }
            // Build the authored master tree from a clone.
            let mut root = doc.find(id)?.clone();
            let (root_x, root_y) = (root.x, root.y);
            let root_freeform = root.layout.is_none();
            fn author(
                node: &mut Node,
                next_key: &mut u64,
                alloc: &mut dyn FnMut() -> u64,
                parent_freeform: bool,
                parent_xy: (f32, f32),
            ) {
                node.id = alloc();
                node.key = *next_key;
                *next_key += 1;
                if parent_freeform && node.offset.is_none() {
                    node.offset = Some(crate::Point {
                        x: node.x - parent_xy.0,
                        y: node.y - parent_xy.1,
                    });
                }
                if node.instance.is_some() {
                    node.children.clear();
                    return;
                }
                let freeform = node.kind == NodeKind::Frame && node.layout.is_none();
                let xy = (node.x, node.y);
                for child in &mut node.children {
                    author(child, next_key, alloc, freeform, xy);
                }
            }
            let mut next_key = 1u64;
            // Root first so keys are preorder; root has no offset.
            root.offset = None;
            author(&mut root, &mut next_key, &mut alloc, false, (0.0, 0.0));
            let _ = root_freeform;
            // Normalize root to origin, rebuilding local cached
            // coords from authoritative offsets in f64 (Dot PR30
            // P2: subtracting rounded absolute f32 coords loses
            // small offsets at large origins; canonicalize would
            // then overwrite the valid offset). Nodes without an
            // offset (auto-layout children) keep their relative
            // delta; the solver recomputes them on resolve.
            fn normalize(node: &mut Node, wx: (f64, f64), widened_valid: bool) {
                let orig = (node.x as f64, node.y as f64);
                node.x = wx.0 as f32;
                node.y = wx.1 as f32;
                let stored = (node.x as f64, node.y as f64);
                // Shared origin invariant with canonicalize: the
                // widened sum is authoritative only for a node
                // reached via a freeform offset edge; an
                // offset-less node resets origin to its stored f32.
                let base = if widened_valid { wx } else { stored };
                if node.instance.is_none() {
                    let freeform = node.layout.is_none();
                    for child in &mut node.children {
                        let (child_wx, child_valid) = match (freeform, child.offset) {
                            (true, Some(o)) => ((base.0 + o.x as f64, base.1 + o.y as f64), true),
                            _ => (
                                (
                                    stored.0 + (child.x as f64 - orig.0),
                                    stored.1 + (child.y as f64 - orig.1),
                                ),
                                false,
                            ),
                        };
                        normalize(child, child_wx, child_valid);
                    }
                }
            }
            let _ = (root_x, root_y);
            normalize(&mut root, (0.0, 0.0), true);
            let (fill, layout) = (root.fill, root.layout);
            doc.components.push(ComponentDef {
                id: component_id,
                name,
                axes: Vec::new(),
                variants: vec![Variant {
                    id: variant_id,
                    props: Vec::new(),
                    root,
                }],
                default_variant: variant_id,
                next_key,
            });
            // Replace the canvas frame with its instance in place.
            let node = doc.find_mut(id)?;
            node.instance = Some(InstanceRef {
                component: component_id,
                variant: variant_id,
                overrides: Vec::new(),
            });
            node.children.clear();
            node.fill = fill;
            node.layout = layout;
            node.key = 0;
            Some(component_id)
        })?;
        if !self.resolve() {
            *self = backup;
            return None;
        }
        self.invalidate_authored_revision();
        Some(component_id)
    }

    /// Insert an instance of `component_id`'s default variant at
    /// (x, y) as a top-level node (RFC 0002 D6: Hug per axis when
    /// the root is auto-layout/hug on that axis, else Fixed at root
    /// size). Transactional like `create_component_from_frame`.
    /// Returns the new instance node id.
    pub fn insert_instance(&mut self, component_id: u64, x: f32, y: f32) -> Option<u64> {
        if !x.is_finite() || !y.is_finite() || x.abs() > 1e6 || y.abs() > 1e6 {
            return None;
        }
        let def = find_component(&self.components, component_id)?;
        let variant = find_variant(def, def.default_variant)?;
        let root = &variant.root;
        let hug = |mode: crate::SizeMode| {
            if root.layout.is_some() || mode == crate::SizeMode::Hug {
                crate::AxisSizing::hug()
            } else {
                crate::AxisSizing::fixed()
            }
        };
        let (name, w, h, fill, layout, sizing, variant_id) = (
            def.name.clone(),
            root.w,
            root.h,
            root.fill,
            root.layout,
            crate::LayoutSizing {
                width: hug(root.sizing.width.mode),
                height: hug(root.sizing.height.mode),
            },
            variant.id,
        );
        let backup = self.clone();
        let node_id = self.apply_growth(1, true, |doc, id| {
            let mut node = Node::new(id, NodeKind::Frame, name, x, y, w, h);
            node.fill = fill;
            node.layout = layout;
            node.sizing = sizing;
            node.instance = Some(InstanceRef {
                component: component_id,
                variant: variant_id,
                overrides: Vec::new(),
            });
            doc.nodes.push(node);
            Some(id)
        })?;
        if !self.resolve() {
            *self = backup;
            return None;
        }
        Some(node_id)
    }

    /// Complete resolve pass with the approximate measurer (§8.1).
    pub fn resolve(&mut self) -> bool {
        self.resolve_with(&ApproxTextMeasurer)
    }

    /// Expand every instance (preserving cache ids by semantic
    /// identity), refresh root projections, then run the layout
    /// solver over the expanded tree. Deterministic, idempotent,
    /// and total on a validated document. Returns false with no
    /// mutation when the document violates the §6.2 caps or the
    /// allocator cannot supply the fresh cache ids (§6.3) — caps are
    /// checked before any expansion allocation.
    pub fn resolve_with(&mut self, measurer: &dyn TextMeasurer) -> bool {
        if !self.has_components() {
            self.relayout_with(measurer);
            return true;
        }
        let max_id = match validate_component_document(self) {
            Ok(max_id) => max_id,
            Err(_) => return false,
        };
        // Collect outermost instances and build their new caches
        // before mutating, so allocator preflight is exact.
        struct Pending {
            instance_id: u64,
            children: Vec<Node>,
            fill: Color,
            layout: Option<AutoLayout>,
            hug_extent: Option<(f32, f32)>,
        }
        let expander = Expander {
            components: &self.components,
            measurer,
        };
        let mut pending: Vec<Pending> = Vec::new();
        let mut fresh_needed: u64 = 0;
        fn collect(
            nodes: &[Node],
            expander: &Expander,
            pending: &mut Vec<Pending>,
            fresh_needed: &mut u64,
        ) {
            for node in nodes {
                if let Some(inst) = &node.instance {
                    let mut index: HashMap<CacheIdentity, u64> = HashMap::new();
                    index_old_cache(&node.children, inst.component, &mut Vec::new(), &mut index);
                    let (mut children, fill, layout) =
                        expander.expand_instance(inst, &inst.overrides, &[]);
                    // Assign reused ids by semantic identity; count
                    // fresh placeholders for allocator preflight.
                    fn assign_reused(
                        nodes: &mut [Node],
                        family: u64,
                        prefix: &mut Vec<OverrideSegment>,
                        index: &mut HashMap<CacheIdentity, u64>,
                        fresh_needed: &mut u64,
                    ) {
                        for node in nodes {
                            prefix.push(OverrideSegment {
                                key: node.key,
                                component: family,
                            });
                            let referenced =
                                node.instance.as_ref().map(|i| i.component).unwrap_or(0);
                            let identity = (prefix.clone(), node.kind, referenced);
                            match index.remove(&identity) {
                                Some(id) => node.id = id,
                                None => *fresh_needed += 1,
                            }
                            let child_family = node
                                .instance
                                .as_ref()
                                .map(|i| i.component)
                                .unwrap_or(family);
                            assign_reused(
                                &mut node.children,
                                child_family,
                                prefix,
                                index,
                                fresh_needed,
                            );
                            prefix.pop();
                        }
                    }
                    assign_reused(
                        &mut children,
                        inst.component,
                        &mut Vec::new(),
                        &mut index,
                        fresh_needed,
                    );
                    // Hug extent for a non-auto root (§8.2), computed
                    // on a probe carrying the instance sizing.
                    let hug_extent = if layout.is_none() {
                        let (w, h) = expander.hug_extent(&children, node.sizing);
                        match (w, h) {
                            (None, None) => None,
                            _ => Some((w.unwrap_or(node.w), h.unwrap_or(node.h))),
                        }
                    } else {
                        None
                    };
                    pending.push(Pending {
                        instance_id: node.id,
                        children,
                        fill,
                        layout,
                        hug_extent,
                    });
                } else {
                    collect(&node.children, expander, pending, fresh_needed);
                }
            }
        }
        collect(&self.nodes, &expander, &mut pending, &mut fresh_needed);
        // Allocator preflight (§6.3): fresh ids come from above both
        // the stored counter and every existing id.
        let alloc_start = self.next_id.max(max_id.saturating_add(1));
        let Some(alloc_end) = alloc_start.checked_add(fresh_needed) else {
            return false;
        };
        // Apply: assign fresh ids depth-first in pending order.
        // Track whether any cache's target identity actually
        // changes (Sol PR32): materializing a stale/empty cache
        // or dropping stale entries must invalidate retained
        // override-target windows, while an idempotent resolve
        // (the app's per-render relayout, ids preserved by
        // semantic identity) must not — otherwise no window
        // would ever hit. Identity is exactly what a target
        // row carries: id, key, kind, name, boundary lineage.
        fn cache_identity_changed(old: &[Node], new: &[Node]) -> bool {
            old.len() != new.len()
                || old.iter().zip(new).any(|(o, n)| {
                    o.id != n.id
                        || o.key != n.key
                        || o.kind != n.kind
                        || o.name != n.name
                        || o.instance.as_ref().map(|i| (i.component, i.variant))
                            != n.instance.as_ref().map(|i| (i.component, i.variant))
                        || cache_identity_changed(&o.children, &n.children)
                })
        }
        let mut identity_changed = false;
        let mut next = alloc_start;
        for item in pending {
            let Pending {
                instance_id,
                mut children,
                fill,
                layout,
                hug_extent,
            } = item;
            fn assign_fresh(nodes: &mut [Node], next: &mut u64) {
                for node in nodes {
                    if node.id == 0 {
                        node.id = *next;
                        *next += 1;
                    }
                    assign_fresh(&mut node.children, next);
                }
            }
            assign_fresh(&mut children, &mut next);
            if let Some(node) = self.find_mut(instance_id) {
                identity_changed |= cache_identity_changed(&node.children, &children);
                node.children = children;
                node.fill = fill;
                node.layout = layout;
                node.text = String::new();
                node.font_size = 16.0;
                node.key = 0;
                if let Some((w, h)) = hug_extent {
                    if node.sizing.width.mode == SizeMode::Hug {
                        node.w = w;
                    }
                    if node.sizing.height.mode == SizeMode::Hug {
                        node.h = h;
                    }
                }
            }
        }
        self.next_id = alloc_end.max(self.next_id);
        // Layout solver over the expanded tree (§8.1 step 2).
        self.relayout_with(measurer);
        if identity_changed {
            self.invalidate_authored_revision();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Axis, AxisSizing, Insets, LayoutSizing};

    fn node(id: u64, kind: NodeKind, name: &str, w: f32, h: f32, key: u64) -> Node {
        let mut n = Node::new(id, kind, name.into(), 0.0, 0.0, w, h);
        n.key = key;
        n
    }

    fn auto_h(gap: f32, pad: f32) -> AutoLayout {
        AutoLayout {
            axis: Axis::Horizontal,
            gap,
            padding: Insets::uniform(pad),
            ..Default::default()
        }
    }

    /// Button: auto root (key 1) > icon rect (key 2), label text
    /// (key 3). Two variants sharing keys (Primary/Secondary).
    fn button_def() -> ComponentDef {
        let variant = |id: u64, root_id: u64, value: &str, fill: Color| Variant {
            id,
            props: vec![("Style".into(), value.into())],
            root: {
                let mut root = node(root_id, NodeKind::Frame, "Button", 120.0, 40.0, 1);
                root.fill = fill;
                root.layout = Some(auto_h(8.0, 12.0));
                root.sizing = LayoutSizing {
                    width: AxisSizing::hug(),
                    height: AxisSizing::hug(),
                };
                let icon = node(root_id + 1, NodeKind::Rectangle, "Icon", 16.0, 16.0, 2);
                let mut label = node(root_id + 2, NodeKind::Text, "Label", 60.0, 20.0, 3);
                label.text = "Button".into();
                label.sizing = LayoutSizing {
                    width: AxisSizing::hug(),
                    height: AxisSizing::hug(),
                };
                root.children = vec![icon, label];
                root
            },
        };
        ComponentDef {
            id: 100,
            name: "Button".into(),
            axes: vec![VariantAxis {
                name: "Style".into(),
                values: vec!["Primary".into(), "Secondary".into()],
            }],
            variants: vec![
                variant(101, 110, "Primary", Color::rgb(59, 130, 246)),
                variant(102, 120, "Secondary", Color::rgb(82, 82, 91)),
            ],
            default_variant: 101,
            next_key: 4,
        }
    }

    fn instance_node(
        id: u64,
        name: &str,
        x: f32,
        y: f32,
        component: u64,
        variant: u64,
        overrides: Vec<Override>,
    ) -> Node {
        let mut n = Node::new(id, NodeKind::Frame, name.into(), x, y, 120.0, 40.0);
        n.sizing = LayoutSizing {
            width: AxisSizing::hug(),
            height: AxisSizing::hug(),
        };
        n.instance = Some(InstanceRef {
            component,
            variant,
            overrides,
        });
        n
    }

    fn text_override(path: Vec<(u64, u64)>, text: &str) -> Override {
        Override {
            path: path
                .into_iter()
                .map(|(component, key)| OverrideSegment { key, component })
                .collect(),
            value: OverrideValue::Text(text.into()),
        }
    }

    fn button_doc() -> Document {
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![button_def()];
        doc.nodes = vec![instance_node(
            1,
            "Save button",
            100.0,
            80.0,
            100,
            101,
            vec![text_override(vec![(100, 3)], "Save changes")],
        )];
        doc.next_id = 200;
        doc
    }

    #[test]
    fn resolve_expands_projects_and_applies_override() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        let inst = doc.find(1).unwrap();
        assert_eq!(inst.fill, Color::rgb(59, 130, 246), "root fill projection");
        assert_eq!(
            inst.layout,
            Some(auto_h(8.0, 12.0)),
            "root layout projection"
        );
        assert_eq!(inst.children.len(), 2);
        let label = &inst.children[1];
        assert_eq!(label.text, "Save changes");
        assert_eq!(label.key, 3);
        // Hug width: padding 24 + icon 16 + gap 8 + label measured
        // 12 chars * 0.6 * 16 = 115.2 (approx measurer).
        assert!((inst.w - 163.2).abs() < 0.01, "w={}", inst.w);
        // Idempotent.
        let once = doc.clone();
        assert!(doc.resolve());
        assert_eq!(doc, once);
    }

    #[test]
    fn cold_warm_and_corrupt_cache_resolve_identically() {
        let mut warm = button_doc();
        assert!(warm.resolve());
        let geometry = |doc: &Document| {
            doc.flatten()
                .iter()
                .map(|n| (n.name.clone(), n.x, n.y, n.w, n.h, n.text.clone()))
                .collect::<Vec<_>>()
        };
        let expected = geometry(&warm);
        // Cold: no cache at all.
        let mut cold = button_doc();
        assert!(cold.resolve());
        assert_eq!(geometry(&cold), expected);
        // Corrupt: stale geometry/text/ids in cache are discarded.
        let mut corrupt = warm.clone();
        corrupt.nodes[0].children[1].text = "STALE".into();
        corrupt.nodes[0].children[1].x = -9999.0;
        corrupt.nodes[0].fill = Color::rgb(1, 2, 3);
        assert!(corrupt.resolve());
        assert_eq!(geometry(&corrupt), expected);
        assert_eq!(corrupt.find(1).unwrap().fill, Color::rgb(59, 130, 246));
    }

    #[test]
    fn cache_ids_preserved_on_variant_switch_retired_on_swap() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        let ids_before: Vec<u64> = doc.nodes[0].children.iter().map(|n| n.id).collect();
        // Variant switch within the family: same keys, ids survive.
        doc.nodes[0].instance.as_mut().unwrap().variant = 102;
        assert!(doc.resolve());
        let ids_after: Vec<u64> = doc.nodes[0].children.iter().map(|n| n.id).collect();
        assert_eq!(ids_before, ids_after);
        assert_eq!(doc.find(1).unwrap().fill, Color::rgb(82, 82, 91));
        // Component swap to a coincidentally identical key layout:
        // lineage changes, cache ids retire.
        let mut other = button_def();
        other.id = 300;
        other.name = "Other".into();
        other.variants[0].id = 301;
        other.variants[0].root.id = 310;
        other.variants[0].root.children[0].id = 311;
        other.variants[0].root.children[1].id = 312;
        other.variants.truncate(1);
        other.axes.clear();
        other.variants[0].props.clear();
        other.default_variant = 301;
        doc.components.push(other);
        doc.next_id = 400;
        let inst = doc.nodes[0].instance.as_mut().unwrap();
        inst.component = 300;
        inst.variant = 301;
        inst.overrides = vec![text_override(vec![(300, 3)], "Swapped")];
        // Swap operation (PR32) clears the cache: plain cache nodes
        // carry only template keys, so lineage retirement is the
        // swap operation's job, not resolve's guesswork.
        doc.nodes[0].children.clear();
        assert!(doc.resolve());
        let ids_swapped: Vec<u64> = doc.nodes[0].children.iter().map(|n| n.id).collect();
        assert!(
            ids_swapped.iter().all(|id| !ids_before.contains(id)),
            "swap must retire cache ids: {ids_before:?} -> {ids_swapped:?}"
        );
    }

    #[test]
    fn round_trip_byte_stable_and_schema_v2() {
        let doc = button_doc();
        let json = doc.to_json().unwrap();
        assert!(json.contains("\"schema_version\": 2"));
        assert!(json.contains("\"components\""));
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.to_json().unwrap(), json, "save-load-save byte-stable");
        assert_eq!(back.schema_version, 2);
        // Component-free documents carry no new fields.
        let mut plain = Document::new();
        plain.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        let plain_json = plain.to_json().unwrap();
        assert!(!plain_json.contains("components"));
        assert!(!plain_json.contains("instance"));
        assert!(!plain_json.contains("\"key\""));
        assert!(!plain_json.contains("schema_version"));
    }

    #[test]
    fn schema_v1_component_payload_rejected() {
        let doc = button_doc();
        let json = doc
            .to_json()
            .unwrap()
            .replace("\"schema_version\": 2", "\"schema_version\": 1");
        assert!(Document::from_json(&json).is_err());
    }

    #[test]
    fn key_allocator_persists_never_derived_from_max() {
        // Keys 1..3 exist; next_key 10 means keys 4..9 were deleted.
        // A derived max+1 counter would resurrect key 4.
        let mut doc = button_doc();
        doc.components[0].next_key = 10;
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.components[0].next_key, 10);
        // Override authored against Primary resolves in Secondary
        // (shared template keys across the variant family).
        let target = resolve_override(
            &back.components,
            100,
            102,
            &[OverrideSegment {
                key: 3,
                component: 100,
            }],
        );
        assert_eq!(target.unwrap().0.kind, NodeKind::Text);
    }

    /// A (200) contains instance of B (210) at key 7; B and C (220)
    /// both have a Text at key 4. Canvas instance of A overrides
    /// [(A,7),(B,4)].
    fn nested_doc() -> Document {
        let leaf = |id: u64, variant: u64, root_id: u64, name: &str| ComponentDef {
            id,
            name: name.into(),
            axes: vec![],
            variants: vec![Variant {
                id: variant,
                props: vec![],
                root: {
                    let mut root = node(root_id, NodeKind::Frame, name, 100.0, 40.0, 1);
                    root.layout = Some(auto_h(0.0, 8.0));
                    let mut label = node(root_id + 1, NodeKind::Text, "Label", 50.0, 20.0, 4);
                    label.text = "leaf".into();
                    label.sizing = LayoutSizing {
                        width: AxisSizing::hug(),
                        height: AxisSizing::hug(),
                    };
                    root.children = vec![label];
                    root
                },
            }],
            default_variant: variant,
            next_key: 5,
        };
        let a = ComponentDef {
            id: 200,
            name: "A".into(),
            axes: vec![],
            variants: vec![Variant {
                id: 201,
                props: vec![],
                root: {
                    let mut root = node(202, NodeKind::Frame, "A", 140.0, 60.0, 1);
                    root.layout = Some(auto_h(0.0, 10.0));
                    let mut nested = instance_node(
                        203,
                        "nested B",
                        0.0,
                        0.0,
                        210,
                        211,
                        vec![text_override(vec![(210, 4)], "inner")],
                    );
                    nested.key = 7;
                    root.children = vec![nested];
                    root
                },
            }],
            default_variant: 201,
            next_key: 8,
        };
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![a, leaf(210, 211, 212, "B"), leaf(220, 221, 222, "C")];
        doc.nodes = vec![instance_node(
            1,
            "A instance",
            0.0,
            0.0,
            200,
            201,
            vec![text_override(vec![(200, 7), (210, 4)], "outer")],
        )];
        doc.next_id = 300;
        doc
    }

    #[test]
    fn nested_override_outer_wins_master_untouched() {
        let mut doc = nested_doc();
        assert!(doc.resolve());
        let nested = &doc.nodes[0].children[0];
        assert_eq!(nested.children[0].text, "outer");
        // Merged effective overrides live only in the cache ref.
        assert_eq!(
            nested.instance.as_ref().unwrap().overrides[0].value,
            OverrideValue::Text("outer".into())
        );
        let stored = &doc.components[0].variants[0].root.children[0]
            .instance
            .as_ref()
            .unwrap()
            .overrides;
        assert_eq!(stored[0].value, OverrideValue::Text("inner".into()));
    }

    #[test]
    fn nested_swap_lineage_prunes_never_transfers() {
        let mut doc = nested_doc();
        assert!(doc.resolve());
        // Master edit: A's nested instance swaps B -> C. C has a
        // Text at the same numeric key 4; lineage must not transfer.
        let nested = &mut doc.components[0].variants[0].root.children[0];
        let inst = nested.instance.as_mut().unwrap();
        inst.component = 220;
        inst.variant = 221;
        inst.overrides = vec![text_override(vec![(220, 4)], "inner C")];
        // Load validation rejects the now-dangling outer override
        // (load never prunes).
        let raw = serde_json::to_string(&doc).unwrap();
        assert!(Document::from_json(&raw).is_err());
        // Transactional revalidation prunes exactly it, then the
        // document saves and reopens.
        assert_eq!(doc.revalidate_overrides(), 1);
        assert!(doc.nodes[0].instance.as_ref().unwrap().overrides.is_empty());
        let json = doc.to_json().unwrap();
        assert!(Document::from_json(&json).is_ok());
    }

    #[test]
    fn layout_disable_prune_then_save_load() {
        // Descendant auto frame with a Layout override; disabling
        // its auto-layout in the master invalidates the override.
        let mut doc = button_doc();
        doc.nodes[0].instance.as_mut().unwrap().overrides = vec![Override {
            path: vec![OverrideSegment {
                key: 3,
                component: 100,
            }],
            value: OverrideValue::Layout(auto_h(4.0, 4.0)),
        }];
        // Label is Text: Layout override invalid from the start.
        assert!(doc.to_json().is_err());
        // Point it at a descendant auto frame instead.
        let root = &mut doc.components[0].variants[0].root;
        let mut row = node(130, NodeKind::Frame, "Row", 80.0, 24.0, 9);
        row.layout = Some(auto_h(2.0, 2.0));
        root.children.push(row);
        doc.components[0].next_key = 10;
        doc.nodes[0].instance.as_mut().unwrap().overrides[0].path[0].key = 9;
        assert!(doc.to_json().is_ok());
        doc.components[0].variants[0].root.children[2].layout = None;
        let raw = serde_json::to_string(&doc).unwrap();
        assert!(Document::from_json(&raw).is_err(), "load never prunes");
        assert_eq!(doc.revalidate_overrides(), 1);
        let json = doc.to_json().unwrap();
        assert!(Document::from_json(&json).is_ok());
    }

    #[test]
    fn override_validation_rejects() {
        let seg = |key: u64| OverrideSegment {
            key,
            component: 100,
        };
        let cases: Vec<Vec<Override>> = vec![
            // Empty path.
            vec![Override {
                path: vec![],
                value: OverrideValue::Text("x".into()),
            }],
            // Unresolvable key.
            vec![text_override(vec![(100, 99)], "x")],
            // Wrong family lineage.
            vec![text_override(vec![(999, 3)], "x")],
            // Root target.
            vec![text_override(vec![(100, 1)], "x")],
            // Duplicate (path, kind).
            vec![
                text_override(vec![(100, 3)], "a"),
                text_override(vec![(100, 3)], "b"),
            ],
            // Text on a rectangle.
            vec![text_override(vec![(100, 2)], "x")],
            // FontSize on a rectangle.
            vec![Override {
                path: vec![seg(2)],
                value: OverrideValue::FontSize(20.0),
            }],
            // FontSize out of domain.
            vec![Override {
                path: vec![seg(3)],
                value: OverrideValue::FontSize(0.0),
            }],
            vec![Override {
                path: vec![seg(3)],
                value: OverrideValue::FontSize(f32::NAN),
            }],
            // Layout on a non-auto frame (icon is a rectangle; use
            // label text for kind mismatch and a layout value with
            // negative gap on the root's child frame case below).
            vec![Override {
                path: vec![seg(3)],
                value: OverrideValue::Layout(auto_h(1.0, 1.0)),
            }],
        ];
        for overrides in cases {
            let mut doc = button_doc();
            doc.nodes[0].instance.as_mut().unwrap().overrides = overrides;
            let raw = serde_json::to_string(&doc).unwrap();
            assert!(
                Document::from_json(&raw).is_err(),
                "must reject: {:?}",
                doc.nodes[0].instance.as_ref().unwrap().overrides
            );
        }
        // Layout override with out-of-domain gap on an auto frame.
        let mut doc = button_doc();
        let mut row = node(130, NodeKind::Frame, "Row", 80.0, 24.0, 9);
        row.layout = Some(auto_h(2.0, 2.0));
        doc.components[0].variants[0].root.children.push(row);
        doc.components[0].next_key = 10;
        doc.nodes[0].instance.as_mut().unwrap().overrides = vec![Override {
            path: vec![seg(9)],
            value: OverrideValue::Layout(AutoLayout {
                gap: -1.0,
                ..auto_h(0.0, 0.0)
            }),
        }];
        assert!(doc.to_json().is_err());
        // Fill override on any non-instance node is valid.
        let mut doc = button_doc();
        doc.nodes[0].instance.as_mut().unwrap().overrides = vec![Override {
            path: vec![seg(2)],
            value: OverrideValue::Fill(Color::rgb(1, 2, 3)),
        }];
        assert!(doc.resolve());
        assert_eq!(doc.nodes[0].children[0].fill, Color::rgb(1, 2, 3));
    }

    #[test]
    fn definition_validation_rejects() {
        let mut cases: Vec<Document> = Vec::new();
        let mut d = button_doc();
        d.components[0].variants.clear();
        cases.push(d);
        let mut d = button_doc();
        d.components[0].default_variant = 999;
        cases.push(d);
        let mut d = button_doc();
        d.components[0].variants[1].props = vec![("Style".into(), "Primary".into())];
        cases.push(d); // duplicate combination
        let mut d = button_doc();
        d.components[0].variants[0].props = vec![("Style".into(), "Nope".into())];
        cases.push(d); // unknown value
        let mut d = button_doc();
        d.components[0].axes.push(VariantAxis {
            name: "Style".into(),
            values: vec!["X".into()],
        });
        cases.push(d); // duplicate axis
        let mut d = button_doc();
        d.components[0].variants[0].root.children[0].key = 3;
        cases.push(d); // duplicate key in variant
        let mut d = button_doc();
        d.components[0].variants[0].root.children[0].key = 0;
        cases.push(d); // key 0 authored
        let mut d = button_doc();
        d.components[0].next_key = 3;
        cases.push(d); // key >= next_key
        let mut d = button_doc();
        d.components[0].variants[0].root.instance = Some(InstanceRef {
            component: 100,
            variant: 101,
            overrides: vec![],
        });
        cases.push(d); // root instance
        let mut d = button_doc();
        d.nodes[0].instance.as_mut().unwrap().component = 999;
        cases.push(d); // unknown component
        let mut d = button_doc();
        let mut dup = button_def();
        dup.id = 400;
        dup.variants[0].id = 401;
        dup.variants[0].root.id = 410;
        dup.variants[0].root.children[0].id = 411;
        dup.variants[0].root.children[1].id = 412;
        dup.variants.truncate(1);
        dup.default_variant = 401;
        d.components.push(dup);
        d.next_id = 500;
        cases.push(d); // duplicate component name
        for doc in cases {
            let raw = serde_json::to_string(&doc).unwrap();
            assert!(Document::from_json(&raw).is_err());
        }
        // Nested instance storing cache children in a definition.
        let mut doc = nested_doc();
        doc.components[0].variants[0].root.children[0].children =
            vec![node(900, NodeKind::Rectangle, "cache", 1.0, 1.0, 1)];
        doc.next_id = 1000;
        let raw = serde_json::to_string(&doc).unwrap();
        assert!(Document::from_json(&raw).is_err());
        // Dependency cycle A -> B -> A.
        let mut doc = nested_doc();
        doc.nodes[0].instance.as_mut().unwrap().overrides.clear();
        doc.components[0].variants[0].root.children[0]
            .instance
            .as_mut()
            .unwrap()
            .overrides
            .clear();
        let b_root = &mut doc.components[1].variants[0].root;
        b_root.children.clear();
        let mut back = instance_node(950, "back to A", 0.0, 0.0, 200, 201, vec![]);
        back.key = 9;
        b_root.children = vec![back];
        doc.components[1].next_key = 10;
        doc.next_id = 1000;
        let raw = serde_json::to_string(&doc).unwrap();
        let err = Document::from_json(&raw).unwrap_err();
        assert!(err.contains("cycle") || err.contains("depth"), "{err}");
    }

    #[test]
    fn stale_cache_loads_authored_invalid_rejects() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        // Corrupt every cache annotation: stale text, geometry, a
        // nested ref to a deleted component inside the cache, and
        // bogus template keys. Load must discard and rebuild.
        doc.nodes[0].children[1].text = "STALE".into();
        doc.nodes[0].children[1].key = 777;
        doc.nodes[0].children[0].instance = Some(InstanceRef {
            component: 9999,
            variant: 9999,
            overrides: vec![text_override(vec![(9999, 1)], "ghost")],
        });
        let raw = serde_json::to_string(&doc).unwrap();
        let back = Document::from_json(&raw).unwrap();
        assert_eq!(back.nodes[0].children[1].text, "Save changes");
        assert_eq!(back.nodes[0].children[1].key, 3);
        assert!(back.nodes[0].children[0].instance.is_none());
        // Duplicate cache id is id-safety corruption: rejected.
        let mut doc = button_doc();
        assert!(doc.resolve());
        doc.nodes[0].children[0].id = 1;
        let raw = serde_json::to_string(&doc).unwrap();
        assert!(Document::from_json(&raw).is_err());
    }

    #[test]
    fn legacy_large_text_loads_component_caps_apply_only_with_components() {
        // Component-free legacy document: 2 MiB text still loads.
        let mut doc = Document::new();
        let id = doc.create(NodeKind::Text, 0.0, 0.0, 100.0, 20.0);
        doc.set_text(id, &"x".repeat(2 * 1024 * 1024));
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.find(id).unwrap().text.len(), 2 * 1024 * 1024);
        // Same payload inside a master: 1 MiB cap rejects.
        let mut doc = button_doc();
        doc.components[0].variants[0].root.children[1].text = "x".repeat(1024 * 1024 + 1);
        assert!(doc.to_json().is_err());
    }

    fn branching_doc(levels: u32, leaf_text: String) -> Document {
        // Leaf component with one big text; each level's root holds
        // two instances of the previous level (binary DAG).
        let mut components = Vec::new();
        let mut next = 1000u64;
        let mut alloc = || {
            next += 1;
            next
        };
        let leaf_id = alloc();
        let leaf_variant = alloc();
        let root_id = alloc();
        let text_id = alloc();
        components.push(ComponentDef {
            id: leaf_id,
            name: "Leaf".into(),
            axes: vec![],
            variants: vec![Variant {
                id: leaf_variant,
                props: vec![],
                root: {
                    let mut root = node(root_id, NodeKind::Frame, "Leaf", 100.0, 40.0, 1);
                    root.layout = Some(auto_h(0.0, 0.0));
                    let mut label = node(text_id, NodeKind::Text, "Label", 50.0, 20.0, 2);
                    label.text = leaf_text;
                    root.children = vec![label];
                    root
                },
            }],
            default_variant: leaf_variant,
            next_key: 3,
        });
        let (mut prev, mut prev_variant) = (leaf_id, leaf_variant);
        for level in 0..levels {
            let id = alloc();
            let variant = alloc();
            let root_id = alloc();
            let a_id = alloc();
            let b_id = alloc();
            components.push(ComponentDef {
                id,
                name: format!("Level{level}"),
                axes: vec![],
                variants: vec![Variant {
                    id: variant,
                    props: vec![],
                    root: {
                        let mut root = node(root_id, NodeKind::Frame, "Level", 100.0, 40.0, 1);
                        root.layout = Some(auto_h(0.0, 0.0));
                        let mut a = instance_node(a_id, "a", 0.0, 0.0, prev, prev_variant, vec![]);
                        a.key = 2;
                        let mut b = instance_node(b_id, "b", 0.0, 0.0, prev, prev_variant, vec![]);
                        b.key = 3;
                        root.children = vec![a, b];
                        root
                    },
                }],
                default_variant: variant,
                next_key: 4,
            });
            prev = id;
            prev_variant = variant;
        }
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = components;
        doc.nodes = vec![instance_node(
            1,
            "top",
            0.0,
            0.0,
            prev,
            prev_variant,
            vec![],
        )];
        doc.next_id = next + 1;
        doc
    }

    #[test]
    fn byte_amplification_dag_rejected_without_expansion() {
        // 10 binary levels: ~2k expanded nodes (under node cap) but
        // the 1 MiB leaf text replicates 1024x = 1 GiB of cache.
        let mut doc = branching_doc(10, "x".repeat(1024 * 1024));
        let err = doc.to_json().unwrap_err();
        assert!(
            err.contains("materializable") || err.contains("256 MiB"),
            "{err}"
        );
        assert!(!doc.resolve(), "resolve must refuse before allocating");
        assert!(doc.nodes[0].children.is_empty(), "no expansion attempted");
    }

    #[test]
    fn serialized_control_char_amplification_rejected() {
        // 100 instances of a 1 MiB control-char text master: raw
        // expanded bytes 100 MiB (under cap), escaped canonical
        // JSON 600 MiB (over the 512 MiB serialized cap).
        let mut doc = branching_doc(0, "\u{1}".repeat(1024 * 1024));
        let (component, variant) = {
            let inst = doc.nodes[0].instance.as_ref().unwrap();
            (inst.component, inst.variant)
        };
        doc.nodes = (0..100u64)
            .map(|i| {
                instance_node(
                    i + 1,
                    "inst",
                    (i % 10) as f32 * 110.0,
                    (i / 10) as f32 * 50.0,
                    component,
                    variant,
                    vec![],
                )
            })
            .collect();
        let err = doc.to_json().unwrap_err();
        assert!(err.contains("serialized"), "{err}");
        assert!(!doc.resolve());
    }

    #[test]
    fn canvas_nodes_count_toward_authored_cap() {
        // 60k master + 60k canvas authored nodes > 100k cap, while
        // expanded (canvas only) stays under its own cap.
        let mut doc = button_doc();
        let root = &mut doc.components[0].variants[0].root;
        root.children = (0..60_000u64)
            .map(|i| node(1_000 + i, NodeKind::Rectangle, "c", 1.0, 1.0, i + 2))
            .collect();
        doc.components[0].next_key = 60_002;
        doc.nodes = (0..60_000u64)
            .map(|i| {
                Node::new(
                    100_000 + i,
                    NodeKind::Rectangle,
                    "r".into(),
                    0.0,
                    0.0,
                    1.0,
                    1.0,
                )
            })
            .collect();
        doc.next_id = 200_000;
        let err = validate_component_document(&doc).unwrap_err();
        assert!(err.contains("authored node count"), "{err}");
    }

    #[test]
    fn saturated_serialized_not_admitted_by_text_override() {
        // Variant with 100 x 1MiB control-char texts: serialized
        // ~600MiB saturated; an override shrinking one text must
        // not bring the saturated total back under the cap.
        let mut doc = branching_doc(0, "\u{1}".repeat(1024 * 1024));
        let (component, variant) = {
            let inst = doc.nodes[0].instance.as_ref().unwrap();
            (inst.component, inst.variant)
        };
        // Grow the master to 100 such text children (keys 2..=101).
        let def = doc
            .components
            .iter_mut()
            .find(|d| d.id == component)
            .unwrap();
        let root = &mut def.variants[0].root;
        let template = root.children[0].clone();
        root.children = (0..100u64)
            .map(|i| {
                let mut n = template.clone();
                n.id = 5_000 + i;
                n.key = i + 2;
                n
            })
            .collect();
        def.next_key = 102;
        doc.nodes = vec![instance_node(
            1,
            "inst",
            0.0,
            0.0,
            component,
            variant,
            vec![text_override(vec![(component, 2)], "x")],
        )];
        doc.next_id = 10_000;
        assert!(validate_component_document(&doc).is_err());
        assert!(!doc.resolve());
    }

    #[test]
    fn shared_heavy_dag_validation_is_memoized() {
        // 2000 variants each instantiating one shared 1000-node
        // definition. Memoized summaries make validation linear in
        // authored size; per-variant re-traversal would be 2M node
        // visits with repeated allocation-free counting.
        let mut components = Vec::new();
        let mut next = 10u64;
        let mut alloc = || {
            next += 1;
            next
        };
        let shared = alloc();
        let shared_variant = alloc();
        let shared_root = alloc();
        let mut children = Vec::new();
        for i in 0..1000u64 {
            children.push(node(
                alloc(),
                NodeKind::Rectangle,
                "cell",
                10.0,
                10.0,
                i + 2,
            ));
        }
        components.push(ComponentDef {
            id: shared,
            name: "Shared".into(),
            axes: vec![],
            variants: vec![Variant {
                id: shared_variant,
                props: vec![],
                root: {
                    let mut root = node(shared_root, NodeKind::Frame, "Shared", 100.0, 40.0, 1);
                    root.layout = Some(auto_h(0.0, 0.0));
                    root.children = children;
                    root
                },
            }],
            default_variant: shared_variant,
            next_key: 1002,
        });
        let mut top = (shared, shared_variant);
        for i in 0..2000 {
            let id = alloc();
            let variant = alloc();
            let root_id = alloc();
            let inst_id = alloc();
            components.push(ComponentDef {
                id,
                name: format!("Wrap{i}"),
                axes: vec![],
                variants: vec![Variant {
                    id: variant,
                    props: vec![],
                    root: {
                        let mut root = node(root_id, NodeKind::Frame, "Wrap", 100.0, 40.0, 1);
                        root.layout = Some(auto_h(0.0, 0.0));
                        let mut inst = instance_node(
                            inst_id,
                            "shared",
                            0.0,
                            0.0,
                            shared,
                            shared_variant,
                            vec![],
                        );
                        inst.key = 2;
                        root.children = vec![inst];
                        root
                    },
                }],
                default_variant: variant,
                next_key: 3,
            });
            top = (id, variant);
        }
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = components;
        doc.nodes = vec![instance_node(1, "top", 0.0, 0.0, top.0, top.1, vec![])];
        doc.next_id = next + 1;
        assert!(validate_component_document(&doc).is_ok());
    }

    fn chain_doc(components_count: u32) -> Document {
        // Linear reference chain C0 -> C1 -> ... -> leaf text.
        let mut components = Vec::new();
        let mut next = 1000u64;
        let mut alloc = || {
            next += 1;
            next
        };
        let mut prev: Option<(u64, u64)> = None;
        for i in 0..components_count {
            let id = alloc();
            let variant = alloc();
            let root_id = alloc();
            let child_id = alloc();
            let child = match prev {
                None => {
                    let mut label = node(child_id, NodeKind::Text, "Label", 50.0, 20.0, 2);
                    label.text = "leaf".into();
                    label
                }
                Some((pc, pv)) => {
                    let mut inst = instance_node(child_id, "next", 0.0, 0.0, pc, pv, vec![]);
                    inst.key = 2;
                    inst
                }
            };
            components.push(ComponentDef {
                id,
                name: format!("Chain{i}"),
                axes: vec![],
                variants: vec![Variant {
                    id: variant,
                    props: vec![],
                    root: {
                        let mut root = node(root_id, NodeKind::Frame, "Chain", 100.0, 40.0, 1);
                        root.layout = Some(auto_h(0.0, 0.0));
                        root.children = vec![child];
                        root
                    },
                }],
                default_variant: variant,
                next_key: 3,
            });
            prev = Some((id, variant));
        }
        let (component, variant) = prev.unwrap();
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = components;
        doc.nodes = vec![instance_node(
            1,
            "top",
            0.0,
            0.0,
            component,
            variant,
            vec![],
        )];
        doc.next_id = next + 1;
        doc
    }

    #[test]
    fn depth_caps_enforced() {
        // Reference depth 32 admitted, 33 rejected.
        assert!(validate_component_document(&chain_doc(32)).is_ok());
        let err = validate_component_document(&chain_doc(33)).unwrap_err();
        assert!(err.contains("reference depth"), "{err}");
        // Composed/authored depth 49 in a variant rejected.
        let mut deep = button_doc();
        let mut current = node(900, NodeKind::Rectangle, "leaf", 10.0, 10.0, 50);
        for i in 0..48u64 {
            current.offset = Some(crate::Point { x: 0.0, y: 0.0 });
            let mut frame = node(800 + i, NodeKind::Frame, "nest", 100.0, 100.0, 49 - i);
            frame.children = vec![current];
            current = frame;
        }
        current.key = 1;
        current.offset = None;
        deep.components[0].variants[0].root = current;
        deep.components[0].next_key = 51;
        deep.nodes[0].instance.as_mut().unwrap().overrides.clear();
        deep.next_id = 1000;
        let err = deep.to_json().unwrap_err();
        assert!(err.contains("depth"), "{err}");
    }

    #[test]
    fn allocator_exhaustion_preflighted() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        // All cache ids reusable: resolve works at next_id = MAX.
        doc.next_id = u64::MAX;
        assert!(doc.resolve());
        // Fresh ids needed but none available: atomic refusal.
        doc.nodes[0].children.clear();
        let before = doc.clone();
        assert!(!doc.resolve());
        assert_eq!(doc, before);
    }

    #[test]
    fn growth_edits_preflight_caps_atomically() {
        // Component document exactly at the authored-node cap:
        // 6 master nodes + 1 instance + 99_993 plain canvas nodes.
        // Every growth edit must refuse with zero mutation
        // (including `next_id`), not push the document over the
        // cap and fail later at resolve/save.
        let mut doc = button_doc();
        let frame_id = 1_000u64;
        doc.nodes.push(Node::new(
            frame_id,
            NodeKind::Frame,
            "plain frame".into(),
            500.0,
            0.0,
            100.0,
            100.0,
        ));
        for i in 1..99_993u64 {
            doc.nodes.push(Node::new(
                frame_id + i,
                NodeKind::Rectangle,
                "r".into(),
                0.0,
                0.0,
                1.0,
                1.0,
            ));
        }
        doc.next_id = 200_000;
        assert!(
            validate_component_document(&doc).is_ok(),
            "fixture sits exactly at the cap"
        );
        let clip = crate::Clipboard {
            components: Vec::new(),
            nodes: vec![Node::new(
                7,
                NodeKind::Rectangle,
                "pasted".into(),
                0.0,
                0.0,
                10.0,
                10.0,
            )],
        };

        let mut attempt = doc.clone();
        assert_eq!(
            attempt.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0),
            0,
            "create over cap refused"
        );
        assert_eq!(attempt, doc, "create refusal mutates nothing");

        let mut attempt = doc.clone();
        assert_eq!(
            attempt.create_child(frame_id, NodeKind::Rectangle, 510.0, 10.0, 10.0, 10.0),
            None,
            "insert over cap refused"
        );
        assert_eq!(attempt, doc, "insert refusal mutates nothing");

        let mut attempt = doc.clone();
        assert!(
            attempt.duplicate(&[frame_id]).is_empty(),
            "duplicate over cap refused"
        );
        assert_eq!(attempt, doc, "duplicate refusal mutates nothing");

        let mut attempt = doc.clone();
        assert!(
            attempt.paste(&clip, Some(frame_id)).is_empty(),
            "paste over cap refused"
        );
        assert_eq!(attempt, doc, "paste refusal mutates nothing");

        // Positive control: one node below the cap, growth works
        // and the result still validates.
        doc.nodes.pop();
        let created = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);
        assert_ne!(created, 0);
        assert!(validate_component_document(&doc).is_ok());
    }

    #[test]
    fn set_text_growth_validates_caps_transactionally() {
        // Dot PR29 P2: text growth on a component document is
        // validated against the §6.2 caps before committing; a
        // refusal mutates nothing (including `next_id`), so the
        // app layer can safely record no history for it.
        let mut doc = button_doc();
        let text_id = 300u64;
        let mut text = Node::new(
            text_id,
            NodeKind::Text,
            "plain".into(),
            0.0,
            0.0,
            100.0,
            20.0,
        );
        text.text = "plain".into();
        doc.nodes.push(text);
        doc.next_id = 400;
        assert!(validate_component_document(&doc).is_ok());
        let before = doc.clone();

        // One byte over the 1 MiB per-node text cap: refused.
        assert!(!doc.set_text(text_id, &"x".repeat(1024 * 1024 + 1)));
        assert_eq!(doc, before, "over-cap set_text mutates nothing");

        // Unknown id and instance target: refused, no mutation.
        assert!(!doc.set_text(999_999, "nope"));
        assert!(!doc.set_text(1, "nope"), "instance text is master intent");
        assert_eq!(doc, before);

        // Exactly at the cap succeeds and still validates; the
        // same text again is a no-op success.
        assert!(doc.set_text(text_id, &"x".repeat(1024 * 1024)));
        assert!(validate_component_document(&doc).is_ok());
        assert!(doc.set_text(text_id, &"x".repeat(1024 * 1024)));

        // Component-free documents keep pre-PR29 behavior: the
        // component text cap does not apply.
        let mut legacy = Document::new();
        let id = legacy.create(NodeKind::Text, 0.0, 0.0, 100.0, 20.0);
        assert!(legacy.set_text(id, &"x".repeat(2 * 1024 * 1024)));
    }

    #[test]
    fn set_name_growth_validates_caps_transactionally() {
        // Dot PR29 P2: a rename is growth, so on a component
        // document it is validated against the §6.2 caps before
        // committing; a refusal mutates nothing (including
        // `next_id`), so the app layer records no history for it.
        let mut doc = button_doc();
        let plain_id = 300u64;
        doc.nodes.push(Node::new(
            plain_id,
            NodeKind::Rectangle,
            "plain".into(),
            0.0,
            0.0,
            100.0,
            20.0,
        ));
        doc.next_id = 400;
        assert!(validate_component_document(&doc).is_ok());
        let before = doc.clone();

        // A name alone crossing the 64 MiB authored cap: refused.
        assert!(!doc.set_name(plain_id, &"x".repeat(64 * 1024 * 1024 + 1)));
        assert_eq!(doc, before, "over-cap set_name mutates nothing");

        // Unknown id: refused, no mutation. Same name: no-op
        // success even though validation would also pass.
        assert!(!doc.set_name(999_999, "nope"));
        assert_eq!(doc, before);
        assert!(doc.set_name(plain_id, "plain"));
        assert_eq!(doc, before);

        // Instance rename is allowed (not master intent) and a
        // valid rename still validates afterwards.
        assert!(doc.set_name(1, "Renamed instance"));
        assert!(doc.set_name(plain_id, &"y".repeat(200)));
        assert!(validate_component_document(&doc).is_ok());

        // Already-invalid document: even a small rename is
        // refused rather than compounding the violation.
        doc.components[0].variants[0].root.children[1].text = "x".repeat(1024 * 1024 + 1);
        let invalid = doc.clone();
        assert!(!doc.set_name(plain_id, "small"));
        assert_eq!(doc, invalid);

        // Component-free documents keep pre-PR29 behavior: the
        // component caps do not apply to names either.
        let mut legacy = Document::new();
        let id = legacy.create(NodeKind::Rectangle, 0.0, 0.0, 100.0, 20.0);
        assert!(legacy.set_name(id, &"x".repeat(2 * 1024 * 1024)));
    }

    #[test]
    fn serialized_bound_dominates_actual_with_huge_next_id() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        doc.next_id = 10_000_000_000_000_000_000; // > 10^19
        let bound = serialized_admission_bound(&doc).unwrap();
        let json = doc.to_json().unwrap();
        assert!(
            bound >= json.len() as u64,
            "bound {bound} < actual {}",
            json.len()
        );
        assert!(json.contains("10000000000000000000"));
    }

    #[test]
    fn measurer_independent_admission_byte_stable_per_measurer() {
        let doc = button_doc();
        let wide =
            |text: &str, font_size: f32| (text.chars().count() as f32 * font_size, font_size);
        let json_a = doc.to_json().unwrap();
        let json_b = doc.to_json_with(&wide).unwrap();
        assert_ne!(json_a, json_b, "geometry depends on measurer");
        // Both reopen and re-save byte-stably in their own
        // environment, in both orders.
        let back_a = Document::from_json(&json_a).unwrap();
        assert_eq!(back_a.to_json().unwrap(), json_a);
        assert_eq!(back_a.to_json_with(&wide).unwrap(), json_b);
        let back_b = Document::from_json(&json_b).unwrap();
        assert_eq!(back_b.to_json_with(&wide).unwrap(), json_b);
        assert_eq!(back_b.to_json().unwrap(), json_a);
    }

    #[test]
    fn hug_non_auto_root_extent_and_fixed_instance() {
        // Freeform root: instance Hug = cache children extent.
        let mut doc = button_doc();
        let root = &mut doc.components[0].variants[0].root;
        root.layout = None;
        root.children[0].x = 12.0;
        root.children[0].y = 12.0;
        root.children[0].offset = Some(crate::Point { x: 12.0, y: 12.0 });
        root.children[1].x = 36.0;
        root.children[1].y = 10.0;
        root.children[1].offset = Some(crate::Point { x: 36.0, y: 10.0 });
        assert!(doc.resolve());
        let inst = doc.find(1).unwrap();
        // Label extent: 36 + 115.2 = 151.2 wide; 10 + 19.2 = 29.2.
        assert!((inst.w - 151.2).abs() < 0.01, "w={}", inst.w);
        assert!((inst.h - 29.2).abs() < 0.01, "h={}", inst.h);
        // Fixed instance of a Hug master keeps its fixed size.
        let mut doc = button_doc();
        doc.nodes[0].sizing = LayoutSizing::default();
        doc.nodes[0].w = 240.0;
        doc.nodes[0].h = 60.0;
        assert!(doc.resolve());
        assert_eq!(
            (doc.find(1).unwrap().w, doc.find(1).unwrap().h),
            (240.0, 60.0)
        );
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(
            (back.find(1).unwrap().w, back.find(1).unwrap().h),
            (240.0, 60.0)
        );
    }

    #[test]
    fn mutation_guards_cache_and_instance_clone() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        let cache_label = doc.nodes[0].children[1].id;
        let before = doc.clone();
        assert!(doc.is_cache_descendant(cache_label));
        assert!(!doc.is_cache_descendant(1));
        assert!(!doc.move_node(cache_label, 5.0, 0.0));
        assert!(doc.remove(cache_label).is_none());
        assert!(doc
            .create_child(1, NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0)
            .is_none());
        assert!(doc
            .create_child(cache_label, NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0)
            .is_none());
        assert!(doc.duplicate(&[cache_label]).is_empty());
        let closure = doc.copy(&[1]);
        assert_eq!(closure.nodes.len(), 1, "instance copy carries node");
        assert_eq!(closure.components.len(), 1, "instance copy carries closure");
        assert_eq!(
            doc.copy(&[cache_label]).nodes[0].id,
            1,
            "cache copy normalizes to the instance"
        );
        // Instance payload without definition closure is dangling
        // and refused (§11); copy() supplies the closure instead.
        let clip = crate::Clipboard {
            nodes: vec![doc.nodes[0].clone()],
            components: Vec::new(),
        };
        assert!(
            doc.paste(&clip, None).is_empty(),
            "dangling instance paste refused"
        );
        assert_eq!(doc, before, "refused paste mutates nothing");
        assert!(!doc.enable_auto_layout(1));
        assert!(!doc.disable_auto_layout(1));
        doc.set_fill(1, Color::rgb(1, 1, 1));
        doc.set_text(cache_label, "nope");
        assert!(!doc.set_name(cache_label, "nope"));
        assert_eq!(doc, before, "guards leave the document untouched");
        // Duplicate instance is allowed (RFC 0002 §9 matrix, PR31):
        // the copy stays linked to the same component.
        let dup = doc.duplicate(&[1]);
        assert_eq!(dup.len(), 1, "instance duplicate allowed");
        assert!(doc.is_instance(dup[0]));
        assert!(doc.remove(dup[0]).is_some());
        // Instance itself still moves/renames/deletes like a frame.
        assert!(doc.move_node(1, 10.0, 0.0));
        assert!(doc.set_name(1, "Renamed instance"));
        assert_eq!(doc.find(1).unwrap().name, "Renamed instance");
        // Plain nodes in a component document still duplicate.
        let plain = doc.create(NodeKind::Rectangle, 500.0, 0.0, 10.0, 10.0);
        assert_eq!(doc.duplicate(&[plain]).len(), 1);
    }

    #[test]
    fn clipboard_same_doc_reuse_and_duplicate_override() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        let clip = doc.copy(&[1]);
        assert_eq!(clip.components.len(), 1);
        let mut hist = crate::History::new();
        hist.commit(&doc);
        let pasted = doc.paste(&clip, None);
        assert_eq!(pasted.len(), 1);
        assert_eq!(doc.components.len(), 1, "deep-equal definition reused");
        assert_eq!(
            doc.find(pasted[0])
                .unwrap()
                .instance
                .as_ref()
                .unwrap()
                .component,
            100,
            "pasted instance stays linked to the same definition"
        );
        assert!(doc.resolve());
        assert_eq!(
            doc.find(pasted[0]).unwrap().children[1].text,
            "Save changes"
        );
        // One undo removes exactly the paste.
        assert!(hist.undo(&mut doc));
        assert!(doc.find(pasted[0]).is_none());
        assert!(hist.redo(&mut doc));
        assert!(doc.find(pasted[0]).is_some());
        // Duplicate: same ref, overrides copied, fresh cache ids.
        let dup = doc.duplicate(&[1]);
        assert_eq!(dup.len(), 1);
        let dup_inst = doc.find(dup[0]).unwrap().instance.as_ref().unwrap();
        assert_eq!(dup_inst.component, 100);
        assert_eq!(dup_inst.overrides.len(), 1);
        assert!(doc.resolve());
        assert_eq!(doc.find(dup[0]).unwrap().children[1].text, "Save changes");
        assert_ne!(
            doc.find(dup[0]).unwrap().children[1].id,
            doc.find(1).unwrap().children[1].id,
            "fresh cache ids"
        );
    }

    #[test]
    fn clipboard_cross_doc_import_preserves_keys_and_override() {
        let mut source = button_doc();
        assert!(source.resolve());
        let clip = source.copy(&[1]);
        // Empty target document: definition imported, not dangling.
        let mut target = Document::new();
        let pasted = target.paste(&clip, None);
        assert_eq!(pasted.len(), 1);
        assert_eq!(target.components.len(), 1);
        let imported = &target.components[0];
        assert_ne!(imported.id, 100, "fresh component id on import");
        assert_eq!(imported.name, "Button");
        assert_eq!(imported.next_key, 4, "key allocator preserved");
        assert_eq!(imported.variants.len(), 2);
        assert!(imported.variants.iter().all(|v| v.id != 101 && v.id != 102));
        // Template keys preserved across the import.
        let keys: Vec<u64> = imported.variants[0]
            .root
            .children
            .iter()
            .map(|n| n.key)
            .collect();
        assert_eq!(keys, vec![2, 3]);
        let inst = target.find(pasted[0]).unwrap().instance.as_ref().unwrap();
        assert_eq!(inst.component, imported.id);
        assert_eq!(
            inst.overrides[0].path[0].component, imported.id,
            "segment remapped"
        );
        assert_eq!(inst.overrides[0].path[0].key, 3, "override key preserved");
        assert!(target.resolve());
        assert_eq!(
            target.find(pasted[0]).unwrap().children[1].text,
            "Save changes"
        );
        // Save/load round-trip of the imported document.
        let json = target.to_json().unwrap();
        assert!(Document::from_json(&json).is_ok());
        // Pasting again into the same target reuses the import only
        // if deep-equal under the mapping: clipboard ids (100) do
        // not exist here, so a second import lands suffixed.
        let pasted2 = target.paste(&clip, None);
        assert_eq!(pasted2.len(), 1);
        assert_eq!(target.components.len(), 2);
        assert_eq!(
            target.components[1].name, "Button 2",
            "name collision suffixed"
        );
        assert!(target.resolve());
    }

    #[test]
    fn clipboard_copy_time_changed_dependency_imports_closure() {
        // A -> B nested; copy A instance, then change B in the
        // source. Paste must reflect copy-time B: B imported as
        // B' and A imported as A' pointing at B' (§11 shallow
        // equality is insufficient), never reused A -> current B.
        let mut doc = nested_doc();
        assert!(doc.resolve());
        let clip = doc.copy(&[1]);
        assert_eq!(clip.components.len(), 2, "A + B closure, C excluded");
        // Change B's label after copying.
        let b_label = &mut doc.components[1].variants[0].root.children[0];
        b_label.text = "changed after copy".into();
        let pasted = doc.paste(&clip, None);
        assert_eq!(pasted.len(), 1);
        assert_eq!(doc.components.len(), 5, "A' and B' imported beside A, B, C");
        // Copy the ids/keys out before resolve() needs &mut doc.
        let (inst_component, seg0, seg1) = {
            let inst = doc.find(pasted[0]).unwrap().instance.as_ref().unwrap();
            let path = &inst.overrides[0].path;
            (
                inst.component,
                (path[0].component, path[0].key),
                (path[1].component, path[1].key),
            )
        };
        assert_ne!(inst_component, 200, "A imported, not reused");
        // Outer override segment families remapped to A'/B'.
        assert_eq!(seg0.0, inst_component);
        assert_ne!(seg1.0, 210, "B segment remapped to B'");
        assert_eq!((seg0.1, seg1.1), (7, 4), "keys preserved");
        assert!(doc.resolve());
        // Copy-time inner value still wins through the outer override.
        assert_eq!(
            doc.find(pasted[0]).unwrap().children[0].children[0].text,
            "outer"
        );
        // The imported B' carries the copy-time label, current B the new one.
        let imported_b = doc.components.iter().find(|c| c.id == seg1.0).unwrap();
        assert_eq!(imported_b.variants[0].root.children[0].text, "leaf");
        let json = doc.to_json().unwrap();
        assert!(
            Document::from_json(&json).is_ok(),
            "save/load after closure import"
        );
    }

    #[test]
    fn clipboard_nested_cross_doc_override_remap() {
        let mut source = nested_doc();
        assert!(source.resolve());
        let clip = source.copy(&[1]);
        let mut target = Document::new();
        let pasted = target.paste(&clip, None);
        assert_eq!(pasted.len(), 1);
        assert_eq!(target.components.len(), 2, "only A and B travel");
        assert!(target.resolve());
        assert_eq!(
            target.find(pasted[0]).unwrap().children[0].children[0].text,
            "outer",
            "nested override survives cross-doc paste"
        );
        let json = target.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.to_json().unwrap(), json);
    }

    #[test]
    fn paste_into_master_cycle_and_success() {
        use crate::MasterEditOutcome;
        let mut doc = nested_doc();
        assert!(doc.resolve());
        // Copy canvas A instance; paste into B's master: A depends
        // on B, so B -> A -> B would cycle. Atomic refusal.
        let clip_a = doc.copy(&[1]);
        let b_root = doc.components[1].variants[0].root.id;
        let before = doc.clone();
        let (outcome, ids) = doc.paste_into_master(210, 211, &clip_a, b_root);
        assert_eq!(outcome, MasterEditOutcome::Cycle);
        assert!(ids.is_empty());
        assert_eq!(doc, before, "cycle paste mutates nothing incl. allocators");
        // Direct self-reference: A instance into A's own master.
        let a_root = doc.components[0].variants[0].root.id;
        let (outcome, _) = doc.paste_into_master(200, 201, &clip_a, a_root);
        assert_eq!(outcome, MasterEditOutcome::Cycle);
        assert_eq!(doc, before);
        // Copy B instance out of A's master, paste it back into A:
        // fresh keys, nested instance stays linked to B.
        let nested_id = doc.components[0].variants[0].root.children[0].id;
        let clip_b = doc.copy_from_master(200, 201, &[nested_id]);
        assert_eq!(clip_b.nodes.len(), 1);
        assert_eq!(clip_b.components.len(), 1, "B closure only");
        let next_key_before = doc.components[0].next_key;
        let (outcome, ids) = doc.paste_into_master(200, 201, &clip_b, a_root);
        assert!(
            matches!(outcome, MasterEditOutcome::Changed { .. }),
            "{outcome:?}"
        );
        assert_eq!(ids.len(), 1);
        assert_eq!(doc.components.len(), 3, "B reused, no import");
        let pasted = doc.components[0].variants[0]
            .root
            .children
            .iter()
            .find(|n| n.id == ids[0])
            .unwrap();
        assert_eq!(pasted.instance.as_ref().unwrap().component, 210);
        assert!(pasted.children.is_empty(), "authored nested cache stripped");
        assert!(pasted.key >= next_key_before, "fresh destination key");
        assert!(doc.components[0].next_key > pasted.key);
        assert!(doc.resolve());
        // Master root cannot be copied.
        assert!(doc.copy_from_master(200, 201, &[a_root]).is_empty());
    }

    #[test]
    fn copy_from_master_captures_solved_preview_geometry() {
        // Auto-layout master: both children authored at x=0 (intent
        // only); preview solves A at x=0 w=50, Fill B at x=60 w=140
        // (root 200 - 50 - gap 10). Copying raw authored geometry
        // would paste both overlapping with B at its stale w=10.
        let mut root = node(402, NodeKind::Frame, "Row", 200.0, 40.0, 1);
        root.layout = Some(auto_h(10.0, 0.0));
        let a = node(403, NodeKind::Rectangle, "A", 50.0, 20.0, 2);
        let mut b = node(404, NodeKind::Rectangle, "B", 10.0, 20.0, 3);
        b.sizing.width = AxisSizing::fill(10.0);
        root.children = vec![a, b];
        let mut doc = Document::new();
        doc.schema_version = 2;
        doc.components = vec![ComponentDef {
            id: 400,
            name: "Row".into(),
            axes: vec![],
            variants: vec![Variant {
                id: 401,
                props: vec![],
                root,
            }],
            default_variant: 401,
            next_key: 4,
        }];
        doc.nodes = vec![instance_node(1, "Row instance", 0.0, 0.0, 400, 401, vec![])];
        doc.next_id = 500;
        assert!(doc.resolve());

        let clip = doc.copy_from_master(400, 401, &[403, 404]);
        assert_eq!(clip.nodes.len(), 2);
        assert_eq!((clip.nodes[0].x, clip.nodes[0].w), (0.0, 50.0));
        assert_eq!(
            (clip.nodes[1].x, clip.nodes[1].w),
            (60.0, 140.0),
            "Fill sibling carries solved preview rect, not authored x=0 w=10"
        );
        // Source authored geometry untouched.
        let authored = &doc.components[0].variants[0].root.children;
        assert_eq!((authored[1].x, authored[1].w), (0.0, 10.0));

        // Paste to freeform root: relative gap preserved, no
        // overlap, Fill converts to Fixed at the solved width.
        let pasted = doc.paste(&clip, None);
        assert_eq!(pasted.len(), 2);
        let pa = doc.find(pasted[0]).unwrap();
        let pb = doc.find(pasted[1]).unwrap();
        assert_eq!(pb.x - (pa.x + pa.w), 10.0, "preview gap preserved");
        assert_eq!(pb.w, 140.0, "Fill size preserved through freeform paste");
        assert_eq!(pb.sizing.width.mode, SizeMode::Fixed);
    }

    #[test]
    fn clipboard_paste_caps_refused_atomically() {
        // Allocator exhaustion: import + paste ids do not fit.
        let mut source = button_doc();
        assert!(source.resolve());
        let clip = source.copy(&[1]);
        let mut target = Document::new();
        target.next_id = u64::MAX - 2;
        let before = target.clone();
        assert!(target.paste(&clip, None).is_empty());
        assert_eq!(target, before, "allocator refusal mutates nothing");
        // Cyclic clipboard payload refuses.
        let mut cyclic = clip.clone();
        cyclic.components[0].variants[0]
            .root
            .children
            .push(instance_node(900, "self", 0.0, 0.0, 100, 101, Vec::new()));
        cyclic.components[0].variants[0].root.children[2].key = 9;
        cyclic.components[0].next_key = 10;
        let mut target2 = Document::new();
        assert!(
            target2.paste(&cyclic, None).is_empty(),
            "self-cycle payload refused"
        );
        assert!(target2.components.is_empty());
        assert!(target2.nodes.is_empty());
    }

    #[test]
    fn marquee_and_select_all_authored_only_one_traversal() {
        // Sol PR32 P2: bulk selection carries the owner context and
        // dedupes by set, preserving preorder hit order; Ctrl+A
        // skips cache subtrees. Nested cache maps to the outermost
        // instance, never the nested one.
        let mut doc = button_doc();
        assert!(doc.resolve());
        // Plain siblings after the instance, one with a child.
        let mut frame = Node::new(
            301,
            NodeKind::Frame,
            "plain frame".into(),
            400.0,
            80.0,
            100.0,
            60.0,
        );
        frame.children.push(Node::new(
            302,
            NodeKind::Rectangle,
            "plain child".into(),
            410.0,
            90.0,
            20.0,
            20.0,
        ));
        doc.nodes.push(Node::new(
            300,
            NodeKind::Rectangle,
            "plain".into(),
            300.0,
            80.0,
            40.0,
            40.0,
        ));
        doc.nodes.push(frame);
        // Whole canvas: instance once (cache deduped), then plain
        // nodes in preorder.
        assert_eq!(
            doc.marquee_selection((0.0, 0.0, 1000.0, 1000.0)),
            vec![1, 300, 301, 302]
        );
        assert_eq!(doc.authored_selection_ids(), vec![1, 300, 301, 302]);
        // Cache-only hit (child moved outside the instance rect):
        // the owner is still discovered from traversal context.
        doc.nodes[0].children[1].x = 2000.0;
        doc.nodes[0].children[1].y = 2000.0;
        assert_eq!(
            doc.marquee_selection((1990.0, 1990.0, 200.0, 200.0)),
            vec![1]
        );
        // Empty region selects nothing.
        assert!(doc
            .marquee_selection((5000.0, 5000.0, 10.0, 10.0))
            .is_empty());

        // Hand-built nested cache: outer instance > nested instance
        // > cache rect, plus a plain sibling.
        let mut nested = Node::new(11, NodeKind::Frame, "nested".into(), 10.0, 10.0, 80.0, 30.0);
        nested.instance = Some(InstanceRef {
            component: 100,
            variant: 101,
            overrides: Vec::new(),
        });
        nested.children.push(Node::new(
            12,
            NodeKind::Rectangle,
            "nested cache".into(),
            15.0,
            15.0,
            10.0,
            10.0,
        ));
        let mut outer = Node::new(10, NodeKind::Frame, "outer".into(), 0.0, 0.0, 100.0, 50.0);
        outer.instance = Some(InstanceRef {
            component: 200,
            variant: 201,
            overrides: Vec::new(),
        });
        outer.children.push(nested);
        let mut doc = Document::new();
        doc.nodes = vec![
            outer,
            Node::new(
                13,
                NodeKind::Rectangle,
                "plain".into(),
                200.0,
                0.0,
                20.0,
                20.0,
            ),
        ];
        assert_eq!(
            doc.marquee_selection((0.0, 0.0, 500.0, 500.0)),
            vec![10, 13]
        );
        // Hit only the deepest cache rect (moved outside both
        // instance rects): outermost owner wins.
        doc.nodes[0].children[0].children[0].x = 500.0;
        doc.nodes[0].children[0].children[0].y = 500.0;
        assert_eq!(doc.marquee_selection((499.0, 499.0, 20.0, 20.0)), vec![10]);
        assert_eq!(doc.authored_selection_ids(), vec![10, 13]);
    }

    #[test]
    fn history_estimator_counts_definitions() {
        let mut doc = button_doc();
        assert!(doc.resolve());
        let with_defs = crate::estimated_bytes(&doc);
        let mut stripped = doc.clone();
        stripped.components.clear();
        assert!(with_defs > crate::estimated_bytes(&stripped));
        // Definition-heavy: a large master text dominates retention
        // even with a tiny canvas.
        doc.components[0].variants[0].root.children[1].text = "x".repeat(100_000);
        assert!(crate::estimated_bytes(&doc) >= 100_000);
    }

    #[test]
    fn shipped_components_fixture_loads_and_round_trips() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/components.craft.json"
        );
        let text = std::fs::read_to_string(path).expect("fixture exists");
        let doc = Document::from_json(&text).expect("fixture loads");
        assert_eq!(doc.schema_version, 2);
        assert_eq!(doc.components.len(), 2);
        // Canonical output is byte-stable from the first save on
        // (fixture floats may use shorter spellings than serde).
        let canonical = doc.to_json().unwrap();
        let back = Document::from_json(&canonical).unwrap();
        assert_eq!(back.to_json().unwrap(), canonical);
        // Nested override reached the cache.
        assert_eq!(doc.nodes[1].children[1].children[1].text, "Nested save");
    }

    #[test]
    fn shipped_depth48_fixture_loads_and_round_trips() {
        // Maximum admitted composed depth (48) and reference depth
        // (32): the new reader reopens its own maximum-depth output,
        // and the legacy-reader CI job proves the 436e9f8 loader
        // parses the same file (§10.1).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/components-depth48.craft.json"
        );
        let text = std::fs::read_to_string(path).expect("fixture exists");
        let doc = Document::from_json(&text).expect("depth-48 fixture loads");
        assert_eq!(doc.to_json().unwrap(), text);
        fn depth(nodes: &[Node], d: u32) -> u32 {
            nodes
                .iter()
                .map(|n| depth(&n.children, d + 1).max(d))
                .max()
                .unwrap_or(d - 1)
        }
        assert_eq!(depth(&doc.nodes, 1), 48);
    }

    #[test]
    fn create_component_from_frame_and_insert_instance() {
        let mut doc = Document::new();
        let frame = doc.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
        doc.find_mut(frame).unwrap().name = "Card".into();
        doc.find_mut(frame).unwrap().layout = Some(auto_h(8.0, 12.0));
        let label = doc
            .create_child(frame, NodeKind::Text, 112.0, 92.0, 80.0, 20.0)
            .unwrap();
        doc.set_text(label, "Hello");
        let rect = doc.create(NodeKind::Rectangle, 0.0, 0.0, 10.0, 10.0);

        // Non-frame refused, no mutation.
        let before = doc.clone();
        assert_eq!(doc.create_component_from_frame(rect), None);
        assert_eq!(doc, before);

        let comp = doc.create_component_from_frame(frame).expect("created");
        assert_eq!(doc.components.len(), 1);
        assert_eq!(doc.components[0].name, "Card");
        assert_eq!(doc.components[0].next_key, 3);
        let inst = doc.find(frame).unwrap();
        assert!(inst.instance.is_some());
        assert_eq!((inst.x, inst.y), (100.0, 80.0));
        // Cache expanded from master.
        assert_eq!(inst.children.len(), 1);
        assert_eq!(inst.children[0].text, "Hello");
        // Instance/cache refused as new master.
        let cache_id = inst.children[0].id;
        assert_eq!(doc.create_component_from_frame(frame), None);
        assert_eq!(doc.create_component_from_frame(cache_id), None);

        // Insert a second instance: Hug/Hug (auto root), resolved.
        let second = doc.insert_instance(comp, 300.0, 80.0).expect("inserted");
        let node = doc.find(second).unwrap();
        assert_eq!(node.name, "Card");
        assert_eq!(node.sizing.width.mode, SizeMode::Hug);
        assert_eq!(node.children[0].text, "Hello");
        assert!(node.w >= 100.0 && node.h >= 40.0);
        assert_eq!(doc.insert_instance(999_999, 0.0, 0.0), None);
        assert_eq!(doc.insert_instance(comp, f32::NAN, 0.0), None);

        // Hit-test resolves to cache, SVG carries instance content.
        let hit = doc.hit_test(312.0, 92.0).expect("hit");
        assert_eq!(doc.outermost_instance_ancestor(hit), Some(second));
        assert!(doc.to_svg().contains("Hello"));

        // Freeform master save/load keeps child geometry (P1).
        let mut free = Document::new();
        let ff = free.create(NodeKind::Frame, 100.0, 80.0, 160.0, 48.0);
        let fc = free
            .create_child(ff, NodeKind::Rectangle, 112.0, 92.0, 16.0, 16.0)
            .unwrap();
        let _ = fc;
        let fcomp = free.create_component_from_frame(ff).unwrap();
        let fjson = free.to_json().unwrap();
        let fback = Document::from_json(&fjson).unwrap();
        let child = &fback.find(ff).unwrap().children[0];
        assert_eq!((child.x, child.y), (112.0, 92.0));
        let mut free2 = fback;
        let inst2 = free2.insert_instance(fcomp, 300.0, 80.0).unwrap();
        let child2 = &free2.find(inst2).unwrap().children[0];
        assert_eq!((child2.x, child2.y), (312.0, 92.0));

        // Large origin + small offset precision (Dot P2).
        let mut big = Document::new();
        let bf = big.create(NodeKind::Frame, 1_000_000.0, 80.0, 160.0, 48.0);
        let bc = big
            .create_child(bf, NodeKind::Rectangle, 1_000_000.0, 92.0, 16.0, 16.0)
            .unwrap();
        big.find_mut(bc).unwrap().offset = Some(crate::Point {
            x: 0.03125,
            y: 12.0,
        });
        let bcomp = big.create_component_from_frame(bf).unwrap();
        assert_eq!(
            big.components[0].variants[0].root.children[0]
                .offset
                .unwrap()
                .x,
            0.03125
        );
        let bjson = big.to_json().unwrap();
        let mut bback = Document::from_json(&bjson).unwrap();
        let binst = bback.insert_instance(bcomp, 0.0, 0.0).unwrap();
        assert_eq!(bback.find(binst).unwrap().children[0].x, 0.03125);

        // Nested freeform through auto-layout boundary (Dot P2).
        let mut nest = Document::new();
        let nf = nest.create(NodeKind::Frame, 1_000_000.0, 80.0, 200.0, 80.0);
        let na = nest
            .create_child(nf, NodeKind::Frame, 1_000_000.0, 80.0, 100.0, 60.0)
            .unwrap();
        nest.find_mut(na).unwrap().layout = Some(auto_h(0.0, 16.0));
        nest.find_mut(na).unwrap().offset = Some(crate::Point {
            x: 2f32.powi(-20), // 2^-20
            y: 0.0,
        });
        let ng = nest
            .create_child(na, NodeKind::Frame, 1_000_016.0, 96.0, 60.0, 40.0)
            .unwrap();
        let nleaf = nest
            .create_child(ng, NodeKind::Rectangle, 1_000_016.0, 96.0, 10.0, 10.0)
            .unwrap();
        nest.find_mut(nleaf).unwrap().offset = Some(crate::Point {
            x: 2f32.powi(-20),
            y: 0.0,
        });
        nest.create_component_from_frame(nf).unwrap();
        let njson = nest.to_json().unwrap();
        let nback = Document::from_json(&njson).unwrap();
        let leaf = &nback.components[0].variants[0].root.children[0].children[0].children[0];
        assert_eq!(leaf.offset.unwrap().x, 2f32.powi(-20));

        // All-freeform chain widened origin (Dot P2 round 3).
        let mut chain = Document::new();
        let cf = chain.create(NodeKind::Frame, 0.0, 0.0, 200.0, 80.0);
        let c1 = chain
            .create_child(cf, NodeKind::Frame, 16.0, 0.0, 100.0, 60.0)
            .unwrap();
        let c2 = chain
            .create_child(c1, NodeKind::Frame, 16.0, 0.0, 80.0, 50.0)
            .unwrap();
        let c3 = chain
            .create_child(c2, NodeKind::Rectangle, 16.0, 0.0, 10.0, 10.0)
            .unwrap();
        chain.find_mut(c2).unwrap().offset = Some(crate::Point {
            x: 2f32.powi(-20),
            y: 0.0,
        });
        chain.find_mut(c3).unwrap().offset = Some(crate::Point {
            x: 2f32.powi(-20),
            y: 0.0,
        });
        chain.create_component_from_frame(cf).unwrap();
        let cjson = chain.to_json().unwrap();
        let cback = Document::from_json(&cjson).unwrap();
        let cleaf = &cback.components[0].variants[0].root.children[0].children[0].children[0];
        assert_eq!(cleaf.offset.unwrap().x, 2f32.powi(-20));

        // Round-trip byte-stable.
        let json = doc.to_json().unwrap();
        let back = Document::from_json(&json).unwrap();
        assert_eq!(back.to_json().unwrap(), json);
        assert_eq!(back.components.len(), 1);
    }
}
