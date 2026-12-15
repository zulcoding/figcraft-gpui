# RFC 0001 — Auto-layout v1

- **Status:** Proposed (PR19, docs only — no production code in this PR)
- **Baseline:** `main` @ `c18d14b` (Milestone B complete, Astra overall 88/100)
- **Milestone:** C — Layout Foundation (target 90–91/100)
- **Decision needed from Rizky:** approve the v1 scope in §3 and the
  defaults in §14 before PR20 starts implementation.

This RFC exists so the layout *document semantics* are decided before any
button, panel, or rendering code locks them in. Every behavior that PR20–PR27
will implement is specified here; anything not specified here is out of
scope for v1 (§3.2), not an invitation to improvise it in a UI PR.

## 1. Problem

Today every node stores a world-absolute rect (`x/y/w/h` in
`crates/figcraft-doc/src/node.rs`), frames hold `children: Vec<Node>`, and
all placement is manual: drag, resize handles, align/distribute, snapping
(PR14). There is no way to say "these children flow left-to-right with 12pt
gaps and 16pt padding, and the frame hugs them" — the single most valuable
capability for maintainable design work, and the largest UX gap Astra's
overall review #3 identified.

Auto-layout touches serialization, undo, selection, snapping, hit-testing,
rendering, export, and the properties panel. Getting the model wrong is
far more expensive to fix after files in the wild depend on it, so the
model comes first (this RFC), implementation second (PR20+).

## 2. Current model facts this RFC builds on

Verified against `c18d14b`, not assumed:

- `Node { id, kind, name, x, y, w, h, fill, text, font_size, children }`;
  kinds are `Frame | Rectangle | Ellipse | Text`. Only frames have
  meaningful children. Coordinates are world-absolute points (`f32`);
  frame children move with their frame via subtree translation.
- `children` order is z-order: later siblings paint and hit-test on top.
- `Document { nodes, next_id }`, serialized as pretty JSON
  (`.craft.json`) with serde. There is **no schema version field today**.
  `examples/welcome.craft.json` is the shipped legacy fixture and already
  has a load/round-trip test.
- Undo is whole-document snapshots (`History`, max 100 entries); the app
  commits the pre-mutation document once per user action. PR15 measured a
  ~364 MiB serialized-size proxy for 100 snapshots of a 10k-node document.
- `figcraft-doc` is pure Rust (serde only, no GPUI). Canvas, hit-testing,
  align/snap, SVG export, and PNG export (via SVG) all read `x/y/w/h`
  directly. Text is single-line (Enter commits the editor); there is no
  text wrapping. Canvas text is shaped by GPUI; export text is rendered
  by resvg with system fonts — two different text stacks.
- Frame clipping already exists in canvas, hit-testing, and SVG export:
  children spilling outside an ancestor frame are clipped and not hit.

## 3. Scope

### 3.1 In scope for v1

- A **frame** may opt in to auto-layout: horizontal or vertical flow of its
  direct children.
- `gap` (uniform, main axis), `padding` (per-side insets).
- Main-axis alignment: `Start | Center | End | SpaceBetween`.
- Cross-axis alignment: `Start | Center | End`.
- Per-node, per-axis sizing: `Fixed | Hug | Fill` (semantics in §5.3).
- Nested auto-layout (auto frame inside auto frame, mixed axes).
- Layout-aware resize, child reorder by drag, reparent in/out.
- Properties UI for all of the above, reusing the PR17 `TextInput`.
- Undo/redo, serialization compatibility, export consistency, benchmarks.

### 3.2 Explicit non-goals for v1

- Wrap layout, grid layout, responsive breakpoints.
- Full CSS Flexbox compatibility (no flex-grow weights, no flex-shrink,
  no min/max constraints, no baseline alignment, no `align-self`).
- Absolute-positioned ("ignore auto-layout") children inside an auto
  frame. Workaround in v1: nest a freeform frame. Revisit after v1.
- Text wrapping / multi-line text measurement.
- Components, variants, constraints/pinning for freeform frames.
- Hidden/locked nodes (the model has no such fields yet; when they are
  added, hidden children must be excluded from layout — noted here so
  that future RFC cannot silently break this one).
- Multiplayer/CRDT considerations.

## 4. Core decision: intent vs. resolved geometry

Three categories of state, kept strictly separate:

| Category | Examples | Persisted | Source of truth |
|---|---|---|---|
| Document intent | axis, gap, padding, alignment, sizing modes, child order, fixed sizes, freeform rects | Yes | **Yes — the only one** |
| Resolved geometry | computed position/size of managed children and hug containers | As cache only (§4.2) | No — always derivable |
| Editor transient state | hover, insertion preview, drag ghost, guides | No | No |

**Principle: one source of truth for layout intent. Resolved geometry is
a deterministic function of intent and is never edited directly.**

### 4.1 Options considered

