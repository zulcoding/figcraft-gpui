# RFC 0002 — Components, instances, overrides, variants v1

- **Status:** Proposed (PR28, docs only — no production code in this PR)
- **Baseline:** `main` @ `436e9f8` (Milestone C complete, Astra overall
  90/100 provisional; auto-layout RFC 0001 implemented PR19–27)
- **Milestone:** D — Components (target: overall 91–92/100 with publish
  still gated separately by Rizky)
- **Decision needed from Rizky:** approve the v1 scope in §3 and the
  defaults in §15 before PR29 starts implementation.

This RFC decides component *document semantics* before any panel, canvas,
or rendering code locks them in. Everything PR29–PR35 implements is
specified here; anything not specified is out of scope for v1 (§3.2),
not an invitation to improvise it in a UI PR. RFC 0001's rules
(intent vs. resolved cache, one source of truth, derived schema
version, one undo per user action) remain in force and are extended,
not replaced.

## 1. Problem

Today reuse means duplicate (Ctrl+D): copies are independent the moment
they exist. Fixing a button's padding in twelve places is twelve edits,
and there is no way to say "these twelve are the same button with
different labels". Components are the largest remaining design-tool
capability gap: a **master** definition, **instances** that track it,
per-instance **overrides** (label, colour), and **variants**
(primary/secondary, small/large) selected per instance.

Components touch serialization, undo, selection, hit-testing,
auto-layout, clipboard, export, and the layers/properties panels.
Getting identity and override semantics wrong is far more expensive to
fix after files depend on them, so the model comes first.

## 2. Current model facts this RFC builds on

Verified against `436e9f8`, not assumed:

- `Node { id, kind, name, x, y, w, h, fill, text, font_size, children,
  layout, sizing, offset }`; kinds `Frame | Rectangle | Ellipse | Text`.
  Only frames have meaningful children. Coordinates world-absolute
  `f32`; `children` order is z-order and (in auto frames) layout order.
- `Document { nodes, next_id, schema_version }`, pretty JSON
  (`.craft.json`), schema version **derived from content** (1 = legacy,
  2 = layout payload), `MAX_SCHEMA_VERSION = 2`. Unknown serde fields
  are ignored on load — a pre-layout binary opens a v2 file, shows the
  materialized geometry, and drops layout intent only if it re-saves
  (RFC 0001 §4.2.5). Forward compatibility is not promised.
- Auto-layout: intent in `layout/sizing/offset`; resolved geometry is a
  materialized cache in `x/y/w/h`, recomputed by pure
  `Document::relayout(measurer)` before paint/hit-test/export/save.
  Managed-ness is derived from the parent, never stored.
- Undo is whole-document snapshots (`History`, 100 entries, 128 MiB
  estimated-retained cap, PR25). One snapshot per user action.
- `figcraft-doc` is pure Rust (serde only). Canvas, hit-test, align/
  snap, SVG and PNG export all read the node tree and `x/y/w/h`
  directly. Clipboard is internal: `Clipboard { nodes }`, paste assigns
  fresh ids. There is no hidden/locked field, no styles, no
  cross-document library, no multiplayer.

## 3. Scope

### 3.1 In scope for v1

- **Create component** from a selected frame; the frame becomes an
  instance of a new master definition.
- **Master editing** in a dedicated editor mode (canvas shows the
  definition root); every instance updates on exit/commit.
- **Instances**: place (duplicate, paste, "insert instance" from a
  components list), move/resize/reparent like frames, nested instances
  (a master may contain instances of other components).
- **Overrides** per instance on descendant nodes: text content, fill,
  font size, and auto-layout gap/padding/alignment of descendant auto
  frames. Reset one override / reset all. Overrides survive master
  edits that don't remove the target.
- **Variants**: a component may have variant axes (e.g. `Style =
  Primary|Secondary`, `Size = S|M`); each axis-value combination that
  exists is a variant with its own master tree. Instance selects a
  variant; switching preserves overrides whose targets still exist.
