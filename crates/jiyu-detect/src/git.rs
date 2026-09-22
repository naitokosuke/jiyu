//! Reading where a dev server runs from its working directory: the worktree,
//! the branch, and the repository name (ADR 0017).

use std::fs;
use std::path::{Path, PathBuf};

use jiyu_core::name::{Origin, repo_name_from_remote};
pub use jiyu_core::server::Placement;

/// Reads the placement of a process running in `cwd`.
///
/// A directory outside any Git worktree (including a bare repository) gets
/// a plain placement.
pub fn place(cwd: &Path) -> Placement {
    let dir = canonical(cwd);
    match worktree_of(&dir) {
        Some(found) => {
            let subdir = (dir != found.root).then(|| file_name(&dir));
            Placement {
                origin: Origin::Git {
                    repo: found.repo,
                    branch: found.branch.clone(),
                    worktree_dir: file_name(&found.root),
                    subdir,
                },
                worktree: Some(found.root),
                branch: found.branch,
                dir,
            }
        }
        None => Placement {
            origin: Origin::Plain { dir: file_name(&dir) },
            worktree: None,
            branch: None,
            dir,
        },
    }
}

struct Found {
    root: PathBuf,
    repo: String,
    branch: Option<String>,
}

fn worktree_of(dir: &Path) -> Option<Found> {
    let root = worktree_root(dir)?;
    let common = common_git_dir(&root)?;
    let repo_name = origin_url(&common)
        .as_deref()
        .and_then(repo_name_from_remote)
        .unwrap_or_else(|| main_worktree_name(&canonical(&common)));
    Some(Found {
        repo: repo_name,
        branch: checked_out_branch(&root),
        root,
    })
}

/// The worktree `dir` belongs to: the nearest directory at or above it that
/// holds a `.git` directory or file.
///
/// A bare repository has no worktree, and the directories inside it hold no
/// `.git` of their own, so a process running there gets a plain placement.
fn worktree_root(dir: &Path) -> Option<PathBuf> {
    let mut at = Some(dir);
    while let Some(dir) = at {
        if fs::symlink_metadata(dir.join(".git")).is_ok() {
            return Some(canonical(dir));
        }
        at = dir.parent();
    }
    None
}

/// The branch checked out in `worktree`, or `None` for a detached HEAD.
fn checked_out_branch(worktree: &Path) -> Option<String> {
    match checked_out(worktree) {
        CheckedOut::Branch(branch) => Some(branch),
        CheckedOut::Detached | CheckedOut::Unknown => None,
    }
}

/// What a worktree has checked out, as [`checked_out`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedOut {
    Branch(String),
    /// A commit rather than a branch, which is also how a `HEAD` pointing
    /// anywhere but at a local branch reads: there is no branch name either
    /// way.
    Detached,
    /// The worktree is gone, or its `HEAD` could not be read.
    Unknown,
}

/// What `worktree` has checked out right now.
///
/// `HEAD` holds `ref: refs/heads/<branch>` while a branch is checked out,
/// and the commit's hash while it is not.
///
/// The placement of a running dev server is read once, when it is found, and
/// names its URL from then on. This is the other question: what the worktree
/// has checked out at the moment someone asks, which `jiyu ls` compares with
/// the branch in the URL (requirements: URL の割り当て). The user switches
/// branches whenever they like and nothing tells jiyu, so the answer holds
/// only for the instant it was read.
pub fn checked_out(worktree: &Path) -> CheckedOut {
    let Some(git_dir) = git_dir(worktree) else {
        return CheckedOut::Unknown;
    };
    let Ok(head) = fs::read_to_string(git_dir.join("HEAD")) else {
        return CheckedOut::Unknown;
    };
    let branch = head
        .trim()
        .strip_prefix("ref:")
        .map(str::trim)
        .and_then(|reference| reference.strip_prefix("refs/heads/"));
    match branch {
        Some(branch) => CheckedOut::Branch(branch.to_owned()),
        None => CheckedOut::Detached,
    }
}

