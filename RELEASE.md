# Figcraft GPUI — Linux alpha 0.1.0-alpha.1

Native Rust + GPUI Kit design canvas. **Linux x86_64 only** for this alpha;
Windows/macOS are not built or verified yet — no support claim.

## Run

```sh
tar xzf figcraft-0.1.0-alpha.1-linux-x86_64.tar.gz
cd figcraft-0.1.0-alpha.1-linux-x86_64
./figcraft-gpui --version          # version + git commit
./figcraft-gpui examples/welcome.craft.json
```

No Rust toolchain needed to run the archive. Save/load/export write
`document.craft.json` / `document.svg` / `document.png` in the current
working directory (Ctrl+S / Ctrl+O / Ctrl+E / Ctrl+Shift+E).

## Runtime dependencies (system libraries)

The default archive is Wayland + X11 and links (verify with
`ldd ./figcraft-gpui`): glibc, libxkbcommon + **libxkbcommon-x11**,
libwayland-client, libX11/libxcb, fontconfig/freetype, Vulkan loader
(`libvulkan.so.1`) with a working GPU driver or lavapipe
(`mesa-vulkan-drivers`). Debian/Ubuntu packages: `libxkbcommon0
libxkbcommon-x11-0 libwayland-client0 libx11-6 libxcb1 libfontconfig1
libfreetype6 libvulkan1 mesa-vulkan-drivers fonts-dejavu-core` (a font
such as DejaVu/Noto is needed for text in PNG export).

A Wayland-only build (`scripts/package-linux.sh --wayland-only`, i.e.
`--no-default-features`) drops the X11 libraries entirely.

### Measured inventory (alpha.1 binary, `ldd` + symbol versions)

Direct `DT_NEEDED`: `libxcb.so.1`, `libxkbcommon.so.0`,
`libxkbcommon-x11.so.0` (default archive only), `libgcc_s.so.1`,
`libm.so.6`, `libc.so.6`. Wayland/Vulkan/fontconfig are loaded at
runtime by GPUI, so the packages above are still required for a
window to open. Highest required symbol version is **GLIBC_2.39**,
so the archive needs glibc >= 2.39 (Ubuntu 24.04+, Debian 13+;
Debian 12 / Ubuntu 22.04 will NOT run it). CI verifies this set in a
clean `ubuntu:24.04` container with runtime packages only — no Rust,
no `-dev` packages (`.github/workflows/ci.yml`, jobs `package` +
`clean-distro`): sha256 check, `ldd` with no unresolved libraries,
`--version`, bad-file-arg failure, X11 launch under Xvfb, and native
Wayland launch of the wayland-only archive under cage (no DISPLAY).
CI archives are workflow artifacts (14-day retention), not a
published GitHub Release.

## Build from source / packaging

Rust 1.100.1 (see `rust-toolchain.toml`). Release profile is in the
workspace `Cargo.toml`: opt-level 3, thin LTO, codegen-units 1, symbols
stripped, panic unwind.

```sh
scripts/package-linux.sh            # dist/*.tar.gz + .sha256
scripts/package-linux.sh --wayland-only
```

The script stamps the git short SHA into `--version` output and the
archive `VERSION` file. It does not publish anything.

## Smoke procedure (release gate)

1. Extract the archive to a clean directory, run `./figcraft-gpui
   --version` (no toolchain on PATH).
2. X11: launch under Xvfb or a desktop, create a rectangle + text,
   edit text inline, Ctrl+S, quit, relaunch with
   `./figcraft-gpui document.craft.json`, Ctrl+Shift+E, check
   `document.png` exists.
3. Wayland: launch in a native Wayland session/compositor (not
   XWayland), repeat create/edit; screenshot the compositor.
4. Open `examples/welcome.craft.json` — 4 nodes, no data loss.

## Known limitations (alpha)

- Auto-layout (RFC 0001, schema v2) has solver + Properties UI +
  reorder/resize interactions. Forward compatibility is not
  promised: pre-PR20 binaries show v2 geometry from cache but drop
  layout intent if they re-save.
- Components model (RFC 0002, PR29): definition registry,
  instances with materialized expansion cache, overrides and
  variants serialize as schema v2 (minimum reader version).
  Pre-PR29 binaries open component files as static expanded
  frames and drop component intent if they re-save; component
  editing UI lands in PR31–PR33, and intermediate builds reject
  operations that would corrupt a component document. No vector
  pen, prototyping, multiplayer, or `.fig` import.
- PNG export supports 1x/2x/3x, alpha/solid background, and
  selection/frame scope; no font installed ⇒ blank text in PNG.
- IME composition (canvas + Properties fields) is implemented via
  the platform input handler and synthetic-tested, but NOT yet
  smoke-tested with a real CJK input method — see
  `docs/IME-VERIFICATION.md` (status: unverified).
- Click-to-position cursor, Shift-click and drag selection use the
  shaped text layout.
- Node copy/paste uses an internal clipboard (text uses the OS
  clipboard); documents are single-file `.craft.json` in the CWD.
- Driver screenshot (`--features driver`) is not implemented on Linux
  by the platform; use compositor screenshots for visual evidence.
- Performance baseline exists (`BENCHMARKS.md`, CI hardware);
  no speed/RAM claims vs other editors.
