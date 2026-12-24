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
- Serialization (schema v2 minimum-reader, §10.1), undo, clipboard closure,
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
    /// Persistent template-key allocator for the whole variant family
    /// (§6.1). Monotonic, never reused, survives save/load.
    pub next_key: u64,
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
    /// Boundary path (§6.2). Never empty; never targets a root or an
    /// instance node itself (§7.1).
    pub path: Vec<OverrideSegment>,
    pub value: OverrideValue,
}

pub struct OverrideSegment {
    /// Template key (§6.1) of the boundary instance node, or of the
    /// final target node in the last segment.
    pub key: u64,
    /// Component family in which `key` was authored. Lineage is part
    /// of identity: if a nested instance is swapped to another
    /// component whose nodes coincidentally share numeric keys, the
    /// segment no longer matches and the override is pruned (§7.4) —
    /// numeric coincidence across families is never correspondence.
    pub component: u64,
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
pub instance: Option<InstanceRef>,  // Some only on Frame; fill/layout are root projection cache (§8.4)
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

- `instance: Some(..)` is only valid on `NodeKind::Frame` with
  `key == 0` in the canvas tree. Its `children` are cache. Its `fill`
  and `layout` are **resolved projections of the master root's**
  fill/layout (§8.4): cache, overwritten by every resolve pass, never
  edited as intent. This makes the static degradation of §4.2.4 real:
  an old binary paints the root background and runs its layout solver
  over the cache children exactly as authored.
- A variant `root` is a `Frame` with `instance: None`, `offset: None`;
  its descendants may contain instances (nested components, §6.2).
  Every **authored** node in a variant tree has `key != 0`, unique
  within that variant tree. Authored traversal **stops at an instance
  node**: a nested instance stored in a master has `children: []`
  (its expansion cache is materialized only in canvas copies, never
  stored in a definition), so cache descendants never enter key
  allocation, uniqueness checks, or authored equality. `flatten()`
  (canvas + cache, for consumers) and authored traversal (definitions,
  validation, clipboard equality) are distinct operations.
- Component, variant, node, and cache ids all come from the single
  `next_id` allocator: no id collisions across namespaces, ever.
  Keys are *not* ids (§6.1). They come from the component's persisted
  `next_key` allocator, shared by the whole variant family and
  **never reused** — not after deletion, not in a sibling variant.
  (A derived `max+1` counter is explicitly rejected: delete the
  max-key node in variant B, add an unrelated node, it inherits the
  key, and an override authored against variant A silently transfers
  on switch. Regression test required.)
- Instance placement intent is the instance node's own fields: `x/y`
  or `offset` (parent-context rules from RFC 0001 §5.2 unchanged),
  `sizing` (Fixed/Hug/Fill per axis, §8.2), and `name` (instance name,
  independent of component name). `text`/`font_size` on the instance
  node are meaningless and canonicalized to defaults; `fill`/`layout`
  are root projections (above), not intent.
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
- Editing a master: new nodes get fresh keys from `next_key`;
  duplicated nodes get fresh keys (a copy is a new template node —
  overrides on the original do not apply to it);
  moved/reordered/renamed/restyled nodes keep their key. Keys are
  never recycled (§5.1), so a key denotes one template lineage for
  the component's whole life, across all variants.
- Duplicating a variant to create a new variant **preserves keys**:
  variants of one component are the same template in different
  configurations, which is exactly what makes override-preserving
  variant switches (§7.5) work. Creating a variant from scratch
  (empty root) assigns fresh keys and switches to it drop overrides —
  surfaced in UI copy, not silent.
- Keys are meaningful only inside their component family. The same
  numeric key in two different components denotes unrelated nodes —
  which is why cross-component swap drops all overrides (§7.5):
  numeric coincidence is not correspondence.

### 6.2 Nested instances and override paths

A master tree may contain instances of other components. An override
path is a list of **instance-boundary keys plus a final target key**:
`[nested_instance_key, …, target_key]`. Ordinary frames between
instance boundaries do not appear in the path. **Normative resolver:**
start with the owning instance's component family and variant as the
current family/variant. For each segment in order: (1) require
`segment.component == current family` — the family in which the key
was authored; (2) find the authored node with `segment.key` in the
current variant (keys unique per variant; lookup by key, not tree
position); (3) if not the last segment, that node must be an instance
node, and current family/variant advance to its referenced
component/variant; (4) the last segment's node is the target, subject
to §7.1 eligibility. Example: A contains key 7 = instance of B, B
contains key 4 = Text; the path is `[(A,7),(B,4)]`. If A's master
swaps B for C (which coincidentally has a Text at key 4), step (1)
fails at the second segment (`B != C`) — the override is pruned by
§7.4 revalidation, never transferred. Regression test required. A path resolving to a variant root (its key) or to an
instance node itself is invalid — roots and instance nodes are never
override endpoints (§7.1), however spelled; instance nodes appear
only as non-terminal boundary segments. Expansion applies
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
validation rejects a cyclic file (§10.2).

**Bounds are a transactional document invariant, not an expansion
error.** Caps: component-reference depth 32; composed tree depth
(authored depth + expansion nesting) **48**; document-wide expanded
node count (canvas nodes + all cache nodes) 100_000; authored nodes
across all definitions 100_000; any single text payload (node text
or override) 1 MiB; **aggregate authored payload** (all strings,
override payloads, collection storage, estimated as in §12) 64 MiB;
**aggregate expanded materialization** (per expanded node: fixed
overhead estimate + its string payloads, overrides included) 256 MiB;
serialized file ingestion 512 MiB, with cache payload counted before
any expansion allocation; and **canonical serialized size** (the
exact pretty-JSON the writer would emit, including string escaping —
a 1 MiB text of U+0001 encodes to 6 MiB — indentation, definitions,
and caches) at most 512 MiB, computed by bounded checked accounting
without allocating the oversized output. The serialized cap is part
of the same transactional invariant: a mutation whose result could
not be saved and reopened is rejected atomically, so the writer can
never produce a file its own reader refuses (regression: 100
instances of a 1 MiB control-character text master). Node-count caps alone are insufficient: a
binary-branching definition DAG can stay under 100_000 expanded nodes
while amplifying a 1 MiB leaf text into tens of GiB of cache — the
byte budgets exist to reject exactly that, atomically and without
attempting the allocation (required regression). Serialized-size
admission is **measurer-independent**: invariant content is accounted
exactly, and every variable-width serialized field is reserved at a
conservative upper bound per field: resolved geometry at the
serializer's maximum finite `f32` JSON width, every id (node, cache,
component, variant, and prospective `next_id`/`next_key`) at 20
bytes (maximum `u64` decimal width). The admission bound must
dominate actual canonical output in regression tests, including with
`next_id > 10^19`. A document admitted under one measurer therefore
remains writable and reopenable under any other.
Byte-stable round-trip (§10.3) is qualified to the same measurement
environment. Regression: two deliberately different deterministic
measurers, near-cap document, save/load/save in both orders.
Additionally, **every variant must be independently materializable**
within the expanded node/byte caps as a single instance, whether or
not it is used on canvas — otherwise master-edit mode (§9.1) could
be asked to render an exponential unused DAG. Creating/editing a
definition whose any variant breaks this is rejected atomically;
load validation enforces it. Temporary expansions (master entry,
variant switch, authored detach, undo restoring master mode) are
therefore always within caps by construction. Every mutation that
can grow expansion — master edit, insert/duplicate/paste instance,
variant switch, swap, detach-all — first computes prospective
count/depth/bytes with checked, saturating-at-budget arithmetic and
bounded traversal (counting stops at the cap; no allocation
proportional to the excess), and is **rejected atomically**
before commit if a cap would break: document, allocator, selection,
and history are exactly as before, status line explains. Unused
definitions count toward authored caps and the per-variant
materializability rule above, not toward document-wide expanded
caps. Load validation enforces the same caps. Expansion itself therefore never
fails on a committed document; it is iterative or depth-accounted,
never unbounded recursion on untrusted input. **Validation work is
bounded too:** expansion-cost accounting uses memoized summaries per
(variant, override-set) over the dependency DAG, so thousands of
variants referencing one large shared definition do not re-traverse
its expansion per variant during load or transactional validation
(shared-heavy-DAG regression required); override-dependent
adjustments are accounted on top of the memoized base cost.

