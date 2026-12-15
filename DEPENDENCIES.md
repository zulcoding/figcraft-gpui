# Dependencies

Audit snapshot: 2026-12-15, `main` at PR #17 merge (`fc1e709`).
Policy is enforced by `deny.toml` + `.github/workflows/supply-chain.yml`
(cargo-deny: advisories, licenses, bans, sources) on every PR, on
pushes to `main`, and weekly (new advisories vs unchanged lockfile).

## Direct dependencies (all verified used, none pruned)

| Crate | Direct deps | Notes |
| --- | --- | --- |
| `figcraft-doc` | `serde` (derive), `serde_json` | Pure model; keep it this light. |
| `figcraft-export` | `figcraft-doc`, `resvg 0.51` (default-features off: `text`, `system-fonts`), `tiny-skia 0.12` | No svgz/raster-images: our SVG has neither. |
| `figcraft-app` | `figcraft-doc`, `figcraft-export`, `unicode-segmentation`, `gpui-kit ~1.0` (default-features off: `gpui-pre`, `component`, `assets`; `x11` default, `driver` opt-in) | Dev-only: same pin + `test-support`. |

No direct dependency or feature was safely removable in this audit:
every direct dep is referenced, and the feature sets above are
already minimal (verified by grep + the spike F1 feature findings).

## Lockfile shape

- **858 packages** in `Cargo.lock` (855 crates.io, 3 workspace),
  **88 names at multiple versions**. The lockfile covers all
  platforms; the shipped Linux x86_64 tree is far smaller
  (~685 normal deps at spike F1). `deny.toml` therefore audits
  `x86_64-unknown-linux-gnu` only.
- Root cause of duplicates: `gpui-kit 1.0` bundles **two GPUI
  backends** — official `gpui 0.3.0` (via `gpui-pre`) and
  `gpui-fast 0.1.23` — plus `gpui-component`/`gpui-base`. Each
  backend pins its own platform stack, so e.g. `accesskit`,
  `ashpd`, `etagere`, `jiff`, `resvg`/`usvg` (0.49 via GPUI vs
  0.51 ours), `fontdb`, `read-fonts`, `skrifa`, `xkbcommon`,
  `zbus`, `zed-font-kit`, `zed-xim` all appear twice or more.
  This is upstream migration debt, not something this repo can
  prune without dropping the Kit facade (revisit if gpui-kit
  converges on one backend, or if we ever drop `component`).
- `multiple-versions = "warn"` in `deny.toml` for that reason:
  duplicates surface in CI logs but don't block. Tighten to
  `deny` (with a skip list) once the count drops materially.

## Policy

- **Licenses:** permissive licenses plus explicitly approved MPL-2.0 (MIT, Apache-2.0, BSD,
  ISC, Zlib, Unicode, CC0, BSL, MPL-2.0, OpenSSL, Unlicense).
  Copyleft is denied by omission. MPL-2.0 is allowed (file-level
  copyleft, common in the font/text stack, compatible with
  shipping MIT OR Apache-2.0 binaries).
- **Sources:** crates.io only; unknown registries and git deps
  denied. Adding a git dependency needs a policy change in the
  same PR, with justification.
- **Advisories:** RustSec defaults (error). Any future `ignore`
  entry needs a reason + expiry in the PR that adds it.
- **Wildcards:** denied — every registry dep carries a version;
  workspace path deps are the intentional exception (`publish = false`).

## Updating

- `gpui-kit` is pinned `~1.0` (patch-only): its GPUI re-export is
  still 0.x, so a minor Kit bump can break the app API. Bump
  deliberately, read the Kit changelog, re-run this audit.
- After any lockfile change, check the supply-chain job log for
  new duplicate-version warnings before merging.
