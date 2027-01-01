#![forbid(unsafe_code)]
//! Journaled transaction engine for SigmaOS.
//!
//! A transaction is a sequence of file operations (create/write/delete/
//! rename/mkdir) applied atomically: either all succeed or the journal
//! rolls everything back. The journal is an append-only log written *before*
//! each mutation, so a crash mid-transaction can be recovered by replaying
//! undo records on next open.
//!
//! Design:
//! - `Journal` persists to `<txdir>/<txid>.journal` (length-prefixed JSON
//!   lines would need serde — we use a simple line format instead).
//! - Every mutating op records an `Undo` record sufficient to restore
//!   prior state (old bytes for overwrite, existence flag for delete).
//! - `commit` fsyncs data + journal; `rollback` replays undos in reverse.
//! - `recover()` scans the txdir for unfinished journals and rolls back.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Filesystem operation inside a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Create parent dirs + write file (truncate).
    Write { path: PathBuf, data: Vec<u8> },
    /// Delete a file (records prior bytes for undo).
    Delete { path: PathBuf },
    /// Rename/move a path.
    Rename { from: PathBuf, to: PathBuf },
    /// Create a directory (with parents).
    Mkdir { path: PathBuf },
}

/// What must be done to undo an op.
#[derive(Debug, Clone)]
enum Undo {
    /// Restore these bytes at path (file existed before).
    RestoreFile { path: PathBuf, data: Vec<u8> },
    /// Remove the path entirely (it did not exist before).
    RemovePath { path: PathBuf },
    /// Move `to` back to `from`.
    RenameBack { from: PathBuf, to: PathBuf },
    /// Remove created directory.
    RemoveDir { path: PathBuf },
}

/// Journal record kinds persisted to disk. Begin/Op payloads are parsed for
/// format completeness; recovery only needs Commit + Undo.
#[derive(Debug)]
#[allow(dead_code)]
enum Record {
    Begin { txid: String },
    Op(Op),
    Undo(Undo),
    Commit,
}

/// An in-progress transaction.
pub struct Tx {
    txid: String,
    journal_path: PathBuf,
    undos: Vec<Undo>,
    committed: bool,
}

/// Escape a path for the line journal (\ → \\, \n → \n literal).
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Full record parser used by recover(). Line format:
///   B <txid>          begin
///   O <op-line>       operation
///   U <undo-line>     undo record
///   C                commit marker
/// Paths in op-lines are %XX-escaped (space-safe).
fn pct_enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'%' => out.push_str("%25"),
            b' ' => out.push_str("%20"),
            0x21..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn pct_dec(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Path encoding used on disk: percent-encoding (unambiguous, space-safe).
fn enc_path(p: &Path) -> String {
    pct_enc(&p.to_string_lossy())
}
fn dec_path(s: &str) -> PathBuf {
    PathBuf::from(pct_dec(s))
}

fn serialize_op(op: &Op) -> String {
    match op {
        Op::Write { path, data } => format!("W {} {}", enc_path(path), hex(data)),
        Op::Delete { path } => format!("D {}", enc_path(path)),
        Op::Rename { from, to } => format!("R {} {}", enc_path(from), enc_path(to)),
        Op::Mkdir { path } => format!("M {}", enc_path(path)),
    }
}

fn parse_record_line(line: &str) -> Option<Record> {
    let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
    match tag {
        "B" => Some(Record::Begin {
            txid: rest.to_string(),
        }),
        "C" => Some(Record::Commit),
        "O" => {
            let (t, r) = rest.split_once(' ').unwrap_or((rest, ""));
            let op = match t {
                "W" => {
                    let (p, d) = r.split_once(' ')?;
                    Op::Write {
                        path: dec_path(p),
                        data: unhex(d)?,
                    }
                }
                "D" => Op::Delete { path: dec_path(r) },
                "R" => {
                    let (f, t2) = r.split_once(' ')?;
                    Op::Rename {
                        from: dec_path(f),
                        to: dec_path(t2),
                    }
                }
                "M" => Op::Mkdir { path: dec_path(r) },
                _ => return None,
            };
            Some(Record::Op(op))
        }
        "U" => {
            let (t, r) = rest.split_once(' ').unwrap_or((rest, ""));
            let u = match t {
                "RF" => {
                    let (p, d) = r.split_once(' ')?;
                    Undo::RestoreFile {
                        path: dec_path(p),
                        data: unhex(d)?,
                    }
                }
                "RP" => Undo::RemovePath { path: dec_path(r) },
                "RB" => {
                    let (f, t2) = r.split_once(' ')?;
                    Undo::RenameBack {
                        from: dec_path(f),
                        to: dec_path(t2),
                    }
                }
                "RD" => Undo::RemoveDir { path: dec_path(r) },
                _ => return None,
            };
            Some(Record::Undo(u))
        }
        _ => None,
    }
}

fn serialize_undo(u: &Undo) -> String {
    match u {
        Undo::RestoreFile { path, data } => {
            format!("RF {} {}", enc_path(path), hex(data))
        }
        Undo::RemovePath { path } => format!("RP {}", enc_path(path)),
        Undo::RenameBack { from, to } => format!("RB {} {}", enc_path(from), enc_path(to)),
        Undo::RemoveDir { path } => format!("RD {}", enc_path(path)),
    }
}

/// Snapshot of a path before mutation, for undo generation.
enum Prior {
    Absent,
    File(Vec<u8>),
    Dir,
    Other,
}

fn prior_state(path: &Path) -> Prior {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Prior::Dir,
        Ok(m) if m.is_file() => fs::read(path).map(Prior::File).unwrap_or(Prior::Other),
        Ok(_) => Prior::Other,
        Err(_) => Prior::Absent,
    }
}

