#![allow(clippy::print_stderr)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use jiyu_core::name::Origin;
use jiyu_detect::git::{Placement, place, repository};
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new() -> Option<Self> {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let sandbox = Sandbox {
            _tmp: tmp,
            root,
            home,
        };
        match sandbox.command(&sandbox.root, &["--version"]).output() {
            Ok(output) if output.status.success() => Some(sandbox),
            _ => {
                eprintln!("skipped: no working `git` on PATH");
                None
            }
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .args([
                "-c",
                "user.name=jiyu test",
                "-c",
                "user.email=test@jiyu.invalid",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "protocol.file.allow=always",
                "-c",
                "advice.detachedHead=false",
            ])
            .args(args)
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", &self.root)
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY");
        command
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        self.command(dir, args).output().unwrap()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = self.run(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn repo_with(&self, rel: &str, init: &[&str]) -> PathBuf {
        let dir = self.path(rel);
        fs::create_dir_all(dir.join("apps/api")).unwrap();
        let mut args = vec!["init", "-q"];
        args.extend_from_slice(init);
        self.git(&dir, &args);
        fs::write(dir.join("README"), "x").unwrap();
        fs::write(dir.join("apps/api/index.js"), "x").unwrap();
        self.git(&dir, &["add", "."]);
        self.git(&dir, &["commit", "-q", "-m", "init"]);
        dir
    }

    fn repo(&self, rel: &str) -> PathBuf {
        self.repo_with(rel, &[])
    }

    fn worktree_add(&self, repo: &Path, rel: &str, args: &[&str]) -> PathBuf {
        let dir = self.path(rel);
        let mut all = vec!["worktree", "add", "-q", dir.to_str().unwrap()];
        all.extend_from_slice(args);
        self.git(repo, &all);
        dir
    }

    fn rev_parse(&self, dir: &Path) -> Option<Git> {
        let output = self.run(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
                "--abbrev-ref",
                "HEAD",
            ],
        );
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8(output.stdout).unwrap();
        let mut lines = stdout.lines();
        let mut next = || lines.next().unwrap().to_owned();
        let toplevel = fs::canonicalize(next()).unwrap();
        let common_dir = fs::canonicalize(next()).unwrap();
        let head = next();
        Some(Git {
            toplevel,
            common_dir,
            branch: (head != "HEAD").then_some(head),
        })
    }

    fn agrees_with_git(&self, placement: &Placement) {
        let git = self.placed_as_git_does(placement);
        let worktree = placement.worktree.as_deref().expect("a worktree");
        assert_eq!(repository(worktree), Some(git.common_dir), "common git dir");
    }

    fn placed_as_git_does(&self, placement: &Placement) -> Git {
        let git = self
            .rev_parse(&placement.dir)
            .unwrap_or_else(|| panic!("git sees no repository at {}", placement.dir.display()));
        let worktree = placement.worktree.as_deref().expect("a worktree");
        assert_eq!(worktree, git.toplevel, "worktree root");
        assert_eq!(placement.branch, git.branch, "checked-out branch");
        git
    }

    fn not_a_repository_to_git(&self, dir: &Path) {
        assert!(
            self.rev_parse(dir).is_none(),
            "git sees a repository at {}",
            dir.display()
        );
    }
}

struct Git {
    toplevel: PathBuf,
    common_dir: PathBuf,
    branch: Option<String>,
}

struct Expected<'a> {
    repo: &'a str,
    branch: Option<&'a str>,
    worktree: &'a Path,
    host: &'a str,
}

fn assert_placed(placement: &Placement, expected: &Expected) {
    let Origin::Git {
        repo,
        branch,
        worktree_dir,
        ..
    } = &placement.origin
    else {
        panic!("a plain placement at {}", placement.dir.display());
    };
    assert_eq!(repo, expected.repo, "repository name");
    assert_eq!(branch.as_deref(), expected.branch, "branch in the origin");
    assert_eq!(placement.branch.as_deref(), expected.branch, "branch");
    assert_eq!(placement.worktree.as_deref(), Some(expected.worktree), "worktree");
    assert_eq!(
        Some(worktree_dir.as_str()),
        expected.worktree.file_name().and_then(|name| name.to_str()),
        "worktree directory name"
    );
    assert_eq!(host(placement), expected.host, "label");
}

