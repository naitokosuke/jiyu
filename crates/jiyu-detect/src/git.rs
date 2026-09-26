//! Reading where a dev server runs from its working directory: the worktree,
//! the branch, and the repository name (ADR 0017).

use std::fs;
use std::path::{Path, PathBuf};

use jiyu_core::name::{Origin, repo_name_from_remote};
use jiyu_core::registry::Presence;
pub use jiyu_core::server::Placement;
use jiyu_core::table::{Entry, Key};

/// Reads the placement of a process running in `cwd`.
///
/// A directory outside any Git worktree (including a bare repository) gets
/// a plain placement.
pub fn place(cwd: &Path) -> Placement {
    let dir = canonical(cwd);
    let device = device_of(&dir);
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
                device,
            }
        }
        None => Placement {
            origin: Origin::Plain { dir: file_name(&dir) },
            worktree: None,
            branch: None,
            dir,
            device,
        },
    }
}

/// The file system `path` is on, as the kernel numbers devices; `None`
/// where `path` cannot be read.
fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|metadata| metadata.dev())
}

/// The file system the nearest ancestor of `path` that does exist is on.
fn device_under(path: &Path) -> Option<u64> {
    path.ancestors().skip(1).find_map(device_of)
}

/// Directory names that say how files are served rather than which project
/// they belong to. A server named after one of these says nothing about
/// which application it is, and a monorepo holding two of them gets
/// `public`, `public-2` (#147).
///
/// The list is short on purpose: a name here only starts the question, and
/// [`skip_serving_dir`] answers it with where the command was run.
const SERVING_DIRS: &[&str] = &["public", "dist", "build", "www"];

/// Whether the directory this placement is named after is one a framework
/// may have chosen, so that [`skip_serving_dir`] is worth the system call
/// that reads another process's directory. Every other server is named by
/// its own working directory, as it always was.
pub fn in_serving_dir(place: &Placement) -> bool {
    place.worktree.as_deref() != Some(place.dir.as_path())
        && SERVING_DIRS.contains(&file_name(&place.dir).as_str())
}

/// Names the server after `command_dir`, where the user ran the command
/// that started it, when a framework put the process that listens in a
/// serving directory below it (#147).
///
/// `php artisan serve` runs in the project and starts the PHP built-in
/// server as a child with its working directory set to `public_path()`, so
/// the directory ADR 0017 names the server after is one the user never
/// chose and never sees: every Laravel application, in every repository, is
/// `public.<branch>.<repo>`.
///
/// Both halves of the rule are needed. The directory being below the one
/// the command was run in is what says the framework chose it rather than
/// the user — but on its own it would take the name away from every server
/// a monorepo's single command starts in a package of its own, which is the
/// case ADR 0017 exists for (`playground/node` starts seven from one
/// `vp run dev`). The name being one that describes serving is what says
/// there is nothing to lose by climbing — but on its own it would rename
/// `apps/www`, which is a package like any other, and whose server is
/// started there.
pub fn skip_serving_dir(place: &mut Placement, command_dir: &Path) {
    let command_dir = canonical(command_dir);
    // Only a directory below the one the command runs in can have been
    // chosen by anything but the user.
    if !place.dir.starts_with(&command_dir) {
        return;
    }
    // Where the climb ends: the directory the command runs in, and the
    // worktree root in any case, because above the root the repository —
    // and so the name — is another one's.
    let mut dir = place.dir.as_path();
    let top = |dir: &Path| dir == command_dir || Some(dir) == place.worktree.as_deref();
    while !top(dir) && SERVING_DIRS.contains(&file_name(dir).as_str()) {
        let Some(parent) = dir.parent() else { break };
        dir = parent;
    }
    // The climb counts only when it went all the way. A directory on the
    // way up that names no serving is one the user could have started the
    // server in, and the server belongs to it: `apps/www` under a monorepo
    // whose one command runs at the root stops at `apps`, and keeps `www`.
    if dir == place.dir || !top(dir) {
        return;
    }
    let dir = dir.to_owned();
    // The worktree, the branch and the repository are the same all the way
    // up to the root; only which directory inside it names the server
    // changes.
    match &mut place.origin {
        Origin::Git { subdir, .. } => {
            *subdir = (Some(dir.as_path()) != place.worktree.as_deref()).then(|| file_name(&dir));
        }
        Origin::Plain { dir: name } => *name = file_name(&dir),
    }
    place.dir = dir;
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
    presence_of(worktree, branch, dir, None) == Presence::Gone
}