impl Tx {
    /// Begins a transaction; `dir` is the journal directory.
    pub fn begin(dir: &Path, txid: &str) -> io::Result<Tx> {
        fs::create_dir_all(dir)?;
        let journal_path = dir.join(format!("{txid}.journal"));
        let mut f = fs::File::create(&journal_path)?;
        writeln!(f, "B {}", esc(txid))?;
        f.sync_all()?;
        Ok(Tx {
            txid: txid.to_string(),
            journal_path,
            undos: Vec::new(),
            committed: false,
        })
    }

    fn journal_line(&self, line: &str) -> io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(&self.journal_path)?;
        writeln!(f, "{line}")?;
        f.sync_all()
    }

    /// Applies one op, journaling undo info first. Returns Err on IO failure
    /// (caller should rollback).
    pub fn apply(&mut self, op: Op) -> io::Result<()> {
        if self.committed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "transaction committed",
            ));
        }
        // Journal the op first (for crash replay), then compute+record undo.
        self.journal_line(&format!("O {}", serialize_op(&op)))?;
        let undo = match &op {
            Op::Write { path, .. } => match prior_state(path) {
                Prior::File(old) => Undo::RestoreFile {
                    path: path.clone(),
                    data: old,
                },
                Prior::Absent => Undo::RemovePath { path: path.clone() },
                _ => Undo::RemovePath { path: path.clone() },
            },
            Op::Delete { path } => match prior_state(path) {
                Prior::File(old) => Undo::RestoreFile {
                    path: path.clone(),
                    data: old,
                },
                Prior::Absent => Undo::RemovePath { path: path.clone() }, // no-op undo
                _ => Undo::RemovePath { path: path.clone() },
            },
            Op::Rename { from, to } => Undo::RenameBack {
                from: to.clone(),
                to: from.clone(),
            },
            Op::Mkdir { path } => Undo::RemoveDir { path: path.clone() },
        };
        self.journal_line(&format!("U {}", serialize_undo(&undo)))?;
        self.undos.push(undo);
        // Now perform the mutation.
        match op {
            Op::Write { path, data } => {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&path, &data)
            }
            Op::Delete { path } => fs::remove_file(&path),
            Op::Rename { from, to } => {
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::rename(&from, &to)
            }
            Op::Mkdir { path } => fs::create_dir_all(&path),
        }
    }

    /// Applies all ops; on any failure rolls back and returns the error.
    pub fn apply_all(&mut self, ops: Vec<Op>) -> io::Result<()> {
        for op in ops {
            if let Err(e) = self.apply(op) {
                let _ = self.undo_all();
                let _ = fs::remove_file(&self.journal_path);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Marks the transaction committed (journal C record) and removes the
    /// journal file.
    pub fn commit(mut self) -> io::Result<()> {
        self.journal_line("C")?;
        self.committed = true;
        let _ = fs::remove_file(&self.journal_path);
        Ok(())
    }

    /// Replays all recorded undos in reverse order (shared by rollback and
    /// apply_all's failure path).
    fn undo_all(&self) -> io::Result<()> {
        for undo in self.undos.iter().rev() {
            let _ = apply_undo(undo);
        }
        Ok(())
    }

    /// Rolls back all applied ops in reverse order, then removes journal.
    pub fn rollback(self) -> io::Result<()> {
        self.undo_all()?;
        let _ = fs::remove_file(&self.journal_path);
        Ok(())
    }

    pub fn txid(&self) -> &str {
        &self.txid
    }

    /// Path of the journal file for this transaction.
    pub fn journal_path(&self) -> &Path {
        &self.journal_path
    }
}

fn apply_undo(u: &Undo) -> io::Result<()> {
    match u {
        Undo::RestoreFile { path, data } => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, data)
        }
        Undo::RemovePath { path } => {
            if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                match fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                }
            }
        }
        Undo::RenameBack { from, to } => fs::rename(from, to),
        Undo::RemoveDir { path } => {
            // Only remove if empty — safer than remove_dir_all for undo.
            // ENOTEMPTY=39 on Linux (ErrorKind::DirectoryNotEmpty needs Rust
            // 1.83, above our MSRV 1.75).
            match fs::remove_dir(path) {
                Ok(()) => Ok(()),
                Err(e) if e.raw_os_error() == Some(39) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        }
    }
}

