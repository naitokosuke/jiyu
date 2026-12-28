//! Reading where a dev server runs from its working directory: the worktree,
//! the branch, and the repository name (ADR 0017).

mod reftable;

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use jiyu_core::name::{Origin, repo_name_from_remote};
use jiyu_core::registry::Presence;
pub use jiyu_core::server::Placement;
use jiyu_core::table::{Entry, Key};
use reftable::Head;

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

fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|metadata| metadata.dev())
}

fn device_under(path: &Path) -> Option<u64> {
    path.ancestors().skip(1).find_map(device_of)
}

/// Directory names that say how files are served rather than which project
/// they belong to. A server named after one of these says nothing about
/// which application it is, and a monorepo holding two of them gets
/// `public`, `public-2` (#147).
const SERVING_DIRS: &[&str] = &["public", "dist", "build", "www"];

pub fn in_serving_dir(place: &Placement) -> bool {
    place.worktree.as_deref() != Some(place.dir.as_path())
        && SERVING_DIRS.contains(&file_name(&place.dir).as_str())
}

/// `vp run dev`). The name being one that describes serving is what says
/// there is nothing to lose by climbing — but on its own it would rename
/// `apps/www`, which is a package like any other, and whose server is
/// started there.
pub fn skip_serving_dir(place: &mut Placement, command_dir: &Path) {
    let command_dir = canonical(command_dir);
    if !place.dir.starts_with(&command_dir) {
        return;
    }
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
    let common = common_git_dir(&root).filter(|common| common.is_dir())?;
    let head = checked_out(&root);
    if head == CheckedOut::Unknown && uses_reftable(&common) {
        return None;
    }
    let repo_name = origin_url(&common)
        .as_deref()
        .and_then(repo_name_from_remote)
        .unwrap_or_else(|| main_worktree_name(&canonical(&common)));
    Some(Found {
        repo: repo_name,
        branch: match head {
            CheckedOut::Branch(branch) => Some(branch),
            CheckedOut::Detached | CheckedOut::Unknown => None,
        },
        root,
    })
}

/// A bare repository has no worktree, and the directories inside it hold no
/// `.git` of their own, so a process running there gets a plain placement.
fn worktree_root(dir: &Path) -> Option<PathBuf> {
    worktree_root_for(dir, jiyu_platform::current_uid())
}

fn worktree_root_for(dir: &Path, me: u32) -> Option<PathBuf> {
    first_dot_git(dir, |dir| {
        let dot_git = fs::symlink_metadata(dir.join(".git")).ok()?;
        Some(fs::metadata(dir).is_ok_and(|holder| trusted(&[dot_git.uid(), holder.uid()], me)))
    })
}

fn first_dot_git(dir: &Path, trusted_here: impl Fn(&Path) -> Option<bool>) -> Option<PathBuf> {
    let (found, trusted) = dir
        .ancestors()
        .find_map(|dir| trusted_here(dir).map(|trusted| (dir, trusted)))?;
    trusted.then(|| canonical(found))
}

fn trusted(owners: &[u32], me: u32) -> bool {
    owners.iter().all(|&owner| owner == me)
}

fn owned(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| trusted(&[metadata.uid()], jiyu_platform::current_uid()))
}

const POINTER_LIMIT: u64 = 4 * 1024;
const CONFIG_LIMIT: u64 = 1024 * 1024;
const PACKED_REFS_LIMIT: u64 = 64 * 1024 * 1024;
const REFTABLE_LIMIT: u64 = 64 * 1024 * 1024;

