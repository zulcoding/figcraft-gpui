## What / why

<!-- The change and the reason for it. One task/feature per PR. -->

## Files changed

<!-- Short summary of the main files/modules touched. -->

## Verification (exact commands + output)

```sh
cargo check --workspace
cargo test --workspace
cargo build --workspace
```

<!-- Paste exit codes / test counts. Aim for 0 warnings.
     Rust 1.100.1 required; GPUI pin v0.3.0 / 531fd5df unchanged
     unless discussed in an issue first. -->

- [ ] `cargo check --workspace` passes
- [ ] `cargo test --workspace` passes (test count: ___)
- [ ] `cargo build --workspace` passes, 0 warnings (or listed below)
- [ ] Bug fix includes a regression test
- [ ] UI/canvas change smoke-tested (Xvfb or real display)

## Scope lock

- [ ] GPUI pin unchanged (v0.3.0 / 531fd5df), or pin change discussed
      in an issue first (link: ___)
- [ ] No unapproved `Cargo.toml` / `Cargo.lock` changes
- [ ] No unbenchmarked performance claims (MB / ms / fps)
- [ ] Evidence (screenshots/logs) attached in this PR description or
      comments — no new committed `screenshots-*/` run folders
- [ ] AI-generated code/review disclosed below

## Screenshots

<!-- Required for UI/canvas changes: attach here in the PR, do not
     commit screenshots-*/ folders. Delete if not applicable. -->

## Known gaps / limits

<!-- State honestly what this PR does not do.
     No performance claims without a benchmark method + numbers. -->

## AI disclosure

- [ ] This PR contains AI-generated code (tool/agent: ___)
- [ ] No AI-generated code
