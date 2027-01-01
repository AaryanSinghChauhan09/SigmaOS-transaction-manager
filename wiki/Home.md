# SigmaOS-transaction-manager

Journaled transaction engine — atomic multi-file ops with rollback journal

**Status:** Beta · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `journaled-tx`, `atomic-ops`, `crash-recovery`, `undo-log`
- **Depends on:** none declared
- **Test evidence:** `cargo test: 14 tests green (unit + CLI crash-recovery); clippy -D warnings clean`
- **Next milestone:** Delta compression; txdir locking; savepoints

## Overview

Journaled transaction engine for SigmaOS — atomic multi-file operations
with crash-safe rollback.

## Features

- **Atomic op batches**: `Write`, `Delete`, `Rename`, `Mkdir` applied as
  one unit — any failure rolls back every prior op.
- **Append-only journal**: every op and its undo record is fsynced *before*
  the mutation runs, so a crash mid-transaction leaves enough state to
  recover.
- **Crash recovery**: `recover()` scans the journal dir, finds journals
  without a `C` (commit) marker, and replays undos in reverse.
- **Undo fidelity**: prior file bytes are captured for overwrite/delete;
  renames are reversed; created dirs are removed only if empty.
- **Space-safe encoding**: journal paths are percent-encoded so paths
  containing spaces/unicode round-trip unambiguously.

## Journal format

One record per line in `<txdir>/<txid>.journal`:

```
B <txid>            begin
O W <path> <hex>    write op
O D <path>          delete op
O R <from> <to>     rename op
O M <path>          mkdir op
U RF <path> <hex>   undo: restore file bytes
U RP <path>         undo: remove path
U RB <from> <to>    undo: rename back
U RD <path>         undo: remove dir (if empty)
C                   commit marker
```

## Usage

```sh
# single-shot transaction
sigmaos-transaction-manager run /var/lib/sigmaos/tx deploy1 \
    write /etc/app.conf 6b65793d31 \
    rename /etc/app.conf.old /etc/app.conf.bak

# inspect / recover
sigmaos-transaction-manager pending /var/lib/sigmaos/tx
sigmaos-transaction-manager recover /var/lib/sigmaos/tx
sigmaos-transaction-manager status  /var/lib/sigmaos/tx
sigmaos-transaction-manager doctor
```

## Library use

```rust
let mut tx = Tx::begin(Path::new("/var/lib/sigmaos/tx"), "deploy1")?;
tx.apply_all(vec![
    Op::Write { path: "a".into(), data: b"x".to_vec() },
    Op::Rename { from: "a".into(), to: "b".into() },
])?;   // auto-rolls-back on failure
tx.commit()?;  // or tx.rollback()? on abort
```

## Development

```sh
cargo build
cargo test          # 14 tests: unit + CLI-level incl. crash-recovery
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

## Known limitations

- Whole-file snapshots for undo — large files cost journal space
  (hex-encoded, ~2× size). No delta encoding yet.
- No nested transactions or savepoints.
- Recovery replays undos best-effort; a journal corrupted mid-line is
  skipped (per-line parse failures ignored).
- Single journal dir per transaction set; no locking between processes —
  callers must serialize access to a txdir.
- `Rename` undo assumes the destination wasn't independently modified.

## See Above

- Journal dir convention: `/var/lib/sigmaos/tx/` (or any caller-chosen dir)

## See Also

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-transaction-manager)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