fn read_bounded(path: &Path, limit: u64) -> std::io::Result<String> {
    String::from_utf8(read_bounded_bytes(path, limit)?)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn read_bounded_bytes(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    if metadata.len() > limit {
        return Err(Error::new(ErrorKind::FileTooLarge, "too large"));
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::new(ErrorKind::FileTooLarge, "too large"));
    }
    Ok(bytes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedOut {
    Branch(String),
    Detached,
    Unknown,
}

pub fn checked_out(worktree: &Path) -> CheckedOut {
    let Some(git_dir) = git_dir(worktree) else {
        return CheckedOut::Unknown;
    };
    let reference = if common_git_dir(worktree).is_some_and(|common| uses_reftable(&common)) {
        match reftable::head(&git_dir.join("reftable")) {
            Some(Head::Symbolic(reference)) => reference,
            Some(Head::Detached) => return CheckedOut::Detached,
            None => return CheckedOut::Unknown,
        }
    } else {
        let Ok(head) = read_bounded(&git_dir.join("HEAD"), POINTER_LIMIT) else {
            return CheckedOut::Unknown;
        };
        match head.trim().strip_prefix("ref:") {
            Some(reference) => reference.trim().to_owned(),
            None => return CheckedOut::Detached,
        }
    };
    match reference.strip_prefix("refs/heads/") {
        Some(branch) => CheckedOut::Branch(branch.to_owned()),
        None => CheckedOut::Detached,
    }
}

fn uses_reftable(common: &Path) -> bool {
    config_value(
        common,
        |section| section.eq_ignore_ascii_case("extensions"),
        "refstorage",
    )
    .is_some_and(|storage| storage.eq_ignore_ascii_case("reftable"))
}

/// The config is read as the plain INI it almost always is. A repository
/// that keeps the remote somewhere else — behind an `include` directive, or
/// in a conditional include — reads as having no remote, and the repository
/// is named after its directory instead.
fn origin_url(common: &Path) -> Option<String> {
    config_value(
        common,
        |section| matches!(section, "remote \"origin\"" | "remote 'origin'" | "remote.origin"),
        "url",
    )
}

fn config_value(common: &Path, wanted: impl Fn(&str) -> bool, wanted_key: &str) -> Option<String> {
    let config = read_bounded(&common.join("config"), CONFIG_LIMIT).ok()?;
    let mut in_section = false;
    for line in config.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_section = wanted(section.trim());
            continue;
        }
        if in_section
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case(wanted_key)
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn git_dir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    let kind = fs::symlink_metadata(&dot_git).ok()?;
    if kind.is_symlink() {
        return None;
    }
    if kind.is_dir() {
        return owned(&dot_git).then_some(dot_git);
    }
    let pointer = read_bounded(&dot_git, POINTER_LIMIT).ok()?;
    let path = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim()).to_owned();
    let path = if path.is_absolute() {
        path
    } else {
        worktree.join(path)
    };
    owned(&path).then_some(path)
}

fn main_worktree_name(common_dir: &Path) -> String {
    if common_dir.file_name().is_some_and(|name| name == ".git")
        && let Some(parent) = common_dir.parent()
    {
        return file_name(parent);
    }
    let name = file_name(common_dir);
    name.strip_suffix(".git").map(str::to_owned).unwrap_or(name)
}

/// A directory that is not there was either deleted or unmounted with the
/// file system it was on. The row remembers which file system that was
/// (`Entry::device`); the nearest ancestor that does exist says which one
/// is there now, and a different number means the mount is what went. An
/// unplugged external drive, a network volume that dropped and a
/// container's bind mount that is not there right now all read as out of
/// reach, and their rows are left alone until they come back.
///
/// This only looks at directories and ref files and does not open the
/// repository, because it runs for every kept name. It answers `Gone` only
/// when the deletion is certain; anything it cannot read counts as present.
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
        (Some(branch), Some(common))
            if branch_is_gone(&common, branch)
                && checked_out(worktree) != CheckedOut::Branch(branch.to_owned()) =>
        {
            Presence::Gone
        }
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

/// What every worktree of one repository shares, and a second clone does
/// not: the Git directory the refs live in (ADR 0031).
pub fn repository(worktree: &Path) -> Option<PathBuf> {
    common_git_dir(worktree).map(|common| canonical(&common))
}

fn common_git_dir(worktree: &Path) -> Option<PathBuf> {
    let git_dir = git_dir(worktree)?;
    // A linked worktree's own directory holds a `commondir` file pointing
    // back at the shared one, which is where the refs live.
    let Ok(common) = read_bounded(&git_dir.join("commondir"), POINTER_LIMIT) else {
        return Some(git_dir);
    };
    let common = git_dir.join(common.trim());
    owned(&common).then_some(common)
}

