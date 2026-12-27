# STATUS — SigmaOS-transaction-manager

## State

**Beta** — working journaled transaction engine; commit, rollback, and
crash-recovery paths all tested including a hand-crafted unfinished
journal.

## Implemented

- `Op` enum: Write/Delete/Rename/Mkdir with prior-state capture
- Line-based journal (`B`/`O`/`U`/`C` records), percent-encoded paths,
  hex-encoded file payloads, fsync per record
- `Tx::begin/apply/apply_all/commit/rollback` + `journal_path()`
- `recover()`: replays undos for journals lacking `C`, removes stale files
- `pending()`: lists journal files
- CLI: `begin`/`run`/`recover`/`pending`/`status`/`doctor`

## Verification

- `cargo test`: 14 tests green — pct roundtrip, commit cleanup,
  write/delete/rename rollback fidelity, apply_all auto-rollback,
  simulated-crash recovery, committed-journal skip, CLI end-to-end
- `cargo clippy --all-targets --all-features -- -D warnings`: clean
  (MSRV 1.75 respected — raw_os_error used instead of
  ErrorKind::DirectoryNotEmpty)
- `cargo fmt --check`: clean
- Live: `run` committed write+mkdir; failing tx rolled back (file absent);
  `pending`/`status`/`doctor` clean

## Known limitations

- Whole-file undo snapshots (no deltas) — journal ~2× file size
- No inter-process locking on txdir
- Corrupt journal lines skipped silently during recover
- No savepoints/nesting

## Next milestones

- Optional zlib delta compression for large files
- Advisory lock file (`<txdir>/.lock`) for multi-process safety
- `verify` command: replay-check journal consistency without mutating
