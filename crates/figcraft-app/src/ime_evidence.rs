//! IME evidence fixtures, traces, and validator.
//!
//! Real IBus/Fcitx5 CJK verification is **UNVERIFIED** (see
//! `docs/IME-VERIFICATION.md`). This module exists so that claim can
//! never be made from synthetic evidence by accident:
//!
//! * Deterministic synthetic fixtures replay composition
//!   start/update/candidate-select/commit/cancel/focus-loss event
//!   traces against [`TextInput`] and render a canonical trace text
//!   whose header says `source: synthetic-fixture`.
//! * [`validate_evidence`] checks a recorded evidence manifest plus
//!   its trace. A manifest claiming `kind: real` is rejected unless
//!   it names a real IBus/Fcitx5 session (engine + versions, distro,
//!   compositor, display server, binary version + SHA-256, ordered
//!   UTC timestamps, every checklist row `pass`, at least one hashed
//!   artifact) and the trace hash/event count match the trace bytes
//!   and the trace carries no synthetic marker. Honest synthetic
//!   evidence validates as [`Verdict::SyntheticOnly`].
//!
//! A manifest is self-authored data: it can never prove its own
//! provenance. The strongest verdict is therefore
//! [`Verdict::RealClaimStructurallyValid`] — the record is complete
//! and internally consistent (and, via
//! [`validate_evidence_with_artifacts`], its artifact/binary bytes
//! match their hashes), but whether a real session actually
//! happened stays **UNVERIFIED** until an independent reviewer
//! attests the session and artifacts. Nothing here is a release
//! gate or a substitute for that attestation.
//!
//! The binary exposes this as
//! `figcraft-gpui --validate-ime-evidence MANIFEST TRACE [BINARY]`
//! (exit 0 = real claim structurally valid, provenance unverified;
//! 3 = synthetic only; 2 = rejected).

/// Checklist row ids, mirroring `docs/IME-VERIFICATION.md`. Every
/// row must be present exactly once in an evidence manifest.
pub(crate) const CHECKLIST_ROWS: [&str; 8] = [
    "canvas-candidate-at-caret",
    "canvas-commit-once",
    "canvas-escape-cancel",
    "canvas-click-elsewhere",
    "canvas-hug-resize",
    "properties-name",
    "properties-numeric",
    "switch-ime-focus",
];

const KNOWN_KEYS: [&str; 17] = [
    "format",
    "kind",
    "ime",
    "engine",
    "engine_version",
    "ime_version",
    "distro",
    "compositor",
    "display_server",
    "binary_version",
    "binary_sha256",
    "started_at",
    "ended_at",
    "trace_sha256",
    "trace_events",
    "checklist",
    "artifacts",
];

const EVENT_KINDS: [&str; 8] = [
    "composition-start",
    "composition-update",
    "candidate-select",
    "commit",
    "cancel",
    "unmark",
    "focus-loss",
    "focus-gain",
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Complete, internally consistent *claim* of a real
    /// IBus/Fcitx5 session. Provenance is NOT verified by this
    /// verdict: self-authored data cannot prove a session
    /// happened. Independent reviewer attestation of the actual
    /// session/artifacts is still required.
    RealClaimStructurallyValid,
    /// Well-formed evidence that is explicitly synthetic. This is
    /// NOT real CJK IME verification.
    SyntheticOnly,
    /// Incomplete, inconsistent, or mislabelled evidence; every
    /// problem found is listed.
    Rejected(Vec<String>),
}