### 6.3 Cache node ids and selection identity

Expanded children need ids because consumers (`find`, selection,
layers) address nodes by id. Rules:

- On expansion, a cache node keeps its previous id only if its
  **semantic identity** is unchanged: same instance, same component
  and variant lineage, same key path, same target kind. Variant
  switch within a family preserves ids for surviving keys (same
  lineage, §6.1); component swap, detach, or a master edit replacing
  a node with a different kind retires the affected cache ids and
  selection on them resets to the instance. New cache nodes allocate
  fresh ids from `next_id`; retired ids are never reused.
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
- **Allocator exhaustion** is part of the transactional invariant:
  before any mutation (including load-time cache rebuild) that needs
  fresh ids or keys, capacity is preflighted with checked arithmetic
  (`next_id`/`next_key` plus prospective allocations must not
  overflow `u64`). Insufficient capacity rejects atomically.
  Wrapping, saturating into duplicates, and counter reuse are
  forbidden.

## 7. Overrides

### 7.1 What can be overridden (v1)

| Target kind | Override | Notes |
|---|---|---|
| Text | `Text(String)` | The headline case (button labels) |
| Any non-instance node | `Fill(Color)` | Frames/ellipses/text; instance nodes are never endpoints (§6.2) — their fill is root projection |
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
- **Transactional revalidation closure (the invariant):** after every
  committed mutation, *every* stored override in the document —
  canvas instances, instances inside definitions, and transitive
  outer overrides — resolves to an eligible target (§7.1 kind rules,
  §6.2 path rules). Any mutation that can invalidate overrides
  (master structural edit, disabling auto-layout on a `Layout`
  override target, changing a nested instance's component/variant,
  variant removal/reassignment, swap, detach, delete-component)
  revalidates the whole affected closure inside the same undo
  transaction: still-valid overrides are preserved untouched, invalid
  ones are pruned, and the pruned count is surfaced in the status
  line. Expansion and load never prune. A document our writer saves
  therefore always reopens — save→load is a required regression test
  for each invalidation trigger above, including layout-disable.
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
- Swapping to a different component: **all overrides drop** (count
  surfaced, one undo step). Numeric key coincidence across components
  is not correspondence (§6.1); v1 has no explicit correspondence
  mapping, so it does not guess.