fn assert_plain(placement: &Placement, host_name: &str) {
    assert!(
        matches!(placement.origin, Origin::Plain { .. }),
        "expected a plain placement, got {:?}",
        placement.origin
    );
    assert_eq!(placement.worktree, None);
    assert_eq!(placement.branch, None);
    assert_eq!(host(placement), host_name);
}

fn host(placement: &Placement) -> String {
    placement.origin.base_name().host("localhost")
}

#[test]
fn a_fresh_repository_at_its_root_and_in_a_subdirectory() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");

    let at_root = place(&shop);
    assert_placed(
        &at_root,
        &Expected {
            repo: "shop",
            branch: Some("main"),
            worktree: &shop,
            host: "main.shop.localhost",
        },
    );
    sb.agrees_with_git(&at_root);

    let in_api = place(&shop.join("apps/api"));
    assert_placed(
        &in_api,
        &Expected {
            repo: "shop",
            branch: Some("main"),
            worktree: &shop,
            host: "api.main.shop.localhost",
        },
    );
    sb.agrees_with_git(&in_api);
}

#[test]
fn a_clone_is_named_after_its_origin_and_reads_packed_refs() {
    let Some(sb) = Sandbox::new() else { return };
    let upstream = sb.repo("upstream/storefront");
    sb.git(&upstream, &["branch", "-q", "release/2.0"]);
    let clone = sb.path("src/my-checkout");
    sb.git(
        &sb.root,
        &[
            "clone",
            "-q",
            "--no-local",
            "--branch",
            "release/2.0",
            upstream.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    assert!(clone.join(".git/packed-refs").is_file(), "clone packs refs");
    assert!(
        !clone.join(".git/refs/remotes/origin/release/2.0").exists(),
        "the remote branch is only in packed-refs"
    );

    let placement = place(&clone);
    assert_placed(
        &placement,
        &Expected {
            repo: "storefront",
            branch: Some("release/2.0"),
            worktree: &clone,
            host: "release-2-0.storefront.localhost",
        },
    );
    sb.agrees_with_git(&placement);

    sb.git(&clone, &["pack-refs", "--all"]);
    assert!(!clone.join(".git/refs/heads/release/2.0").exists());
    assert_eq!(place(&clone), placement, "packing every ref changes nothing");
}

#[test]
fn a_linked_worktree_made_by_git_worktree_add() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let linked = sb.worktree_add(&shop, "agents/task-17", &["-b", "fix/cart"]);

    let placement = place(&linked);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop",
            branch: Some("fix/cart"),
            worktree: &linked,
            host: "fix-cart.shop.localhost",
        },
    );
    sb.agrees_with_git(&placement);

    let in_api = place(&linked.join("apps/api"));
    assert_eq!(host(&in_api), "api.fix-cart.shop.localhost");
    sb.agrees_with_git(&in_api);
}

#[test]
fn a_gwq_style_sibling_worktree() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/github.com/acme/shop");
    sb.git(
        &shop,
        &["remote", "add", "origin", "git@github.com:acme/shop.git"],
    );
    let sibling = sb.worktree_add(
        &shop,
        "src/github.com/acme/shop---feat-checkout",
        &["-b", "feat/checkout"],
    );

    let placement = place(&sibling);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop",
            branch: Some("feat/checkout"),
            worktree: &sibling,
            host: "feat-checkout.shop.localhost",
        },
    );
    sb.agrees_with_git(&placement);

    let main = place(&shop);
    assert_eq!(host(&main), "main.shop.localhost");
    assert_eq!(repository(&shop), repository(&sibling), "one repository");
}