/// The fetch URL of the `origin` remote, read from the repository's config.
///
/// The config is read as the plain INI it almost always is. A repository
/// that keeps the remote somewhere else — behind an `include` directive, or
/// in a conditional include — reads as having no remote, and the repository
/// is named after its directory instead.
fn origin_url(common: &Path) -> Option<String> {
    let config = fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_origin = matches!(
                section.trim(),
                "remote \"origin\"" | "remote 'origin'" | "remote.origin"
            );
            continue;
        }
        if in_origin
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "url"
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

/// The Git directory of `worktree` itself: `.git` in the main worktree, and
/// the directory the `.git` file points at in a linked one.
fn git_dir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let pointer = fs::read_to_string(&dot_git).ok()?;
    let path = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim()).to_owned();
    // The pointer may be relative to the worktree, as `git worktree` writes
    // it when the worktree sits beside the repository.
    Some(if path.is_absolute() {
        path
    } else {
        worktree.join(path)
    })
}

/// Name of the main worktree's directory, from the common Git directory
/// (`/src/shop/.git` gives `shop`). Linked worktrees share it, so they all
/// get the same repository name even when placed elsewhere.
fn main_worktree_name(common_dir: &Path) -> String {
    if common_dir.file_name().is_some_and(|name| name == ".git")
        && let Some(parent) = common_dir.parent()
    {
        return file_name(parent);
    }
    let name = file_name(common_dir);
    name.strip_suffix(".git").map(str::to_owned).unwrap_or(name)
}

/// Whether the worktree, branch, or directory a name was assigned to has
/// been deleted, so the name can be reclaimed.
///
/// This only looks at directories and ref files and does not open the
/// repository, because it runs for every kept name. It answers `true` only
/// when the deletion is certain; anything it cannot read counts as present.
pub fn is_gone(worktree: Option<&Path>, branch: Option<&str>, dir: &Path) -> bool {
    if !dir.exists() {
        return true;
    }
    let Some(worktree) = worktree else { return false };
    if !worktree.exists() {
        return true;
    }
    match (branch, common_git_dir(worktree)) {
        (Some(branch), Some(common)) => branch_is_gone(&common, branch),
        _ => false,
    }
}

/// The Git directory holding refs shared by all worktrees.
fn common_git_dir(worktree: &Path) -> Option<PathBuf> {
    let git_dir = git_dir(worktree)?;
    // A linked worktree's own directory holds a `commondir` file pointing
    // back at the shared one, which is where the refs live.
    let Ok(common) = fs::read_to_string(git_dir.join("commondir")) else {
        return Some(git_dir);
    };
    Some(git_dir.join(common.trim()))
}

