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

const BASE: &str = "origin/main";

struct Worktree {
    path: PathBuf,
    branch: Option<String>,
    locked: bool,
}

pub(crate) fn run() -> ExitCode {
    let Some(listing) = git(&["worktree", "list", "--porcelain"]) else {
        return ExitCode::FAILURE;
    };
    let here = git(&["rev-parse", "--show-toplevel"])
        .map(|top| PathBuf::from(top.trim()))
        .unwrap_or_default();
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
        match merged(branch) {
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
fn merged(branch: &str) -> Option<bool> {
    let ancestor = Command::new("git")
        .args(["merge-base", "--is-ancestor", branch, BASE])
        .status()
        .ok()?;
    if ancestor.success() {
        return Some(true);
    }
    let out = Command::new("gh")
        .args([
            "pr", "list", "--state", "merged", "--head", branch, "--json", "number", "--jq", "length",
        ])
        .output();
    match out {
        Ok(out) if out.status.success() => Some(String::from_utf8_lossy(&out.stdout).trim() != "0"),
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

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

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
}
