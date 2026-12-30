# metrofour — agent notes
Last verified: 2026-12-30

## Build & test

- Rust 1.93+, edition 2024. Standalone workspace (not part of spaph): plugin crate `crates/metrofour`, bundler `crates/xtask`.
- Keep `CARGO_HOME` project-local (`$PWD/.cargo-home`); never install at user level. Dependencies are vendored in `vendor/` (452 MB, gitignored) with the crates-io replacement in `.cargo/config.toml`, so builds run offline.
- `cargo test -p metrofour` — 13 unit tests (Scheduler + ClickVoice, no audio device needed).
- `cargo xtask bundle metrofour --release` — produces `target/bundled/metrofour.vst3` and writes `Contents/Resources/moduleinfo.json` (the xtask wrapper `crates/xtask/src/main.rs` does this; nice-plug's bundler does not).
- Regenerating `vendor/` after dependency changes: temporarily remove the `[source.*]` replacement from `.cargo/config.toml`, fetch, `rm -rf vendor && cargo vendor vendor`, re-add the printed snippet.
- Windows bundle: built via GitHub Actions (not yet run at time of writing); `cargo check --target x86_64-pc-windows-gnu` passes locally.

## Layout & invariants

- Everything lives in `crates/metrofour/src/lib.rs`: `ClickVoice` (synthesized clicks), `Scheduler` (PPQ-driven beat scheduling), params, egui editor, VST3 export.
- The scheduler trusts only `playing`, `tempo`, and `pos_beats` from the host. Never trust host time-signature/bar-position fields: spaph supplies neither a real time signature nor a correct bar origin (hard-coded 4/4). Bar alignment is derived from absolute PPQ position.
- Time-signature resolution (`Scheduler::resolve_time_sig`): params default to 4/4 (`DEFAULT_TIME_SIG`). A *changed* host meter is adopted at the next bar; the first host meter of a stream is adopted only while params/effective are still the 4/4 default, so a constant host default never clobbers a manual non-default meter. Known trap: after host adoption, setting the param back to the *same* default value is a no-op (value-based change detection) — move the param away and back, or fix with a follow-host toggle if this bites.
- Meter changes (param or host) apply at the next bar boundary; a seek/resync applies a pending meter immediately.
- xtask sync requirements: `moduleinfo.json` CID must stay the hex of the 16-byte `VST3_CLASS_ID` (`"MetroFourMetron1"`), and its hardcoded `"0.1.0"` versions must be bumped with the crate version.

## Testing against spaph

- First: `spaph --probe <metrofour.vst3>` (isolated load check, no audio device needed).
- Runtime: FIFO-stdin harness (see README) with `--working-dir` under `/tmp`; set `audio master 0` for silent automated runs. Note spaph opens the editor on load.
- spaph console params: indices are VST3 param IDs (hashes from `plugin param list`), values normalized 0..1 (e.g. numerator 7 in 1..32 = `0.1935` for ID `1747334793`). Allow ~1 s after `param set` before `param get` (flush on next audio blocks).
- End-to-end sample capture harness (throwaway, in `/tmp`): drives the bundle through spaph's vendored `vst3-host` by path with spaph-adapter semantics (`set_tempo`/`set_playing`, seek only at stop/first apply) and asserts click onsets/accents on captured samples. This is the evidence pattern for transport claims — unit tests alone bypass the host delivery path.
- Known minor glitch (accepted, do not chase without measuring): editor show/hide causes a slight beat delay. Audio already runs on its own callback thread; the stall is lock coupling (spaph per-block plugin mutex + first-frame egui/GL creation under the editor-open path). Musical (PPQ) position does not drift — the hiccup is wall-clock only.
