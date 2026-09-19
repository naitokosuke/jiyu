//! Project tasks, run with `cargo xtask <task>`.
//!
//! `cargo xtask ci` runs the checks GitHub Actions runs, so they can be run
//! on a Mac too: GitHub Actions only has Linux, because its macOS runners
//! cost too much for this project.

use std::process::{Command, ExitCode};
use std::time::Instant;

/// The checks, in order; the first failure stops the rest.
const CI: &[(&str, &[&str])] = &[
    ("format", &["fmt", "--all", "--check"]),
    // Warnings fail here rather than through RUSTFLAGS, which would make
    // every other cargo command rebuild from scratch.
    (
        "lint",
        &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
    ),
    ("test", &["test", "--workspace"]),
];

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("ci") => ci(),
        _ => {
            eprintln!("usage: cargo xtask ci");
            eprintln!();
            eprintln!("  ci    run the format, lint, and test checks that GitHub Actions runs");
            ExitCode::FAILURE
        }
    }
}

fn ci() -> ExitCode {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let started = Instant::now();
    for (name, args) in CI {
        eprintln!("==> {name}: cargo {}", args.join(" "));
        let status = Command::new(&cargo).args(*args).status();
        match status {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("✗ {name} failed ({status})");
                return ExitCode::FAILURE;
            }
            Err(err) => {
                eprintln!("✗ {name} could not run: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!("✓ format, lint, and test passed in {:.0?}", started.elapsed());
    ExitCode::SUCCESS
}
