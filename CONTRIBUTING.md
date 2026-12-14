# Contributing to Figcraft GPUI

Repository: https://github.com/zulcoding/figcraft-gpui

This is a public repository. **Anyone can open issues, open pull
requests, and comment on / review pull requests** — there are no
interaction limits. Be respectful and evidence-based: point at code,
logs, screenshots, or measurements, not at people.

## Workflow

Branch + PR workflow is **mandatory** for all ongoing work:

1. Fork the repo (or branch, if you have write access).
2. Branch naming: `feat/<short-name>`, `fix/<short-name>`,
   `refactor/<short-name>`, `docs/<short-name>`.
3. One PR per task/feature. Keep PRs small and focused — a reviewer
   should be able to read the whole diff.
4. `main` is branch-protected: **a pull request is required before
   merging** (repository admin override is reserved for Rizky).
   Maintainers merge approved PRs with merge commits.
5. Nobody — contributors or maintainers — pushes directly to `main`
   for normal work. Direct pushes were only for the initial bootstrap;
   from now on they are emergency-only and must state the reason in
   the commit message / follow-up issue.

## Before opening a PR

All of these must pass locally:

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # if cargo is not on your PATH
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo build --workspace
```

Aim for **0 warnings**.

- **Rust 1.100.1 is required**, pinned in `rust-toolchain.toml`
  (single source of truth for local + CI, includes clippy + rustfmt). Rust 1.99
  fails to build this project: GPUI's macros use the then-unstable
  `trim_prefix_suffix` library feature (`error[E0658]`). With rustup,
  the toolchain file selects/installs the right version automatically.
  CI also gates `cargo fmt --all -- --check` (run `cargo fmt --all`
  before pushing) and
  `cargo clippy --workspace --all-targets -- -D warnings`.
  Tip: `git config blame.ignoreRevsFile .git-blame-ignore-revs` makes
  local `git blame` skip the repo-wide formatting commit (GitHub does
  this automatically).
- **GPUI Kit is pinned** `~1.0` (official GPUI 0.3.0 backend via
  `gpui-pre`). Do not change the pin without discussing it in an issue
  first — the GPUI re-export is still 0.x and can break in Kit minors.
  Default build is Wayland+X11 (needs `libxkbcommon-x11` at runtime);
  `--no-default-features` is the Wayland-only opt-out. CI gates both
  variants. Driver QA: `--features driver`, `GPUI_KIT_DRIVER=stdin`;
  driver screenshot is not implemented on Linux — use compositor grabs.
- Linux system dependencies: fontconfig, freetype, libvulkan1,
  wayland/x11/xkbcommon dev packages. `./restore-deps.sh --check-only`
  reports status; `./restore-deps.sh` reinstalls the two packages that
  are commonly missing (`libxkbcommon-x11-dev`, `mesa-vulkan-drivers`).
- UI/canvas changes need a smoke test under Xvfb (or a real display)
  with screenshot evidence attached to the PR.

## Evidence belongs in the PR, not in Git history

- Verification screenshots and logs belong in the **PR description or
  PR comments** — upload/attach them there so they stay with the
  discussion.
- Do **not** commit run-by-run screenshot folders (`screenshots-*/`)
  to `main`; they bloat Git history permanently for evidence that only
  matters during review. `.gitignore` ignores `screenshots-*/` to
  enforce this for new run folders. (The already-tracked
  `screenshots-mvp2/` and `screenshots-split/` from bootstrap remain
  tracked — `.gitignore` does not untrack files — but do not add new
  run folders alongside them.)
- The only exception is a minimal golden fixture used by automated
  image-diffing tests. Those live with the tests (e.g.
  `tests/fixtures/`), are as small as possible, and the PR must say
  why the fixture is needed.

## PR description requirements

Use the PR template. Every PR must state:

- **What / why** — the change and the reason.
- **Files changed** — a short summary, not just the diff stat.
- **Exact verification** — commands run and their output (exit codes,
  test counts). Do not paraphrase results you did not run.
- **Screenshots** for any UI/canvas change, attached to the PR
  itself (see "Evidence belongs in the PR" above).
- **Known gaps / limits**, stated honestly.
- **No performance claims** (MB / ms / fps) without a benchmark method
  and measured numbers on named hardware.

## Review rules

- Reviewers — human or AI agents (e.g. Gemini, Dot, Muse) — comment
  **directly on the PR** so the discussion stays with the code.
- A score out of 100 is optional; findings are not. Findings must be
  specific: file/line, what is wrong, and what would fix it.
- Use the standardized verdict format so authors can tell at a glance
  what must change before merge:

  ```md
  ## Blocking
  - <must fix before merge, or "None">

  ## Non-blocking
  - <suggestions / follow-ups, or "None">

  Score: NN/100            <!-- optional -->
  Verdict: APPROVE         <!-- or: Verdict: CHANGES REQUESTED -->
  ```

- Every review ends with that explicit final line:
  `Verdict: APPROVE` or `Verdict: CHANGES REQUESTED`.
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
