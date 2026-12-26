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
#[cfg(test)]
mod scratch;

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
        "--skip",
        "the_fingerprint_is_the_one_security_deletes_by",
        "--skip",
        "concurrent_checks_agree_on_the_bundle",
        "--skip",
        "nothing_the_os_refuses_as_a_tls_root_reaches_the_bundle",
    ],
    needs: None,
};

fn main() -> ExitCode {
    let task = std::env::args().nth(1);
    match task.as_deref() {
        Some("ci") => run(&cargo(), "ci", CI),
        Some("measure") => measure::run(&cargo(), &MEASURE, &measure::output()),
        Some("measure-compare") => measure::compare(&std::env::args().skip(2).collect::<Vec<_>>()),
        Some("mutants") => {
            let cargo = cargo();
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

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn run(cargo: &str, task: &str, checks: &[Check]) -> ExitCode {
    let started = Instant::now();
    for check in checks {
        if let Some(tool) = &check.needs
            && !has_subcommand(cargo, tool.subcommand)
        {
            eprintln!(
                "✗ {} needs `cargo {}`; install it with:",
                check.name, tool.subcommand
            );
            eprintln!("    {}", tool.install);
            return ExitCode::FAILURE;
        }
        eprintln!("==> {}: cargo {}", check.name, check.args.join(" "));
        match Command::new(cargo).args(check.args).status() {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;
    use crate::scratch::Scratch;

    fn jobs(workflow: &str) -> BTreeMap<String, String> {
        let mut jobs = BTreeMap::new();
        let mut current: Option<String> = None;
        let body = workflow.split_once("\njobs:\n").unwrap().1;
        for line in body.lines() {
            let name = line
                .strip_prefix("  ")
                .filter(|rest| !rest.starts_with(' ') && !rest.starts_with('#'))
                .and_then(|rest| rest.strip_suffix(':'));
            if let Some(name) = name {
                current = Some(name.to_owned());
                jobs.insert(name.to_owned(), String::new());
            } else if let Some(job) = &current {
                let text = jobs.get_mut(job).unwrap();
                text.push_str(line.trim());
                text.push('\n');
            }
        }
        jobs
    }

    fn ci_workflow() -> BTreeMap<String, String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/ci.yml");
        jobs(&std::fs::read_to_string(path).unwrap())
    }

    fn running(jobs: &BTreeMap<String, String>, step: &str) -> Vec<String> {
        jobs.iter()
            .filter(|(_, text)| text.lines().any(|line| line == format!("- run: {step}")))
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[test]
    fn ci_runs_the_checks_the_workflow_expects() {
        let checks: Vec<(&str, String)> = CI.iter().map(|c| (c.name, c.args.join(" "))).collect();
        assert_eq!(
            checks,
            [
                ("format", "fmt --all --check".to_owned()),
                (
                    "lint",
                    "clippy --workspace --all-targets -- -D warnings".to_owned()
                ),
                ("test", "test --workspace".to_owned()),
                ("dependencies", "deny --log-level error check".to_owned()),
            ]
        );
        let tools: Vec<_> = CI
            .iter()
            .filter_map(|c| c.needs.as_ref().map(|t| (c.name, t.subcommand)))
            .collect();
        assert_eq!(tools, [("dependencies", "deny")]);

        let jobs = ci_workflow();
        let ci = running(&jobs, "cargo xtask ci");
        assert_eq!(ci, ["check", "check-macos"]);
        for job in &ci {
            let text = &jobs[job];
            assert!(
                text.contains("tool: cargo-deny\n"),
                "{job} does not install cargo-deny"
            );
            assert!(
                text.contains("rustflags: \"\"\n"),
                "{job} lets RUSTFLAGS turn warnings into errors"
            );
        }
    }

    #[test]
    fn the_daily_deny_run_checks_the_dependencies_as_ci_does() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/deny.yml");
        let workflow = std::fs::read_to_string(&path).unwrap();
        assert!(workflow.contains("\n  schedule:\n"), "deny.yml has no schedule");
        assert!(workflow.contains("\n  workflow_dispatch:\n"));
        assert!(workflow.contains("\npermissions: {}\n"));

        let dependencies = CI.iter().find(|c| c.name == "dependencies").unwrap();
        let jobs = jobs(&workflow);
        let step = format!("cargo {}", dependencies.args.join(" "));
        assert_eq!(running(&jobs, &step), ["deny"]);
        let text = &jobs["deny"];
        assert!(
            text.contains("tool: cargo-deny\n"),
            "deny does not install cargo-deny"
        );
        assert!(text.contains("permissions:\ncontents: read\n"));
        assert!(!workflow.contains(": write"));
    }

    #[test]
    fn measure_runs_the_ignored_measurements_in_a_release_build_in_a_job_of_its_own() {
        assert_eq!(MEASURE.name, "measurements");
        assert!(
            MEASURE
                .args
                .join(" ")
                .starts_with("test --workspace --release -- --ignored --nocapture --skip ")
        );
        assert!(MEASURE.needs.is_none());

        let jobs = ci_workflow();
        assert_eq!(running(&jobs, "cargo xtask measure"), ["measure"]);
        assert!(
            running(&jobs, "cargo xtask ci")
                .iter()
                .all(|job| job != "measure")
        );
        assert!(jobs["measure"].contains("rustflags: \"\"\n"));
    }

    #[test]
    fn measure_skips_every_test_ignored_for_reading_the_keychains_and_nothing_else() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/jiyu-platform/src/trust.rs");
        let trust = std::fs::read_to_string(path).unwrap();
        let keychain_tests: Vec<&str> = trust
            .split("#[ignore = \"reads this machine's keychains\"]")
            .skip(1)
            .filter_map(|after| after.split("fn ").nth(1)?.split('(').next())
            .collect();
        let skipped: Vec<&str> = MEASURE
            .args
            .windows(2)
            .filter(|pair| pair[0] == "--skip")
            .map(|pair| pair[1])
            .collect();
        assert_eq!(keychain_tests.len(), 3, "{keychain_tests:?}");
        assert_eq!(skipped, keychain_tests);
    }

    fn fake(scratch: &Scratch, failing: &str) -> String {
        scratch.fake_cargo(&format!(
            "case \"$*\" in\n  \"{failing}\") exit 1 ;;\nesac\nexit 0"
        ))
    }

    #[test]
    fn ci_passes_when_every_check_passes_and_runs_them_in_order() {
        let scratch = Scratch::new("ci-pass");
        let cargo = fake(&scratch, "nothing");
        assert_eq!(run(&cargo, "ci", CI), ExitCode::SUCCESS);
        assert_eq!(
            scratch.cargo_calls(),
            [
                "fmt --all --check",
                "clippy --workspace --all-targets -- -D warnings",
                "test --workspace",
                "deny --version",
                "deny --log-level error check",
            ]
        );
    }

    #[test]
    fn ci_fails_at_the_first_failing_check_and_runs_none_after_it() {
        let scratch = Scratch::new("ci-fail");
        let cargo = fake(&scratch, "clippy --workspace --all-targets -- -D warnings");
        assert_eq!(run(&cargo, "ci", CI), ExitCode::FAILURE);
        assert_eq!(
            scratch.cargo_calls(),
            [
                "fmt --all --check",
                "clippy --workspace --all-targets -- -D warnings"
            ]
        );

        let scratch = Scratch::new("ci-fail-last");
        let cargo = fake(&scratch, "deny --log-level error check");
        assert_eq!(run(&cargo, "ci", CI), ExitCode::FAILURE);
    }

    #[test]
    fn ci_fails_without_running_a_check_whose_tool_is_missing() {
        let scratch = Scratch::new("ci-nodeny");
        let cargo = fake(&scratch, "deny --version");
        assert_eq!(run(&cargo, "ci", CI), ExitCode::FAILURE);
        let calls = scratch.cargo_calls();
        assert_eq!(calls.last().map(String::as_str), Some("deny --version"));
        assert!(!calls.iter().any(|c| c == "deny --log-level error check"));
        assert!(!has_subcommand(&cargo, "deny"));
        assert!(has_subcommand(&cargo, "mutants"));
    }

    #[test]
    fn the_measure_job_compares_with_main_even_when_listing_main_s_runs_fails() {
        let jobs = ci_workflow();
        let listing: Vec<&str> = jobs["measure"]
            .lines()
            .filter(|line| line.contains("gh run list"))
            .collect();
        let [line] = listing[..] else {
            panic!("{listing:?}");
        };
        assert!(line.starts_with("runs=$(gh run list "), "{line}");
        assert!(line.ends_with(") || runs=\"\""), "{line}");
    }

    #[test]
    fn fails_when_cargo_cannot_run() {
        let scratch = Scratch::new("ci-nocargo");
        let missing = scratch.path("bin/missing").display().to_string();
        let out = scratch.path("measurements.tsv");
        assert_eq!(measure::run(&missing, &MEASURE, &out), ExitCode::FAILURE);
        assert!(!has_subcommand(&missing, "mutants"));
    }

    #[test]
    fn measure_passes_or_fails_with_its_one_check() {
        let scratch = Scratch::new("measure");
        let cargo = fake(&scratch, "nothing");
        let out = scratch.path("measurements.tsv");
        assert_eq!(measure::run(&cargo, &MEASURE, &out), ExitCode::SUCCESS);
        assert!(out.exists());
        let cargo = fake(&scratch, &MEASURE.args.join(" "));
        assert_eq!(measure::run(&cargo, &MEASURE, &out), ExitCode::FAILURE);
    }
}
