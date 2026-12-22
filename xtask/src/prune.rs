//! `cargo xtask prune-worktrees`: removes the worktrees whose branches have
//! been merged (#307).
//!
//! An agent's worktree outlives its pull request: Claude Code removes one
//! only when it is left unchanged, and each keeps its own `target/`, which
//! runs to gigabytes. Merged is read two ways, because most branches here
//! are squash-merged, which leaves the branch's own commits out of main:
//! the branch is an ancestor of `origin/main`, or GitHub has a merged pull
//! request from it.
//!
//! What is not certain is left alone: a locked worktree, one with changes
//! or untracked files (`git worktree remove` without `--force` refuses
//! those itself), one on a detached HEAD, and the checkout this runs from.

use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BASE: &str = "origin/main";
const FRESH_FOR: Duration = Duration::from_hours(24);

struct Worktree {
    path: PathBuf,
    branch: Option<String>,
    locked: bool,
}

pub(crate) fn run() -> ExitCode {
    prune(&|| Command::new("git"), &merged_heads_on_github)
}

fn prune(git_command: &dyn Fn() -> Command, github: &dyn Fn(&str) -> Option<Vec<String>>) -> ExitCode {
    let git = |args: &[&str]| git(git_command, args);
    let Some(listing) = git(&["worktree", "list", "--porcelain"]) else {
        return ExitCode::FAILURE;
    };
    let here = git(&["rev-parse", "--show-toplevel"]).map_or_default(|top| PathBuf::from(top.trim()));
    let mut removed = 0;
    let mut failed = false;
    // The first entry is the main checkout, which is never removed.
    for worktree in parse(&listing).into_iter().skip(1) {
        let shown = worktree.path.display();
        if worktree.locked {
            eprintln!("- {shown}: locked, left alone");
            continue;
        }
        if worktree.path == here {
            eprintln!("- {shown}: this command runs from it, left alone");
            continue;
        }
        let Some(branch) = &worktree.branch else {
            eprintln!("- {shown}: on a detached HEAD, left alone");
            continue;
        };
        if just_created(git_command, branch) {
            eprintln!("- {shown}: {branch} was created within a day and has no commits yet, left alone");
            continue;
        }
        match merged(git_command, github, branch) {
            Some(true) => {}
            Some(false) => {
                eprintln!("- {shown}: {branch} is not merged, left alone");
                continue;
            }
            None => {
                failed = true;
                continue;
            }
        }
        let path = worktree.path.to_string_lossy();
        if git(&["worktree", "remove", &path]).is_none() {
            eprintln!("- {shown}: has changes or untracked files, left alone");
            continue;
        }
        if git(&["branch", "-D", branch]).is_none() {
            failed = true;
        }
        eprintln!("✓ removed {shown} and its branch {branch}");
        removed += 1;
    }
    eprintln!("{removed} worktree(s) removed");
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn parse(listing: &str) -> Vec<Worktree> {
    listing
        .split("\n\n")
        .filter_map(|entry| {
            let mut path = None;
            let mut branch = None;
            let mut locked = false;
            for line in entry.lines() {
                if let Some(rest) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(rest));
                } else if let Some(rest) = line.strip_prefix("branch ") {
                    branch = Some(rest.trim_start_matches("refs/heads/").to_owned());
                } else if line == "locked" || line.starts_with("locked ") {
                    locked = true;
                }
            }
            Some(Worktree {
                path: path?,
                branch,
                locked,
            })
        })
        .collect()
}

/// `None` when it could not be told, which leaves the worktree alone.
fn merged(
    git_command: &dyn Fn() -> Command,
    github: &dyn Fn(&str) -> Option<Vec<String>>,
    branch: &str,
) -> Option<bool> {
    let ancestor_of = |commit: &str| {
        git_command()
            .args(["merge-base", "--is-ancestor", branch, commit])
            .status()
    };
    if ancestor_of(BASE).ok()?.success() {
        return Some(true);
    }
    let heads = github(branch)?;
    Some(
        heads
            .iter()
            .any(|head| ancestor_of(head).is_ok_and(|status| status.success())),
    )
}

fn just_created(git_command: &dyn Fn() -> Command, branch: &str) -> bool {
    let reference = format!("refs/heads/{branch}");
    let Some(log) = git(
        git_command,
        &["reflog", "show", "--date=unix", "--format=%gd", &reference],
    ) else {
        return false;
    };
    let mut entries = log.lines();
    let (Some(only), None) = (entries.next(), entries.next()) else {
        return false;
    };
    let created = only
        .rsplit_once("@{")
        .and_then(|(_, rest)| rest.strip_suffix('}'))
        .and_then(|seconds| seconds.parse::<u64>().ok());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    created.is_some_and(|created| now.saturating_sub(created) < FRESH_FOR.as_secs())
}