- **Detach instance** → plain frame tree with overrides baked in.
- **Swap component** on an instance (same overrides remapped where
  possible, dropped count surfaced).
- Auto-layout interaction both ways: instance as managed child
  (Fixed/Hug/Fill), auto-layout inside masters, text override changing
  a Hug instance's size.
- Serialization (schema v3, derived), undo, clipboard closure,
  export consistency, benchmarks, properties/layers UI.

### 3.2 Explicit non-goals for v1

- Component **properties panel** abstraction (typed text/boolean/
  instance-swap properties exposed by the master). Overrides are
  direct (§7); a properties layer can be added later without changing
  override storage.
- Boolean visibility overrides and instance-swap overrides — the model
  has no `visible` field yet; adding one affects layout exclusion
  (RFC 0001 §3.2 note) and belongs to its own change.
- Cross-document / team libraries, linked files, versioning of
  definitions, "push updates" flows. Definitions live in the document.
- Styles (colour/text/effect tokens) — separate RFC.
- Interactive components / prototyping states, variant animations.
- Editing an instance's internal structure in place (add/remove/reorder
  children inside an instance). Structure comes from the master only;
  detach is the escape hatch.
- Multiplayer/CRDT considerations.

## 4. Core decision: definition registry + materialized expansion

Three categories of state, as in RFC 0001:

| Category | Examples | Persisted | Source of truth |
|---|---|---|---|
| Document intent | definitions, variant trees, instance refs, overrides, instance placement/sizing | Yes | **Yes — the only one** |
| Resolved cache | expanded instance children + their geometry | As cache only (§4.2) | No — always derivable |
| Editor transient | master-edit mode, hover, selection path | No | No |

**Principle: a definition is stored once; an instance stores only a
reference plus overrides; everything the instance *looks like* is a
deterministic function of definition + overrides + placement.**

### 4.1 Options considered

**A. Registry + materialized expansion cache (chosen).**
`Document.components: Vec<ComponentDef>` holds masters outside the
canvas tree. An instance is an ordinary `Frame` node carrying
`instance: Option<InstanceRef>`; its `children` hold the *expanded
cache* — a resolved copy of the variant tree with overrides applied
and geometry resolved. All current consumers (canvas, hit-test,
selection, snap, align, SVG/PNG export, properties) keep reading the
tree and `x/y/w/h` and automatically agree. This is RFC 0001 option A
applied again, deliberately: the same honesty rules (§4.2) already
proved themselves for layout.

**B. Master as a canvas frame, instances reference it.** Figma-like,
but then the master is also a placed, deletable, movable canvas node:
deleting/moving/duplicating it needs special cases everywhere, master
geometry (its canvas position) leaks into instance geometry, and
"which frames are masters" becomes a flag consumers must check.
Rejected: two roles for one node is the two-sources-of-truth failure
in a new costume.

**C. No cache: expand on the fly into a resolved map.** Every consumer
refactored to read expansion results instead of `children`; any
consumer still reading the tree silently shows empty instances.
Rejected for the same reason RFC 0001 rejected its option B.

**D. New `NodeKind::Instance`.** Cleaner type-wise, but an unknown enum
variant makes old binaries *fail to parse* the file, losing RFC 0001's
graceful degradation. A `Frame` + `instance` field is ignored by old
binaries (unknown serde field), which then show the expanded cache as
a static frame tree and drop component intent only on re-save.
Chosen representation is therefore `Frame` + field; the kind enum is
unchanged. Code must treat `instance.is_some()` as a distinct node
class everywhere structure is edited (§9 behavior matrix) — that
discipline is the price, and it is testable.

### 4.2 Rules that keep option A honest

1. `Document::expand(measurer)` (name in §8) is deterministic and
   total: same definitions + overrides + placement + measurer ⇒ same
   expanded cache. It runs wherever `relayout` runs today — before
   paint, hit-test, export, and save — as one combined
   resolve pass (§8.3 ordering with layout).
2. Expanded cache children are **never edited directly** and never
   read as intent. Any code path that mutates a node must first check
   it is not inside an instance's cache (§9); debug builds assert
   expand-idempotence like relayout-idempotence today.
