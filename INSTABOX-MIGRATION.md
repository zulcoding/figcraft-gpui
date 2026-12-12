# Figcraft-GPUI MVP — InstaBox migration record

Task: figcraft-gpui-instabox-001. Date: 2026-12-11. All times UTC unless noted.

## Target machine

- Name: muse-box
- Machine id: m_agrdlv3e4f66onzokucvh6ieea
- Workspace: ihalotec, org id org_7be6fd87168b42c0bd43763375e165fb, free tier
- Spec: 4 vCPU, 8192 MiB, 20 GiB persistent disk at /data, 16 GiB root disk
- Template: agent-browser 2026-12-01.t3553e6c6
- Guest user: rizky, home /data/home, persistent work dir /data/workspace
- Machine was resumed before this task and left RUNNING at the end (it
  auto-suspends after 30 minutes idle). Do not confuse it with linux-box
  (zulraisa workspace) or layar-runner (varzaputra workspace): those use
  different keys and were not touched in this task.

## Snapshot (the persistence step)

- Name: figcraft-gpui-mvp-1
- Snapshot id: sn_agrgiyxtvka2mppssyae2uojki
- Created: 2026-12-11T09:15:36Z
- Status: ready (confirmed by polling GET /v1/snapshots/{id}; it was
  pending for about 8 minutes while the running machine's disks uploaded,
  then ready)
- Source machine: m_agrdlv3e4f66onzokucvh6ieea, source snapshot seq 2
- Starting a new machine from this snapshot id restores the MVP source,
  the installed Rust toolchain and the apt packages below.

## Transfer method

- Tarball of the MVP source only, made on this VM:
  `tar --exclude=target --exclude=upstream-figcraft -czf
  figcraft-gpui-mvp.tar.gz Cargo.toml Cargo.lock README.md
  TASK-MVP-001.md restore-deps.sh crates`
- Size 64K, sha256
  74ae4994b1a72ea223a400459764e0893de0d38e99a599b86be84b22e4ae8ad1
- Uploaded with Muse built-in remote-storage
  (`/opt/hatch/bin/remote-storage upload-file`), link expired
  2026-12-13T09:06:05Z. Downloaded inside muse-box with curl, sha256
  verified identical, extracted to /data/workspace/figcraft-gpui/.
- No target/ (564 MB debug build, rebuildable) and no upstream-figcraft/
  were copied. No credential was in the archive or in any command.

## What is on muse-box

- /data/workspace/figcraft-gpui/ with Cargo.toml, Cargo.lock, README.md,
  TASK-MVP-001.md, restore-deps.sh, crates/figcraft-doc and
  crates/figcraft-app. muse-signup and muse-tools in /data/workspace were
  not touched, and nothing on the box was deleted.
- Disk before the build: 23% used on /data (16 GB free).

## Rust version on the box

- Box default: cargo/rustc 1.99.0 (rustup toolchain 1.99.0, active default).
- 1.99.0 FAILS to build this MVP: `cargo check --workspace` exit 101,
  `error[E0658]: use of unstable library feature 'trim_prefix_suffix'`
  in gpui-macros (crates/gpui_macros/src/derive_inspector_reflection.rs).
  The same failure repeated for check, test and build.
- Fix, recorded not hidden: installed Rust 1.100.1 on the box with
  `rustup toolchain install 1.100.1` (exit 0, rustc 1.100.1 20ddd0171
  2026-11-25), then `rustup override set 1.100.1` in
  /data/workspace/figcraft-gpui. The MVP was not downgraded and the GPUI
  pin was not changed (GPUI v0.3.0, commit 531fd5df).

## Apt packages installed on muse-box

- Command (run in the background on the box, sudo, passwordless):
  `sudo apt-get update -qq && sudo apt-get install -y
  libxkbcommon-x11-dev mesa-vulkan-drivers libwayland-dev libx11-dev
  libfontconfig-dev libfreetype-dev libxkbcommon-dev`
- Result: exit 0. Installed versions: libxkbcommon-x11-dev 1.7.0,
  mesa-vulkan-drivers 25.0.7, libwayland-dev 1.23.1, libx11-dev 1.8.12,
  libfontconfig-dev 2.15.0, libfreetype-dev 2.13.3.
- Runtime libs (fontconfig, freetype, libvulkan1, libxkbcommon0) were
  already present; the -dev packages were missing. Xvfb was already
  present (/usr/bin/Xvfb, /usr/bin/xvfb-run).

## Cargo results on muse-box (Rust 1.100.1)

Run in /data/workspace/figcraft-gpui, sequential, log /tmp/cargo-mvp2.log:

- `cargo check --workspace` — exit 0
- `cargo test --workspace` — exit 0; figcraft-doc 13 passed, 0 failed
- `cargo build --workspace` — exit 0; binary
  target/debug/figcraft-gpui, 564 MB, 2026-12-11 09:13 UTC

## Run verification on muse-box

- Command: Xvfb :99, 1280x800x24; then
  `DISPLAY=:99 timeout 12
  /data/workspace/figcraft-gpui/target/debug/figcraft-gpui`
- Result: RUNNING after 7 seconds (ps check), log empty, no
  missing-library or GPU-adapter error. Process exit 124 is the
  `timeout 12` kill, as designed, because it was still running.
- Note: the first run attempt failed with exit 127, "No such file or
  directory". That was a shell bug in the test command (`cd ... &&
  Xvfb ... &` backgrounds the whole chain, so the app ran from the wrong
  directory), not an app bug. The retry with the absolute binary path
  passed.

## Still NOT done

- No GUI screenshot or interactive verification on muse-box: only
  process-alive plus an empty log, same level as the local Xvfb check.
- Restoring a fresh machine from snapshot sn_agrgiyxtvka2mppssyae2uojki
  and rebuilding/running there is untested.
- The MVP's own known gaps still apply (README.md): SVG-only export,
  frame children not clipped, create-drag ending outside the canvas does
  not commit, Ctrl+wheel zoom / Space-drag / Delete / marquee / Load and
  Frame/Text drags tested only via shared code paths.
- The local transfer tarball (~/workspace/figcraft-gpui-mvp.tar.gz) and
  the remote-storage link expire 2026-12-13T09:06:05Z; the snapshot is
  the durable copy, not the link.