**A. Materialized cache (chosen).** After every mutation, a pure
`Document::relayout()` recomputes resolved geometry and writes it back
into the existing `x/y/w/h` fields of managed nodes. All current
consumers (canvas, hit-test, selection, snap targets, align, SVG/PNG
export, properties) keep reading `x/y/w/h` and automatically agree with
each other. Intent lives in new fields (§5); for a managed node, `x/y`
(and `w/h` when sizing is Hug/Fill) are cache, not intent.

**B. Separate resolved map.** `resolve(doc) -> HashMap<Id, Rect>` computed
per frame; every consumer refactored to read the map instead of node
fields. Purer, but it rewrites canvas/hit-test/snap/align/export/
properties in one step, and during the transition any consumer still
reading `x/y/w/h` silently diverges — exactly the two-sources-of-truth
failure this RFC must avoid.

**C. Parent-relative coordinates.** Migrating all coordinates to
parent-relative space is a bigger breaking change than auto-layout needs
and would invalidate hit-testing, clipping, align, and export math that
currently work. Rejected.

### 4.2 Rules that keep option A honest

1. `relayout()` is pure, deterministic, and total: same intent + same
   text measurer (§7) ⇒ same resolved geometry, on every run.
2. Every mutating `Document` operation that can affect layout ends by
   relayouting, or the app layer relayouts immediately after the
   operation and before paint. No code path may paint, hit-test, export,
   or save a document whose cache-classified geometry (§5.2) is stale. PR22 adds a
   debug-build assertion (relayout is idempotent: running it again
   changes nothing) to catch bypasses in tests.
3. On load, fields classified as cache under §5.2 are treated as a
   cache hint and overwritten by relayout before first paint. A
   hand-edited or stale cache in a file can therefore never corrupt
   layout; intent-classified fields remain authoritative.
4. Direct geometry edits (drag, resize handles, properties x/y/w/h,
   align, nudge) never write a managed node's cache fields as intent;
   they are translated into intent changes or rejected per the behavior
   matrix (§9).
5. Because the cache is serialized in the existing fields, a pre-PR20
   binary opening a layout document shows the correct static geometry
   (graceful degradation) — but see §8.3: it will drop layout intent if
   it re-saves. Forward compatibility is explicitly not promised.

## 5. Data model (PR20 implements exactly this)

New types in `figcraft-doc` (pure, no GPUI types):

```rust
pub enum Axis { Horizontal, Vertical }
pub enum MainAlign { Start, Center, End, SpaceBetween }
pub enum CrossAlign { Start, Center, End }
pub enum SizeMode { Fixed, Hug, Fill }

pub struct Insets { pub left: f32, pub right: f32, pub top: f32, pub bottom: f32 }

pub struct AutoLayout {
    pub axis: Axis,
    pub gap: f32,            // >= 0, finite
    pub padding: Insets,     // each >= 0, finite
    pub main_align: MainAlign,
    pub cross_align: CrossAlign,
}

pub struct AxisSizing {
    pub mode: SizeMode,      // default Fixed
    /// Authoritative intrinsic basis for Fill fallback (§6.2): captured
    /// from the resolved size at the moment the axis enters Fill.
    /// Meaningful only when mode == Fill; never derived from cache.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub basis: f32,
}

pub struct LayoutSizing {
    pub width: AxisSizing,   // default Fixed
    pub height: AxisSizing,  // default Fixed
}

pub struct Point { pub x: f32, pub y: f32 }
```

`Node` gains three fields, all serde-defaulted so legacy files parse
unchanged:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub layout: Option<AutoLayout>,        // Some only on Frame; None = freeform
#[serde(default, skip_serializing_if = "LayoutSizing::is_default")]
pub sizing: LayoutSizing,              // Fixed/Fixed unless set
#[serde(default, skip_serializing_if = "Option::is_none")]
pub offset: Option<Point>,             // Some iff child of a freeform frame (§5.4)
```

`Document` gains a schema version (§8):

```rust
#[serde(default = "legacy_schema_version",
        skip_serializing_if = "is_legacy_schema_version")]  // absent = 1, omitted when 1