#[test]
fn a_directory_that_only_claims_another_repository_has_none() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let sibling = sb.worktree_add(&shop, "src/shop---fix", &["-b", "fix"]);
    let git_dir = shop.join(".git");
    assert_eq!(repository(&sibling), Some(git_dir.clone()));

    let pointed = sb.path("downloads/pointed");
    fs::create_dir_all(&pointed).unwrap();
    fs::write(pointed.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
    assert_eq!(repository(&pointed), None, "a gitfile naming the main git dir");

    let as_linked = sb.path("downloads/as-linked");
    fs::create_dir_all(&as_linked).unwrap();
    let linked = fs::read_to_string(sibling.join(".git")).unwrap();
    fs::write(as_linked.join(".git"), linked).unwrap();
    assert_eq!(
        repository(&as_linked),
        None,
        "a copy of a linked worktree's gitfile"
    );

    let shared = sb.path("downloads/shared");
    fs::create_dir_all(shared.join(".git")).unwrap();
    fs::write(shared.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(shared.join(".git/commondir"), format!("{}\n", git_dir.display())).unwrap();
    assert_eq!(
        repository(&shared),
        None,
        "a git dir of its own naming another as its common dir"
    );

    assert_eq!(repository(&shop), Some(git_dir.clone()));
    assert_eq!(repository(&sibling), Some(git_dir));
}

#[test]
fn a_gwq_style_sibling_without_a_remote_is_named_after_the_main_checkout() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let sibling = sb.worktree_add(&shop, "src/shop---fix-cart", &["-b", "fix/cart"]);

    let placement = place(&sibling);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop",
            branch: Some("fix/cart"),
            worktree: &sibling,
            host: "fix-cart.shop.localhost",
        },
    );
    sb.agrees_with_git(&placement);
}

#[test]
fn a_detached_head_in_the_main_checkout_and_in_a_linked_worktree() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let linked = sb.worktree_add(&shop, "src/shop---review", &["--detach", "HEAD"]);
    sb.git(&shop, &["checkout", "-q", "--detach"]);

    let main = place(&shop);
    assert_placed(
        &main,
        &Expected {
            repo: "shop",
            branch: None,
            worktree: &shop,
            host: "shop.shop.localhost",
        },
    );
    sb.agrees_with_git(&main);

    let review = place(&linked);
    assert_placed(
        &review,
        &Expected {
            repo: "shop",
            branch: None,
            worktree: &linked,
            host: "shop-review.shop.localhost",
        },
    );
    sb.agrees_with_git(&review);
}