fn merged_heads_on_github(branch: &str) -> Option<Vec<String>> {
    let out = Command::new("gh")
        .args([
            "pr",
            "list",
            "--state",
            "merged",
            "--head",
            branch,
            "--json",
            "headRefOid",
            "--jq",
            ".[].headRefOid",
        ])
        .output();
    match out {
        Ok(out) if out.status.success() => Some(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
        ),
        Ok(out) => {
            eprintln!(
                "✗ could not ask GitHub about {branch}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            None
        }
        Err(err) => {
            eprintln!("✗ gh could not run: {err}");
            None
        }
    }
}

fn git(git_command: &dyn Fn() -> Command, args: &[&str]) -> Option<String> {
    let out = git_command().args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::scratch::Scratch;

    #[test]
    fn reads_branches_locks_and_detached_heads_from_the_listing() {
        let listing = "worktree /src/jiyu\nHEAD 1\nbranch refs/heads/main\n\n\
                       worktree /src/jiyu/.claude/worktrees/a\nHEAD 2\nbranch refs/heads/305-trim\n\n\
                       worktree /tmp/b\nHEAD 3\ndetached\n\n\
                       worktree /tmp/c\nHEAD 4\nbranch refs/heads/x\nlocked reason here\n";
        let parsed = parse(listing);
        let seen: Vec<_> = parsed
            .iter()
            .map(|w| (w.path.as_path(), w.branch.as_deref(), w.locked))
            .collect();
        assert_eq!(
            seen,
            [
                (Path::new("/src/jiyu"), Some("main"), false),
                (
                    Path::new("/src/jiyu/.claude/worktrees/a"),
                    Some("305-trim"),
                    false
                ),
                (Path::new("/tmp/b"), None, false),
                (Path::new("/tmp/c"), Some("x"), true),
            ]
        );
    }

    fn worktree(scratch: &Scratch, name: &str) {
        scratch.git(
            "main",
            &["worktree", "add", "-q", "-b", name, &format!("../wt/{name}")],
        );
    }

    fn remains(scratch: &Scratch, name: &str) -> (bool, bool) {
        let worktree = scratch.path(&format!("wt/{name}")).exists();
        let branch = !scratch.git("main", &["branch", "--list", name]).is_empty();
        (worktree, branch)
    }

    #[test]
    fn removes_only_the_merged_clean_worktrees() {
        let scratch = Scratch::new("prune");
        scratch.repository();
        let mut heads = std::collections::HashMap::new();
        for name in [
            "merged",
            "squashed",
            "moved-on",
            "reused",
            "unmerged",
            "dirty",
            "untracked",
            "locked",
            "unknown",
        ] {
            worktree(&scratch, name);
            let head = scratch.commit(&format!("wt/{name}"), &format!("{name}.txt"), name);
            heads.insert(name, head);
        }
        for name in ["merged", "dirty", "untracked", "locked"] {
            scratch.git("main", &["merge", "-q", "--no-ff", "-m", name, name]);
        }
        for name in ["squashed", "moved-on"] {
            scratch.git("main", &["merge", "-q", "--squash", name]);
            scratch.git("main", &["commit", "-q", "-m", name]);
        }
        scratch.git("main", &["push", "-q", "origin", "main"]);
        scratch.git("main", &["worktree", "add", "-q", "--detach", "../wt/detached"]);
        worktree(&scratch, "fresh");
        let stale = scratch.git_command(&scratch.path("main"))()
            .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
            .args(["worktree", "add", "-q", "-b", "stale", "../wt/stale"])
            .status()
            .unwrap();
        assert!(stale.success());

        scratch.write("wt/merged/target/debug/big", "build output");
        scratch.commit("wt/moved-on", "later.txt", "committed after the merge");
        scratch.write("wt/dirty/dirty.txt", "edited after the merge");
        scratch.write("wt/untracked/notes.txt", "not added");
        scratch.git("main", &["worktree", "lock", "../wt/locked"]);

        let asked = std::cell::RefCell::new(Vec::new());
        let github = |branch: &str| {
            asked.borrow_mut().push(branch.to_owned());
            match branch {
                "squashed" | "moved-on" => Some(vec![heads[branch].clone()]),
                "reused" => Some(vec!["1".repeat(40)]),
                "unknown" => None,
                _ => Some(Vec::new()),
            }
        };
        let code = prune(&scratch.git_command(&scratch.path("main")), &github);

        assert_eq!(code, ExitCode::FAILURE, "GitHub could not be asked about one");
        assert_eq!(remains(&scratch, "merged"), (false, false));
        assert_eq!(remains(&scratch, "squashed"), (false, false));
        assert_eq!(remains(&scratch, "stale"), (false, false));
        for kept in [
            "moved-on",
            "reused",
            "fresh",
            "unmerged",
            "dirty",
            "untracked",
            "locked",
            "unknown",
        ] {
            assert_eq!(remains(&scratch, kept), (true, true), "{kept}");
        }
        assert!(scratch.path("wt/detached").exists());
        assert!(scratch.path("wt/moved-on/later.txt").exists());
        assert_eq!(
            std::fs::read_to_string(scratch.path("wt/dirty/dirty.txt")).unwrap(),
            "edited after the merge"
        );
        assert!(scratch.path("wt/untracked/notes.txt").exists());
        assert_eq!(
            *asked.borrow(),
            ["moved-on", "reused", "squashed", "unknown", "unmerged"]
        );
    }

    #[test]
    fn succeeds_when_everything_was_told_and_leaves_the_checkout_it_runs_from() {
        let scratch = Scratch::new("prune-here");
        scratch.repository();
        for name in ["here", "elsewhere"] {
            worktree(&scratch, name);
            scratch.commit(&format!("wt/{name}"), &format!("{name}.txt"), name);
            scratch.git("main", &["merge", "-q", "--no-ff", "-m", name, name]);
        }
        scratch.git("main", &["push", "-q", "origin", "main"]);

        let code = prune(&scratch.git_command(&scratch.path("wt/here")), &|_| {
            Some(Vec::new())
        });

        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(remains(&scratch, "here"), (true, true));
        assert_eq!(remains(&scratch, "elsewhere"), (false, false));
        assert!(scratch.path("main").exists());
    }

    #[test]
    fn fails_and_removes_nothing_outside_a_repository() {
        let scratch = Scratch::new("prune-none");
        let code = prune(&scratch.git_command(&scratch.root), &|_| Some(Vec::new()));
        assert_eq!(code, ExitCode::FAILURE);
    }
}