- Axis UI: Properties shows one selector per axis **and** a direct
  list of existing variants (prop combinations). Axis changes resolve
  the exact combination; if it does not exist, that axis change is a
  no-op with a status message (v1 does not synthesize missing
  variants or nearest-match), but every existing variant remains
  reachable in one action via the direct list — sparse combinations
  (Primary/Small + Secondary/Large) are never a trap.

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
There is no iterate-until-stable loop. Step 1 is structural
(measurer-independent) and step 2 is the existing solver, which
arranges cache children as ordinary children of the instance frame
(whose projected `layout` is the root's, §8.4) once the instance's
own size is assigned by its parent context. Hug intrinsic size of an
instance is computed from the authored master tree + overrides, never
seeded from previous cache geometry: resolve from an empty cache and
resolve from a corrupted cache must produce identical authoritative
geometry (required test). The pass is idempotent (debug-asserted,
like relayout today); PR30 proves it with nested Hug/Fill instances,
cold vs. warm cache, and parent-resize cases.

Expansion writes cache `x/y/w/h` as *relative-to-instance-origin
resolved geometry* translated to world coordinates, consistent with
how frame children already store world-absolute rects. **Finite
geometry is guaranteed by domain, not hoped for:** authored intent
already lives in RFC 0001's validated domain (coords ±1e6, sizes
1..=1e6, offsets ±2e6, gap/padding 0..=1e6 — `validate.rs`), measurer
output is sanitized by the solver (non-finite → 1, clamped), and
expansion translation arithmetic is `f64` with resolved origins
clamped to ±2e6 and sizes to 1..=1e6 through the same solver
sanitizers before narrowing to `f32`. Resolved geometry is therefore
always finite and serializable (never JSON `null`), and within the
historical reader's cache-coordinate domain (±2e6, `validate.rs`).
Geometry determinism is per-measurer (§8.3); clamping bounds being
constant guarantees finiteness and admission, not identical geometry
across measurers. **Saturation rules:** authoritative re-expansion
always supersedes incremental cache translation — moving an instance
ends with resolve, and subtree translation is only an optimization
when no clamp engaged, so translate-then-expand disagreement at
saturation cannot persist. **Detach representability:** detach
preflights that every resulting authored coord/offset lies in the
authored domain (top-level ±1e6, freeform-child offset ±2e6, cache
±2e6); if exact appearance cannot be represented, detach is rejected
atomically with a status message rather than silently moving nodes.
Overflow, saturation-translation, detach-at-boundary, historical
load, and save→load regressions required, including
instance-at-boundary × descendant-at-boundary. Moving an
instance translates its cache subtree like any frame (existing
subtree-translation code path), and the next resolve pass re-derives
the same result — translation and expansion must agree, tested.