#[test]
fn a_submodule_is_its_own_repository_named_after_its_origin() {
    let Some(sb) = Sandbox::new() else { return };
    let lib = sb.repo("upstream/ui-kit");
    let app = sb.repo("src/app");
    sb.git(
        &app,
        &["submodule", "add", "-q", lib.to_str().unwrap(), "vendor/kit"],
    );
    sb.git(&app, &["commit", "-q", "-m", "add kit"]);
    let submodule = app.join("vendor/kit");
    assert!(submodule.join(".git").is_file(), "a gitfile into .git/modules");

    let placement = place(&submodule);
    assert_placed(
        &placement,
        &Expected {
            repo: "ui-kit",
            branch: Some("main"),
            worktree: &submodule,
            host: "main.ui-kit.localhost",
        },
    );
    sb.agrees_with_git(&placement);

    let clone = sb.path("src/app-clone");
    sb.git(
        &sb.root,
        &[
            "clone",
            "-q",
            "--recurse-submodules",
            app.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let cloned = clone.join("vendor/kit");
    let detached = place(&cloned.join("apps/api"));
    assert_placed(
        &detached,
        &Expected {
            repo: "ui-kit",
            branch: None,
            worktree: &cloned,
            host: "api.kit.ui-kit.localhost",
        },
    );
    sb.agrees_with_git(&detached);

    let superproject = place(&clone.join("vendor"));
    assert_eq!(host(&superproject), "vendor.main.app.localhost");
    sb.agrees_with_git(&superproject);
}

#[test]
fn a_bare_repository_with_worktrees() {
    let Some(sb) = Sandbox::new() else { return };
    let upstream = sb.repo("upstream/shop");
    let bare = sb.path("src/shop.git");
    sb.git(
        &sb.root,
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let main = sb.worktree_add(&bare, "src/shop/main", &["main"]);
    let fix = sb.worktree_add(&bare, "src/shop/fix", &["-b", "fix/cart"]);

    for (dir, branch, label) in [
        (&main, "main", "main.shop.localhost"),
        (&fix, "fix/cart", "fix-cart.shop.localhost"),
    ] {
        let placement = place(dir);
        assert_placed(
            &placement,
            &Expected {
                repo: "shop",
                branch: Some(branch),
                worktree: dir,
                host: label,
            },
        );
        sb.agrees_with_git(&placement);
        assert_eq!(repository(dir), Some(bare.clone()));
    }

    assert_plain(&place(&bare), "shop-git.localhost");
}

#[test]
fn a_bare_repository_without_a_remote_is_named_without_its_git_suffix() {
    let Some(sb) = Sandbox::new() else { return };
    let upstream = sb.repo("upstream/elsewhere");
    let bare = sb.path("src/shop.git");
    sb.git(
        &sb.root,
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    sb.git(&bare, &["remote", "remove", "origin"]);
    let main = sb.worktree_add(&bare, "src/shop---main", &["main"]);

    let placement = place(&main);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop",
            branch: Some("main"),
            worktree: &main,
            host: "main.shop.localhost",
        },
    );
    sb.agrees_with_git(&placement);
    assert_eq!(repository(&main), Some(bare));
}

#[test]
fn a_bare_clone_in_dot_bare_with_a_gitfile_beside_it() {
    let Some(sb) = Sandbox::new() else { return };
    let upstream = sb.repo("upstream/shop");
    let project = sb.path("src/shop");
    let bare = project.join(".bare");
    sb.git(
        &sb.root,
        &[
            "clone",
            "-q",
            "--bare",
            upstream.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    fs::write(project.join(".git"), "gitdir: ./.bare\n").unwrap();
    let fix = sb.worktree_add(&project, "src/shop/fix-cart", &["-b", "fix/cart"]);

    let placement = place(&fix);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop",
            branch: Some("fix/cart"),
            worktree: &fix,
            host: "fix-cart.shop.localhost",
        },
    );
    sb.agrees_with_git(&placement);
}

#[test]
fn a_separate_git_dir_names_the_repository_after_the_git_dir_as_git_worktree_list_does() {
    let Some(sb) = Sandbox::new() else { return };
    let work = sb.path("src/site");
    let store = sb.path("store/blob.git");
    fs::create_dir_all(work.join("apps/api")).unwrap();
    fs::create_dir_all(store.parent().unwrap()).unwrap();
    sb.git(
        &work,
        &["init", "-q", "--separate-git-dir", store.to_str().unwrap()],
    );
    sb.git(&work, &["commit", "-q", "--allow-empty", "-m", "init"]);
    sb.git(&work, &["checkout", "-q", "-b", "feat/hero"]);
    assert!(work.join(".git").is_file());

    let placement = place(&work.join("apps/api"));
    assert_placed(
        &placement,
        &Expected {
            repo: "blob",
            branch: Some("feat/hero"),
            worktree: &work,
            host: "api.feat-hero.blob.localhost",
        },
    );
    sb.placed_as_git_does(&placement);
    assert_eq!(
        repository(&work),
        None,
        "a separate git dir keeps no record of its worktree to check the gitfile against"
    );
    sb.git(&work, &["config", "core.worktree", work.to_str().unwrap()]);
    assert_eq!(repository(&work), Some(store.clone()));
    let listed = sb.git(&work, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        listed.lines().next(),
        Some(format!("worktree {}", store.display()).as_str()),
        "git calls the separate git dir the main worktree"
    );
}

#[test]
fn a_work_tree_set_by_core_worktree_holds_no_git_and_is_plain_to_both() {
    let Some(sb) = Sandbox::new() else { return };
    let meta = sb.repo("src/meta");
    let site = sb.path("src/site");
    fs::create_dir_all(&site).unwrap();
    sb.git(&meta, &["config", "core.worktree", site.to_str().unwrap()]);

    assert_plain(&place(&site), "site.localhost");
    sb.not_a_repository_to_git(&site);
}

#[test]
fn a_repository_inside_another_is_its_own() {
    let Some(sb) = Sandbox::new() else { return };
    let outer = sb.repo("src/monorepo");
    let inner = sb.repo("src/monorepo/experiments/widget");
    sb.git(&inner, &["checkout", "-q", "-b", "spike"]);

    let placement = place(&inner.join("apps/api"));
    assert_placed(
        &placement,
        &Expected {
            repo: "widget",
            branch: Some("spike"),
            worktree: &inner,
            host: "api.spike.widget.localhost",
        },
    );
    sb.agrees_with_git(&placement);

    let around = place(&outer.join("experiments"));
    assert_eq!(host(&around), "experiments.main.monorepo.localhost");
    sb.agrees_with_git(&around);
}

#[test]
fn a_worktree_whose_main_checkout_was_moved_after_repair() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let linked = sb.worktree_add(&shop, "src/shop---fix-cart", &["-b", "fix/cart"]);
    let moved = sb.path("src/shop-moved");
    fs::rename(&shop, &moved).unwrap();
    sb.git(&moved, &["worktree", "repair", linked.to_str().unwrap()]);

    let placement = place(&linked);
    assert_placed(
        &placement,
        &Expected {
            repo: "shop-moved",
            branch: Some("fix/cart"),
            worktree: &linked,
            host: "fix-cart.shop-moved.localhost",
        },
    );
    sb.agrees_with_git(&placement);
}

#[test]
fn a_worktree_whose_main_checkout_was_moved_or_deleted_is_no_repository() {
    let Some(sb) = Sandbox::new() else { return };
    let shop = sb.repo("src/shop");
    let moved = sb.worktree_add(&shop, "src/shop---moved", &["-b", "fix/cart"]);
    let deleted = sb.repo("src/blog");
    let orphan = sb.worktree_add(&deleted, "src/blog---orphan", &["-b", "draft"]);

    fs::rename(&shop, sb.path("src/shop-moved")).unwrap();
    fs::remove_dir_all(&deleted).unwrap();

    for (dir, label) in [
        (&moved, "shop-moved.localhost"),
        (&orphan, "blog-orphan.localhost"),
    ] {
        sb.not_a_repository_to_git(dir);
        assert_plain(&place(dir), label);
    }
}

fn reftable_repo(sb: &Sandbox, rel: &str) -> Option<PathBuf> {
    let probe = sb.path("probe");
    fs::create_dir_all(&probe).unwrap();
    if !sb
        .run(&probe, &["init", "-q", "--ref-format=reftable"])
        .status
        .success()
    {
        eprintln!("skipped: this git cannot make reftable repositories (needs 2.45 or later)");
        return None;
    }
    let repo = sb.repo_with(rel, &["--ref-format=reftable"]);
    assert!(repo.join(".git/reftable").is_dir());
    assert_eq!(
        fs::read_to_string(repo.join(".git/HEAD")).unwrap().trim(),
        "ref: refs/heads/.invalid",
        "the HEAD file is only a stub"
    );
    Some(repo)
}

#[test]
fn a_reftable_repository_and_its_linked_worktrees_are_named_by_their_branches() {
    let Some(sb) = Sandbox::new() else { return };
    let Some(shop) = reftable_repo(&sb, "src/shop") else {
        return;
    };
    let fix = sb.worktree_add(&shop, "src/shop---fix-cart", &["-b", "fix/cart"]);
    let hero = sb.worktree_add(&shop, "src/shop---feat-hero", &["-b", "feat/hero"]);

    for (dir, branch, label) in [
        (&shop, "main", "main.shop.localhost"),
        (&fix, "fix/cart", "fix-cart.shop.localhost"),
        (&hero, "feat/hero", "feat-hero.shop.localhost"),
    ] {
        let placement = place(dir);
        assert_placed(
            &placement,
            &Expected {
                repo: "shop",
                branch: Some(branch),
                worktree: dir,
                host: label,
            },
        );
        sb.agrees_with_git(&placement);
    }

    let in_api = place(&fix.join("apps/api"));
    assert_eq!(host(&in_api), "api.fix-cart.shop.localhost");
    sb.agrees_with_git(&in_api);
}

#[test]
fn a_reftable_head_is_read_again_after_a_checkout_and_when_detached() {
    let Some(sb) = Sandbox::new() else { return };
    let Some(shop) = reftable_repo(&sb, "src/shop") else {
        return;
    };
    let review = sb.worktree_add(&shop, "src/shop---review", &["--detach", "HEAD"]);
    for branch in ["feat/one", "feat/two"] {
        sb.git(
            &shop,
            &[
                "-c",
                "reftable.autoCompaction=false",
                "checkout",
                "-q",
                "-b",
                branch,
            ],
        );
    }
    let tables = fs::read_to_string(shop.join(".git/reftable/tables.list")).unwrap();
    assert!(
        tables.lines().count() > 1,
        "HEAD is in the newest of several tables"
    );

    let main = place(&shop);
    assert_placed(
        &main,
        &Expected {
            repo: "shop",
            branch: Some("feat/two"),
            worktree: &shop,
            host: "feat-two.shop.localhost",
        },
    );
    sb.agrees_with_git(&main);

    let detached = place(&review);
    assert_placed(
        &detached,
        &Expected {
            repo: "shop",
            branch: None,
            worktree: &review,
            host: "shop-review.shop.localhost",
        },
    );
    sb.agrees_with_git(&detached);

    sb.git(&shop, &["checkout", "-q", "--detach"]);
    let main = place(&shop);
    assert_eq!(main.branch, None);
    assert_eq!(host(&main), "shop.shop.localhost");
    sb.agrees_with_git(&main);
}

#[test]
fn a_reftable_that_cannot_be_read_gives_a_plain_placement_not_a_wrong_name() {
    let Some(sb) = Sandbox::new() else { return };
    let Some(shop) = reftable_repo(&sb, "src/shop") else {
        return;
    };
    let fix = sb.worktree_add(&shop, "src/shop---fix-cart", &["-b", "fix/cart"]);
    let git_dir = PathBuf::from(sb.git(&fix, &["rev-parse", "--absolute-git-dir"]));
    fs::write(git_dir.join("reftable/tables.list"), "missing.ref\n").unwrap();
    for table in fs::read_dir(shop.join(".git/reftable")).unwrap() {
        let table = table.unwrap().path();
        if table.extension().is_some_and(|ext| ext == "ref") {
            fs::write(&table, b"REFT garbage").unwrap();
        }
    }

    assert_plain(&place(&shop), "shop.localhost");
    assert_plain(&place(&fix), "shop-fix-cart.localhost");
}

#[test]
fn a_reftable_repository_and_its_linked_worktree_are_found() {
    let Some(sb) = Sandbox::new() else { return };
    let probe = sb.path("probe");
    fs::create_dir_all(&probe).unwrap();
    if !sb
        .run(&probe, &["init", "-q", "--ref-format=reftable"])
        .status
        .success()
    {
        eprintln!("skipped: this git cannot make reftable repositories (needs 2.45 or later)");
        return;
    }
    let shop = sb.repo_with("src/shop", &["--ref-format=reftable"]);
    assert!(shop.join(".git/reftable").is_dir());
    let linked = sb.worktree_add(&shop, "src/shop---fix-cart", &["-b", "fix/cart"]);

    for dir in [&shop, &linked] {
        let placement = place(dir);
        let Origin::Git { repo, .. } = &placement.origin else {
            panic!("a plain placement at {}", dir.display());
        };
        assert_eq!(repo, "shop");
        let git = sb.rev_parse(dir).expect("git sees the repository");
        assert_eq!(placement.worktree.as_deref(), Some(git.toplevel.as_path()));
        assert_eq!(repository(dir), Some(git.common_dir));
    }
}