3. On load, cache children are a hint, overwritten by expansion before
   first paint. A hand-edited or stale cache cannot corrupt the
   document; definitions and overrides are authoritative.
4. Because the cache is serialized in `children`, a pre-PR29 binary
   shows correct static geometry (graceful degradation) but drops
   component intent if it re-saves (§10.3). Forward compatibility is
   explicitly not promised.
5. Cache node ids (§6.3) are the one part of the cache that is
   *preserved* across expansions, for selection stability. They carry
   no semantics; losing them (e.g. hand-edited file) only resets
   selection, never geometry or intent.

## 5. Data model (PR29 implements exactly this)

New types in `figcraft-doc` (pure, no GPUI types):

```rust
pub struct ComponentDef {
    pub id: u64,                    // from Document::next_id allocator
    pub name: String,               // unique per document (enforced §10.2)
    pub axes: Vec<VariantAxis>,     // may be empty (single-variant)
    pub variants: Vec<Variant>,     // >= 1, always
    pub default_variant: u64,       // a Variant::id in `variants`
}

pub struct VariantAxis {
    pub name: String,               // e.g. "Style"
    pub values: Vec<String>,        // e.g. ["Primary", "Secondary"], >= 1
}

pub struct Variant {
    pub id: u64,                    // from next_id allocator
    /// Axis name -> value. Exactly one entry per axis; the combination
    /// is unique within the component (§10.2). Empty iff axes empty.
    pub props: Vec<(String, String)>,
    pub root: Node,                 // a Frame; the master tree
}

pub struct InstanceRef {
    pub component: u64,             // ComponentDef::id
    pub variant: u64,               // Variant::id within that component
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<Override>,
}

pub struct Override {
    /// Path of template keys (§6.1) from the variant root's children
    /// down to the target node. Never empty; never targets the root
    /// itself (root appearance is master intent; instance placement
    /// and sizing are instance intent, §7.3).
    pub path: Vec<u64>,
    pub value: OverrideValue,
}

pub enum OverrideValue {
    Text(String),
    Fill(Color),
    FontSize(f32),
    /// Whole-layout replacement for a descendant auto frame; the
    /// target must have `layout: Some(..)` in the master.
    Layout(AutoLayout),
}
```

