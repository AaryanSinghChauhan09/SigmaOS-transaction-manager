//! CLI-level integration tests for sigmaos-transaction-manager.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_sigmaos-transaction-manager")
}

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin()).args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("sigmaos-tx-test-{}-{}", tag, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn run_commits_multi_ops() {
    let d = tmpdir("commit");
    let txdir = d.join("tx");
    let work = d.join("work");
    fs::create_dir_all(&work).unwrap();
    let (ok, out, err) = run(&[
        "run",
        txdir.to_str().unwrap(),
        "t1",
        "write",
        work.join("a.txt").to_str().unwrap(),
        "68656c6c6f",
        "mkdir",
        work.join("sub").to_str().unwrap(),
    ]);
    assert!(ok, "stderr: {err}");
    assert!(out.contains("committed"));
    assert_eq!(fs::read(work.join("a.txt")).unwrap(), b"hello");
    assert!(work.join("sub").is_dir());
    assert!(tm_pending_empty(&txdir));
}

fn tm_pending_empty(dir: &PathBuf) -> bool {
    fs::read_dir(dir)
        .map(|rd| {
            !rd.flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".journal"))
        })
        .unwrap_or(true)
}

#[test]
fn run_rolls_back_on_failure() {
    let d = tmpdir("rollback");
    let txdir = d.join("tx");
    let work = d.join("work");
    fs::create_dir_all(&work).unwrap();
    // delete of nonexistent file fails mid-transaction → whole thing rolls back
    let (ok, _, err) = run(&[
        "run",
        txdir.to_str().unwrap(),
        "t2",
        "write",
        work.join("a.txt").to_str().unwrap(),
        "00",
        "delete",
        work.join("missing.txt").to_str().unwrap(),
    ]);
    assert!(!ok);
    assert!(err.contains("rolled back"), "err={err}");
    assert!(!work.join("a.txt").exists());
    assert!(tm_pending_empty(&txdir));
}

#[test]
fn recover_fixes_unfinished_journal() {
    let d = tmpdir("recover");
    let txdir = d.join("tx");
    let work = d.join("work");
    fs::create_dir_all(&work).unwrap();
    let victim = work.join("v.txt");
    fs::write(&victim, b"orig").unwrap();
    // Craft an unfinished journal manually via library semantics:
    // simplest is `begin` via CLI? begin creates journal but no ops.
    // Instead simulate: use run on a tx that we kill? Non-deterministic.
    // Write journal file directly matching format.
    fs::create_dir_all(&txdir).unwrap();
    // Journal: B line, O W op, U RF undo (restore "orig"), no C.
    let jp = txdir.join("crash.journal");
    let enc = |p: &PathBuf| p.to_string_lossy().replace('%', "%25").replace(' ', "%20");
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    fs::write(
        &jp,
        format!(
            "B crash\nO W {} {}\nU RF {} {}\n",
            enc(&victim),
            hex(b"tampered"),
            enc(&victim),
            hex(b"orig")
        ),
    )
    .unwrap();
    // Tamper the file as the crashed tx would have.
    fs::write(&victim, b"tampered").unwrap();
    let (ok, out, _) = run(&["recover", txdir.to_str().unwrap()]);
    assert!(ok);
    assert!(out.contains("recovered 1"));
    assert_eq!(fs::read(&victim).unwrap(), b"orig");
}

#[test]
fn pending_lists_journals() {
    let d = tmpdir("pending");
    let txdir = d.join("tx");
    fs::create_dir_all(&txdir).unwrap();
    fs::write(txdir.join("a.journal"), "B a\n").unwrap();
    fs::write(txdir.join("b.journal"), "B b\nC\n").unwrap(); // committed-looking but still file
    let (ok, out, _) = run(&["pending", txdir.to_str().unwrap()]);
    assert!(ok);
    assert!(out.contains("a.journal"));
    assert!(out.contains("b.journal"));
}

#[test]
fn doctor_passes() {
    let (ok, _, _) = run(&["doctor"]);
    assert!(ok);
}