fn is_sha256_hex(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_placeholder_hash(v: &str) -> bool {
    // All-same-character hashes are placeholders, not evidence.
    v.bytes().all(|b| b == v.as_bytes()[0])
}

fn is_missing_value(v: &str) -> bool {
    let v = v.trim().to_ascii_lowercase();
    v.is_empty() || matches!(v.as_str(), "unknown" | "n/a" | "na" | "-" | "todo" | "tbd")
}

fn looks_synthetic(v: &str) -> bool {
    let v = v.to_ascii_lowercase();
    ["synthetic", "mock", "fake", "stub", "simulat", "fixture"]
        .iter()
        .any(|m| v.contains(m))
}

/// Strict `YYYY-MM-DDTHH:MM:SSZ` (UTC only, so ordering is plain
/// lexicographic). Returns true iff the shape and ranges are valid.
fn valid_utc_timestamp(v: &str) -> bool {
    let b = v.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return false;
    }
    let num = |from: usize, to: usize| -> Option<u32> {
        v[from..to]
            .parse()
            .ok()
            .filter(|_| v[from..to].bytes().all(|c| c.is_ascii_digit()))
    };
    let (Some(year), Some(month), Some(day), Some(hh), Some(mm), Some(ss)) = (
        num(0, 4),
        num(5, 7),
        num(8, 10),
        num(11, 13),
        num(14, 16),
        num(17, 19),
    ) else {
        return false;
    };
    if !(2024..=2100).contains(&year) || hh > 23 || mm > 59 || ss > 60 {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// SHA-256 (FIPS 180-4), std-only: evidence hashes must match
/// `sha256sum` without adding a dependency for one validator.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// Resolves an artifact name from a manifest to its actual bytes.
pub(crate) type ArtifactResolver<'a> = dyn Fn(&str) -> Option<Vec<u8>> + 'a;

/// The one contained artifact resolver shared by the CLI and the
/// committed-evidence CI test (Dot #37 R2 P2: CI must not bless a
/// bundle the CLI refuses). Artifacts live beside the manifest:
/// the candidate's canonical path must stay inside the manifest
/// directory's canonical path and be a regular file, so `..`,
/// absolute paths, and symlinks pointing outside resolve to
/// `None` (missing) instead of escaping.
pub(crate) fn contained_artifact_resolver(
    manifest_dir: &std::path::Path,
) -> impl Fn(&str) -> Option<Vec<u8>> {
    let contained_dir = std::fs::canonicalize(manifest_dir).ok();
    move |name: &str| {
        let dir = contained_dir.as_ref()?;
        let path = std::fs::canonicalize(dir.join(name)).ok()?;
        if !path.starts_with(dir) || !path.is_file() {
            return None;
        }
        std::fs::read(path).ok()
    }
}

/// Validate an evidence manifest (`key: value` lines, `#` comments)
/// against its trace text, structurally only (artifact/binary
/// bytes not checked). Test-only convenience; the CLI always
/// checks artifact bytes via [`validate_evidence_with_artifacts`].
#[cfg(test)]
pub(crate) fn validate_evidence(manifest: &str, trace: &str) -> Verdict {
    validate_evidence_with_artifacts(manifest, trace, None, None)
}

/// Structural validation plus integrity of the actual bytes:
/// when `artifact_bytes` is given, every artifact named by a real
/// claim must resolve to bytes whose SHA-256 matches the manifest
/// (missing/mismatched artifact = rejected); when `binary_bytes`
/// is given, its SHA-256 must match `binary_sha256`. Even with
/// bytes matching, the verdict is only
/// [`Verdict::RealClaimStructurallyValid`] — provenance of the
/// session itself remains unverified without attestation.
pub(crate) fn validate_evidence_with_artifacts(
    manifest: &str,
    trace: &str,
    artifact_bytes: Option<&ArtifactResolver<'_>>,
    binary_bytes: Option<&[u8]>,
) -> Verdict {
    let mut errors: Vec<String> = Vec::new();
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for (n, line) in manifest.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            errors.push(format!("manifest line {}: not `key: value`", n + 1));
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if !KNOWN_KEYS.contains(&key) {
            errors.push(format!("unknown manifest key `{key}`"));
        } else if fields.iter().any(|(k, _)| *k == key) {
            errors.push(format!("duplicate manifest key `{key}`"));
        } else {
            fields.push((key, value));
        }
    }
    let get = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    for key in KNOWN_KEYS {
        if get(key).is_none() {
            errors.push(format!("missing manifest key `{key}`"));
        }
    }
    if let Some(fmt) = get("format") {
        if fmt != "figcraft-ime-evidence/1" {
            errors.push(format!("unsupported format `{fmt}`"));
        }
    }
    let kind = get("kind").unwrap_or("");
    let real = match kind {
        "real" => true,
        "synthetic" => false,
        other => {
            errors.push(format!("kind must be `real` or `synthetic`, got `{other}`"));
            false
        }
    };

    // Session identity: the anti-mislabel core. Real evidence must
    // name IBus/Fcitx5; synthetic evidence must say so.
    match (real, get("ime")) {
        (true, Some("ibus" | "fcitx5")) => {}
        (true, Some(other)) => errors.push(format!(
            "kind: real requires ime: ibus|fcitx5, got `{other}` (synthetic evidence cannot be labelled real)"
        )),
        (false, Some("synthetic")) => {}
        (false, Some(other)) if kind == "synthetic" => errors.push(format!(
            "kind: synthetic requires ime: synthetic, got `{other}`"
        )),
        _ => {}
    }
    if let Some(engine) = get("engine") {
        if is_missing_value(engine) {
            errors.push("engine is missing/placeholder".into());
        } else if real && looks_synthetic(engine) {
            errors.push(format!(
                "engine `{engine}` looks synthetic but kind is real"
            ));
        } else if !real && kind == "synthetic" && !looks_synthetic(engine) {
            errors.push(format!(
                "synthetic evidence must label its engine synthetic, got `{engine}`"
            ));
        }
    }
    for key in [
        "engine_version",
        "ime_version",
        "distro",
        "compositor",
        "binary_version",
    ] {
        if let Some(v) = get(key) {
            if is_missing_value(v) || (real && looks_synthetic(v)) {
                errors.push(format!("{key} `{v}` is missing/placeholder for this kind"));
            }
        }
    }
    match get("display_server") {
        Some("x11" | "wayland") => {}
        Some("none") if !real => {}
        Some("xwayland") => errors
            .push("display_server: xwayland does not count; record native x11 or wayland".into()),
        Some(other) => errors.push(format!(
            "display_server must be x11|wayland{}, got `{other}`",
            if real { "" } else { "|none" }
        )),
        None => {}
    }
    match get("binary_sha256") {
        Some("none") if !real => {}
        Some(v) if is_sha256_hex(v) && !is_placeholder_hash(v) => {}
        Some(v) => errors.push(format!(
            "binary_sha256 `{v}` is not a real SHA-256 hex digest"
        )),
        None => {}
    }

    // Timestamps: present, strict UTC, strictly ordered.
    let (started, ended) = (get("started_at"), get("ended_at"));
    for (key, v) in [("started_at", started), ("ended_at", ended)] {
        if let Some(v) = v {
            if !valid_utc_timestamp(v) {
                errors.push(format!("{key} `{v}` is not YYYY-MM-DDTHH:MM:SSZ (UTC)"));
            }
        }
    }
    if let (Some(s), Some(e)) = (started, ended) {
        if valid_utc_timestamp(s) && valid_utc_timestamp(e) && e <= s {
            errors.push("ended_at must be after started_at".into());
        }
    }

    // Checklist: every row exactly once; real verification needs
    // every row `pass` (a recorded `fail` is honest evidence, but
    // it is not verification).
    if let Some(checklist) = get("checklist") {
        let mut seen: Vec<&str> = Vec::new();
        for row in checklist
            .split(',')
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            let Some((id, result)) = row.split_once('=') else {
                errors.push(format!("checklist row `{row}` is not `id=result`"));
                continue;
            };
            let (id, result) = (id.trim(), result.trim());
            if !CHECKLIST_ROWS.contains(&id) {
                errors.push(format!("unknown checklist row `{id}`"));
                continue;
            }
            if seen.contains(&id) {
                errors.push(format!("duplicate checklist row `{id}`"));
                continue;
            }
            seen.push(id);
            match result {
                "pass" => {}
                "fail" if real => errors.push(format!(
                    "checklist row `{id}` = fail: recorded honestly, but not verified"
                )),
                "fail" | "not-run" if !real => {}
                other => errors.push(format!(
                    "checklist row `{id}` result `{other}` invalid for kind `{kind}`"
                )),
            }
        }
        for id in CHECKLIST_ROWS {
            if !seen.contains(&id) {
                errors.push(format!("checklist row `{id}` missing"));
            }
        }
    }

    // Artifacts (screenshots/video): real evidence needs at least
    // one, each pinned by SHA-256.
    match get("artifacts") {
        Some("none") if !real => {}
        Some(list) => {
            let items: Vec<&str> = list
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .collect();
            if items.is_empty() {
                errors.push("artifacts is empty; real evidence needs >= 1 hashed artifact".into());
            }
            for item in items {
                match item.rsplit_once(':') {
                    Some((name, hash))
                        if !name.is_empty()
                            && !name.contains(char::is_whitespace)
                            && !name.starts_with('/')
                            && !name.split('/').any(|p| p == "..")
                            && is_sha256_hex(hash)
                            && !is_placeholder_hash(hash) =>
                    {
                        if real {
                            if let Some(resolve) = artifact_bytes {
                                match resolve(name) {
                                    Some(bytes)
                                        if sha256_hex(&bytes).eq_ignore_ascii_case(hash) => {}
                                    Some(_) => errors.push(format!(
                                        "artifact `{name}` bytes do not match manifest SHA-256"
                                    )),
                                    None => errors.push(format!(
                                        "artifact `{name}` missing/unreadable: a real claim needs the actual artifact bytes"
                                    )),
                                }
                            }
                        }
                    }
                    _ => errors.push(format!(
                        "artifact `{item}` is not `relative-name:sha256hex`"
                    )),
                }
            }
        }
        None => {}
    }

    // Trace: hash + event count must match the bytes, events must
    // be known kinds with non-decreasing t_ms, and a real session
    // trace must show composition and a commit/candidate selection
    // and carry no synthetic marker.
    let trace_hash = sha256_hex(trace.as_bytes());
    match get("trace_sha256") {
        Some(v) if is_sha256_hex(v) && v.eq_ignore_ascii_case(&trace_hash) => {}
        Some(v) => errors.push(format!(
            "trace_sha256 `{v}` does not match trace bytes ({trace_hash})"
        )),
        None => {}
    }
    let mut event_count = 0usize;
    let mut last_t_ms: Option<u64> = None;
    let (mut saw_composition, mut saw_commit) = (false, false);
    for (n, line) in trace.lines().enumerate() {
        let Some(rest) = line.trim().strip_prefix("event:") else {
            continue;
        };
        event_count += 1;
        let mut t_ms = None;
        let mut event_kind = None;
        for token in rest.split_whitespace() {
            if let Some(v) = token.strip_prefix("t_ms=") {
                t_ms = v.parse::<u64>().ok();
            } else if let Some(v) = token.strip_prefix("kind=") {
                event_kind = Some(v);
            }
        }
        match t_ms {
            Some(t) => {
                if last_t_ms.is_some_and(|last| t < last) {
                    errors.push(format!("trace line {}: t_ms goes backwards", n + 1));
                }
                last_t_ms = Some(t);
            }
            None => errors.push(format!("trace line {}: event without t_ms=<ms>", n + 1)),
        }
        match event_kind {
            Some(k) if EVENT_KINDS.contains(&k) => {
                saw_composition |= matches!(k, "composition-start" | "composition-update");
                saw_commit |= matches!(k, "commit" | "candidate-select");
            }
            other => errors.push(format!(
                "trace line {}: unknown event kind `{}`",
                n + 1,
                other.unwrap_or("<missing>")
            )),
        }
    }
    match get("trace_events").map(str::parse::<usize>) {
        Some(Ok(n)) if n == event_count && n > 0 => {}
        Some(Ok(n)) => errors.push(format!(
            "trace_events {n} does not match {event_count} event lines in trace"
        )),
        Some(Err(_)) => errors.push("trace_events is not a positive integer".into()),
        None => {}
    }
    if event_count > 0 && !saw_composition {
        errors.push("trace has no composition-start/update event".into());
    }
    if event_count > 0 && !saw_commit {
        errors.push("trace has no commit/candidate-select event".into());
    }
    let trace_lower = trace.to_ascii_lowercase();
    if real && trace_lower.contains("synthetic") {
        errors.push(
            "trace is marked synthetic but kind is real: synthetic evidence cannot verify a real IME session"
                .into(),
        );
    }
    if !real && kind == "synthetic" && !trace_lower.contains("source: synthetic") {
        errors.push("synthetic trace must carry a `source: synthetic...` header".into());
    }

    if let (true, Some(bytes), Some(claimed)) = (real, binary_bytes, get("binary_sha256")) {
        if !sha256_hex(bytes).eq_ignore_ascii_case(claimed) {
            errors.push("binary bytes do not match binary_sha256".into());
        }
    }

    if errors.is_empty() {
        if real {
            Verdict::RealClaimStructurallyValid
        } else {
            Verdict::SyntheticOnly
        }
    } else {
        Verdict::Rejected(errors)
    }
}

