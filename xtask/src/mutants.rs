//! `cargo xtask mutants`: the pull request's mutation testing, run here
//! before pushing (`.github/workflows/mutants.yml`, "Mutants in the
//! diff").

use std::path::Path;
use std::process::{Command, ExitCode};

/// Where the pull request will be merged. Read from the remote's copy, as
/// the job reads `origin/<base>`, so fetch first for an up-to-date answer.
const BASE: &str = "origin/main";

pub(crate) fn run(cargo: &str) -> ExitCode {
    mutate(cargo, &|| Command::new("git"), Path::new("target/xtask-mutants"))
}

fn mutate(cargo: &str, git_command: &dyn Fn() -> Command, out: &Path) -> ExitCode {
    let git = |args: &[&str]| git(git_command, args);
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

    let in_diff = out.join("pr.diff");
    if let Err(err) = std::fs::create_dir_all(out).and_then(|()| std::fs::write(&in_diff, &diff)) {
        eprintln!("✗ mutants: could not write the diff: {err}");
        return ExitCode::FAILURE;
    }
    let (in_diff, output) = (in_diff.to_string_lossy(), out.to_string_lossy());
    let base = [
        "mutants",
        "-p",
        "jiyu-core",
        "--in-diff",
        &in_diff,
        "--output",
        &output,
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

fn git(git_command: &dyn Fn() -> Command, args: &[&str]) -> Option<Vec<u8>> {
    match git_command().args(args).output() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    fn feature_branch(scratch: &Scratch) {
        scratch.repository();
        scratch.commit("main", "crates/jiyu-core/src/lib.rs", "pub fn a() {}\n");
        scratch.git("main", &["push", "-q", "origin", "main"]);
        scratch.git("main", &["checkout", "-q", "-b", "feature"]);
    }

    fn mutate_in(scratch: &Scratch, cargo: &str) -> ExitCode {
        mutate(
            cargo,
            &scratch.git_command(&scratch.path("main")),
            &scratch.path("out"),
        )
    }

    #[test]
    fn the_diff_runs_from_the_fork_to_the_working_tree_and_the_calls_match_the_workflow() {
        let scratch = Scratch::new("mutants-diff");
        feature_branch(&scratch);
        scratch.commit("main", "crates/jiyu-core/src/committed.rs", "committed\n");
        scratch.write("main/crates/jiyu-core/src/lib.rs", "pub fn a() { 1; }\n");
        scratch.git(".", &["clone", "-q", "origin.git", "other"]);
        scratch.commit("other", "crates/jiyu-core/src/later.rs", "later\n");
        scratch.git("other", &["push", "-q", "origin", "main"]);
        scratch.git("main", &["fetch", "-q"]);
        let cargo = scratch.fake_cargo("exit 2");

        assert_eq!(mutate_in(&scratch, &cargo), ExitCode::SUCCESS);

        let diff = std::fs::read_to_string(scratch.path("out/pr.diff")).unwrap();
        assert!(diff.contains("+++ b/crates/jiyu-core/src/committed.rs"), "{diff}");
        assert!(diff.contains("+pub fn a() { 1; }"), "{diff}");
        assert!(!diff.contains("later"), "{diff}");

        let out = scratch.path("out").display().to_string();
        let first = format!("mutants -p jiyu-core --in-diff {out}/pr.diff --output {out}");
        let again = format!("{first} --iterate --test-workspace=true --timeout 120");
        assert_eq!(scratch.cargo_calls(), [first.clone(), again.clone()]);

        let workflow = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/mutants.yml"),
        )
        .unwrap();
        for call in [first, again] {
            let as_the_job_runs_it = call
                .replace(&format!(" --output {out}"), "")
                .replace(&format!("{out}/pr.diff"), "pr.diff");
            assert!(
                workflow.contains(&format!("cargo {as_the_job_runs_it} -j 2")),
                "mutants.yml does not run `cargo {as_the_job_runs_it}`"
            );
        }
        assert!(workflow.contains(r#"git diff "origin/${{ github.base_ref }}..." > pr.diff"#));
        assert_eq!(BASE, "origin/main");
    }

    #[test]
    fn a_diff_outside_jiyu_core_runs_nothing() {
        let scratch = Scratch::new("mutants-elsewhere");
        feature_branch(&scratch);
        scratch.commit("main", "docs/notes.md", "notes\n");
        scratch.write("main/crates/jiyu-core-extra/src/lib.rs", "untracked\n");
        let cargo = scratch.fake_cargo("exit 1");

        assert_eq!(mutate_in(&scratch, &cargo), ExitCode::SUCCESS);
        assert!(scratch.cargo_calls().is_empty());
        assert!(!scratch.path("out").exists());
    }

    #[test]
    fn fails_without_a_base_to_diff_against() {
        let scratch = Scratch::new("mutants-nobase");
        scratch.git(".", &["init", "-q", "main"]);
        scratch.commit("main", "crates/jiyu-core/src/lib.rs", "pub fn a() {}\n");
        let cargo = scratch.fake_cargo("exit 0");

        assert_eq!(mutate_in(&scratch, &cargo), ExitCode::FAILURE);
        assert!(scratch.cargo_calls().is_empty());
    }

    #[test]
    fn exit_statuses_follow_the_job() {
        let scratch = Scratch::new("mutants-exits");
        feature_branch(&scratch);
        scratch.commit("main", "crates/jiyu-core/src/lib.rs", "pub fn a() { 1; }\n");
        let out = scratch.path("out").display().to_string();
        let cases = [
            (0, 0, false, ExitCode::SUCCESS, 1),
            (1, 0, false, ExitCode::FAILURE, 1),
            (4, 0, false, ExitCode::FAILURE, 1),
            (2, 0, false, ExitCode::SUCCESS, 2),
            (2, 3, false, ExitCode::SUCCESS, 2),
            (3, 3, false, ExitCode::SUCCESS, 2),
            (2, 2, true, ExitCode::FAILURE, 2),
            (2, 3, true, ExitCode::FAILURE, 2),
            (3, 0, true, ExitCode::FAILURE, 2),
            (2, 1, false, ExitCode::FAILURE, 2),
            (2, 4, false, ExitCode::FAILURE, 2),
        ];
        for (first, second, missed, expected, calls) in cases {
            scratch.forget_cargo_calls();
            let _ = std::fs::remove_dir_all(scratch.path("out"));
            let missed = if missed {
                format!(
                    "mkdir -p '{out}/mutants.out'; echo 'src/lib.rs:1: replace a with ()' > '{out}/mutants.out/missed.txt';"
                )
            } else {
                String::new()
            };
            let cargo = scratch.fake_cargo(&format!(
                "case \"$*\" in\n  *--iterate*) {missed} exit {second} ;;\n  *) exit {first} ;;\nesac"
            ));
            let case = (first, second, !missed.is_empty());
            assert_eq!(mutate_in(&scratch, &cargo), expected, "{case:?}");
            assert_eq!(scratch.cargo_calls().len(), calls, "{case:?}");
        }
    }

    #[test]
    fn fails_when_cargo_cannot_run() {
        let scratch = Scratch::new("mutants-nocargo");
        feature_branch(&scratch);
        scratch.commit("main", "crates/jiyu-core/src/lib.rs", "pub fn a() { 1; }\n");
        let missing = scratch.path("bin/missing").display().to_string();

        assert_eq!(mutate_in(&scratch, &missing), ExitCode::FAILURE);
    }
}
