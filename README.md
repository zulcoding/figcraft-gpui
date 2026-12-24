# Figcraft GPUI

A Figma-like design canvas, built in **Rust-only GPUI** — no Electron, no
webview, no JavaScript/TypeScript anywhere in the app. The UI is drawn by
[GPUI](https://github.com/zed-industries/gpui) (the GPU-accelerated UI
framework behind Zed, and behind Discord's new native client), so the whole
app is one native binary.

This is a clean-room, Figcraft-*inspired* MVP. It is **not** Figcraft itself.

## How this differs from upstream Figcraft

Upstream Figcraft ([github.com/storytold/figcraft](https://github.com/storytold/figcraft),
~5,925 stars, early alpha) is also Rust, but its UI is built on
**egui + tiny-skia** (see `upstream-figcraft/`, kept here for reference only
— do not build it as our app, do not copy its code wholesale).

Our version replaces that whole UI layer with **GPUI**:

|  | Upstream Figcraft | This MVP |
|---|---|---|
| UI framework | egui (immediate-mode, CPU raster via tiny-skia) | GPUI (retained elements, GPU-drawn quads/paths) |
| App shell | egui app + web (WASM) + server | Single native GPUI desktop window |
| Document model | `figcraft-doc` etc. (egui-era crates) | New pure-Rust `figcraft-doc` crate, no UI dependency |

The document model here is deliberately independent of GPUI so it can be
unit-tested without a window.

## GPUI Kit 1.0 (exact)

- **Facade:** `gpui-kit ~1.0` (patch-only; GPUI re-export is still 0.x),
  aliased as `gpui` in `crates/figcraft-app/Cargo.toml` so existing
  `gpui::` call sites are unchanged. Features: `gpui-pre` (official
  GPUI 0.3.0 backend — must be explicit with `default-features = false`,
  `component,assets` alone fails to resolve), `component`, `assets`.
- **Default build is Wayland + X11** (`default = ["x11"]`), like before.
  The default binary therefore needs the **`libxkbcommon-x11`** runtime
  library on Linux (dev package `libxkbcommon-x11-dev` to link).
- **Wayland-only opt-out:** `cargo build --no-default-features` drops
  X11 and the `libxkbcommon-x11` dependency entirely (verified: `ldd`
  shows only `libxkbcommon.so.0`; native Wayland smoke under cage
  headless, `DISPLAY` unset).
- **Driver (QA):** `--features driver` + `GPUI_KIT_DRIVER=stdin`
  (or `socket:<path>`) enables find/click/drag automation against
  `test_support()` elements. Known limitation: driver `screenshot`
  returns `render_to_image not implemented for this platform` on Linux;
  use a compositor screenshot (grim/Xvfb grab) for visual evidence.

## How to run

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo run -p figcraft-app
```

Build / test everything:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo check --workspace
cargo test --workspace
cargo build --workspace
```

Interaction tests: `crates/figcraft-app/src/interaction_tests.rs` holds
headless `#[gpui::test]` / `TestAppContext` tests (pan, zoom
clamp/anchor, marquee, Shift-select, Delete, drag-create + outside
clamping, degenerate drags, tool keys, move/resize, undo/redo) that run
inside `cargo test` with no display. They use GPUI's `test-support`
feature via a **dev-dependency only** (same v0.3.0 pin), so it never
enters the shipped binary — check with
`cargo tree -p figcraft-app -e normal --format "{p} [{f}]"` (no
`test-support` in the normal gpui features). Painting/pixels and frame
clipping visuals still need the Xvfb smoke test below.

Linux system dependencies: fontconfig, freetype, libvulkan1,
wayland-dev, x11-dev, libxkbcommon-dev, gcc, pkg-config. Two of these
were NOT present on this VM and had to be installed during the build
(`apt-get install libxkbcommon-x11-dev mesa-vulkan-drivers` — the first
fixes a linker error for `-lxkbcommon-x11`, the second provides the
lavapipe software Vulkan ICD so GPUI/wgpu finds an adapter). The VM has
no display server, so the app can be smoke-tested under Xvfb:
`xvfb-run -a cargo run -p figcraft-app`. After a VM restart those two apt
packages are wiped — re-install them with `./restore-deps.sh`
(`./restore-deps.sh --check-only` just reports their status).

## What the MVP does

- 1280×800 dark Figma-like shell: top toolbar, left **Layers** panel,
  right **Properties** panel, central canvas.
- Infinite canvas with dot grid; pan (middle-drag or Space-drag), zoom
  (Ctrl+wheel, clamped 10%–800%), zoom buttons in the toolbar.
- Tools (toolbar or keys): **Select (V), Frame (F), Rectangle (R),
  Ellipse (O), Text (T)**. Drag on canvas to create; shapes dragged
  inside a frame become children of that frame.
- Select / move / resize (8 handles) / marquee-select / Shift-click
  multi-select; **Delete** key deletes; arrow keys nudge (Shift = ×10).
- Document model in `crates/figcraft-doc` (pure Rust, no GPUI): nodes
  with id, kind, x/y/w/h, fill, name, text; parent/children for frames;
  hit-testing (ellipse uses the ellipse equation, children beat their
  frame); undo/redo (Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y); JSON save/load
  (`document.craft.json` in the working directory, Ctrl+S / Ctrl+O).
- Layers panel lists nodes (indented for children), click to select,
  double-click to rename. Header controls act on the selection:
  **↑ Fwd / ↓ Back / ⇑ Front / ⇓ Rear** (sibling z-order) and
  **⇥ Into frame / ⇤ Out** (reparenting, world position preserved).
- **Duplicate (Ctrl+D)**, **copy/paste (Ctrl+C / Ctrl+V**, internal
  clipboard — paste into a selected frame lands inside it, otherwise
  as a sibling/root at +16/+16), **z-order (Ctrl+] / Ctrl+[**,
  Ctrl+Shift+] / Ctrl+Shift+[ for front/back). Every operation is a
  single undo step.
- Properties panel edits name, x, y, w, h, fill colour (swatches + hex
  field), and text content for text nodes. Fields are full text inputs
  (shared primitive with the canvas editor): click selects all, cursor/
  selection, native IME composition, OS clipboard, session undo;
  Enter commits (validated: finite numbers, w/h >= 1, non-empty name,
  `#rrggbb` hex; decimal comma and `px` suffix accepted), Escape
  cancels, Tab/Shift+Tab moves between fields, invalid input stays
  open with an error instead of reaching the document. One undo entry
  per commit; unchanged commits record nothing.
- **Auto-layout** (RFC 0001): select a frame and enable it in
  Properties — direction (horizontal/vertical), gap, per-side padding,
  main/cross alignment, and per-axis **Fixed/Hug/Fill** sizing
  selectors for any node. Managed children show read-only x/y (and
  w/h unless Fixed); disabling preserves geometry. One undo per
  committed edit; intent round-trips in `.craft.json` schema v2.
  See `examples/auto-layout.craft.json`.
- **Align/distribute**: Properties buttons or Alt+A/D/W/S (edges),
  Alt+H/V (centers), Alt+Shift+H/V (distribute, 3+ nodes). Reference:
  selection bbox for 2+ nodes, parent frame for a single node.
  **Smart guides** snap move/resize edges+centers within 6 screen px
  (zoom-independent); Alt-drag bypasses, Alt+G toggles. One undo each.
- **Inline text editing**: click with the Text tool (or drag a box) to
  create a text node and type immediately; double-click a text node to
  edit it in place. Cursor/selection (click to position from the actual text layout,
  Shift-click and drag to select, arrows, Shift, Home/End, Ctrl+A),
  Enter or click-outside commits, Escape cancels; one editing session
  (creation included) is a single undo step, and cancelling a new node
  leaves nothing behind. Tool shortcut letters type while editing.
  Native IME composition (preedit underlined, Escape cancels the
  composition first, Enter commits it first) via GPUI's
  `EntityInputHandler`; grapheme-safe cursor/delete (emoji, flags,
  combining marks); OS clipboard plain text with Ctrl+C/X/V inside
  the editor (node copy/paste stays internal outside editing);
  Ctrl+Z/Y mid-edit is session-local undo/redo.
- Export: **SVG** (`document.svg`, Ctrl+E / toolbar button), with frame
  children clipped via `<clipPath>`; **PNG** (`document.png`,
  Ctrl+Shift+E / toolbar button) at **1x/2x/3x scale (toolbar cycle), transparent or solid-white
  background (toolbar toggle)**, selection/frame only when selected
  (exact bbox) else whole document, rendered headlessly by the isolated
  `crates/figcraft-export` crate (document SVG -> resvg + tiny-skia;
  system fonts for text nodes, 1x/2x/3x and solid-background options
  in its API).
- Frame children are **clipped to frame bounds** on canvas (GPUI content
  mask; text overlays via an overflow-hidden wrapper). Selection outlines
  are not clipped, so a spilling child stays selectable.
- A create/marquee drag whose mouse-up lands **outside the canvas**
  commits with the release position clamped to the canvas rect
  (`on_mouse_up_out`), instead of being silently dropped.
- Starter document on first open: one frame with a rectangle, an
  ellipse and a "Hello, Figcraft GPUI" text node.

## Explicitly out of scope for this MVP

- Wrap/grid layout, absolute-positioned children in auto frames
- Component styles UI (components/instances/overrides/variants done PR #29–33; styles are a separate RFC)
- Vector networks / pen tool / boolean ops
- Prototyping / interactions
- Multiplayer / collaboration / CRDT sync
- `.fig` import (or any Figma file import)
- Rich text / mixed styles in the inline editor (plain text only)

## Performance

Measured baselines (document ops, layout relayout, history retention,
PNG export at 100/1k/10k nodes) live in [BENCHMARKS.md](BENCHMARKS.md),
recorded on CI hardware with method and p50/p95. They are not FPS or
startup claims; do not quote Discord/GPUI marketing numbers for this app.

## Roadmap / status

- Milestone A (PR #9–11): inline text, IME/clipboard, Linux alpha packaging — done.
- Milestone B (PR #12–18): distribution hardening, cursor hit-test,
  alignment/snapping, perf baseline, export options, properties inputs,
  dependency audit — done. Alpha release publication is pending owner go.
- Milestone C (PR #19–27): auto-layout RFC, model, solver, resolved
  geometry, properties UI, resize/reorder, perf/history hardening, IME
  regression evidence, stabilization — done.
- Milestone D (PR #28–): components/instances/overrides/variants —
  [RFC 0002](docs/rfcs/0002-components.md) signed off; model/resolve
  (PR #29), app wiring + basic create/insert instance (PR #30),
  component picker + master-edit mode + rename/delete-with-detach-all
  (PR #31), overrides UI + detach/swap/reset (PR #32), and variants
  axes/duplicate/switch UI (PR #33), history proptest (PR #34)
  done; clipboard closure + component perf/history fixtures
  (PR #35) in progress — perf numbers pending a CI perf run.
- Next candidates: incremental GPUI Kit chrome, real CJK IME smoke
  (IBus/Fcitx5 manual checklist), publish alpha.

## Layout

```
figcraft-gpui/
├── Cargo.toml                  # workspace
├── README.md                   # this file
├── TASK-MVP-001.md             # MVP task record (status, pin, evidence)
├── TASK-MVP-002.md             # MVP-2 hardening record + live-test evidence
├── TASK-SPLIT-001.md           # Git baseline + main.rs split record
├── CONTRIBUTING.md             # contribution + PR review rules
├── screenshots-mvp2/           # MVP-2 Xvfb screenshots
├── screenshots-split/          # split re-verification screenshots
├── upstream-figcraft/          # REFERENCE ONLY — upstream repo, untouched
├── crates/
│   ├── figcraft-doc/           # pure-Rust document model + tests
│   │   └── src/{lib,color,node,document,geom,handles,history,svg,edit,
│   │              align,layout,solver,validate}.rs
│   ├── figcraft-export/        # PNG export (resvg + tiny-skia, isolated)
│   └── figcraft-app/           # GPUI binary (figcraft-gpui)
│       └── src/{main,state,canvas,io,text_edit,input}.rs
│           + panels/{toolbar,layers,properties}.rs
└── target/                     # cargo build output (not committed)
```

## Contributing

Repository: https://github.com/zulcoding/figcraft-gpui — public, anyone
can open issues and comment on / review pull requests. See
[CONTRIBUTING.md](CONTRIBUTING.md) for workflow, verification, and
review rules. Architecture proposals live in
[docs/rfcs/](docs/rfcs/0001-auto-layout.md).

## Linux alpha release

`scripts/package-linux.sh` builds the portable
`figcraft-0.1.0-alpha.1-linux-x86_64.tar.gz` (+ `.sha256`) with binary,
README, licenses, and `examples/welcome.craft.json`; see
[RELEASE.md](RELEASE.md) for runtime dependencies, smoke procedure, and
known limitations. Linux x86_64 only; Windows/macOS unverified.
