# Figcraft-GPUI MVP — maswarni fresh-build record

Task: figcraft-gpui-maswarni-001. Date: 2026-12-12. All times UTC unless noted.

## Why this build

- Restoring the ihalotec snapshot `figcraft-gpui-mvp-1`
  (`sn_agrgiyxtvka2mppssyae2uojki`) in place was blocked: the ihalotec free
  plan allows maxMachines 1 and muse-box counts against it, so a throwaway
  restore-test machine could not be created there (HTTP 429 quota_exceeded).
- Rizky directed using another InstaBox key (maswarni Google account) instead
  of deleting muse-box.
- The ihalotec snapshot is NOT visible in maswarni: Main verified
  `snapshot-get sn_agrgiyxtvka2mppssyae2uojki` in maswarni returned
  404 not_found. Snapshots are org-private, so this was a fresh build from
  source, not a snapshot restore.
- muse-box / ihalotec, linux-box and layar-runner were not touched.

## Target machine

- Name: figcraft-box
- Machine id: m_agrgquha7h6isl27dw2dfjyfeq
- Workspace: maswarni.omas@gmail.com, org id
  org_1273473aadab41098e6b8c08a3c2a914, free tier, personal, admin
- Before create: 0 machines, 0 snapshots, maxMachines 1, maxSnapshots 5
- Create: `POST /v1/machines` with
  `{"name":"figcraft-box","templateId":"agent-browser","templateVersion":"2026-12-01.t3553e6c6"}`
  plus an Idempotency-Key, via the new `create` command in the maswarni
  helper. Response was an operation `op_agrgquha7ffemzdsfm4wjhnpcu`,
  state queued, createdAt 2026-12-12T03:34:20.659613Z.
- Template: agent-browser 2026-12-01.t3553e6c6, digest
  sha256:3553e6c6d884d1874d807cee840bdf98334056163f4d8939552d05b2534fdc62
  (same template version and digest as muse-box)
- Spec: 4 vCPU, 8192 MiB, 20 GiB persistent disk at /data, 16 GiB root disk
- Guest user: user, home /data/home, persistent work dir /data/workspace
- State after create: running, desiredState running, runtime.ready true,
  readyAt 2026-12-12T03:34:21.632497Z, autoSuspendAfterSeconds 1800,
  maxRunMinutes 120
- Disk before build: /data 20G total, 4.1G used, 16G available (21%)
- Machine was left RUNNING at the end (it auto-suspends after 30 minutes
  idle). It was not deleted.

## Snapshot (the persistence step)

- Name: figcraft-gpui-mvp-1
- Snapshot id: sn_agrgqvu6o2254s6tlt2wsln26q
- Created: 2026-12-12T03:40:36.851455Z
- Status: ready (pending at creation 2026-12-12T03:40:36Z, confirmed ready
  by polling `snapshot-get` and by `snapshots` listing, which returned this
  one snapshot with status ready).
- Source machine: m_agrgquha7h6isl27dw2dfjyfeq, source snapshot seq 0,
  guest user user, sizeLocked true
- Starting a new machine from this snapshot id in the maswarni workspace
  restores the MVP source, the installed Rust toolchain and the apt packages
  below. It is a second durable copy, independent of the ihalotec snapshot.

## Transfer method

- Tarball of the MVP source only, made on this VM:
  `tar --exclude=target --exclude=upstream-figcraft -czf
  figcraft-gpui-mvp.tar.gz Cargo.toml Cargo.lock README.md
  TASK-MVP-001.md restore-deps.sh crates`
- Size 64734 bytes, sha256
  74ae4994b1a72ea223a400459764e0893de0d38e99a599b86be84b22e4ae8ad1
  (identical to the tarball used for the muse-box migration)
- Uploaded with Muse built-in remote-storage
  (`/opt/hatch/bin/remote-storage upload-file`), link expires
  2026-12-14T03:36:42Z. Downloaded inside figcraft-box with curl, sha256
  verified identical, extracted to /data/workspace/figcraft-gpui/.
- No target/ and no upstream-figcraft/ were copied. No credential was in
  the archive or in any command. Nothing else on the box was deleted;
  /data/workspace was empty before the transfer.

## What is on figcraft-box

