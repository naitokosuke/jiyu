//! Project tasks, run with `cargo xtask <task>`.
//!
//! `cargo xtask ci` runs the checks GitHub Actions runs, so they can be run
//! on a Mac too: GitHub Actions only has Linux, because its macOS runners
//! cost too much for this project. Its second job type-checks the macOS
//! arms from there, which on a Mac the lint check below already covers.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

struct Check {
    name: &'static str,
    args: &'static [&'static str],
    /// A cargo subcommand the check needs that does not ship with Rust.
    needs: Option<Tool>,
}

struct Tool {
    subcommand: &'static str,
    install: &'static str,
}

/// The checks, in order; the first failure stops the rest.
const CI: &[Check] = &[
    Check {
        name: "format",
        args: &["fmt", "--all", "--check"],
        needs: None,
    },
    // Warnings fail here rather than through RUSTFLAGS, which would make
    // every other cargo command rebuild from scratch. The lints themselves
    // are in the workspace Cargo.toml.
    Check {
        name: "lint",
        args: &["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
        needs: None,
    },
    Check {
        name: "test",
        args: &["test", "--workspace"],
        needs: None,
    },
    // The measurements behind the non-functional requirements. They are
    // `#[ignore]`d so that the ordinary test run stays quick, which left
    // them run by nobody: #89 went in with the idle measurement green
    // because nothing had run it since the change that broke it (#94).
    // They take about a minute together, and they come last so that a
    // failure here is read after everything else has passed.
    //
    // `--nocapture` because what they print is the point. Each of them
    // passes on a bound that is looser than the number it took, and the
    // number is what says how much room is left and what the machine was
    // doing at the time. Both of them also say there when they found the
    // machine too busy for the number to be jiyu's doing rather than the
    // machine's, and leave that part unjudged: the latency measurement its
    // 99th percentile (#113), the idle measurement the processor share
    // (#139). What they still judge on any machine is judged there too, so
    // a failure in this stage is the change and not the load.
    // Without this the whole stage prints nothing unless it fails.
    Check {
        name: "measurements",
        args: &["test", "--workspace", "--", "--ignored", "--nocapture"],
        needs: None,
    },
    // Advisories, licenses, duplicate crates, and sources (deny.toml).
    Check {
        name: "dependencies",
        args: &["deny", "--log-level", "error", "check"],
        needs: Some(Tool {
            subcommand: "deny",
            install: "cargo install --locked cargo-deny (or: nix profile install nixpkgs#cargo-deny)",
        }),
    },
];

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    if let Some("ci") = task.as_deref() {
        ci()
    } else {
        eprintln!("usage: cargo xtask ci");
        eprintln!();
        eprintln!(
            "  ci    run the checks GitHub Actions runs: format, lint, test, measurements, and dependencies"
        );
        ExitCode::FAILURE
    }
}

fn ci() -> ExitCode {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let started = Instant::now();
    for check in CI {
        if let Some(tool) = &check.needs
            && !has_subcommand(&cargo, tool.subcommand)
        {
            eprintln!(
                "✗ {} needs `cargo {}`; install it with:",
                check.name, tool.subcommand
            );
            eprintln!("    {}", tool.install);
            return ExitCode::FAILURE;
        }
        eprintln!("==> {}: cargo {}", check.name, check.args.join(" "));
        match Command::new(&cargo).args(check.args).status() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                eprintln!("✗ {} failed ({status})", check.name);
                return ExitCode::FAILURE;
            }
            Err(err) => {
                eprintln!("✗ {} could not run: {err}", check.name);
                return ExitCode::FAILURE;
            }
        }
    }
    let names: Vec<&str> = CI.iter().map(|c| c.name).collect();
    eprintln!("✓ {} passed in {:.0?}", names.join(", "), started.elapsed());
    ExitCode::SUCCESS
}

fn has_subcommand(cargo: &str, subcommand: &str) -> bool {
    Command::new(cargo)
        .args([subcommand, "--version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
