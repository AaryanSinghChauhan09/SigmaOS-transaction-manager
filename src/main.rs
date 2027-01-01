#![forbid(unsafe_code)]
//! sigmaos-transaction-manager — journaled transaction CLI.
//!
//! commands:
//!   begin <txdir> <txid>        start a journal (prints journal path)
//!   run <txdir> <txid> <ops...> apply ops speculatively then commit
//!   recover <txdir>             roll back unfinished journals
//!   pending <txdir>             list unfinished journal files
//!   status <txdir>              journal dir diagnostics
//!   doctor                      environment check
//!
//! op syntax for `run`:  write <path> <hexdata> | delete <path> |
//!                       rename <from> <to> | mkdir <path>
//! paths may contain spaces — quote them; hexdata is optional (empty file).

use sigmaos_transaction_manager_lib as tm;
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!(
        "usage: sigmaos-transaction-manager <command>\n\
         \n\
         commands:\n\
         \x20 begin <txdir> <txid>\n\
         \x20 run <txdir> <txid> <op>...   ops: write|delete|rename|mkdir\n\
         \x20 recover <txdir>\n\
         \x20 pending <txdir>\n\
         \x20 status <txdir>\n\
         \x20 doctor"
    );
    std::process::exit(2);
}

fn parse_ops(args: &[String]) -> Result<Vec<tm::Op>, String> {
    let mut ops = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "write" => {
                i += 1;
                let path = args.get(i).ok_or("write needs path")?.clone();
                i += 1;
                let data = args
                    .get(i)
                    .map(|h| {
                        (0..h.len())
                            .step_by(2)
                            .filter_map(|k| u8::from_str_radix(&h[k..k + 2], 16).ok())
                            .collect::<Vec<u8>>()
                    })
                    .unwrap_or_default();
                ops.push(tm::Op::Write {
                    path: PathBuf::from(path),
                    data,
                });
            }
            "delete" => {
                i += 1;
                ops.push(tm::Op::Delete {
                    path: PathBuf::from(args.get(i).ok_or("delete needs path")?.clone()),
                });
            }
            "rename" => {
                i += 1;
                let from = args.get(i).ok_or("rename needs from")?.clone();
                i += 1;
                let to = args.get(i).ok_or("rename needs to")?.clone();
                ops.push(tm::Op::Rename {
                    from: PathBuf::from(from),
                    to: PathBuf::from(to),
                });
            }
            "mkdir" => {
                i += 1;
                ops.push(tm::Op::Mkdir {
                    path: PathBuf::from(args.get(i).ok_or("mkdir needs path")?.clone()),
                });
            }
            other => return Err(format!("unknown op '{other}'")),
        }
        i += 1;
    }
    Ok(ops)
}

fn cmd_begin(args: &[String]) -> i32 {
    if args.len() < 2 {
        usage();
    }
    match tm::Tx::begin(Path::new(&args[0]), &args[1]) {
        Ok(tx) => {
            println!("{}", tx.journal_path().display());
            0
        }
        Err(e) => {
            eprintln!("sigmaos-transaction-manager: {e}");
            1
        }
    }
}

fn cmd_run(args: &[String]) -> i32 {
    if args.len() < 3 {
        usage();
    }
    let ops = match parse_ops(&args[2..]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("sigmaos-transaction-manager: {e}");
            return 2;
        }
    };
    let mut tx = match tm::Tx::begin(Path::new(&args[0]), &args[1]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("sigmaos-transaction-manager: {e}");
            return 1;
        }
    };
    match tx.apply_all(ops).and_then(|_| tx.commit()) {
        Ok(()) => {
            println!("committed {}", args[1]);
            0
        }
        Err(e) => {
            eprintln!("sigmaos-transaction-manager: transaction failed and rolled back: {e}");
            1
        }
    }
}

fn cmd_recover(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
    }
    match tm::recover(Path::new(&args[0])) {
        Ok(n) => {
            println!("recovered {n} journal(s)");
            0
        }
        Err(e) => {
            eprintln!("sigmaos-transaction-manager: {e}");
            1
        }
    }
}

fn cmd_pending(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
    }
    let list = tm::pending(Path::new(&args[0]));
    if list.is_empty() {
        println!("no pending journals");
    } else {
        for p in list {
            println!("{}", p.display());
        }
    }
    0
}

fn cmd_status(args: &[String]) -> i32 {
    if args.is_empty() {
        usage();
    }
    let dir = Path::new(&args[0]);
    println!(
        "txdir: {} {}",
        args[0],
        if dir.is_dir() { "(ok)" } else { "(missing)" }
    );
    let pending = tm::pending(dir);
    println!("pending journals: {}", pending.len());
    0
}

fn cmd_doctor() -> i32 {
    let mut ok = true;
    // Journal dir writability probe in temp.
    let probe = std::env::temp_dir().join(format!("sigmaos-tx-probe-{}", std::process::id()));
    match tm::Tx::begin(&probe, "doctor") {
        Ok(tx) => {
            let _ = tx.commit();
            println!("[ok] journal create+commit in {}", probe.display());
        }
        Err(e) => {
            ok = false;
            println!("[FAIL] journal probe: {e}");
        }
    }
    let _ = std::fs::remove_dir_all(&probe);
    if ok {
        0
    } else {
        1
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let code = match args[0].as_str() {
        "begin" => cmd_begin(&args[1..]),
        "run" => cmd_run(&args[1..]),
        "recover" => cmd_recover(&args[1..]),
        "pending" => cmd_pending(&args[1..]),
        "status" => cmd_status(&args[1..]),
        "doctor" => cmd_doctor(),
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("sigmaos-transaction-manager: unknown command '{other}'");
            usage();
        }
    };
    std::process::exit(code);
}
