//! `cargo xtask mutants`: the pull request's mutation testing, run here
//! before pushing (`.github/workflows/mutants.yml`, "Mutants in the
//! diff").
//!
//! The job is the one a pull request most often fails, and the slowest to
//! learn from: a missed mutant is found only after the push, on a billed
//! runner, and every fix is another push and another run. The same two
//! steps run here against the same diff, so a miss is found first on the
//! machine that made it.

use std::path::Path;
use std::process::{Command, ExitCode};

/// Where the pull request will be merged. Read from the remote's copy, as
/// the job reads `origin/<base>`, so fetch first for an up-to-date answer.
const BASE: &str = "origin/main";

pub(crate) fn run(cargo: &str) -> ExitCode {
    // From where the branch left the base to the working tree, edits not
    // yet committed included: cargo-mutants refuses a diff that does not
    // match the files it finds, and this is run before the commit too.
    let Some(fork) = git(&["merge-base", BASE, "HEAD"]) else {
        return ExitCode::FAILURE;
    };
    let fork = String::from_utf8_lossy(&fork).trim().to_owned();
    let Some(diff) = git(&["diff", &fork]) else {
        return ExitCode::FAILURE;
    };
    // The workflow runs only for these paths, and its mutants are
    // jiyu-core's, so a diff without them has nothing to test.
    let touches = String::from_utf8_lossy(&diff)
        .lines()
        .filter_map(|line| line.strip_prefix("+++ b/"))
        .any(|path| path.starts_with("crates/jiyu-core/"));
    if !touches {
        eprintln!("✓ mutants: nothing in crates/jiyu-core changed against {BASE}");
        return ExitCode::SUCCESS;
    }

    let out = Path::new("target/xtask-mutants");
    if let Err(err) = std::fs::create_dir_all(out).and_then(|()| std::fs::write(out.join("pr.diff"), &diff)) {
        eprintln!("✗ mutants: could not write the diff: {err}");
        return ExitCode::FAILURE;
    }
    let base = [
        "mutants",
        "-p",
        "jiyu-core",
        "--in-diff",
        "target/xtask-mutants/pr.diff",
        "--output",
        "target/xtask-mutants",
    ];

    // First jiyu-core's own tests; the whole suite only for what they did
    // not catch, with the job's timeout. Exit 2 is a miss and 3 a timeout.
    eprintln!("==> mutants: cargo {}", base.join(" "));
    match status(cargo, &base) {
        Some(0) => return done(),
        Some(2 | 3) => {}
        Some(code) => {
            eprintln!("✗ mutants failed (exit {code})");
            return ExitCode::FAILURE;
        }
        None => return ExitCode::FAILURE,
    }
    let again = [
        &base[..],
        &["--iterate", "--test-workspace=true", "--timeout", "120"],
    ]
    .concat();
    eprintln!("==> mutants: cargo {}", again.join(" "));
    match status(cargo, &again) {
        // Against the whole suite a timeout is a catch: the tests never
        // pass with that mutant. What was missed is read from the file.
        Some(0 | 2 | 3) => {}
        Some(code) => {
            eprintln!("✗ mutants failed (exit {code})");
            return ExitCode::FAILURE;
        }
        None => return ExitCode::FAILURE,
    }
    let missed = std::fs::read_to_string(out.join("mutants.out/missed.txt")).unwrap_or_default();
    if missed.trim().is_empty() {
        return done();
    }
    eprintln!("✗ mutants: the tests did not notice these, and the pull request's job will fail on them:");
    eprint!("{missed}");
    ExitCode::FAILURE
}

fn git(args: &[&str]) -> Option<Vec<u8>> {
    match Command::new("git").args(args).output() {
        Ok(out) if out.status.success() => Some(out.stdout),
        Ok(out) => {
            eprintln!(
                "✗ mutants: git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            None
        }
        Err(err) => {
            eprintln!("✗ mutants: git could not run: {err}");
            None
        }
    }
}

fn status(cargo: &str, args: &[&str]) -> Option<i32> {
    match Command::new(cargo).args(args).status() {
        Ok(status) => status.code(),
        Err(err) => {
            eprintln!("✗ mutants: cargo could not run: {err}");
            None
        }
    }
}

fn done() -> ExitCode {
    eprintln!("✓ mutants: every mutant in the diff was caught");
    ExitCode::SUCCESS
}