`Node` gains two fields, serde-defaulted so legacy files parse
unchanged:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub instance: Option<InstanceRef>,  // Some only on Frame; layout must be None
#[serde(default, skip_serializing_if = "is_zero_u64")]
pub key: u64,                       // template key, §6.1; 0 = not in a master
```

`Document` gains the registry, omitted when empty so component-free
documents serialize byte-identically to today:

```rust
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub components: Vec<ComponentDef>,
```

### 5.1 Invariants

- `instance: Some(..)` is only valid on `NodeKind::Frame`, and such a
  node must have `layout: None` (its internal layout is the master
  root's) and `key == 0` in the canvas tree. Its `children` are cache.
- A variant `root` is a `Frame` with `instance: None`, `offset: None`;
  its descendants may contain instances (nested components, §6.2).
  Every node in a variant tree has `key != 0`, unique within that
  variant tree.
- Component, variant, node, and cache ids all come from the single
  `next_id` allocator: no id collisions across namespaces, ever.
  Keys are *not* ids (§6.1) and come from a per-variant counter
  derived as `max(existing keys) + 1` at edit time — no persisted
  counter needed because keys are never reused within a variant's
  lifetime in a way that matters: if the max-key node is deleted and a
  new node later reuses its key, stale overrides for the deleted node
  were already pruned at deletion time (§7.4), so reuse cannot
  resurrect them. This argument must be covered by a regression test.
- Instance placement intent is the instance node's own fields: `x/y`
  or `offset` (parent-context rules from RFC 0001 §5.2 unchanged),
  `sizing` (Fixed/Hug/Fill per axis, §8.2), and `name` (instance name,
  independent of component name). `fill`/`text`/`font_size` on the
  instance node itself are meaningless and canonicalized to defaults.
- Definitions are not canvas nodes: they do not appear in `flatten()`,
  hit-testing, align/snap targets, or export except through instance
  expansion. `node_count()` counts canvas + cache nodes (documented;
  benchmarks state which they mean, §12).

## 6. Identity: template keys, nested paths, cache ids

Overrides must survive master edits (move, rename, restyle, reorder)
and variant switches, so they cannot key on node id (ids differ per
variant copy and per expansion), name (renames, duplicates), or child
index (reorder). They key on **template keys**.

### 6.1 Template keys

- When a frame becomes a component, every node in its tree is assigned
  a key (depth-first, from 1). The root gets a key too, for uniformity,
  though overrides never target it.
- Editing a master: new nodes get fresh keys; duplicated nodes get
  fresh keys (a copy is a new template node — overrides on the
  original do not apply to it); moved/reordered/renamed/restyled nodes
  keep their key.
- Duplicating a variant to create a new variant **preserves keys**:
  variants of one component are the same template in different
  configurations, which is exactly what makes override-preserving
  variant switches (§7.5) work. Creating a variant from scratch
  (empty root) assigns fresh keys and switches to it drop overrides —
  surfaced in UI copy, not silent.
- Keys are meaningful only inside their variant tree. The same key in
  two components, or two variants created independently, denotes
  unrelated nodes.

### 6.2 Nested instances and override paths

A master tree may contain instances of other components. An override
targeting a node inside a nested instance is addressed by the full
key path: `[nested_instance_key, …, target_key]`, where all but the
last segment identify instance nodes in successive masters, and the
last identifies the target in the innermost master. Expansion applies
overrides at the level where the target lives: when expanding a
nested instance, the outer instance's overrides with that path prefix
are merged over the nested instance's own stored overrides (outer
wins on conflict — the closer authorial intent). The nested
instance's stored `InstanceRef` in the master is never mutated by an
outer override; merging happens only in the expanded cache.

**Cycles are forbidden.** The component dependency graph (def →
defs instantiated inside any of its variants) must be acyclic.
Create-component, paste, swap, and master-edit operations that would
close a cycle are rejected atomically with a status message; load
validation rejects a cyclic file (§10.2). Expansion additionally
enforces a hard depth cap (32) and expanded-node cap (100_000) as
defense in depth: exceeding either is a validation error, never a
hang or stack overflow. Recursive expansion is implemented
iteratively or with explicit depth accounting — no unbounded recursion
on untrusted input (load path included: tree depth in files is
already a concern today and this RFC does not make it worse; PR29
adds a document tree-depth validation bound of 512 for all trees).

### 6.3 Cache node ids and selection identity

Expanded children need ids because consumers (`find`, selection,
layers) address nodes by id. Rules:

- On expansion, a cache node that existed in the previous cache at the
  same key path keeps its id; new cache nodes allocate fresh ids from
  `next_id`. Ids of vanished cache nodes are retired, never reused
  (allocator monotonicity already guarantees this).
- Cache ids are serialized (they are ordinary `Node::id`s in
  `children`), so selection survives save/load. On load they are
  validated for global uniqueness like all ids; `next_id` is raised
  above the maximum, as today.
- Selection identity for a node inside an instance is therefore just
  its cache id, but the *semantic* identity (for properties editing
  and override creation) is `(instance_id, key_path)`, derived by
  walking from the selected cache node up to the instance root
  collecting keys. Cache nodes carry their template `key` (copied
  during expansion) precisely to make this derivation possible; keys
  in cache are read-only annotations, not intent.
- Undo snapshots include cache ids, so undo/redo restores selection
  targets exactly. History memory impact is benchmarked in §12.

## 7. Overrides

### 7.1 What can be overridden (v1)

| Target kind | Override | Notes |
|---|---|---|
| Text | `Text(String)` | The headline case (button labels) |
| Any | `Fill(Color)` | Including frames/ellipses |
| Text | `FontSize(f32)` | Validated like properties input (> 0, finite) |
| Frame with auto-layout | `Layout(AutoLayout)` | Gap/padding/align as one value |

Not overridable in v1: structure (add/remove/reorder), node kind,
name, sizing mode, fixed sizes, position. Those are master intent;
detach is the escape hatch. This list is deliberately short — each
override kind is a permanent serialization commitment.

### 7.2 Precedence

For any field of an expanded node, exactly one source wins, in order:
instance override (outermost applicable, §6.2) > master value. There
is no merging within a value (a `Layout` override replaces the whole
`AutoLayout`). At most one override per `(path, value-kind)` per
instance; setting an existing one replaces it. An override equal to
the current master value is still stored (it pins the field against
future master changes — that is a feature, and "reset" is how you
unpin).

### 7.3 What is *not* an override

Instance placement, instance sizing, and instance name live on the
instance node (§5.1) and are edited like any frame's. The master
root's fill/layout/sizing are master intent: to vary root appearance
per instance, use a variant or override a descendant. (Root fill
override is the most likely v2 addition; it is excluded now because
the root is also the instance's own frame and conflating the two
fills invites exactly the ambiguity §4 exists to prevent.)

### 7.4 Lifecycle

- **Set/reset** from Properties when a cache node is selected (§9):
  one undo step; resetting the last override returns the instance to
  pure master tracking.
- **Master edit removes/renames-kind of a target:** overrides pointing
  at a removed key are pruned in the same undo step as the master
  edit, across all instances of that component (and, transitively,
  outer overrides whose path passes through a removed nested
  instance). The count pruned is surfaced in the status line. Pruning
  is part of the master-edit operation, never a silent side effect of
  expansion or load.
- **Load:** an override whose path does not resolve in the referenced
  variant is a validation error (§10.2), not silently pruned — a file
  our own writer produced can never contain one (pruning above), so
  its presence means corruption or hand-editing, and failing loudly
  beats losing user intent quietly. This asymmetry is intentional.
- **Detach** bakes overrides into a plain tree (§9); overrides cease
  to exist because the instance does.

### 7.5 Variant switch and component swap

- Switching variant within a component: overrides whose path resolves
  in the new variant (same keys, §6.1) and whose value kind is valid
  for the target kind there are kept; the rest are dropped and the
  count surfaced. One undo step.
- Swapping to a different component: same remap rule by key path —
  in practice most overrides drop unless the components were built
  from a common ancestor. Dropped count surfaced; never silent.
- Axis UI: Properties shows one selector per axis; choosing a value
  resolves the exact prop combination. If that combination has no
  variant, the switch is a no-op with a status message (v1 does not
  synthesize missing variants or nearest-match).

## 8. Expansion and auto-layout interaction

### 8.1 The resolve pass

Today the app calls `relayout(measurer)` before paint/hit-test/export/
save. PR30 replaces that call with one `resolve(measurer)` in
`figcraft-doc` that performs, in order:

1. **Expand** every instance (depth-first, outermost first): build
   cache children from variant root + overrides (§6.2 merging),
   preserving cache ids (§6.3). Nested instances inside the cache are
   themselves expanded in the same pass.
2. **Layout**: existing solver over the expanded tree, treating each
   instance node as a frame whose internal layout is its master
   root's `layout` and whose children are the cache.
3. Repeat 1–2 only if step 2 changed an instance's size in a way that
   affects its internal arrangement — in practice the solver already
   arranges cache children when it arranges the instance, because
   cache children are ordinary children by then. The pass must be
   idempotent (debug-asserted, like relayout today) and PR30 must
   prove idempotence with nested Hug/Fill instances in tests rather
   than assume it.

Expansion writes cache `x/y/w/h` as *relative-to-instance-origin
resolved geometry* translated to world coordinates, consistent with
how frame children already store world-absolute rects. Moving an
instance translates its cache subtree like any frame (existing
subtree-translation code path), and the next resolve pass re-derives
the same result — translation and expansion must agree, tested.

### 8.2 Instance sizing semantics

The instance node's `sizing` (per axis) means, exactly as for frames:

- **Fixed:** instance `w/h` is intent; master root is arranged into
  that size (root's own sizing ignored for that axis; root layout
  still arranges children, Fill children stretch, Hug root content
  may overflow and clip like any frame).
- **Hug:** instance size = master root's intrinsic size with
  overrides applied (text override lengthening a label widens a Hug
  button). Root sizing Fixed/Hug both contribute their intrinsic
  size; root Fill contributes its `basis` (RFC 0001 §6.2 fallback).
- **Fill:** as a managed child, the parent auto frame assigns the
  size; internal arrangement follows Fixed rules at the assigned
  size. Fill basis captured on entering Fill, as today.

Default on create-component: instance sizing = the original frame's
sizing; on insert-instance: Hug/Hug if the root hugs or is auto,
else Fixed at root size. (D-decision §15.)

### 8.3 Measurer and determinism

Text measurement inside masters uses the same `TextMeasurer` as
layout (GPUI-shaped in app, approx in doc tests/export), so a Hug
instance measures identically wherever relayout already does. No new
text stack is introduced. Expansion itself (structure + overrides)
is measurer-independent; only geometry depends on the measurer, as
today.

## 9. Behavior matrix

Every existing operation, specified against instances. "Cache node"
means a node inside an instance's expanded children.

| Operation | On instance node | On cache node |
|---|---|---|
| Select (click) | Selects instance | Selects instance (first click); double-click enters instance context and selects the cache node for override editing |
| Move / nudge / align / snap | As frame | Rejected (managed by master); status hint |
| Resize handles | Edits instance sizing intent per RFC 0001 transitions | Rejected |
| Delete | Deletes instance | Rejected (edit master or detach) |
| Duplicate | New instance, same ref + overrides copy, fresh cache ids | Rejected |
| Copy/paste | Clipboard carries definition closure (§11) | Copies the *instance* (never a cache subtree as plain nodes) |
| Reparent in/out | As frame, sizing conversion rules unchanged | Rejected |
| Z-order | As frame | Rejected |
| Rename | Instance name | Rejected (master intent) |
| Properties x/y/w/h/fill | x/y/w/h per sizing rules; fill read-only (§7.3) | Fill/text/font-size/layout fields write **overrides**; geometry fields read-only |
| Inline text edit | n/a | Edits via override: session commits one `Text` override, one undo; Escape cancels; empty text is a valid override |
| Create child into it | Rejected (structure is master's) | Rejected |
| Enable auto-layout on it | Rejected (root layout is master's; override via descendant rule does not apply to root) | n/a |
| Detach | → plain frame, overrides baked, fresh ids for cache subtree, keys cleared, layout/sizing from root | n/a |
| Edit master | Enters master-edit mode (§9.1) | Same |

### 9.1 Master-edit mode

Editor state, not document state: canvas and layers show the variant
root tree; a banner/breadcrumb shows `Component / Variant` and an
exit affordance; selection, tools, and properties operate on master
nodes (keys preserved per §6.1). All edits are ordinary document
mutations of the definition, each its own undo step, and instances
re-expand on the next resolve pass — including while still in master
mode if the canvas shows a preview, but v1 simply re-expands on exit
and on undo/redo. Exiting with an empty root is allowed (instances
expand to empty frames). Deleting the component is only possible
from the components list, not from inside master mode.

### 9.2 Component lifecycle operations

- **Create component** (frame selected): definition created (one
  variant, no axes, root = frame tree with keys assigned), frame
  replaced in place by an instance preserving id, placement, sizing,
  offset, and name. One undo step. Creating from a frame that
  contains instances is allowed (nesting); creating from an instance
  itself is rejected (it already is one; detach first).
- **Insert instance**: from components list; placed at canvas center
  (or drop point), default variant, no overrides, sizing per §8.2.
- **Rename component**: definition name only; instance names
  untouched. Name uniqueness enforced (§10.2) with suffixing on
  create/paste import, rejection on explicit rename collision.
- **Delete component**: if instances exist, the operation requires
  choosing *detach all instances* or cancel — never leaves dangling
  references. One undo step including detaches.
- **Add axis / add value / add variant**: adding an axis gives every
  existing variant the axis's first value; adding a value creates no
  variants by itself; "duplicate variant" copies a tree (keys
  preserved) under a new prop combination, rejecting duplicate
  combinations. Removing a variant that instances reference requires
  reassigning them to the default variant in the same undo step, or
  cancel. Removing the last variant is rejected (delete the
  component instead).

## 10. Serialization

### 10.1 Schema v3, derived

`MAX_SCHEMA_VERSION` becomes 3. Derived version: 3 iff the document
has any component payload (`components` non-empty or any
`instance: Some(..)`), else 2/1 as today. Canonicalize-on-save
extends: instance `layout` forced `None`, instance
`fill/text/font_size` reset to defaults, cache refreshed by resolve
before writing (so the static-degradation geometry is current),
keys cleared outside variant trees and cache annotations.

### 10.2 Load validation (reject with clear error, never panic)

- Schema version > 3, or version inconsistent with payload in the
  direction that would lose data (payload present but version < 3 is
  *accepted* and re-derived — version is derived, not authoritative,
  exactly as v2 behaves today).
- Duplicate component ids, duplicate variant ids within a component,
  `default_variant` not in variants, empty variants list.
- Duplicate component names; duplicate axis names; axis with no
  values or duplicate values; variant props not matching axes exactly
  (missing/extra/unknown value); duplicate prop combinations.
- Instance referencing unknown component/variant; instance on
  non-Frame; instance with `layout: Some(..)`.
- Variant root not a Frame, root with `instance: Some(..)` or
  `offset: Some(..)`; any master-tree node with `key == 0` or
  duplicate key within the variant.
- Dependency cycle among components; expansion depth/node caps (§6.2)
  exceeded; document tree depth > 512 anywhere.
- Override with empty path, unresolvable path, duplicate
  `(path, kind)`, kind invalid for target (e.g. `Text` on a
  rectangle, `Layout` on a non-auto frame), non-finite or
  out-of-domain values (font size, layout gap/padding — same domains
  as RFC 0001 validation).
- All existing v1/v2 validation unchanged. Legacy fixtures
  (`welcome.craft.json`, `auto-layout.craft.json`) load identically;
  a components fixture joins them in PR29.

### 10.3 Compatibility

- New binary, old file: unchanged behavior.
- Old binary, v3 file: parses (unknown fields ignored), shows expanded
  cache as static frames, drops definitions/overrides/instance refs
  if re-saved. Documented in RELEASE.md when PR29 lands; not promised
  beyond that.
- Round-trip: save → load → save is byte-stable after canonicalize
  (cache ids preserved, §6.3), tested.

## 11. Clipboard and duplicate

`Clipboard` gains the transitive closure of definitions referenced by
copied instances (nested included). Paste rules:

- If a definition id already exists in the target document **and is
  deep-equal** to the clipboard's, reuse it (same-document paste does
  not fork definitions).
- Otherwise import as a new definition with fresh component/variant
  ids, remapping instance refs inside the pasted nodes and inside
  imported masters; name collision gets a numeric suffix.
- Overrides travel with instances unchanged (keys are
  definition-local and the definition travels with them).
- Paste remains one undo step; a paste that would create a cycle
  (only possible via hand-crafted clipboard state) is rejected
  atomically. Cross-document paste is out of scope until the app has
  multiple documents; the closure design is what makes it possible
  later without format change.

## 12. Performance and history

- Expansion cost is O(expanded nodes). Benchmarks (PR34, extending
  `BENCHMARKS.md` method): resolve pass for 100 instances × 100-node
  master, 10k instances of a 5-node master, nested depth 8, override
  count effect, Hug text-override remeasure. Report p50/p95 on CI
  hardware, no FPS claims.
- History snapshots now contain definitions + every instance's cache:
  worst case is many large instances. The 128 MiB retained cap (PR25)
  already bounds this; PR34 measures snapshot size for the benchmark
  documents and confirms eviction behavior (newest kept, inverse
  preserved) under component load. No structural sharing in v1;
  revisit only if measurements demand it.
- No expansion caching across resolve passes in v1 beyond cache-id
  preservation; if benchmarks show resolve dominating frame time,
  dirty-tracking is a v2 optimization with this RFC's determinism
  rules as its correctness contract.

## 13. UI summary (PR31–PR33, specified here only in outline)

- Layers: instance rows get a component badge; expandable to show
  cache children read-only with override dots; master-edit mode
  replaces the tree with the variant tree + breadcrumb.
- Properties: instance selection shows component name, variant axis
  selectors, override count, buttons Edit master / Detach / Reset
  overrides; cache-node selection shows override-capable fields with
  "overridden" affordance and per-field reset.
- Components list: panel section listing definitions with instance
  counts, insert, rename, delete (with §9.2 choice), edit master.
- Canvas: instance outline tint distinct from plain frames; double-
  click enters instance context (cache selection), double-click on
  instance border / Edit master enters master mode. Exact gestures
  are PR31's to finalize within §9's matrix; the matrix, not the
  gesture, is the contract.

## 14. Implementation plan

| PR | Scope | Proof |
|---|---|---|
| PR29 | Model + serialization + validation (§5, §10), schema v3, fixture | Unit/round-trip/validation tests, CI |
| PR30 | Expansion + resolve pass + layout integration (§6, §8), export parity | Idempotence, nested Hug/Fill, hit-test/SVG parity tests |
| PR31 | Create/insert instance, master-edit mode, layers/properties basics (§9, §13) | Interaction tests + visual screenshot |
| PR32 | Overrides UI + detach/swap/reset (§7, §9.2) | Interaction tests + visual |
| PR33 | Variants: axes, duplicate variant, switch UI (§7.5, §9.2) | Interaction tests + visual |
| PR34 | Clipboard closure, perf/history benchmarks (§11, §12) | Perf run recorded in BENCHMARKS.md |
| PR35 | Stabilization, docs, Astra overall review #5 | Review ≥ 90 or named blocker |

Each PR: Gemini pre-push review of the diff, CI exact-head green,
Astra High final ≥ 90, merge on gate; publish remains Rizky's call.

## 15. Decisions for Rizky (defaults proposed)

- **D1.** Master lives in a registry, edited in master-edit mode —
  not as a canvas frame (§4.1 B rejected).
- **D2.** Instance = Frame + `instance` field with expanded cache,
  preserving old-binary graceful degradation (§4.1 D).
- **D3.** Override kinds v1 = Text / Fill / FontSize / Layout only;
  no structure, sizing, visibility, or root-fill overrides (§7).
- **D4.** Variants are full master trees per prop combination, keys
  preserved across duplicated variants (§6.1); missing combination =
  no-op, never synthesized (§7.5).
- **D5.** Delete component with instances = detach-all-or-cancel;
  stale overrides pruned at master-edit time with count surfaced,
  but rejected at load (§7.4, §9.2).
- **D6.** Insert-instance default sizing Hug/Hug for auto/hug roots,
  else Fixed at root size (§8.2); PR29–PR35 sequence as §14.

## 16. Risks and open questions

- **Cache-id churn vs. selection:** structural master edits retire
  cache ids; selection inside an instance may reset. Accepted;
  instance-level selection is stable.
- **Snapshot memory** with many large instances (§12) — measured in
  PR34 before any optimization is designed.
- **Override discoverability:** double-click-to-enter is a learned
  gesture; PR31 visual review must show the affordance is findable,
  or add a Properties "edit overrides" entry point.
- **Variant explosion:** axes multiply trees; v1 has no shared
  sub-tree between variants beyond key identity. If real use shows
  pain, variant *deltas* are a v2 model change — explicitly not
  pre-built now.
- Open: should create-component also work from a multi-selection
  (wrapping frame synthesized)? Proposed: no in v1, frame only;
  revisit after PR31 usage.