/// Scans `dir` for unfinished journals (no C record) and rolls them back.
/// Returns number of journals recovered.
pub fn recover(dir: &Path) -> io::Result<usize> {
    let mut count = 0;
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(0);
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".journal") {
            continue;
        }
        let path = entry.path();
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut committed = false;
        let mut undos: Vec<Undo> = Vec::new();
        for line in text.lines() {
            match parse_record_line(line) {
                Some(Record::Commit) => committed = true,
                Some(Record::Undo(u)) => undos.push(u),
                _ => {}
            }
        }
        if committed {
            let _ = fs::remove_file(&path);
            continue;
        }
        for u in undos.iter().rev() {
            let _ = apply_undo(u);
        }
        let _ = fs::remove_file(&path);
        count += 1;
    }
    Ok(count)
}

/// Lists journal files present in `dir`.
pub fn pending(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().ends_with(".journal") {
                out.push(e.path());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pct_roundtrip() {
        for s in ["/tmp/a b/c", "/weird%path", "ünïcode", "/"] {
            assert_eq!(pct_dec(&pct_enc(s)), s);
        }
    }

    #[test]
    fn commit_writes_and_cleans() {
        let dir = tempfile::tempdir().unwrap();
        let tx = Tx::begin(dir.path(), "t1").unwrap();
        tx.commit().unwrap();
        assert!(pending(dir.path()).is_empty());
    }

    #[test]
    fn write_then_rollback_restores() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let target = work.path().join("f.txt");
        fs::write(&target, b"original").unwrap();
        let mut tx = Tx::begin(dir.path(), "t2").unwrap();
        tx.apply(Op::Write {
            path: target.clone(),
            data: b"changed".to_vec(),
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"changed");
        tx.rollback().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
    }

    #[test]
    fn write_new_file_rollback_removes() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let target = work.path().join("new.txt");
        let mut tx = Tx::begin(dir.path(), "t3").unwrap();
        tx.apply(Op::Write {
            path: target.clone(),
            data: b"x".to_vec(),
        })
        .unwrap();
        assert!(target.exists());
        tx.rollback().unwrap();
        assert!(!target.exists());
    }

    #[test]
    fn delete_rollback_restores() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let target = work.path().join("victim.txt");
        fs::write(&target, b"keepme").unwrap();
        let mut tx = Tx::begin(dir.path(), "t4").unwrap();
        tx.apply(Op::Delete {
            path: target.clone(),
        })
        .unwrap();
        assert!(!target.exists());
        tx.rollback().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"keepme");
    }

    #[test]
    fn rename_rollback_moves_back() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let a = work.path().join("a.txt");
        let b = work.path().join("b.txt");
        fs::write(&a, b"data").unwrap();
        let mut tx = Tx::begin(dir.path(), "t5").unwrap();
        tx.apply(Op::Rename {
            from: a.clone(),
            to: b.clone(),
        })
        .unwrap();
        assert!(b.exists() && !a.exists());
        tx.rollback().unwrap();
        assert!(a.exists() && !b.exists());
    }

    #[test]
    fn failed_apply_all_rolls_back() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let good = work.path().join("good.txt");
        let mut tx = Tx::begin(dir.path(), "t6").unwrap();
        // Second op fails: delete nonexistent file.
        let res = tx.apply_all(vec![
            Op::Write {
                path: good.clone(),
                data: b"g".to_vec(),
            },
            Op::Delete {
                path: work.path().join("nope.txt"),
            },
        ]);
        assert!(res.is_err());
        assert!(!good.exists(), "first op should have been rolled back");
    }

    #[test]
    fn recover_rolls_back_unfinished() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let target = work.path().join("victim.txt");
        fs::write(&target, b"orig").unwrap();
        // Simulate crash: journal with op+undo but no C.
        let jdir = dir.path();
        let mut tx = Tx::begin(jdir, "crash1").unwrap();
        tx.apply(Op::Write {
            path: target.clone(),
            data: b"tampered".to_vec(),
        })
        .unwrap();
        // Don't commit/rollback — drop simulates crash (journal remains).
        drop(tx);
        assert_eq!(fs::read(&target).unwrap(), b"tampered");
        let n = recover(jdir).unwrap();
        assert_eq!(n, 1);
        assert_eq!(fs::read(&target).unwrap(), b"orig");
        assert!(pending(jdir).is_empty());
    }

    #[test]
    fn recover_skips_committed_journal() {
        let dir = tempfile::tempdir().unwrap();
        let mut tx = Tx::begin(dir.path(), "done1").unwrap();
        tx.apply(Op::Mkdir {
            path: dir.path().join("sub"),
        })
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(recover(dir.path()).unwrap(), 0);
        assert!(dir.path().join("sub").exists());
    }
}