pub schema_version: u32,
```

### 5.1 Invariants

- `layout: Some(..)` is only valid on `NodeKind::Frame`. Load validation
  rejects it on other kinds with a clear error (§8.2) rather than
  silently ignoring intent.
- Freeform remains first-class: `layout: None` frames and top-level nodes
  behave exactly as today. Auto-layout is opt-in per frame.
- Node ids are stable across enable/disable/reorder/relayout.
- **Child order is `children` Vec order, which is also z-order.** There
  is no second ordering list. Reordering a managed child therefore also
  changes its z-order among siblings; this is accepted for v1 (children
  of an auto frame rarely overlap by construction) and documented in the
  UI copy if it ever surprises. Layers panel order and layout order can
  never disagree because they are the same list.
- A node is **managed** iff its parent frame has `layout: Some(..)`.
  Managed-ness is derived from the parent, never stored on the child.

### 5.2 What `x/y/w/h` mean, per node

Position ownership depends exclusively on parent context, regardless of
the node's own layout:

| Parent context | `x/y` |
|---|---|
| Top-level | Intent (authoritative) |
| Freeform frame | Cache: parent resolved origin + `offset` intent (§5.4) |
| Auto frame (managed) | Cache (resolved by parent layout) |

Dimension ownership is per-axis and follows **effective** sizing
semantics, not merely the stored enum:

| Effective sizing on that axis | `w`/`h` |
|---|---|
| Fixed | Intent |
| Active Hug (auto frame, or text) | Cache |
| Active managed Fill | Cache |
| Dormant Fill (top-level or freeform parent: no container to fill) | Intent — behaves as Fixed at stored size; mode and `basis` preserved so reparenting into an auto frame activates it |
| Unsupported Hug (Rectangle/Ellipse/freeform frame: behaves as Fixed) | Intent |

The properties UI only offers Hug for auto frames and text, and Fill
only where it can be active or deliberately dormant via reparenting.
A non-Fill axis's `basis` is meaningless: it is cleared on
canonicalization and never serialized.

### 5.3 Sizing semantics

- **Fixed:** the stored `w`/`h` on that axis is the intent. Minimum 1pt,
  as today.
- **Hug:** size on that axis is derived from content: for an auto frame,
  padding + children extent on that axis; for text, measured intrinsic
  size (§7). `Hug` on a **freeform** frame is not supported in v1 and
  behaves as `Fixed`: with world-absolute child coordinates a freeform
  hug would have to either move the frame's authoritative `x/y` or clip
  children outside it, and neither is acceptable silently. Enabling
  auto-layout is the v1 way to get a content-sized frame.
- **Fill:** size on that axis is allocated by the parent auto-layout
  (§6): equal share among Fill siblings on a non-Hug main axis,
  intrinsic contribution under a Hug parent, stretch on the cross axis
  (§6.2). No weights in v1.

### 5.4 Freeform subtree coordinates (offset intent)

World-absolute storage breaks down when a freeform frame is itself
managed: relayout moves the frame, and its descendants must follow
without trusting any cached position. Therefore position intent is
relative exactly where a parent owns placement:

- **Top-level node:** `x/y` is intent, `offset: None`.
- **Child of a freeform frame:** `offset` is intent (position relative
  to the frame's resolved origin); `x/y` is cache, recomputed by
  relayout as `parent_origin + offset`, recursively for deeper
  freeform descendants. A nested auto frame under a freeform ancestor
  is reached by the same traversal: its origin comes from its offset,
  its children from its layout.
- **Managed child:** `x/y` is cache from the parent layout,
  `offset: None`.

Dragging a freeform child edits its `offset`; moving a freeform frame
(top-level intent, or managed cache) carries the whole subtree through
relayout. Reparenting recomputes `offset` (or clears it) to preserve
the visual rect when the destination is freeform/top-level (§9).
Legacy v1 files have no `offset`: on load it is derived top-down using
the same working-origin convention as the solver (§6), never a
separate `f32` reconstruction pass:

```text
parent_working_origin: f64
offset = f32(f64(legacy_child_position) - parent_working_origin)
child_working_origin = parent_working_origin + f64(offset)
```

Deriving against the already-reconstructed parent working origin —
not the legacy parent value — keeps reconstruction error from
accumulating with nesting depth: each restored position differs from
its legacy value by at most 0.125pt within the §8.2 domain,
independent of depth. PR20 requires an alternating-magnitude nested
legacy fixture; PR21 verifies the resulting geometry through the
actual solver. The derived offset becomes the intent and is
written on save; thereafter it, not the legacy cache, is
authoritative. A nested legacy precision fixture is required in PR20.
In a v2 file, `offset` present on a top-level/managed node, or absent
on a freeform child, is a load error (§8.2) — intent is never guessed
from cache in v2. Acceptance, restricted to fields that are actually
cache under §5.2 effective ownership and within the §8.2 numeric
domain: tampering only with serialized cache fields never changes
resolved geometry after relayout. (Dormant-Fill and unsupported-Hug
dimensions are intent, so changing them legitimately changes geometry.)

## 6. Layout algorithm (PR21 implements exactly this)

Deterministic two-phase layout, recursive over the tree. No iteration to
fixpoint, no constraint solver, no dependence on hash-map order.
Arithmetic model: all solver intermediates use `f64`. Reductions
follow `children` Vec order using a fixed evaluation order (floating
point addition is not associative, so determinism comes from specified
order, not order independence). No intermediate numeric-domain
saturation is applied; semantic minimum-size and
nonnegative-inner-space rules remain applicable. Recursive placement
propagates an **unrounded `f64` working origin**; rounded materialized
`f32` caches are never reused as intermediate placement inputs, so
rounding does not accumulate across descendants. Saturation applies
only when materializing output: resolved sizes clamp to 1..=1e6 and
resolved origins clamp to ±2e6, then cast to `f32` cache; the working
origin itself is not saturated during traversal. Identical intent,
measurer results, and evaluation order produce identical resolved
geometry. Example fixture: Fixed parent width
1e6, three Fixed children width 1e6, gap 0, `MainAlign::End`, parent
x=0 ⇒ first child resolved x = -2e6 exactly (alignment computed before
origin saturation), second -1e6, third 0.

```text
relayout(doc, measurer):
  for each top-level node: layout_node(node, available = None)