### 8.2 Instance sizing semantics

The instance node's `sizing` (per axis) means, exactly as for frames:

- **Fixed:** instance `w/h` is intent; master root is arranged into
  that size (root's own sizing ignored for that axis; root layout
  still arranges children, Fill children stretch, Hug root content
  may overflow and clip like any frame).
- **Hug:** instance size is **exactly** what the materialized
  ordinary frame (projected layout + cache children, instance sizing
  Hug) resolves to under RFC 0001 rules, with overrides applied
  (text override lengthening a label widens a Hug button).
  Master-root sizing contributes **nothing** — not Fixed root size,
  not Fill basis. A Fixed-240 root with 80-wide content and a Hug
  instance resolves to 80, not 240; a non-auto root hugs to its
  cache children's extent exactly as an ordinary freeform Hug frame
  does. This single rule is deliberate: Hug geometry must be
  representable by the materialized frame alone, so detach (§9.3)
  and legacy readers (§10.3) reproduce it exactly. The sizing
  cross-product tests (Fixed/Hug/Fill root × Fixed/Hug/Fill
  instance) assert expected numeric results, not just parity.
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

### 8.4 Master-root projection

The instance node materializes the master root's appearance:
`fill := root.fill`, `layout := root.layout` (both cache, refreshed
every resolve and before save). Root `sizing` is *not* projected and
contributes nothing to instance geometry — instance sizing is
instance intent (§8.2). Canvas, SVG, and PNG therefore
paint the root background through the ordinary frame path, and an old
binary (§10.3) shows the same static result. Parity tests with a
non-default root fill + auto-layout root are required in PR30
(canvas screenshot, SVG, PNG, and the actual `436e9f8` loader
reading the canonical fixture, §10.1).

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
| Detach | → plain frame per §9.3 (appearance + instance sizing preserved) | n/a |
| Edit master | Enters master-edit mode (§9.1) | Same |
| Paste / reparent / drop **into** it | Rejected (structure is master's); paste targets the instance's parent instead, with status hint | Rejected |
| Mixed multi-selection (plain + instance + cache) | Operations apply per-node under this matrix; cache nodes in a selection are normalized to their instance for move/delete/duplicate, and rejected operations report how many were skipped — never partially applied silently | Same |

### 9.1 Master-edit mode

Editor state, not document state: canvas and layers show the variant
root tree; a banner/breadcrumb shows `Component / Variant` and an
exit affordance; selection, tools, and properties operate on master
nodes (keys preserved per §6.1). All edits are ordinary document
mutations of the definition, each its own undo step, and instances
re-expand on the next resolve pass — including while still in master
mode if the canvas shows a preview, but v1 simply re-expands on exit
and on undo/redo. Cache-id retirement/allocation is nevertheless
**logically transactional at every committed master edit**, even when
visual materialization is deferred: switching a nested instance away
and back inside one master session retires and reallocates exactly
as if a resolve had run between the edits, so allocator consumption
never depends on incidental resolve timing (regression required,
including at allocator exhaustion). Exiting with an empty root is allowed (instances
expand to empty frames). Deleting the component is only possible
from the components list, not from inside master mode. **Editor
reconciliation:** if undo/redo removes or replaces the definition or
variant being edited, master mode exits to the canvas with a status
message — it never holds a stale target, and no pending inline edit
survives a variant switch, detach, delete, or undo that invalidates
its target (the edit session is cancelled, document unchanged by it).
Cache-node selection inside nested instances is owned relative to
the active editing domain: in canvas mode, the outermost authored
canvas instance; in master mode, the outermost authored instance
within the edited variant (so editing B's expanded text inside
unused master A stores the override on A's authored B instance).
Temporary expansion nodes never own persisted overrides. Edit/reset,
undo/redo, and save/load tests cover the unused-master case.
**Preview identity is editor-local:** temporary master-mode expansion
nodes are addressed by `(variant, authored owner, override path)`,
never by persistent document ids — entering, selecting within, and
exiting master mode consumes no `next_id`, changes no document bytes
or history, and works even at allocator exhaustion. Persistent cache
ids (§6.3) exist only in canvas expansion.

### 9.2 Component lifecycle operations

- **Create component** (frame selected): definition created (one
  variant, no axes, root = frame tree with keys assigned from a fresh
  `next_key`, root given a **fresh node id** distinct from the
  instance's and its placement `offset` cleared — the root is
  authored intent, not placed), frame replaced in place by an
  instance preserving the original id, placement, sizing, offset, and
  name. Nested instances inside keep their refs; their caches are
  stripped to `children: []` in the authored tree (§5.1). One undo
  step. Creating from an instance itself is rejected (detach first).
- **Insert instance**: from components list; placed at canvas center
  (or drop point), default variant, no overrides, sizing per §8.2.
- **Rename component**: definition name only; instance names
  untouched. Name uniqueness enforced (§10.2) with suffixing on
  create/paste import, rejection on explicit rename collision.
- **Delete component**: if instances exist anywhere — canvas or
  inside other masters — the operation requires choosing *detach all
  instances* or cancel; never leaves dangling references. Detaching
  inside a master replaces the nested instance with its expanded tree
  as authored nodes: fresh keys from that component's `next_key`,
  and outer overrides that targeted the nested subtree are remapped
  to the new keys by **boundary-local path rewriting**: unaffected
  outer prefix segments are preserved, exactly the detached boundary
  segment is removed, newly authored nodes are remapped to their
  fresh keys (with the containing family recorded), and suffixes
  crossing still-linked deeper instances are preserved — e.g.
  deleting B in `D→A→B→C→Text` rewrites `[a,b,c,t]` to `[a,c′,t]`,
  not to a bare target key. Rewriting happens before §7.4 closure
  validation. Two instances of the outer component with different
  overrides keep their different values (multilevel regression with
  undo/redo required). One undo step including all detaches and
  remaps; §6.2 caps revalidated transactionally.
- **Add axis / add value / add variant**: adding an axis gives every
  existing variant the axis's first value; adding a value creates no
  variants by itself; "duplicate variant" copies a tree (keys
  preserved, fresh node ids) under a new prop combination, rejecting
  duplicate combinations (combination identity is order-independent:
  `props` canonicalized sorted by axis declaration order, compared as
  a set). Removing a variant that instances reference requires
  reassigning them in the same undo step, or cancel; if the removed
  variant was the default, the earliest remaining variant in
  `variants` order becomes default *before* reassignment, and
  reassigned instances go to it with override filtering per §7.5.
  Removing the last variant is rejected (delete the component
  instead).

### 9.3 Detach semantics

Detach preserves resolved appearance and instance intent, exactly:
the resulting plain frame keeps the instance's id, placement, offset,
name, and **sizing** (a Fixed 240px instance of a Hug master stays
240px after detach and after the next resolve — restoring master
sizing is explicitly wrong); `fill`/`layout` become authored from
the root projection; cache children become authored children with
fresh ids, keys cleared, offsets recomputed from resolved geometry.
Nested instances inside remain instances (still linked), and outer
overrides targeting inside a nested instance convert into that
nested instance's own overrides (outer wins on conflict, §6.2);
overrides targeting other descendants bake into the authored nodes.
Required proof: geometry + visual equality before/after detach,
after another resolve, and across undo/redo.

**Detach inside master mode** uses the authored-detach algorithm of
§9.2 (the same one delete-component uses), not the canvas algorithm
above: the nested instance is temporarily expanded, replaced in the
authored tree by that expansion as authored nodes with fresh keys
from the containing component's `next_key` (never cleared keys —
authored nodes require `key != 0`, §5.1), deeper instances remain
linked, and transitive outer overrides are rewritten boundary-locally
before §7.4 validation. One undo step.

## 10. Serialization

### 10.1 Schema version stays 2 (minimum reader version)

`MAX_SCHEMA_VERSION` stays 2, and the derived version is 2 iff the
document has layout **or component** payload, else 1. Rationale:
`schema_version` is the minimum reader version that can open the
file meaningfully. A pre-PR29 (v2) binary ignores the unknown
`components`/`instance`/`key` fields and shows the expanded cache
with root projection as static frames (§10.3) — bumping to 3 would
make its explicit version gate reject the file outright and destroy
that degradation for no benefit. Component *editing* requires a
PR29+ binary; that is a capability fact, not a format-version fact.
PR29 must prove this with the actual `436e9f8` loader/validator
against a canonical component fixture, not a simulated field-drop,
including at the maximum admitted composed depth (48, §6.2 — chosen
so nested `children` JSON stays within serde_json's default
128-level recursion envelope for both the historical and new reader;
if the proven envelope is smaller, the cap is lowered to the proven
value before PR29 merges). The new writer's maximum-depth output
must likewise reopen in the new reader. Canonicalize-on-save
extends: instance `fill`/`layout` refreshed from the root projection
(§8.4), instance `text/font_size` reset to defaults, cache refreshed
by resolve before writing (so the static-degradation geometry is
current), nested-instance caches stripped inside definitions (§5.1),
`props` sorted by axis order, keys cleared outside variant trees and
cache annotations. PR29 implements the complete doc-level resolve
pass (expansion + existing layout solver, §8.1) and canonicalize
runs it before writing, so the writer can never emit stale cache
geometry — structural expansion alone would not suffice for a Hug
instance whose text override changed its size. PR30 then wires
resolve into the app/export paths; it does not introduce a second
geometry semantics.

### 10.2 Load validation (reject with clear error, never panic)

- Schema version 0 or > 2; component or layout payload present with
  `schema_version == 1` (rejected, fail-loud, exactly as v2 rejects
  layout payload in a v1 document today — `validate.rs`). Version is
  derived on save, but a too-low version on load means the file was
  written by something that did not understand the payload, and
  silently accepting it risks dropping intent.
- Duplicate component ids, duplicate variant ids within a component,
  `default_variant` not in variants, empty variants list.
- Duplicate component names; duplicate axis names; axis with no
  values or duplicate values; variant props not matching axes exactly
  (missing/extra/unknown value); duplicate prop combinations.
- Instance referencing unknown component/variant; instance on
  non-Frame. (Instance `fill`/`layout` in a file are projection
  cache: accepted as-is, overwritten by resolve, never validated
  against the root — stale cache is not corruption, §4.2.3.)
- Variant root not a Frame, root with `instance: Some(..)` or
  `offset: Some(..)`; any authored master-tree node with `key == 0`,
  duplicate key within the variant, or `key >= next_key`; nested
  instance in a definition with non-empty `children` (cache stored
  in a definition is invalid, §5.1).
- Dependency cycle among components; any §6.2 cap exceeded
  (reference depth, composed depth, expanded/authored node counts,
  text payload size), computed with bounded traversal.
- Override with empty path, unresolvable path, duplicate
  `(path, kind)`, kind invalid for target (e.g. `Text` on a
  rectangle, `Layout` on a non-auto frame), non-finite or
  out-of-domain values (font size, layout gap/padding — same domains
  as RFC 0001 validation).
- All existing v1/v2 validation unchanged. Legacy fixtures
  (`welcome.craft.json`, `auto-layout.craft.json`) load identically;
  a components fixture joins them in PR29.
- **Validation domains are explicit.** Authored intent (canvas nodes
  outside caches, definitions, stored overrides) gets full
  validation above. Serialized cache children get only: raw
  ingestion/resource limits, structural JSON sanity, and id safety
  (§6.3 uniqueness, `next_id` raising). Stale cache references to
  deleted components, stale override paths inside cache, and cache
  template keys are **ignored and discarded** by the authoritative
  rebuild, which runs before any consumer observes the document —
  including in PR29's intermediate build. A file with valid
  definitions and a stale nested cache therefore loads; a file with
  invalid authored intent does not. Regression required.
- **Cap applicability:** the §6.2 caps apply to documents with
  component payload and to any prospective mutation that would
  introduce it (first create-component preflights the whole
  prospective component document and rejects atomically). Component-free
  v1/v2 documents keep exactly today's validation — a legacy 2 MiB
  text node still loads — and removing the last component returns
  the document to legacy semantics. The compatibility promise in
  §10.3 is scoped accordingly.

### 10.3 Compatibility

- New binary, old file: unchanged behavior.
- Old (pre-PR29, v2) binary, component file: parses (unknown fields ignored), shows expanded
  cache as static frames, drops definitions/overrides/instance refs
  if re-saved. Documented in RELEASE.md when PR29 lands; not promised
  beyond that.
- Round-trip: save → load → save is byte-stable after canonicalize
  (cache ids preserved, §6.3), tested.

## 11. Clipboard and duplicate

`Clipboard` gains the transitive closure of definitions referenced by
copied instances (nested included). Paste semantics are **copy-time**:
the pasted result reflects definitions as they were when copied,
even if the document's definitions changed since. Paste rules,
applied bottom-up over the definition DAG (dependencies first):

- A clipboard definition is reused only if a definition with the same
  id exists in the target **and** its authored content is deep-equal
  (caches excluded, §5.1) **and** every dependency it references maps
  to the reused/imported counterpart of the clipboard's dependency.
  Shallow equality is explicitly insufficient: if A is unchanged but
  its dependency B changed since copy, A is imported as A′ pointing
  at imported B′, never reused pointing at current B.
- Otherwise import as a new definition with fresh component/variant
  ids and fresh authored node ids (keys and `next_key` preserved —
  lineage travels), remapping instance refs inside the pasted nodes
  and inside imported masters; name collision gets a numeric suffix.
- Overrides travel with instances with keys preserved and every
  `OverrideSegment.component` **remapped through the clipboard
  component-id mapping** (including overrides stored inside imported
  definitions, transitively): an override authored as `[(A,7)]`
  pasted as an import A′ becomes `[(A′,7)]`. Source-document family
  ids are never carried into a document where they denote a
  different definition. Regression: copy A→B→C with overrides at
  multiple depths, modify C, paste, verify closure, values,
  undo/redo, save→load.
- Paste remains one undo step and is rejected atomically if it would
  create a cycle — including the ordinary case of pasting an instance
  of A into master B while A depends on B — or break a §6.2 cap.
  Cross-document paste is out of scope until the app has multiple
  documents; the closure design makes it possible later without
  format change.

## 12. Performance and history

- Expansion cost is O(expanded nodes). Benchmarks (PR35, extending
  `BENCHMARKS.md` method): resolve pass for 100 instances × 100-node
  master, 10k instances of a 5-node master, nested depth 8, override
  count effect, Hug text-override remeasure. Report p50/p95 on CI
  hardware, no FPS claims.
- History snapshots now contain definitions + every instance's cache.
  The PR25 retained-size estimator is **extended in PR29** (with the
  model, not deferred to benchmarks) to count definitions, variants,
  axes, names, authored trees, override paths/payloads, nested refs,
  and materialized caches, so the 128 MiB cap bounds real retention;
  newest-entry and immediate-inverse guarantees hold even for a
  single oversized snapshot. PR35 then measures snapshot size for
  the benchmark documents and confirms eviction under component
  load, including definition-heavy/canvas-light documents. No
  structural sharing in v1; revisit only if measurements demand it.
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
| PR29 | Model + serialization + validation (§5, §10), schema-v2 component payload, fixture, complete doc-level resolve in canonicalize (§8.1), history estimator extension (§12) | Unit/round-trip/validation tests incl. key-reuse, nested-swap lineage, byte-amplification DAG, layout-disable save→load oracles, CI |
| PR30 | App wiring of resolve (paint/hit-test/export), legacy-read parity (§8, §10.3) | Idempotence cold/warm/corrupted cache, nested Hug/Fill, hit-test/SVG/PNG parity tests |
| PR31 | Create/insert instance, master-edit mode, layers/properties basics (§9, §13) | Interaction tests + visual screenshot |
| PR32 | Overrides UI + detach/swap/reset (§7, §9.2) | Interaction tests + visual |
| PR33 | Variants: axes, duplicate variant, switch UI (§7.5, §9.2) | Interaction tests + visual |
| PR34 | History proptest (inserted) | Property tests, CI |
| PR35 | Clipboard closure, perf/history benchmark fixtures (§11, §12) | Perf run recorded in BENCHMARKS.md (pending CI perf run) |
| PR36 | Stabilization, docs, Astra overall review #5 | Review ≥ 90 or named blocker |

Each PR: Gemini pre-push review of the diff, CI exact-head green,
Astra High final ≥ 90, merge on gate; publish remains Rizky's call.

**Intermediate-state safety:** from PR29 on, a component document may exist
in the editor before every operation in §9 is implemented. PR29
therefore also lands foundational mutation guards: any existing
command that would mutate a cache descendant, duplicate/paste an
instance without closure, or otherwise violate §9 is rejected with a
status message until its implementation PR lands. No intermediate
build may silently corrupt a component document or produce edits that
canonical resolve then overwrites; each PR31–PR35 removes exactly the
guards for the operations it implements, with tests.

## 15. Decisions for Rizky (defaults proposed)

- **D1.** Master lives in a registry, edited in master-edit mode —
  not as a canvas frame (§4.1 B rejected).
- **D2.** Instance = Frame + `instance` field with expanded cache,
  preserving old-binary graceful degradation (§4.1 D).
- **D3.** Override kinds v1 = Text / Fill / FontSize / Layout only;
  no structure, sizing, visibility, or root-fill overrides (§7).
- **D4.** Variants are full master trees per prop combination, keys
  from a persistent per-family allocator, never reused (§6.1);
  missing combination = axis no-op, never synthesized, direct variant
  list always available (§7.5); cross-component swap drops overrides.
- **D5.** Delete component with instances = detach-all-or-cancel;
  override validity revalidated transactionally on every mutation
  with pruned count surfaced, but invalid overrides rejected at load
  (§7.4, §9.2).
- **D6.** Insert-instance default sizing Hug/Hug for auto/hug roots,
  else Fixed at root size (§8.2); PR29–PR35 sequence as §14.

## 16. Risks and open questions

- **Cache-id churn vs. selection:** structural master edits retire
  cache ids; selection inside an instance may reset. Accepted;
  instance-level selection is stable.
- **Snapshot memory** with many large instances (§12) — measured in
  PR35 before any optimization is designed.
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