fn branch_is_gone(common: &Path, branch: &str) -> bool {
    let reference = format!("refs/heads/{branch}");
    if common.join(&reference).is_file() {
        return false;
    }
    // Repositories using the reftable format keep no loose refs; without
    // reading the table we cannot tell.
    if common.join("reftable").exists() {
        return false;
    }
    match fs::read_to_string(common.join("packed-refs")) {
        Ok(packed) => !packed
            .lines()
            .any(|line| line.split_once(' ').is_some_and(|(_, name)| name == reference)),
        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "root".to_owned(), |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A repository at `<tmp>/shop` with one commit.
    fn repo(tmp: &Path) -> PathBuf {
        let root = tmp.join("shop");
        fs::create_dir_all(root.join("apps/api")).unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join("README"), "x").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        canonical(&root)
    }

    fn host(placement: &Placement) -> String {
        placement.origin.base_name().host("localhost")
    }

    #[test]
    fn repository_root_without_a_remote_uses_the_directory_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let placement = place(&root);
        assert_eq!(host(&placement), "main.shop.localhost");
        assert_eq!(placement.worktree.as_deref(), Some(root.as_path()));
        assert_eq!(placement.branch.as_deref(), Some("main"));
    }

    #[test]
    fn origin_remote_names_the_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        git(
            &root,
            &["remote", "add", "origin", "git@github.com:acme/storefront.git"],
        );
        assert_eq!(host(&place(&root)), "main.storefront.localhost");
    }

    #[test]
    fn subdirectory_gets_its_own_label() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let placement = place(&root.join("apps/api"));
        assert_eq!(host(&placement), "api.main.shop.localhost");
        assert_eq!(placement.worktree.as_deref(), Some(root.as_path()));
    }

    #[test]
    fn linked_worktree_anywhere_keeps_the_repository_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let elsewhere = tmp.path().join("agents/task-17");
        fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix/cart",
                elsewhere.to_str().unwrap(),
            ],
        );

        let placement = place(&elsewhere);
        assert_eq!(host(&placement), "fix-cart.shop.localhost");
        assert_eq!(placement.branch.as_deref(), Some("fix/cart"));
    }

    #[test]
    fn detached_head_uses_the_worktree_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        git(&root, &["checkout", "-q", "--detach"]);
        let placement = place(&root);
        assert_eq!(placement.branch, None);
        assert_eq!(host(&placement), "shop.shop.localhost");
    }

    /// Git writes the remote in a section header with the name quoted, and
    /// people write the file by hand too.
    #[test]
    fn the_origin_url_is_found_among_other_sections_and_remotes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        git(
            &root,
            &["remote", "add", "upstream", "https://example.com/them/up.git"],
        );
        git(
            &root,
            &["remote", "add", "origin", "https://example.com/acme/shop-web.git"],
        );
        git(&root, &["config", "branch.main.remote", "origin"]);
        assert_eq!(host(&place(&root)), "main.shop-web.localhost");
    }

    /// A worktree inside the repository, which `git worktree` points at with
    /// a relative path.
    #[test]
    fn a_worktree_beside_the_repository_is_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let inside = root.join("wt/fix");
        git(
            &root,
            &["worktree", "add", "-q", "-b", "fix", inside.to_str().unwrap()],
        );
        let placement = place(&canonical(&inside));
        assert_eq!(host(&placement), "fix.shop.localhost");
        assert_eq!(placement.branch.as_deref(), Some("fix"));
    }

    /// A bare repository has no worktree; a server started inside one is
    /// named after its directory, as it was with gix.
    #[test]
    fn inside_a_bare_repository_there_is_no_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("shop.git");
        fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        let placement = place(&canonical(&bare));
        assert_eq!(placement.worktree, None);
        assert_eq!(host(&placement), "shop-git.localhost");
    }

    #[test]
    fn directory_outside_git_is_plain() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("scratch-site");
        fs::create_dir(&dir).unwrap();
        let placement = place(&dir);
        assert_eq!(placement.worktree, None);
        assert_eq!(host(&placement), "scratch-site.localhost");
    }

    #[test]
    fn deletions_are_detected_for_directories_worktrees_and_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let linked = tmp.path().join("shop-fix");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "fix/cart",
                linked.to_str().unwrap(),
            ],
        );
        let linked = canonical(&linked);

        assert!(!is_gone(Some(&root), Some("main"), &root.join("apps/api")));
        assert!(!is_gone(Some(&linked), Some("fix/cart"), &linked));
        assert!(is_gone(Some(&root), Some("main"), &root.join("apps/gone")));

        // A branch that only exists in packed-refs is still present.
        git(&root, &["branch", "-q", "old"]);
        git(&root, &["pack-refs", "--all"]);
        assert!(!is_gone(Some(&root), Some("old"), &root));

        git(&root, &["branch", "-q", "-D", "old"]);
        assert!(is_gone(Some(&root), Some("old"), &root));

        git(&root, &["worktree", "remove", linked.to_str().unwrap()]);
        assert!(is_gone(Some(&linked), Some("fix/cart"), &linked));
    }

    /// The branch a running server was named for can stop being the branch
    /// checked out, and only a fresh read of `HEAD` says so (#95).
    #[test]
    fn the_checked_out_branch_is_read_again_every_time() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        assert_eq!(checked_out(&root), CheckedOut::Branch("main".into()));

        git(&root, &["checkout", "-q", "-b", "fix/cart"]);
        assert_eq!(checked_out(&root), CheckedOut::Branch("fix/cart".into()));

        git(&root, &["checkout", "-q", "--detach"]);
        assert_eq!(checked_out(&root), CheckedOut::Detached);

        assert_eq!(checked_out(&tmp.path().join("gone")), CheckedOut::Unknown);
    }

    #[test]
    fn plain_directories_are_gone_only_when_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_gone(None, None, tmp.path()));
        assert!(is_gone(None, None, &tmp.path().join("missing")));
    }
}
