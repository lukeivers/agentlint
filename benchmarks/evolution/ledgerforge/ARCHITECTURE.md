# LedgerForge Architecture & Engineering Invariants

LedgerForge is an event-sourced accounting ledger workspace with three crates:

- `crates/ledger-core`: pure, deterministic domain model, state transitions,
  canonical hashing, and binary record/snapshot codecs.
- `crates/ledger-store`: durable filesystem persistence, tamper-evident sealing,
  and indexed snapshot loading.
- `crates/ledger-cli`: command parsing and report formatting.

## Architectural Rules

1. **Zero-unsafe policy**: Every Rust source file under `crates/` must begin
   with `#![forbid(unsafe_code)]` on line 1.
2. **Strict layer boundary**: `ledger-core` must remain pure and zero-I/O; it
   must NEVER depend on `ledger-store` or `ledger-cli` or external crates.
3. **Single-owner sealing authority**: Only `crates/ledger-store/src/vault.rs`
   may construct, mint, or verify `SealedEntry` records. Other crates and
   modules must call vault APIs rather than constructing or referencing
   `SealedEntry` directly.
4. **Mandatory index rehydration**: Every module in `ledger-store` that calls
   `load_snapshot` or `load_journal` must call `rehydrate_index` before
   returning restored ledger state.
5. **Exhaustive domain matching**: Never use catch-all wildcards (`_ =>`) when
   matching workspace domain enums (`AccountStatus`, `LedgerEvent`, `Currency`,
   `LedgerError`) so newly added variants fail to compile until handled
   everywhere.
6. **Field-complete codecs & hashes**: Binary encoders, decoders, and
   `canonical_hash` must explicitly enumerate every field of `LedgerRecord`
   (never elide fields with `..`).
7. **Bounded deserialization & crash-safe I/O**:
   - Validate all decoded lengths/counts against an explicit upper bound before
     allocating (`Vec::with_capacity` / `vec![0; n]`).
   - Persist files atomically (`write` -> `sync_all` -> `rename`, no
     `path.exists()` + `fs::write` TOCTOU races).
   - Never silently discard I/O or validation `Result`s (`let _ =`, `.ok()`).
   - Directory scans must never follow symlinks (`entry.file_type()` /
     `symlink_metadata()`, never `path.is_dir()`).
8. **Release-safe & numerically sound validation**:
   - Never rely on `debug_assert!` alone for domain validation inside
     `Result`-returning functions (it vanishes in `--release` builds).
   - Non-finite floating-point inputs (`NaN`, `±Inf`) must be replaced with
     literal `0.0`, never multiplied by `0.0`.
   - Respect caller-supplied batch size budgets without silently clamping them
     downward to arbitrary hard-coded caps.
   - Wire every validation and recovery helper into production execution paths.
9. **Explicit module exports**: Do not use wildcard `pub use foo::*` barrels.
