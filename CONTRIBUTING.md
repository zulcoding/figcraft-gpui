# Contributing to Figcraft GPUI

Repository: https://github.com/zulcoding/figcraft-gpui

This is a public repository. **Anyone can open issues, open pull
requests, and comment on / review pull requests** — there are no
interaction limits. Be respectful and evidence-based: point at code,
logs, screenshots, or measurements, not at people.

## Workflow

1. Fork the repo (or branch, if you have write access).
2. Branch naming: `feat/<short-name>`, `fix/<short-name>`,
   `refactor/<short-name>`, `docs/<short-name>`.
3. One PR per task/feature. Keep PRs small and focused — a reviewer
   should be able to read the whole diff.
4. Contributors do not push directly to `main`. Maintainers merge
   approved PRs with merge commits.

## Before opening a PR

All of these must pass locally:

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # if cargo is not on your PATH
cargo check --workspace
cargo test --workspace
cargo build --workspace
```

Aim for **0 warnings**.

- **Rust 1.100.1 is required.** Rust 1.99 fails to build this project:
  GPUI's macros use the then-unstable `trim_prefix_suffix` library
  feature (`error[E0658]`). If your default toolchain is older, install
  1.100.1 with rustup and use a directory override.
- **GPUI is pinned** to tag `v0.3.0`, commit
  `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`. Do not change the pin
  without discussing it in an issue first — GPUI is pre-1.0 and breaks
  API frequently.
- Linux system dependencies: fontconfig, freetype, libvulkan1,
  wayland/x11/xkbcommon dev packages. `./restore-deps.sh --check-only`
  reports status; `./restore-deps.sh` reinstalls the two packages that
  are commonly missing (`libxkbcommon-x11-dev`, `mesa-vulkan-drivers`).
- UI/canvas changes need a smoke test under Xvfb (or a real display)
  with screenshot evidence attached to the PR.

## PR description requirements

Use the PR template. Every PR must state:

- **What / why** — the change and the reason.
- **Files changed** — a short summary, not just the diff stat.
- **Exact verification** — commands run and their output (exit codes,
  test counts). Do not paraphrase results you did not run.
- **Screenshots** for any UI/canvas change.
- **Known gaps / limits**, stated honestly.
- **No performance claims** (MB / ms / fps) without a benchmark method
  and measured numbers on named hardware.

## Review rules

- Reviewers — human or AI agents (e.g. Gemini, Dot, Muse) — comment
  **directly on the PR** so the discussion stays with the code.
- A score out of 100 is optional; findings are not. Findings must be
  specific: file/line, what is wrong, and what would fix it.
- Every review ends with a clear verdict: **APPROVE** or
  **CHANGES REQUESTED**.
- The author addresses each finding, or rebuts it with evidence.
  Fixes get a re-review before merge.
- Merge only after the review gate (and CI, when present) passes.
- **AI-generated code and AI reviews must be disclosed as such** in the
  PR description / review comment.

## Code rules

- `crates/figcraft-doc` stays **pure Rust with no GPUI dependency** so
  the document model is unit-testable without a window.
- App code respects the module boundaries in `crates/figcraft-app/src/`:
  `main.rs` (bootstrap/keymap), `state.rs` (editor/viewport/tool/
  selection/drag), `canvas.rs` (painting/clipping/overlays),
  `panels/` (toolbar/layers/properties), `io.rs` (save/load/export).
- **Clean-room:** upstream Figcraft is reference only. Do not copy its
  code wholesale into this repo.
- Geometry/clipping/hit-testing logic belongs in `figcraft-doc` with
  unit tests, not only in the GPUI layer.
- **Every bug fix needs a regression test** that fails before the fix
  and passes after.
- No secrets, API keys, tokens, or credentials in code, commits, issues,
  or PRs. Ever.

## Commit messages

Imperative mood, scoped, one logical change per commit:

```
Fix: hit-testing respects frame clipping
Refactor: split figcraft-app main.rs into state/canvas/panels/io
Docs: add CONTRIBUTING rules and PR template
```

## Issues

- **Bug report:** repro steps, expected vs actual behavior, OS and Rust
  version, screenshot and/or log output.
- **Feature request:** use case, proposed behavior, and acceptance
  criteria (how we will know it works).