/// Whether the place a row of the assignment table was assigned to is
/// still there, out of reach, or gone (ADR 0017).
///
/// Two things ask it, and they ask the same function so that they cannot
/// disagree: the sweep, which reclaims the names of places that are gone,
/// every five minutes (`jiyu::daemon::records`); and the choosing of a
/// name, for the one row that would otherwise make this name a suffixed
/// one, so that a worktree that moved carries its URLs with it instead of
/// earning a `-2` against the rows it left behind
/// (`jiyu_core::registry::Registry::asking`).
///
/// A directory that is not there was either deleted or unmounted with the
/// file system it was on. The row remembers which file system that was
/// (`Entry::device`); the nearest ancestor that does exist says which one
/// is there now, and a different number means the mount is what went. An
/// unplugged external drive, a network volume that dropped and a
/// container's bind mount that is not there right now all read as out of
/// reach, and their rows are left alone until they come back.
pub fn presence(key: &Key, entry: &Entry) -> Presence {
    let place = &key.place;
    presence_of(
        place.worktree.as_deref(),
        place.branch.as_deref(),
        &place.dir,
        entry.device,
    )
}

fn presence_of(worktree: Option<&Path>, branch: Option<&str>, dir: &Path, device: Option<u64>) -> Presence {
    if !dir.exists() {
        return missing(device, device_under(dir));
    }
    let Some(worktree) = worktree else {
        return Presence::Present;
    };
    if !worktree.exists() {
        return missing(device, device_under(worktree));
    }
    match (branch, common_git_dir(worktree)) {
        (Some(branch), Some(common)) if branch_is_gone(&common, branch) => Presence::Gone,
        _ => Presence::Present,
    }
}