// ---------------------------------------------------------------------------
// Deterministic synthetic fixtures (test-only): canonical IME event
// traces replayed against TextInput exactly as a platform IME would
// drive it. These prove handler behaviour only — never a real
// IBus/Fcitx5 session.
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod fixtures {
    use crate::input::TextInput;

    #[derive(Debug, Clone, Copy)]
    pub(crate) enum ImeEvent {
        CompositionStart(&'static str),
        /// Preedit plus optional inner selection (UTF-16, relative
        /// to the preedit start), as candidate windows report it.
        CompositionUpdate(&'static str, Option<(usize, usize)>),
        CandidateSelect {
            candidates: &'static [&'static str],
            index: usize,
        },
        Commit(&'static str),
        Cancel,
        Unmark,
        FocusLoss,
        FocusGain,
    }

    pub(crate) struct Fixture {
        pub(crate) name: &'static str,
        pub(crate) initial: &'static str,
        pub(crate) events: &'static [ImeEvent],
        pub(crate) expected_buffer: &'static str,
        pub(crate) expected_marked: bool,
    }

    pub(crate) const FIXTURES: &[Fixture] = &[
        Fixture {
            name: "jp-candidate-commit",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("に"),
                ImeEvent::CompositionUpdate("にほ", None),
                ImeEvent::CompositionUpdate("にほんご", None),
                ImeEvent::CandidateSelect {
                    candidates: &["日本語", "二本語"],
                    index: 0,
                },
            ],
            expected_buffer: "日本語",
            expected_marked: false,
        },
        Fixture {
            name: "zh-pinyin-two-compositions",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("n"),
                ImeEvent::CompositionUpdate("ni", None),
                ImeEvent::CompositionUpdate("你", None),
                ImeEvent::CandidateSelect {
                    candidates: &["你", "尼", "泥"],
                    index: 0,
                },
                ImeEvent::CompositionStart("hao"),
                ImeEvent::CompositionUpdate("好", None),
                ImeEvent::Commit("好"),
            ],
            expected_buffer: "你好",
            expected_marked: false,
        },
        Fixture {
            name: "ko-hangul-update-commit",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("ㅎ"),
                ImeEvent::CompositionUpdate("하", None),
                ImeEvent::CompositionUpdate("한", None),
                ImeEvent::Commit("한"),
            ],
            expected_buffer: "한",
            expected_marked: false,
        },
        Fixture {
            name: "cancel-keeps-prefix-then-commit",
            initial: "AB",
            events: &[
                ImeEvent::CompositionStart("にほ"),
                ImeEvent::CompositionUpdate("にほん", None),
                ImeEvent::Cancel,
                ImeEvent::CompositionStart("日"),
                ImeEvent::Commit("日"),
            ],
            expected_buffer: "AB日",
            expected_marked: false,
        },
        Fixture {
            name: "focus-loss-simulated-flush",
            initial: "x",
            events: &[
                ImeEvent::CompositionStart("中文"),
                // Simulated TextInput-level blur transition only:
                // marked cleared, text kept. This does NOT execute
                // the production state.rs flush (covered by the
                // interaction tests); focus gain must not
                // resurrect or duplicate the flushed preedit.
                ImeEvent::FocusLoss,
                ImeEvent::FocusGain,
                ImeEvent::CompositionStart("文"),
                ImeEvent::Commit("文"),
            ],
            expected_buffer: "x中文文",
            expected_marked: false,
        },
        Fixture {
            name: "inner-selection-update",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("あいう"),
                ImeEvent::CompositionUpdate("あいう", Some((1, 2))),
                ImeEvent::CompositionUpdate("愛う", None),
                ImeEvent::Commit("愛う"),
            ],
            expected_buffer: "愛う",
            expected_marked: false,
        },
        Fixture {
            name: "empty-update-clears-mark",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("に"),
                ImeEvent::CompositionUpdate("", None),
                ImeEvent::Commit("日"),
            ],
            expected_buffer: "日",
            expected_marked: false,
        },
        Fixture {
            name: "unmark-keeps-preedit",
            initial: "",
            events: &[ImeEvent::CompositionStart("漢字"), ImeEvent::Unmark],
            expected_buffer: "漢字",
            expected_marked: false,
        },
        Fixture {
            name: "surrogate-preedit-commit",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("😀a"),
                ImeEvent::CompositionUpdate("😀b", Some((0, 2))),
                ImeEvent::Commit("😀b"),
            ],
            expected_buffer: "😀b",
            expected_marked: false,
        },
        Fixture {
            name: "commit-without-composition",
            initial: "hi ",
            events: &[ImeEvent::Commit("世界")],
            expected_buffer: "hi 世界",
            expected_marked: false,
        },
        Fixture {
            name: "ends-mid-composition",
            initial: "",
            events: &[
                ImeEvent::CompositionStart("に"),
                ImeEvent::CompositionUpdate("にほ", None),
            ],
            expected_buffer: "にほ",
            expected_marked: true,
        },
    ];

    /// Replay a fixture, checking the marked-state invariant after
    /// every event. Returns the final input or a failure message.
    pub(crate) fn replay(fixture: &Fixture) -> Result<TextInput, String> {
        let mut input = TextInput::new(fixture.initial.to_string());
        for (i, event) in fixture.events.iter().enumerate() {
            let expect_marked = match *event {
                ImeEvent::CompositionStart(text) => {
                    input.replace_and_mark_utf16(None, text, None);
                    !text.is_empty()
                }
                ImeEvent::CompositionUpdate(text, selected) => {
                    input.replace_and_mark_utf16(None, text, selected.map(|(a, b)| a..b));
                    !text.is_empty()
                }
                ImeEvent::CandidateSelect { candidates, index } => {
                    let text = candidates.get(index).ok_or_else(|| {
                        format!(
                            "{} event {i}: candidate index {index} out of range",
                            fixture.name
                        )
                    })?;
                    input.replace_range_utf16(None, text);
                    false
                }
                ImeEvent::Commit(text) => {
                    input.replace_range_utf16(None, text);
                    false
                }
                ImeEvent::Cancel => {
                    input.cancel_composition();
                    false
                }
                // Unmark / focus-loss flush: keep the preedit text,
                // clear the marked range (state.rs flush rule).
                ImeEvent::Unmark | ImeEvent::FocusLoss => {
                    input.marked = None;
                    false
                }
                // Gain never creates/resurrects a marked range;
                // in this sequence it follows a flush, so the
                // preedit must stay unmarked, kept exactly once.
                ImeEvent::FocusGain => false,
            };
            if input.marked.is_some() != expect_marked {
                return Err(format!(
                    "{} event {i} ({event:?}): marked={} expected {expect_marked}, buffer={:?}",
                    fixture.name,
                    input.marked.is_some(),
                    input.buffer
                ));
            }
        }
        if input.buffer != fixture.expected_buffer
            || input.marked.is_some() != fixture.expected_marked
        {
            return Err(format!(
                "{}: final buffer={:?} marked={} expected {:?}/{}",
                fixture.name,
                input.buffer,
                input.marked.is_some(),
                fixture.expected_buffer,
                fixture.expected_marked
            ));
        }
        Ok(input)
    }

    /// Canonical deterministic trace text for a fixture. The header
    /// labels it synthetic so the evidence validator rejects it if
    /// it is ever presented as a real session trace.
    pub(crate) fn render_trace(fixture: &Fixture) -> Result<String, String> {
        let input = replay(fixture)?;
        let mut out = String::new();
        out.push_str("# figcraft-ime-trace/1\n");
        out.push_str("source: synthetic-fixture\n");
        out.push_str(&format!("fixture: {}\n", fixture.name));
        for (i, event) in fixture.events.iter().enumerate() {
            let t_ms = i * 100;
            let line = match *event {
                ImeEvent::CompositionStart(text) => {
                    format!("event: t_ms={t_ms} kind=composition-start preedit={text}")
                }
                ImeEvent::CompositionUpdate(text, selected) => match selected {
                    Some((a, b)) => format!(
                        "event: t_ms={t_ms} kind=composition-update preedit={text} selected_utf16={a}..{b}"
                    ),
                    None => {
                        format!("event: t_ms={t_ms} kind=composition-update preedit={text}")
                    }
                },
                ImeEvent::CandidateSelect { candidates, index } => format!(
                    "event: t_ms={t_ms} kind=candidate-select index={index} candidates={} text={}",
                    candidates.join("|"),
                    candidates[index]
                ),
                ImeEvent::Commit(text) => {
                    format!("event: t_ms={t_ms} kind=commit text={text}")
                }
                ImeEvent::Cancel => format!("event: t_ms={t_ms} kind=cancel"),
                ImeEvent::Unmark => format!("event: t_ms={t_ms} kind=unmark"),
                ImeEvent::FocusLoss => format!("event: t_ms={t_ms} kind=focus-loss"),
                ImeEvent::FocusGain => format!("event: t_ms={t_ms} kind=focus-gain"),
            };
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str(&format!("final-buffer: {}\n", input.buffer));
        out.push_str(&format!(
            "final-marked: {}\n",
            if input.marked.is_some() {
                "yes"
            } else {
                "none"
            }
        ));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{render_trace, replay, FIXTURES};
    use super::{sha256_hex, validate_evidence, Verdict, CHECKLIST_ROWS};

    fn checklist(result: &str) -> String {
        CHECKLIST_ROWS
            .iter()
            .map(|id| format!("{id}={result}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A complete, internally consistent *synthetic* manifest for
    /// the jp fixture trace; tests mutate it into real/fake forms.
    fn synthetic_manifest(trace: &str) -> String {
        let events = trace.lines().filter(|l| l.starts_with("event:")).count();
        format!(
            "format: figcraft-ime-evidence/1\n\
             kind: synthetic\n\
             ime: synthetic\n\
             engine: synthetic-fixture\n\
             engine_version: synthetic-1\n\
             ime_version: synthetic-1\n\
             distro: synthetic-none\n\
             compositor: synthetic-none\n\
             display_server: none\n\
             binary_version: synthetic-fixture\n\
             binary_sha256: none\n\
             started_at: 2026-12-26T03:50:00Z\n\
             ended_at: 2026-12-26T03:50:01Z\n\
             trace_sha256: {}\n\
             trace_events: {events}\n\
             checklist: {}\n\
             artifacts: none\n",
            sha256_hex(trace.as_bytes()),
            checklist("not-run")
        )
    }

    /// The same record relabelled as a complete real IBus session.
    fn real_manifest(trace: &str) -> String {
        synthetic_manifest(trace)
            .replace("kind: synthetic", "kind: real")
            .replace("ime: synthetic", "ime: ibus")
            .replace("engine: synthetic-fixture", "engine: anthy")
            .replace("engine_version: synthetic-1", "engine_version: 1.5.13")
            .replace("ime_version: synthetic-1", "ime_version: 1.5.29")
            .replace("distro: synthetic-none", "distro: Debian 13")
            .replace("compositor: synthetic-none", "compositor: GNOME 48")
            .replace("display_server: none", "display_server: wayland")
            .replace(
                "binary_version: synthetic-fixture",
                "binary_version: 0.1.0-alpha.1",
            )
            .replace(
                "binary_sha256: none",
                &format!("binary_sha256: {}", "a1".repeat(32)),
            )
            .replace(&checklist("not-run"), &checklist("pass"))
            .replace(
                "artifacts: none",
                &format!("artifacts: candidate-window.png:{}", "b2".repeat(32)),
            )
    }

    fn jp_trace() -> String {
        render_trace(&FIXTURES[0]).expect("jp fixture replays")
    }

    /// A trace with no synthetic marker, as a real recorder emits.
    fn real_trace() -> String {
        jp_trace()
            .replace("source: synthetic-fixture", "source: ibus-session")
            .replace("fixture: jp-candidate-commit", "session: recorded")
    }

    fn rejected(manifest: &str, trace: &str) -> Vec<String> {
        match validate_evidence(manifest, trace) {
            Verdict::Rejected(errors) => errors,
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56-byte message: padding spills into a second block.
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn all_fixtures_replay_deterministically() {
        let mut names: Vec<_> = FIXTURES.iter().map(|f| f.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), FIXTURES.len(), "fixture names unique");
        for fixture in FIXTURES {
            replay(fixture).unwrap_or_else(|e| panic!("{e}"));
            let a = render_trace(fixture).unwrap();
            let b = render_trace(fixture).unwrap();
            assert_eq!(a, b, "{} trace not deterministic", fixture.name);
            assert!(a.contains("source: synthetic-fixture"));
        }
    }

    #[test]
    fn synthetic_evidence_is_synthetic_only_never_verified() {
        let trace = jp_trace();
        assert_eq!(
            validate_evidence(&synthetic_manifest(&trace), &trace),
            Verdict::SyntheticOnly
        );
        // Even with every checklist row claimed pass, synthetic
        // stays synthetic.
        let claimed = synthetic_manifest(&trace).replace(&checklist("not-run"), &checklist("pass"));
        assert_eq!(validate_evidence(&claimed, &trace), Verdict::SyntheticOnly);
    }

    #[test]
    fn complete_real_claim_is_structurally_valid_not_verified() {
        // Even a complete, consistent real claim is only
        // structurally valid: self-authored data cannot verify
        // that a session happened (Dot #37 R1 P1). There is no
        // verified-real verdict to reach.
        let trace = real_trace();
        assert_eq!(
            validate_evidence(&real_manifest(&trace), &trace),
            Verdict::RealClaimStructurallyValid
        );
    }

    #[test]
    fn real_claim_artifact_and_binary_bytes_must_match() {
        let trace = real_trace();
        let artifact = b"fake-png-bytes".to_vec();
        let manifest = real_manifest(&trace).replace(&"b2".repeat(32), &sha256_hex(&artifact));
        let resolve = |name: &str| (name == "candidate-window.png").then(|| artifact.clone());
        // Matching artifact bytes: structurally valid claim.
        assert_eq!(
            super::validate_evidence_with_artifacts(&manifest, &trace, Some(&resolve), None),
            Verdict::RealClaimStructurallyValid
        );
        // Missing artifact bytes: rejected (a nonexistent artifact
        // must not pass).
        let missing = |_: &str| None;
        assert!(matches!(
            super::validate_evidence_with_artifacts(&manifest, &trace, Some(&missing), None),
            Verdict::Rejected(ref e) if e.iter().any(|e| e.contains("missing/unreadable"))
        ));
        // Tampered artifact bytes: rejected.
        let tampered = |_: &str| Some(b"other-bytes".to_vec());
        assert!(matches!(
            super::validate_evidence_with_artifacts(&manifest, &trace, Some(&tampered), None),
            Verdict::Rejected(ref e) if e.iter().any(|e| e.contains("do not match"))
        ));
        // Binary bytes not matching binary_sha256: rejected.
        assert!(matches!(
            super::validate_evidence_with_artifacts(
                &manifest,
                &trace,
                Some(&resolve),
                Some(b"not-the-binary")
            ),
            Verdict::Rejected(ref e) if e.iter().any(|e| e.contains("binary bytes"))
        ));
        // Matching binary bytes (hash pinned in manifest): valid.
        let binary = b"figcraft-binary".to_vec();
        let manifest = manifest.replace(&"a1".repeat(32), &sha256_hex(&binary));
        assert_eq!(
            super::validate_evidence_with_artifacts(
                &manifest,
                &trace,
                Some(&resolve),
                Some(&binary)
            ),
            Verdict::RealClaimStructurallyValid
        );
    }

    #[test]
    fn synthetic_labelled_as_real_is_rejected() {
        // Relabel only kind/ime: synthetic engine + synthetic trace
        // header must still give it away.
        let trace = jp_trace();
        let fake = synthetic_manifest(&trace)
            .replace("kind: synthetic", "kind: real")
            .replace("ime: synthetic", "ime: fcitx5");
        let errors = rejected(&fake, &trace);
        assert!(
            errors.iter().any(|e| e.contains("marked synthetic")),
            "{errors:?}"
        );
        // Fully dressed-up manifest, but the trace itself is the
        // synthetic fixture trace: still rejected.
        let dressed = real_manifest(&trace);
        let errors = rejected(&dressed, &trace);
        assert!(
            errors.iter().any(|e| e.contains("marked synthetic")),
            "{errors:?}"
        );
    }

    #[test]
    fn incomplete_real_evidence_is_rejected() {
        let trace = real_trace();
        let full = real_manifest(&trace);
        for (label, mutated) in [
            (
                "missing engine_version",
                full.replace("engine_version: 1.5.13\n", ""),
            ),
            (
                "unknown distro",
                full.replace("distro: Debian 13", "distro: unknown"),
            ),
            (
                "xwayland",
                full.replace("display_server: wayland", "display_server: xwayland"),
            ),
            (
                "placeholder binary hash",
                full.replace(&"a1".repeat(32), &"0".repeat(64)),
            ),
            (
                "ended before started",
                full.replace(
                    "ended_at: 2026-12-26T03:50:01Z",
                    "ended_at: 2026-12-26T03:49:59Z",
                ),
            ),
            (
                "non-utc timestamp",
                full.replace(
                    "started_at: 2026-12-26T03:50:00Z",
                    "started_at: 2026-12-26 03:50:00",
                ),
            ),
            (
                "checklist row missing",
                full.replace("properties-numeric=pass, ", ""),
            ),
            (
                "checklist row fail",
                full.replace("canvas-commit-once=pass", "canvas-commit-once=fail"),
            ),
            (
                "checklist row not-run",
                full.replace("canvas-commit-once=pass", "canvas-commit-once=not-run"),
            ),
            (
                "no artifacts",
                full.replace(
                    &format!("artifacts: candidate-window.png:{}", "b2".repeat(32)),
                    "artifacts: none",
                ),
            ),
            (
                "artifact hash placeholder",
                full.replace(&"b2".repeat(32), &"f".repeat(64)),
            ),
            ("unknown key", format!("{full}reviewer: someone\n")),
            ("duplicate key", format!("{full}kind: real\n")),
        ] {
            let errors = rejected(&mutated, &trace);
            assert!(!errors.is_empty(), "{label} must be rejected");
        }
    }

    #[test]
    fn trace_tampering_is_rejected() {
        let trace = real_trace();
        let manifest = real_manifest(&trace);
        // Edited trace: hash no longer matches.
        let edited = trace.replace("日本語", "二本語");
        assert!(rejected(&manifest, &edited)
            .iter()
            .any(|e| e.contains("does not match trace bytes")));
        // Wrong event count.
        let wrong_count = manifest.replace("trace_events: 4", "trace_events: 5");
        assert!(rejected(&wrong_count, &trace)
            .iter()
            .any(|e| e.contains("trace_events")));
        // Backwards timestamps, hash recomputed to match.
        let backwards = trace.replace("t_ms=300", "t_ms=50");
        let manifest = real_manifest(&backwards);
        assert!(rejected(&manifest, &backwards)
            .iter()
            .any(|e| e.contains("t_ms goes backwards")));
        // No commit event.
        let no_commit: String = trace
            .lines()
            .filter(|l| !l.contains("candidate-select"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let manifest = real_manifest(&no_commit);
        assert!(rejected(&manifest, &no_commit)
            .iter()
            .any(|e| e.contains("no commit")));
    }

    #[test]
    fn contained_resolver_rejects_symlink_and_escape() {
        // Shared CLI/CI resolver (Dot #37 R2 P2): local regular
        // file resolves; missing, `..` escape, and a symlink to a
        // sibling outside the manifest dir do not.
        let base =
            std::env::temp_dir().join(format!("figcraft-ime-resolver-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let manifest_dir = base.join("evidence");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        std::fs::write(manifest_dir.join("shot.png"), b"png-bytes").unwrap();
        std::fs::write(base.join("outside.png"), b"outside-bytes").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("outside.png"), manifest_dir.join("link.png"))
            .unwrap();
        let resolve = super::contained_artifact_resolver(&manifest_dir);
        assert_eq!(resolve("shot.png").as_deref(), Some(&b"png-bytes"[..]));
        assert_eq!(resolve("missing.png"), None);
        assert_eq!(resolve("../outside.png"), None);
        #[cfg(unix)]
        assert_eq!(
            resolve("link.png"),
            None,
            "symlink outside must not resolve"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn committed_evidence_examples_validate() {
        // Every manifest committed under docs/ime-evidence/ must
        // validate with its paired trace AND its actual artifact
        // bytes; a synthetic example must stay SyntheticOnly, a
        // real claim at most RealClaimStructurallyValid (CI checks
        // structure/integrity, never provenance).
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/ime-evidence");
        let mut manifests: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "manifest"))
            .collect();
        manifests.sort();
        assert!(
            !manifests.is_empty(),
            "docs/ime-evidence must keep at least the synthetic example"
        );
        for path in manifests {
            let manifest = std::fs::read_to_string(&path).unwrap();
            let trace_path = path.with_extension("trace");
            let trace = std::fs::read_to_string(&trace_path)
                .unwrap_or_else(|e| panic!("read {}: {e}", trace_path.display()));
            let resolve = super::contained_artifact_resolver(&dir);
            let verdict =
                super::validate_evidence_with_artifacts(&manifest, &trace, Some(&resolve), None);
            if manifest.contains("kind: real") {
                assert_eq!(
                    verdict,
                    Verdict::RealClaimStructurallyValid,
                    "{}",
                    path.display()
                );
            } else {
                assert_eq!(verdict, Verdict::SyntheticOnly, "{}", path.display());
            }
        }
        // The committed synthetic example trace is exactly the
        // deterministic jp fixture trace (no hand-edited drift).
        let example = std::fs::read_to_string(dir.join("synthetic-example.trace")).unwrap();
        assert_eq!(example, jp_trace());
    }
}
