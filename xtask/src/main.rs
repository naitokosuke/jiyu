//! Project tasks, run with `cargo xtask <task>`.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

mod measure;
mod mutants;
mod probe;
mod prune;

use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

struct Check {
    name: &'static str,
    args: &'static [&'static str],
    needs: Option<Tool>,
}

struct Tool {
    subcommand: &'static str,
    install: &'static str,
}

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
    Check {
        name: "dependencies",
        args: &["deny", "--log-level", "error", "check"],
        needs: Some(Tool {
            subcommand: "deny",
            install: "cargo install --locked cargo-deny (or: nix profile install nixpkgs#cargo-deny)",
        }),
    },
];

/// The measurements behind the numbers in the requirements (docs/design/
/// README.md, 数値の要件の測定). They are `#[ignore]`d so that the
/// ordinary test run stays quick, which once left them run by nobody: #89
/// went in with the idle measurement green because nothing had run it
/// since the change that broke it (#94). They are a stage of their own
/// rather than one of the checks above because a number is only jiyu's
/// when nothing else is using the machine: in CI they run in a job of
/// their own, on a runner the checks do not share.
///
/// A release build, because the numbers the requirements give are for the
/// binary a user runs, and a debug build's are not those.
///
/// `--nocapture` because what they print is the point. Each of them
/// passes on a bound that is looser than the number it took, and the
/// number is what says how much room is left and what the machine was
/// doing at the time. Both of them also say there when they found the
/// machine too busy for the number to be jiyu's doing rather than the
/// machine's, and leave that part unjudged: the latency measurement its
/// 99th percentile (#113), the idle measurement the processor share
/// (#139). What they still judge on any machine is judged there too, so
/// a failure here is the change and not the load.
const MEASURE: Check = Check {
    name: "measurements",
    args: &[
        "test",
        "--workspace",
        "--release",
        "--",
        "--ignored",
        "--nocapture",
    ],
    needs: None,
};

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("ci") => run("ci", CI),
        Some("measure") => {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
            measure::run(&cargo, &MEASURE)
        }
        Some("measure-compare") => measure::compare(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("mutants") => {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
            if !has_subcommand(&cargo, "mutants") {
                eprintln!("✗ mutants needs `cargo mutants`; install it with:");
                eprintln!("    cargo install --locked cargo-mutants (or: nix develop, which has it)");
                return ExitCode::FAILURE;
            }
            mutants::run(&cargo)
        }
        Some("probe") => probe::probe(),
        Some("prune-worktrees") => prune::run(),
        Some("probe-dev") => probe::dev(&std::env::args().skip(2).collect::<Vec<_>>()),
        _ => {
            eprintln!(
                "usage: cargo xtask <ci | measure | measure-compare | mutants | probe | prune-worktrees>"
            );
            eprintln!();
            eprintln!(
                "  ci         run the checks GitHub Actions runs: format, lint, test, and dependencies"
            );
            eprintln!(
                "  measure    run the measurements behind the requirements' numbers, in a release build, into target/measurements.tsv"
            );
            eprintln!(
                "  measure-compare  print a Markdown table of two measure runs' measurements.tsv, main's first"
            );
            eprintln!(
                "  mutants    run the pull request's mutation testing on what changed against origin/main"
            );
            eprintln!(
                "  probe      check the extension features through `jiyu browser` (asks you to approve)"
            );
            eprintln!("  prune-worktrees  remove the worktrees whose branches have merged into origin/main");
            ExitCode::FAILURE
        }
    }
}

fn run(task: &str, checks: &[Check]) -> ExitCode {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let started = Instant::now();
    for check in checks {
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
    let names: Vec<&str> = checks.iter().map(|c| c.name).collect();
    eprintln!(
        "✓ {task}: {} passed in {:.0?}",
        names.join(", "),
        started.elapsed()
    );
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