/// What a directory that is not there is: deleted, or on a file system
/// that is not mounted. `recorded` is the file system it was on when the
/// name was assigned, and `now` the one its nearest existing ancestor is
/// on. Without either, deleted, which is what a row from before the file
/// system was recorded has always been taken to mean.
pub fn missing(recorded: Option<u64>, now: Option<u64>) -> Presence {
    match (recorded, now) {
        (Some(recorded), Some(now)) if recorded != now => Presence::Unreachable,
        _ => Presence::Gone,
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

    /// Measured on a real Mac in `playground/laravel`: `php artisan serve
    /// --port=8001` runs in the project, and the PHP built-in server it
    /// starts listens from `public/` (#147).
    #[test]
    fn a_server_a_framework_moved_into_public_is_named_by_the_project() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let project = root.join("apps/laravel");
        fs::create_dir_all(project.join("public")).unwrap();

        let mut placement = place(&project.join("public"));
        assert_eq!(host(&placement), "public.main.shop.localhost");
        skip_serving_dir(&mut placement, &project);
        assert_eq!(host(&placement), "laravel.main.shop.localhost");
        assert_eq!(placement.dir, project);
    }

    /// The name of the directory alone does not decide: a package called
    /// `www` is where its own server is started, and keeps its name.
    #[test]
    fn a_package_that_serves_is_only_renamed_when_it_was_not_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let package = root.join("apps/www");
        fs::create_dir_all(&package).unwrap();

        // Started in the package itself, as a monorepo's own command is.
        let mut own = place(&package);
        skip_serving_dir(&mut own, &package);
        assert_eq!(host(&own), "www.main.shop.localhost");

        // And by one command at the root, which is the case ADR 0017 keeps
        // a name per package for: the climb stops at the package, because
        // the root is not its parent.
        let mut from_root = place(&package);
        skip_serving_dir(&mut from_root, &root);
        assert_eq!(host(&from_root), "www.main.shop.localhost");
    }

    /// A directory the command was not run above at all says nothing about
    /// the server, so nothing moves.
    #[test]
    fn the_climb_stays_inside_the_directory_the_command_ran_in() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        fs::create_dir_all(root.join("apps/api/public")).unwrap();

        let mut elsewhere = place(&root.join("apps/api/public"));
        skip_serving_dir(&mut elsewhere, &tmp.path().join("somewhere-else"));
        assert_eq!(host(&elsewhere), "public.main.shop.localhost");

        // Outside Git the rule is the same, on the one label there is.
        let site = tmp.path().join("site");
        fs::create_dir_all(site.join("public")).unwrap();
        let mut plain = place(&site.join("public"));
        assert_eq!(host(&plain), "public.localhost");
        skip_serving_dir(&mut plain, &site);
        assert_eq!(host(&plain), "site.localhost");
    }

    /// Two serving directories in a row, and a project that is the worktree
    /// root: the first label goes away rather than becoming the root's own
    /// directory name, which is what a server at the root gets.
    #[test]
    fn climbing_to_the_worktree_root_leaves_the_branch_and_the_repository() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        fs::create_dir_all(root.join("public/build")).unwrap();

        let mut placement = place(&root.join("public/build"));
        assert_eq!(host(&placement), "build.main.shop.localhost");
        skip_serving_dir(&mut placement, &root);
        assert_eq!(host(&placement), "main.shop.localhost");
        assert_eq!(placement.dir, root);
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

    /// A directory that is not there was deleted when the file system it
    /// was on is the one still there, and unmounted when it is not. Without
    /// a record of which it was on, deleted, as every row was taken to be
    /// before the file system was recorded (ADR 0017: 場所の在り方).
    #[test]
    fn a_missing_directory_is_unreachable_only_when_its_file_system_went_with_it() {
        assert_eq!(
            missing(Some(7), Some(7)),
            Presence::Gone,
            "deleted under a live mount"
        );
        assert_eq!(
            missing(Some(7), Some(1)),
            Presence::Unreachable,
            "the mount is gone"
        );
        assert_eq!(missing(None, Some(1)), Presence::Gone, "nothing recorded");
        assert_eq!(missing(Some(7), None), Presence::Gone, "no ancestor answers");
    }

    /// The same, against the file system: a directory deleted under the
    /// temporary directory is on the file system it was on, so it is gone
    /// and not out of reach, and the device recorded for it is the one its
    /// parent is on.
    #[test]
    fn a_deleted_directory_under_a_live_mount_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("site");
        fs::create_dir(&dir).unwrap();
        let device = device_of(&dir);
        assert!(device.is_some());
        assert_eq!(device, device_under(&dir), "same file system as its parent");
        fs::remove_dir(&dir).unwrap();
        assert_eq!(
            device_of(&dir),
            None,
            "a path that is not there is on no file system, and answering \
             anything for it would make every missing place look present"
        );
        assert_eq!(
            device_under(&dir),
            device,
            "the nearest ancestor that does exist is the parent"
        );
        assert_eq!(presence_of(None, None, &dir, device), Presence::Gone);
        assert_eq!(
            presence_of(None, None, &dir, Some(u64::MAX)),
            Presence::Unreachable
        );
    }

    /// Reading another process's working directory costs a system call,
    /// so it is made only for a directory a framework may have chosen
    /// rather than one the user did (#147). Both halves of the question
    /// matter: the name has to be one of the serving directories, and the
    /// directory has to be below the worktree rather than the worktree
    /// itself — a repository that is *called* `dist` is the user's own
    /// choice of name and is not looked past.
    #[test]
    fn only_a_serving_directory_below_the_worktree_is_worth_looking_past() {
        let placement = |worktree: &str, dir: &str| Placement {
            worktree: Some(PathBuf::from(worktree)),
            branch: Some("main".to_owned()),
            dir: PathBuf::from(dir),
            origin: Origin::Plain {
                dir: file_name(Path::new(dir)),
            },
            device: None,
        };

        assert!(in_serving_dir(&placement("/src/shop", "/src/shop/public")));
        assert!(in_serving_dir(&placement("/src/shop", "/src/shop/dist")));
        assert!(
            !in_serving_dir(&placement("/src/shop", "/src/shop/apps/api")),
            "a directory of the project's own"
        );
        assert!(
            !in_serving_dir(&placement("/src/public", "/src/public")),
            "the worktree itself, whatever it is called"
        );

        let mut outside = placement("/src/shop", "/src/shop/public");
        outside.worktree = None;
        assert!(
            in_serving_dir(&outside),
            "outside Git there is no worktree to be, so the name decides"
        );
    }

    /// Git's config takes both `#` and `;` as a comment, so a commented
    /// remote is not a remote. Reading one would name the repository after
    /// a URL its owner had struck out.
    #[test]
    fn a_commented_out_remote_is_not_the_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path();

        for comment in ['#', ';'] {
            fs::write(
                common.join("config"),
                format!(
                    "[remote \"origin\"]\n\
                     {comment}\turl = git@github.com:acme/old.git\n"
                ),
            )
            .unwrap();
            assert_eq!(
                origin_url(common),
                None,
                "a line commented with {comment} says nothing"
            );
        }

        fs::write(
            common.join("config"),
            "[remote \"origin\"]\n\
             ;\turl = git@github.com:acme/old.git\n\
             \turl = git@github.com:acme/new.git\n",
        )
        .unwrap();
        assert_eq!(
            origin_url(common).as_deref(),
            Some("git@github.com:acme/new.git"),
            "the line that is not commented is the one that counts"
        );
    }

    /// A branch whose ref is nowhere — not loose, not packed — is gone,
    /// and the row named after it can be reclaimed. A repository that
    /// keeps no `packed-refs` at all is the ordinary case for a fresh
    /// clone, so "there is no such file" has to read as "not packed
    /// either", not as "cannot tell".
    #[test]
    fn a_branch_with_no_ref_anywhere_is_gone_even_without_packed_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path();
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        assert!(!common.join("packed-refs").exists());

        assert!(branch_is_gone(common, "fix/cart"));

        fs::write(common.join("refs/heads/main"), "0\n").unwrap();
        assert!(!branch_is_gone(common, "main"), "loose");

        fs::write(
            common.join("packed-refs"),
            "# pack-refs with: peeled\n0 refs/heads/release\n",
        )
        .unwrap();
        assert!(!branch_is_gone(common, "release"), "packed");
        assert!(branch_is_gone(common, "fix/cart"), "in neither");
    }
}