layout_node(node, available):        # returns resolved size
  Phase A — measure (bottom-up):
    intrinsic size per axis from sizing mode:
      Fixed -> stored size
      Hug   -> content extent (children measured first, recursively)
      Fill  -> intrinsic fallback (see §6.2) for measuring purposes
    text intrinsic comes from the injected measurer (§7)
  Phase B — arrange (top-down), only if node is an auto frame:
    inner main size  = resolved main size - main padding (clamped >= 0)
    fixed/intrinsic children take their measured main size
    remaining = inner - sum(fixed/intrinsic) - gap * max(n - 1, 0)
    if parent main-axis sizing == Hug:
        Fill children retain individual measured contributions (§6.2)
    else:
        each Fill child gets max(1.0, remaining / fill_count) on main axis
    cross axis: Fill child gets inner cross size (max 1.0);
                others keep measured size, offset by cross_align
    main positions from main_align; SpaceBetween distributes any
    positive remaining as extra inter-child space on top of gap
    recurse into child frames with their resolved rect as available
  if node is a freeform frame:
    each child origin = node resolved origin + child offset (§5.4);
    recurse into every child (reaching nested auto frames)
  write resolved x/y/w/h cache for managed children, freeform
  children, and hug sizes
```

### 6.1 Edge cases (all defined, all unit-tested in PR21)

| Case | Behavior |
|---|---|
| Empty auto frame, Fixed | Keeps fixed size; nothing to arrange |
| Empty auto frame, Hug | Size = padding sum per axis, min 1pt |
| Single child | No gap applied; `SpaceBetween` behaves as `Start` |
| `SpaceBetween` with Fill children | Fill children consume positive remaining space first; main alignment then operates on post-Fill remaining space, which is 0, so `SpaceBetween` adds nothing beyond `gap` when any Fill child expanded |
| Multiple Fill children | Equal split of remaining main space, except under a Hug parent where each keeps its intrinsic contribution (§6.2) |
| Remaining space <= 0 (non-Hug parent) | Fill children get 1pt main size; overflow, no shrink of fixed children (no flex-shrink in v1) |
| Children larger than container | Overflow in flow direction; existing frame clipping applies visually and in hit-testing |
| Padding larger than fixed size | Inner size clamps to 0; see alignment precedence row below |
| `Center`/`End` with overflow | Formula still applied: content may start before the padding edge (center overflows both sides). No special-casing |
| Fractional sizes | Intent and materialized geometry use `f32`; solver intermediates use `f64` per §6. No integer rounding is performed |
| Nested mixed axes | Recursion handles it; a hug parent measures an auto child by the child's own layout rules |
| Deep nesting | Recursion depth = tree depth; PR21 tests depth >= 32; stack safety for pathological depth is a PR25 benchmark item, not a v1 solver concern |
| Extreme finite values | Numeric domain (§8.2): intent coordinates within ±1e6, offsets/cache within ±2e6, sizes/basis 1..=1e6, gap/padding 0..=1e6; measurer output clamped to 1..=1e6 per axis, non-finite (incl. NaN) treated as 1 (empty Hug text resolves to 1pt min); intermediates are `f64` with saturation only at final size/origin (§6). Resolved sizes never exceed 1e6, so basis capture from any resolved size is always valid intent. Valid intent therefore never produces non-finite geometry |
| Padding exceeds container + Center/End | Inner box origin is `x + padding.left` (resp. top), inner size clamps to 0, alignment formula applies within that inner box; content overflows from there. Padding offset does not override alignment |

### 6.2 Hug/Fill dependency (the cycle case)

```text
Parent width: Hug
└── Child width: Fill
```

The parent needs the child's size; the child needs the parent's. V1
resolves this by **deterministic intrinsic fallback, without rewriting
intent**: when measuring a hug container, a Fill child contributes its
**intrinsic contribution** — text measured (§7), auto frame content
extent, and for nodes without intrinsic content
(Rectangle/Ellipse/freeform frame) the persisted per-axis `basis`
captured when the axis entered Fill (§5). Intrinsic contribution is
distinct from allocated resolved size: under equal-split allocation a
Fill child may resolve larger or smaller than it contributed, and
transitions that preserve geometry (§9 disable) must preserve the
contribution, not the allocation.
Basis is intent, stored independently of resolved geometry, so editing
serialized cache fields can never change the fallback. Allocation
precedence on the main axis is normative:

| Parent main-axis sizing | Fill child allocation |
|---|---|
| Fixed | Equal share of remaining space (§6 Phase B) |
| Fill (externally resolved allocation) | Equal share of remaining space |
| Hug | Each Fill child keeps its own intrinsic contribution — unequal intrinsics stay unequal; equal-split does not apply |

On the **cross axis** of a hug-cross container, a Fill child contributes
its intrinsic size during measurement, then stretches to the container's
resolved inner cross size (matching the tallest/widest sibling) — that
is the expected fill behavior, not a contradiction of the fallback. If
the parent later becomes Fixed (or is itself given more space as a Fill
child of *its* parent), the same child intent starts filling for real —
no mode was destroyed. PR21 fixtures include unequal-intrinsic Fill
siblings under Hug (mixed text/rectangle/nested auto frame) with
explicit expected geometry, identical after repeated relayout.

There is no relayout loop: measure is one bottom-up pass, arrange is one
top-down pass, and the fallback makes every size well-defined in the
measure pass.

## 7. Text measurement boundary

Hug text needs an intrinsic size, but `figcraft-doc` must stay pure and
font-free. Therefore:

```rust
pub trait TextMeasurer {
    /// Intrinsic single-line size of `text` at `font_size`.
    fn measure(&self, text: &str, font_size: f32) -> (f32, f32);
}
```

- The app injects a GPUI-backed measurer (shaped line width, font line
  height) — the same shaping the editor already uses for cursor
  hit-testing (PR13), so hug size matches what the user sees.
- Tests and headless use inject a deterministic fake (fixed per-char
  advance). Layout correctness tests never depend on real fonts.
- `figcraft-doc` ships a documented approximate default measurer
  (advance estimate from `font_size`) used only when no measurer is
  injected; it is labeled approximate wherever exposed.
- Export does **not** re-layout: PNG/SVG export reads materialized
  resolved geometry (§4), so canvas and export consume identical
  resolved layout rectangles even though resvg's font stack differs
  from GPUI's. Glyph extents/fallback/clipping may still differ between
  the two font stacks; the guarantee is rectangle identity, not pixel
  identity. This is a deliberate consequence of option A.
- Hug text size is therefore font-dependent across machines, like every
  design tool. The serialized cache (§4.2 rule 3) gives the opening
  machine the author's geometry until its first relayout with local
  fonts.
- During inline text editing, the container does not resize live;
  relayout happens once on commit (one undo, §10). The editor overlay
  uses the pre-edit resolved rect.

## 8. Serialization & compatibility (PR20)

### 8.1 Legacy documents

- Files without `layout`/`sizing`/`offset`/`schema_version` (the layout payload, matching schema derivation in §8.1) (everything written
  up to `c18d14b`, including `examples/welcome.craft.json`) load with
  v1 semantics: every frame freeform, every sizing Fixed/Fixed, offsets
  derived (§5.4). Compatibility guarantees preserved visual/document
  meaning, not serialized shape: a legacy document containing freeform
  children becomes a canonical v2 document on save because it now
  carries `offset` intent, even if auto-layout was never enabled. A
  legacy document with only top-level nodes re-saves as v1 with no new
  fields.
- `schema_version` is **derived, never independently authoritative**:
  it is computed from content (2 iff the document contains any
  `layout: Some(..)`, non-default `sizing`, or `offset`; otherwise 1),
  canonicalized on load (after legacy offset derivation), after every
  mutation, and on save, so the in-memory field and the serialized
  field cannot disagree. Load lifecycle:

  | Version in file | Layout payload | Handling |
  |---|---|---|
  | absent | none | Legacy v1 semantics; offsets derived (§5.4); canonical version then derived from content |
  | 1 | none | Same legacy handling as absent |
  | absent or 1 | present | Load error: layout intent in a v1 document is never silently accepted or dropped |
  | 2 | none | Accepted only if structural offset validation (§5.4) passes — a v2 document with freeform children but no offsets is invalid, not "layout-free"; canonical save writes 1 only if content truly derives 1 |
  | 2 | present | Valid v2 |
  | 0 or > MAX_SUPPORTED | any | Load error naming found vs. supported version |

### 8.2 Validation on load

Supported numeric domain: top-level intent `x/y` finite within ±1e6;
`offset` components finite within ±2e6 (the full difference of two
valid legacy coordinates; transitions involving resolved v2
coordinates remain subject to §9 destination-domain preflight —
positional intent is never silently clamped);
serialized cache origins finite within ±2e6 (saturation occurs only
when materializing output geometry per §6; intermediate working
origins remain unsaturated); `w/h` and Fill `basis` finite within
1..=1e6; `gap`/padding finite within 0..=1e6. Clear load errors (no silent intent loss) for
anything outside that domain — including legacy files, whose
out-of-domain coordinates are rejected with a clear error rather than
silently clamped — plus: `layout` on a non-frame; `offset` inconsistent
with parent kind in v2 (§5.4); unknown enum values (serde already
errors); and the version/payload combinations in §8.1. Every legal
transition produces in-domain intent: resolved sizes saturate at 1e6
(§6.1), so basis capture and Fixed materialization are always
serializable. UI input validation clamps gap/padding to finite
0..=1e6 before intent is written, reusing PR17 field validation
patterns. PR20 fixtures cover every §8.1 row and each domain boundary.

### 8.3 Forward compatibility

Explicitly **not** promised: a pre-PR20 binary ignores unknown fields,
shows correct static geometry from the cache, but drops layout intent if
it re-saves. `schema_version: 2` exists so current and future binaries
can detect and error clearly; it cannot retroactively protect old
binaries. This limitation goes in RELEASE.md known limitations when
PR20 lands.

### 8.4 Round-trip

Save → load → relayout must reproduce identical intent and identical
resolved geometry (with the same measurer). Acceptance is split by PR:
PR20 proves intent serialization, validation, and structural round-trip
(legacy welcome file, nested auto-layout document, invalid documents,
every §8.1 combination); PR21 proves solver geometry round-trip and
idempotence; PR22 proves app-level load/relayout enforcement before
first paint.

## 9. Interaction behavior matrix (PR23/PR24 implement exactly this)

Two rules govern every row. **Destination-domain preflight:** a
transition whose derived intent would leave the §8.2 domain (e.g.
reparenting a node resolved at x=1,000,100 to top level, where intent
is bounded ±1e6; or a derived offset beyond ±2e6) is rejected
atomically — status message, no mutation, no history entry, never a
silent positional clamp. This applies to reparent, disable, and
paste/duplicate alike, with boundary fixtures. One named case:
disabling a managed Fill auto frame whose intrinsic contribution
exceeds the 1e6 basis domain (e.g. two Fixed 750,000 children) is
rejected atomically, unlike ordinary Fill entry which captures the
bounded resolved size; fixture required. **Precision contract:**
geometry-preserving transitions (disable, reparent to freeform,
legacy migration) preserve each node's position within 0.125pt
absolute — the `f32` reconstruction bound at domain magnitudes —
with no accumulation across descendants. Offset derivation in every
geometry-preserving transition uses pre-transition **unrounded child
working positions** and reconstructed post-transition parent working
origins, subtraction in `f64`, one final conversion to `f32` offset
intent — never materialized cache values. Placement propagates
unrounded `f64` working origins (§6); the contract applies when no
output saturation engages. Required fixtures: multilevel
fractional-offset disable, including a large-origin case where
deriving from materialized positions would move a grandchild by
0.25pt. This tolerance is
distinct from exact relayout idempotence and canonical save/load
round-trip, which remain exact. A fractional large-origin disable
fixture is required.

| Interaction | Behavior |
|---|---|
| Enable auto-layout on frame | Children keep order (= z-order); existing child sizing intent is preserved (dormant Hug/Fill activates), plain Fixed children keep sizes; the frame's own outer sizing is preserved (a dormant Hug axis becomes a real hug; outer Fill stays Fill); defaults axis Horizontal, gap 0, padding 0, align Start/Start; children rearrange immediately; one undo |
| Disable auto-layout | Geometry preservation covers the frame, its children, and all descendants. `layout = None`; each direct child gains `offset` derived from unrounded working positions per §9 precision contract (§5.4); direct-child Fill axes convert to Fixed at resolved size and Hug leaves to Fixed, but active Hug on nested auto-frame/text children is preserved (resetting it would redistribute that child's own Fill descendants); the frame's own Hug axes reset to Fixed at resolved size (freeform Hug unsupported, §5.3), while a Fill axis preserved because the frame is itself managed by an outer auto frame has its `basis` set to the pre-disable **intrinsic contribution** (§6.2) — not the allocated resolved size, which differs under equal-split allocation — before the frame becomes freeform. Fixture-tested: direct Hug parent, nested Hug→Fill-auto→unequal Fill siblings, and Hug child with unequal Fill descendants, across disable/undo/redo/save/load; one undo |
| Create/draw shape or text inside auto frame | New node appended at end of flow with Fixed/Fixed at drawn size, relayout immediately; one undo |
| Multi-selection drag containing managed children | Rejected as a whole with a status message, matching align/distribute; v1 reorder drag is single-child only |
| Change axis/gap/padding/align | Intent change + relayout; one undo per committed field edit |
| Resize Fixed auto container | Container size intent changes; Fill children reallocate; one undo per gesture |
| Resize Hug container (handle drag) | That axis converts Hug → Fixed at the dragged size; other axis unchanged; one undo |
| Resize managed Fill/Hug child | That axis converts to Fixed at the dragged size; other axis unchanged; one undo |
| Resize managed Fixed child | Size intent changes; siblings reflow; one undo |
| Drag managed child within parent | Reorder: insertion index from pointer position vs. sibling main-axis midpoints, insertion indicator shown, dragged child follows pointer as ghost; drop commits order change, one undo; Esc cancels with no history entry |
| Drag managed child out of parent | Past parent bounds, drop reparents per destination rules below; one undo |
| Drag free node into auto frame | Insert at index from pointer position; existing sizing intent preserved (dormant Fill/Hug activates, Fixed keeps size); one undo |
| Reparent destination rules | Freeform/top-level destination: visual rect preserved at drop, `offset` recomputed; Fill axes convert to Fixed at resolved size, Hug (text/auto frame) preserved, Hug leaf converts to Fixed. Auto destination: insertion index determines position and destination layout determines geometry — visual rect is *not* promised; sizing intent preserved. Destination resolution precedence: (1) if the drop point targets the dragged node or any descendant frame, the drop is rejected outright — no fall-through to an underlying frame or canvas, no mutation, no history; (2) otherwise eligible destinations exclude the dragged subtree, and among nested/overlapping eligible frames the deepest, then topmost, wins; an unchanged drop creates no history entry |
| Explicit sizing selector change | Entering Fill from Fixed or Hug captures `basis` = current resolved size; Fill/Hug→Fixed makes current resolved size the Fixed intent; →Hug needs no basis and clears any stale basis. One undo |
| Drag auto container itself | Moves as a whole (subtree translation, as today); if managed, dragging reorders it among siblings instead |
| Align/distribute selection containing a managed child | Rejected as a whole with a status message (no partial application to the free subset) |
| Arrow-key nudge managed child | No-op with status message (position is layout-owned) |
| Snapping | Managed children are never snap-moved; the container snaps as a whole; resolved rects of managed nodes remain valid snap *targets* for free nodes |
| Properties x/y of managed child | Read-only resolved values (disabled fields) |
| Properties w/h | Editable only when that axis is Fixed; otherwise the sizing-mode selector is the control |
| Duplicate managed child | Clone inserted immediately after source, copying sizing (including `basis`) and (for frames) layout intent deep; freeform-subtree offsets copied relative; fresh ids; one undo |
| Copy/paste into auto frame | Pasted at end of flow, intent copied deep; paste into freeform preserves visual rect as today |
| Delete managed child | Siblings reflow in the same transaction; one undo |
| Text commit inside auto frame | Relayout once on commit; container hug size updates; one undo total for the edit |
| Layers panel reorder (z-order buttons) on managed child | Same list as layout order (§5.1): z-order change is a flow reorder; both update together; one undo |

Smart guides must never suggest a position the layout engine will
immediately override: guides apply to free nodes and containers, not to
managed children.

## 10. Undo/redo & history

- **One committed user action that changes document intent = one undo
  entry.** Cancellation, rejection, and no-op edits (unchanged reorder
  drop, repeated property commit with same value) create none. Relayout
  is an internal
  consequence and never commits history per affected child. This matches
  the existing snapshot-once pattern in `state.rs`.
- Snapshots store intent + cache together (whole `Document` clone, as
  today); undo restores both, and relayout idempotence (§4.2) guarantees
  the restored cache matches restored intent.
- History memory: layout fields add a small constant per node; the
  dominant term remains whole-document snapshots (~364 MiB proxy at
  10k nodes / 100 entries, PR15). V1 does not rewrite history
  speculatively. PR25 re-measures with layout documents and only then
  evaluates delta history / structural sharing / snapshot budget, based
  on evidence.

## 11. Performance requirements (PR25 measures; targets set here)

Workloads to add to the existing perf baseline (`BENCHMARKS.md`,
`perf_baseline` example, manual `perf` label / dispatch — normal PRs are
not slowed):

| Scenario | Sizes | What it proves |
|---|---|---|
| Flat auto frame, relayout | 100 / 1k / 10k children | Near-linear arrange cost |
| Nested auto frames (mixed axes) | 1k / 10k nodes, depth 8/32 | No recursive amplification |
| Mixed freeform + auto document | 10k nodes | Relayout cost when most of the doc is freeform |
| Single child resize in 10k doc | — | Invalidation scope of full relayout |
| Gap/padding change | 1k / 10k | Recompute cost of the common edit |
| Hug text change | 1k text nodes | Measurer cost, cache need |
| Save/load layout document | 10k nodes | Serialization overhead vs. PR15 baseline |
| History commit, layout document | 10k nodes | Snapshot memory proxy vs. ~364 MiB baseline |

Design targets (proposed, not measured claims): relayout cost grows
near-linearly in processed nodes; v1 does full-document relayout per
mutation and only adds incremental invalidation if PR25 numbers show a
material problem. Regression gate once baselined: p95 within 2× of the
recorded baseline on the same workflow, or an explicit explanation in
the PR. Microbenchmarks are never presented as FPS/frame-time claims.

## 12. Dependency decision

Implement the solver in `figcraft-doc` with **no new dependency** for v1.
The v1 rule set (single-axis flow, gap, padding, three sizing modes) is
small, and owning it keeps the pure crate serde-only and the semantics
exactly as specified here. A general layout library (e.g. a flexbox/grid
engine) was considered and deferred: it brings a much larger style model
than v1 needs, a mapping layer that can diverge from this RFC, and
dependency-governance cost under the PR18 `cargo-deny` policy. Revisit
only if wrap/grid enters scope, with a dependency review per PR18 rules.
This is a scope decision, not a claim that libraries are worse in
general; no library was benchmarked for this RFC.

## 13. PR20–PR27 plan (Milestone C)

Each PR: Gemini pre-push review with inline diff, push, exact-head CI
green (default + wayland-only + package + clean-distro + supply-chain),
Astra High final review, merge when gate ≥90 is met. No Rust builds on
the VM; CI is the build evidence. Publish remains Rizky's decision only.

| PR | Scope | Acceptance gate |
|---|---|---|
| PR19 | This RFC (docs only) | Architecture approval; Rizky approves v1 scope (§14) |
| PR20 | Layout model & serialization (§5, §8); no UI, no solver behavior change | Legacy fixture loads with meaning preserved; layout round-trip; invalid intent errors clearly; freeform behavior identical; offset synchronization regression: legacy load → move freeform child → save → reopen preserves the edited position (no stale authoritative offsets from existing mutation paths) |
| PR21 | Pure layout engine (§6, §7 trait + fake measurer) | Deterministic unit tests with explicit expected geometry for every §6.1 case; no non-finite geometry from valid intent |
| PR22 | Resolved-geometry integration: relayout wiring, canvas/hit-test/selection/snap/export consistency, GPUI measurer | Canvas and PNG/SVG export agree on nested fixtures; visual evidence from CI artifact; freeform regression tests green |
| PR23 | Properties UI: enable/disable, axis, gap, padding, align, sizing selectors (PR17 `TextInput` reuse) | Single undo per edit; save/reopen/undo consistent; visual evidence |
| PR24 | Resize/reorder/reparent interactions per §9 (split into sub-PRs if scope demands) | Deterministic interaction scenarios; cancel-gesture safety; nested visual evidence |
| PR25 | Performance & history hardening (§11 workloads) | Before/after evidence with method; invalidation strategy documented from numbers |
| PR26 | Real IME verification (IBus/Fcitx5, canvas + properties), interaction regression scenarios, evidence refresh | Manual evidence or explicit `unverified` status — unit tests do not substitute |
| PR27 | Milestone C stabilization: fixtures, export verification, known limitations, release notes draft | Astra overall review #4; publish still Rizky's call |

Required regression fixtures (named now, implemented in PR20–PR24):
tampered Fill-leaf cache → unchanged geometry; unequal-intrinsic Fill
siblings under Hug → explicit individual allocation; mixed
text/rectangle Fill under Hug → relayout idempotence; managed freeform
frame with descendants → relative placement preserved across
relayout/save/load; nested auto → freeform → auto → complete recursive
resolution; dormant Fill reparented into auto → defined transition;
managed child reparented between auto frames → destination geometry;
frame dropped into its own descendant → rejected without
mutation/history; empty Hug text → 1pt minimum; extreme finite
padding/gap → §8.2 domain policy; version/layout payload mismatch →
§8.1 table; nested Hug → Fill-auto (unequal historical basis) →
disable → geometry preserved across undo/redo/reload; descendant drop
→ rejected with no fall-through mutation/history; numeric-domain
boundaries (coordinates, offset, basis capture, NaN measurer,
destination-preflight rejection, extreme-overflow alignment §6,
fractional large-origin disable precision).

## 14. Decisions for Rizky

Defaults below are already baked into the sections above so PR20 is not
blocked on answers; Rizky approving this RFC approves them, and any
single one can be flipped before PR20 without redesigning the rest.

| # | Decision | RFC default |
|---|---|---|
| D1 | V1 scope (§3) | Horizontal/vertical, gap, padding, Fixed/Hug/Fill, nested; no wrap/grid/absolute children |
| D2 | Geometry ownership (§4, §5.4) | Materialized cache in `x/y/w/h`; intent in `layout`/`sizing`/`basis`/`offset`; export never re-layouts |
| D3 | Hug/Fill cycle (§6.2) | Intrinsic fallback (persisted `basis` for leaves), intent preserved; Hug parent keeps unequal Fill intrinsics unequal |
| D4 | Child order = z-order (§5.1) | One list; reorder changes both |
| D5 | Forward compatibility (§8.3) | Not promised; legacy-read guaranteed, `schema_version` for clear errors |
| D6 | Solver dependency (§12) | Own pure implementation, no new dependency in v1 |

## 15. Approval checklist

- [x] Data model specified (§5)
- [x] Source-of-truth rules specified (§4)
- [x] Hug/Fill cycle behavior specified (§6.2)
- [x] Nested layout algorithm specified (§6)
- [x] Resize/interaction matrix specified (§9)
- [x] Undo transaction semantics specified (§10)
- [x] Serialization compatibility specified (§8)
- [x] Text measurement boundary specified (§7)
- [x] Performance workloads specified (§11)
- [x] Dependency decision recorded (§12)
- [x] Explicit non-goals listed (§3.2)
- [ ] Rizky approves v1 scope and §14 defaults