fn branch_is_gone(common: &Path, branch: &str) -> bool {
    let reference = format!("refs/heads/{branch}");
    if common.join(&reference).is_file() {
        return false;
    }
    if uses_reftable(common) {
        return reftable::has_ref(&common.join("reftable"), &reference) == Some(false);
    }
    if common.join("reftable").is_dir() {
        return false;
    }
    match read_bounded(&common.join("packed-refs"), PACKED_REFS_LIMIT) {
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

    fn is_gone(worktree: Option<&Path>, branch: Option<&str>, dir: &Path) -> bool {
        presence_of(worktree, branch, dir, None) == Presence::Gone
    }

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

    #[test]
    fn a_package_that_serves_is_only_renamed_when_it_was_not_chosen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let package = root.join("apps/www");
        fs::create_dir_all(&package).unwrap();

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

    #[test]
    fn the_climb_stays_inside_the_directory_the_command_ran_in() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        fs::create_dir_all(root.join("apps/api/public")).unwrap();

        let mut elsewhere = place(&root.join("apps/api/public"));
        skip_serving_dir(&mut elsewhere, &tmp.path().join("somewhere-else"));
        assert_eq!(host(&elsewhere), "public.main.shop.localhost");

        let site = tmp.path().join("site");
        fs::create_dir_all(site.join("public")).unwrap();
        let mut plain = place(&site.join("public"));
        assert_eq!(host(&plain), "public.localhost");
        skip_serving_dir(&mut plain, &site);
        assert_eq!(host(&plain), "site.localhost");
    }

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
    fn worktrees_share_a_repository_and_a_second_clone_does_not() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let linked = tmp.path().join("shop-fix");
        git(
            &root,
            &["worktree", "add", "-q", "-b", "fix", linked.to_str().unwrap()],
        );
        let clone = tmp.path().join("shop-clone");
        git(
            tmp.path(),
            &["clone", "-q", root.to_str().unwrap(), clone.to_str().unwrap()],
        );

        let shared = repository(&root).expect("a repository");
        assert_eq!(shared, root.join(".git"));
        assert_eq!(repository(&linked), Some(shared.clone()));
        assert_ne!(repository(&clone), Some(shared));
        assert_eq!(repository(&root.join("apps")), None, "not a worktree root");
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

        git(&root, &["branch", "-q", "old"]);
        git(&root, &["pack-refs", "--all"]);
        assert!(!is_gone(Some(&root), Some("old"), &root));

        git(&root, &["branch", "-q", "-D", "old"]);
        assert!(is_gone(Some(&root), Some("old"), &root));

        git(&root, &["worktree", "remove", linked.to_str().unwrap()]);
        assert!(is_gone(Some(&linked), Some("fix/cart"), &linked));
    }

    #[test]
    fn a_checked_out_branch_with_no_commit_yet_is_present() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("fresh");
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        let root = canonical(&root);
        assert!(!root.join(".git/refs/heads/main").exists());
        assert!(!is_gone(Some(&root), Some("main"), &root));

        fs::write(root.join("README"), "x").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        git(&root, &["switch", "-q", "--orphan", "gh-pages"]);
        assert!(!is_gone(Some(&root), Some("gh-pages"), &root));
        assert!(!is_gone(Some(&root), Some("main"), &root));

        git(&root, &["switch", "-q", "main"]);
        assert!(
            is_gone(Some(&root), Some("gh-pages"), &root),
            "a branch nobody checked out and nobody committed to is not there"
        );
    }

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

    #[test]
    fn a_reftable_directory_without_ref_storage_in_config_keeps_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path();
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        fs::create_dir(common.join("reftable")).unwrap();
        assert!(!branch_is_gone(common, "fix/cart"), "no config");

        fs::write(
            common.join("config"),
            "[extensions]\n\trefStorage = \"reftable\"\n",
        )
        .unwrap();
        assert!(!branch_is_gone(common, "fix/cart"), "quoted value");
    }

    #[test]
    fn a_branch_deleted_in_a_reftable_repository_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("shop");
        fs::create_dir(&root).unwrap();
        let made = Command::new("git")
            .args([
                "-c",
                "init.defaultBranch=main",
                "init",
                "-q",
                "--ref-format=reftable",
            ])
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .is_ok_and(|status| status.success());
        if !made {
            return;
        }
        git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&root, &["branch", "-q", "fix/cart"]);
        let common = root.join(".git");
        assert!(!branch_is_gone(&common, "fix/cart"));
        assert!(!branch_is_gone(&common, "main"));

        git(&root, &["branch", "-q", "-D", "fix/cart"]);
        assert!(branch_is_gone(&common, "fix/cart"));
        assert!(!branch_is_gone(&common, "main"));
    }

    #[test]
    fn a_fifo_named_git_in_an_ancestor_does_not_block_placement() {
        let tmp = tempfile::tempdir().unwrap();
        let root = canonical(tmp.path());
        let dir = root.join("app");
        fs::create_dir_all(&dir).unwrap();
        let status = Command::new("mkfifo").arg(root.join(".git")).status().unwrap();
        assert!(status.success());

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tx.send((place(&dir), checked_out(&root), repository(&root)))
                .unwrap();
        });
        let (placement, head, repository) = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("placement returns");
        assert_eq!(placement.branch, None);
        assert_eq!(head, CheckedOut::Unknown);
        assert_eq!(repository, None);
    }

    #[test]
    fn a_git_directory_another_user_owns_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let me = jiyu_platform::current_uid();
        let dir = root.join("apps/api");
        assert_eq!(worktree_root_for(&dir, me), Some(root));
        assert_eq!(worktree_root_for(&dir, me.wrapping_add(1)), None);
    }

    #[test]
    fn the_nearest_git_decides_and_an_untrusted_one_hides_the_repositories_around_it() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = canonical(tmp.path());
        let inner = outer.join("inner");
        let dir = inner.join("src");
        fs::create_dir_all(&dir).unwrap();
        let inner_foreign = |at: &Path| {
            if at == inner.as_path() {
                Some(false)
            } else {
                (at == outer.as_path()).then_some(true)
            }
        };
        assert_eq!(first_dot_git(&dir, inner_foreign), None);
        let outer_only = |at: &Path| (at == outer.as_path()).then_some(true);
        assert_eq!(first_dot_git(&dir, outer_only), Some(outer.clone()));
    }

    #[test]
    fn a_symlinked_git_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(root.join(".git"), elsewhere.join(".git")).unwrap();
        assert!(git_dir(&root).is_some());
        assert_eq!(git_dir(&elsewhere), None);

        let pointer = tmp.path().join("pointer");
        fs::write(&pointer, format!("gitdir: {}\n", root.join(".git").display())).unwrap();
        let linked = tmp.path().join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&pointer, linked.join(".git")).unwrap();
        assert_eq!(git_dir(&linked), None);
    }

    #[test]
    fn only_what_the_current_user_owns_is_trusted() {
        assert!(trusted(&[501, 501], 501));
        assert!(!trusted(&[502, 501], 501));
        assert!(!trusted(&[501, 0], 501));
        assert!(!trusted(&[0, 0], 501));
    }

    #[test]
    fn an_oversized_packed_refs_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path();
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        let packed = fs::File::create(common.join("packed-refs")).unwrap();
        packed.set_len(PACKED_REFS_LIMIT + 1).unwrap();

        assert!(!branch_is_gone(common, "fix/cart"), "unread counts as present");
        let err = read_bounded(&common.join("packed-refs"), PACKED_REFS_LIMIT).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn only_regular_files_are_read_and_up_to_the_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("HEAD");
        fs::write(&file, "ref: refs/heads/main\n").unwrap();
        assert_eq!(read_bounded(&file, 21).unwrap(), "ref: refs/heads/main\n");
        assert!(read_bounded(&file, 20).is_err());
        assert!(read_bounded(tmp.path(), POINTER_LIMIT).is_err(), "a directory");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read_bounded(&link, POINTER_LIMIT).is_err(), "a symlink");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_longer_than_it_says_is_still_read_up_to_the_limit() {
        let grows = Path::new("/proc/self/status");
        assert_eq!(fs::metadata(grows).unwrap().len(), 0);
        let err = read_bounded(grows, 16).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn git_files_as_large_as_real_repositories_have_are_read() {
        let tmp = tempfile::tempdir().unwrap();
        let common = tmp.path().join("common");
        fs::create_dir_all(common.join("refs/heads")).unwrap();
        let worktree = tmp.path().join("linked");
        fs::create_dir(&worktree).unwrap();
        let trailing = "\n".repeat(2000);
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}{trailing}", common.display()),
        )
        .unwrap();
        assert!(git_dir(&worktree).is_some(), "a pointer of 2 KiB");

        let sections = "[branch \"b\"]\n\tremote = origin\n".repeat(4000);
        fs::write(
            common.join("config"),
            format!("{sections}[remote \"origin\"]\n\turl = git@github.com:acme/shop.git\n"),
        )
        .unwrap();
        assert_eq!(
            origin_url(&common).as_deref(),
            Some("git@github.com:acme/shop.git"),
            "a config of 100 KiB"
        );

        let refs = "0123456789012345678901234567890123456789 refs/heads/old\n".repeat(40_000);
        fs::write(
            common.join("packed-refs"),
            format!("{refs}0123456789012345678901234567890123456789 refs/heads/main\n"),
        )
        .unwrap();
        assert!(!branch_is_gone(&common, "main"), "packed refs of 2 MiB");
        assert!(branch_is_gone(&common, "fix/cart"));
    }

    #[test]
    fn a_commondir_pointing_at_a_missing_directory_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("wt");
        fs::create_dir_all(worktree.join(".git")).unwrap();
        fs::write(worktree.join(".git/commondir"), "/nonexistent-jiyu-510\n").unwrap();
        assert_eq!(common_git_dir(&worktree), None);
    }
}