- /data/workspace/figcraft-gpui/ with Cargo.toml, Cargo.lock, README.md,
  TASK-MVP-001.md, restore-deps.sh, crates/figcraft-doc and
  crates/figcraft-app, plus the built target/debug/figcraft-gpui.

## Rust version on the box

- Box default: cargo 1.99.0 (5f94df478 2026-08-27),
  rustc 1.99.0 (b940084d7 2026-09-28), at /usr/local/bin.
- The 1.99.0 failure was already proven on muse-box
  (`error[E0658]: use of unstable library feature 'trim_prefix_suffix'`
  in gpui-macros, cargo check exit 101; see INSTABOX-MIGRATION.md), so it
  was not re-run here. Rust 1.100.1 was installed directly.
- Fix: `rustup toolchain install 1.100.1` exit 0, then
  `rustup override set 1.100.1` in /data/workspace/figcraft-gpui.
  Verified: cargo 1.100.1 (3acc79c0c 2026-11-05),
  rustc 1.100.1 (20ddd0171 2026-11-25).
- The MVP was not downgraded and the GPUI pin was not changed
  (GPUI v0.3.0, commit 531fd5df; cargo log shows
  gpui_platform_linux v0.3.0 from tag v0.3.0 at 531fd5df).

## Apt packages installed on figcraft-box

- Command (run in the background on the box, sudo, passwordless):
  `sudo apt-get update -qq && sudo apt-get install -y
  libxkbcommon-x11-dev mesa-vulkan-drivers libwayland-dev libx11-dev
  libfontconfig-dev libfreetype-dev libxkbcommon-dev`
- Result: exit 0 (APT_EXIT:0 in /tmp/setup.log on the box).
- Installed versions: libxkbcommon-x11-dev 1.7.0-2,
  libxkbcommon-dev 1.7.0-2, mesa-vulkan-drivers 25.0.7-2+deb13u1,
  libwayland-dev 1.23.1-3, libx11-dev 2:1.8.12-1,
  libfontconfig-dev 2.15.0-2.3, libfreetype-dev 2.13.3+dfsg-1+deb13u2.
- Xvfb was already present (/usr/bin/Xvfb).

## Cargo results on figcraft-box (Rust 1.100.1)

Run in /data/workspace/figcraft-gpui, sequential in the background,
log /tmp/cargo.log on the box:

- `cargo check --workspace` — CHECK_EXIT:0
- `cargo test --workspace` — TEST_EXIT:0; figcraft-doc 13 passed,
  0 failed (other test binaries 0 tests)
- `cargo build --workspace` — BUILD_EXIT:0; binary
  target/debug/figcraft-gpui, 564M, 2026-12-12 03:39 UTC

## Run verification on figcraft-box

- Command: Xvfb :99, 1280x800x24; then
  `DISPLAY=:99 timeout 12
  /data/workspace/figcraft-gpui/target/debug/figcraft-gpui`
  in the background, checked after 7 seconds.
- Result: RUNNING_AFTER_7S (ps showed the timeout process at 00:07
  elapsed), app log 0 bytes, Xvfb log empty, no missing-library or
  GPU-adapter error. Process exit 124 is the `timeout 12` kill, as
  designed, because it was still running.

## Still NOT done

- No GUI screenshot or interactive verification on figcraft-box: only
  process-alive plus an empty log, same level as the muse-box check.
- Restoring a fresh machine from either snapshot (ihalotec
  sn_agrgiyxtvka2mppssyae2uojki or maswarni sn_agrgqvu6o2254s6tlt2wsln26q)
  and rebuilding/running there is still untested. On a free plan with
  maxMachines 1 that test requires deleting the existing machine in that
  workspace first.
- The 1.99.0 cargo failure was not re-run on this box; it is documented
  from muse-box in INSTABOX-MIGRATION.md.
- The MVP's own known gaps still apply (README.md): SVG-only export,
  frame children not clipped, create-drag ending outside the canvas does
  not commit, and some interactions tested only via shared code paths.
- The local transfer tarball
  (~/workspace/figcraft-gpui/figcraft-gpui-mvp.tar.gz) and the
  remote-storage link expire 2026-12-14T03:36:42Z; the snapshot is the
  durable copy, not the link.
