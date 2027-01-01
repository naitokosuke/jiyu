use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::Record;

pub mod hook;
pub mod proxy;
mod run;
pub mod runtimes;

pub use hook::{
    Installed, Removed, install, is_installed, managed, not_sourced, shells_in_use, startup_file,
    startup_line, uninstall, without_hook,
};
pub use run::run;
pub use runtimes::{Runtime, runtimes};

pub const ADDING: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "DENO_CERT"];

pub const REPLACING: [&str; 3] = ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"];

const SAVED_PREFIX: &str = "_JIYU_SAVED_";

pub const MARKER: &str = "# added by jiyu init (SSR CA variables)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    pub value: Option<String>,
}

impl Change {
    fn set(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: Some(value.to_owned()),
        }
    }

    fn remove(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

impl Shell {
    pub const ALL: [Shell; 3] = [Shell::Zsh, Shell::Bash, Shell::Fish];

    pub fn name(self) -> &'static str {
        match self {
            Shell::Zsh => "zsh",
            Shell::Bash => "bash",
            Shell::Fish => "fish",
        }
    }

    pub fn from_name(name: &str) -> Option<Shell> {
        Shell::ALL.into_iter().find(|s| name.ends_with(s.name()))
    }

    pub fn home_manager_option(self) -> &'static str {
        match self {
            Shell::Zsh => "programs.zsh.envExtra",
            Shell::Bash => "programs.bash.bashrcExtra",
            Shell::Fish => "xdg.configFile.\"fish/conf.d/jiyu.fish\".text",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Files {
    pub root: PathBuf,
    pub bundle: PathBuf,
    pub repos: PathBuf,
    dir: PathBuf,
}

impl Files {
    pub fn new(data_dir: &Path) -> Self {
        let dir = data_dir.join("ssr");
        Self {
            root: jiyu_pki::ca::root_path(&data_dir.join("ca")),
            bundle: dir.join("bundle.pem"),
            repos: dir.join("repos"),
            dir,
        }
    }

    pub fn locate() -> anyhow::Result<Self> {
        Ok(Self::new(&jiyu_platform::paths::data_dir()?))
    }

    pub fn hook(&self, shell: Shell) -> PathBuf {
        self.dir.join(format!("hook.{}", shell.name()))
    }

    pub fn assigned_url_in(&self, dir: &Path) -> bool {
        let Ok(list) = fs::read_to_string(&self.repos) else {
            return false;
        };
        list.lines()
            .filter(|line| !line.is_empty())
            .any(|root| dir.starts_with(root))
    }

    pub fn changes(&self, assigned: bool, read: impl Fn(&str) -> Option<String>) -> Vec<Change> {
        let mut changes = Vec::new();
        let root = self.root.to_string_lossy().into_owned();
        let bundle = self.bundle.to_string_lossy().into_owned();
        for name in ADDING {
            if read(name).is_none_or(|had| had.is_empty()) {
                changes.push(Change::set(name, &root));
            }
        }
        for name in REPLACING {
            let saved = format!("{SAVED_PREFIX}{name}");
            let had = read(name);
            if assigned {
                if had.as_deref() == Some(bundle.as_str()) {
                    continue;
                }
                changes.push(match had {
                    Some(theirs) => Change::set(&saved, &theirs),
                    None => Change::remove(&saved),
                });
                changes.push(Change::set(name, &bundle));
            } else if had.as_deref() == Some(bundle.as_str()) {
                changes.push(match read(&saved) {
                    Some(theirs) => Change::set(name, &theirs),
                    None => Change::remove(name),
                });
                changes.push(Change::remove(&saved));
            }
        }
        changes
    }

    pub fn outside_a_repo_said(&self, read: impl Fn(&str) -> Option<String>) -> Vec<String> {
        let root = self.root.to_string_lossy();
        let mut trusting = Vec::new();
        let mut kept = Vec::new();
        for name in ADDING {
            let runtimes = list(runtimes_of(name));
            let (trust, them) = if runtimes_of(name).len() == 1 {
                ("trusts", "it")
            } else {
                ("trust", "them")
            };
            match read(name).filter(|had| !had.is_empty()) {
                Some(theirs) if theirs != root => kept.push(format!(
                    "{name} already points at {theirs}, and jiyu leaves it as it is, so {runtimes} \
                     {trust} that file's CAs and not jiyu's root; adding {root} to that file makes \
                     {them} trust jiyu too."
                )),
                _ => trusting.extend_from_slice(runtimes_of(name)),
            }
        }
        let follow = if trusting.is_empty() {
            "Start a dev server in this directory once, and Python, Ruby and curl trust jiyu from \
             then on."
                .to_owned()
        } else {
            format!(
                "{} already {} jiyu here. Start a dev server in this directory once, and \
                 Python, Ruby and curl follow from then on.",
                list(&trusting),
                if trusting.len() == 1 { "trusts" } else { "trust" }
            )
        };
        std::iter::once(follow).chain(kept).collect()
    }

    pub fn write_bundle(&self) -> anyhow::Result<()> {
        let anchors = jiyu_platform::trust::system_certificates().context("reading the system's CAs")?;
        let root =
            fs::read_to_string(&self.root).with_context(|| format!("reading {}", self.root.display()))?;
        write_atomically(&self.bundle, &jiyu_platform::trust::bundle(&anchors, &root))
    }

    pub fn bundle_holds_root(&self) -> bool {
        let (Ok(bundle), Ok(root)) = (fs::read_to_string(&self.bundle), fs::read_to_string(&self.root))
        else {
            return false;
        };
        let packed = |text: &str| text.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let root = packed(&root);
        !root.is_empty() && packed(&bundle).contains(&root)
    }

    pub fn write_repos(&self, records: &[Record]) -> anyhow::Result<()> {
        let mut text = String::new();
        for root in repo_roots(records) {
            let _ = writeln!(text, "{}", root.display());
        }
        write_atomically(&self.repos, &text)
    }

    pub fn write_hooks(&self) -> anyhow::Result<()> {
        for shell in Shell::ALL {
            write_atomically(&self.hook(shell), &hook::script(self, shell))?;
        }
        Ok(())
    }
}

fn runtimes_of(name: &str) -> &'static [&'static str] {
    match name {
        "NODE_EXTRA_CA_CERTS" => &["Node", "Bun"],
        "DENO_CERT" => &["Deno"],
        _ => &[],
    }
}

fn list(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_owned(),
        None => String::new(),
    }
}

pub fn repo_roots(records: &[Record]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = records
        .iter()
        .map(|r| {
            r.key
                .place
                .worktree
                .clone()
                .unwrap_or_else(|| r.key.place.dir.clone())
        })
        .filter(|root| root.parent().is_some() && !root.as_os_str().as_encoded_bytes().contains(&b'\n'))
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

fn write_atomically(path: &Path, text: &str) -> anyhow::Result<()> {
    jiyu_platform::private::write(path, text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

fn quote(path: &Path, shell: Shell) -> String {
    quoted(&path.to_string_lossy(), shell)
}

fn quoted(text: &str, shell: Shell) -> String {
    match shell {
        Shell::Fish => format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'")),
        Shell::Zsh | Shell::Bash => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

pub fn ca_env(changes: &[Change], shell: Shell, bypass: Option<&str>) -> String {
    let bypassed = bypass
        .into_iter()
        .flat_map(|list| proxy::BYPASS.map(|name| Change::set(name, list)));
    let mut out = String::new();
    for change in changes.iter().cloned().chain(bypassed) {
        let name = &change.name;
        let _ = match (change.value, shell) {
            (Some(value), Shell::Fish) => writeln!(out, "set -gx {name} {}", quoted(&value, shell)),
            (Some(value), _) => writeln!(out, "export {name}={}", quoted(&value, shell)),
            (None, Shell::Fish) => writeln!(out, "set -e {name}"),
            (None, _) => writeln!(out, "unset {name}"),
        };
    }
    out
}

pub fn ensure(files: &Files) -> anyhow::Result<()> {
    crate::ca::ensure(&crate::ca::dir()?, crate::tld::current())?;
    if !files.bundle_holds_root() {
        files.write_bundle()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use jiyu_core::name::Origin;
    use jiyu_core::table::{Entry, Holders, Key, Place};

    use super::*;

    fn record(worktree: Option<&str>, dir: &str) -> Record {
        let name = Origin::Plain { dir: "x".into() }.base_name();
        Record {
            key: Key {
                place: Place {
                    worktree: worktree.map(PathBuf::from),
                    branch: None,
                    dir: dir.into(),
                },
                slot: jiyu_core::table::Slot::Port(0),
            },
            entry: Entry {
                base: name.clone(),
                name,
                running: false,
                last_used: 0,
                processes: Holders::default(),
                run: None,
                device: None,
            },
        }
    }

    #[test]
    fn every_variable_jiyu_adds_names_the_runtimes_it_feeds() {
        for name in ADDING {
            assert!(!runtimes_of(name).is_empty(), "{name} names no runtime");
        }
    }

    #[test]
    fn outside_a_repo_only_the_runtimes_whose_variable_points_at_jiyu_are_said_to_trust_it() {
        let files = Files::new(Path::new("/d"));
        let root = files.root.to_string_lossy().into_owned();

        let unset = files.outside_a_repo_said(|_| None);
        assert_eq!(unset.len(), 1, "{unset:?}");
        assert!(
            unset[0].starts_with("Node, Bun and Deno already trust jiyu here."),
            "{unset:?}"
        );

        let jiyus = files.outside_a_repo_said(|name| {
            Some(if name == "DENO_CERT" {
                root.clone()
            } else {
                String::new()
            })
        });
        assert_eq!(
            jiyus, unset,
            "an empty value is set by jiyu, and jiyu's own root is already jiyu's"
        );

        let company = files.outside_a_repo_said(|name| {
            (name == "NODE_EXTRA_CA_CERTS").then(|| "/etc/company/ca.pem".to_owned())
        });
        assert!(
            company[0].starts_with("Deno already trusts jiyu here."),
            "{company:?}"
        );
        assert_eq!(company.len(), 2, "{company:?}");
        assert!(
            company[1].contains("NODE_EXTRA_CA_CERTS already points at /etc/company/ca.pem"),
            "{company:?}"
        );
        assert!(
            company[1].contains("Node and Bun trust that file's CAs and not jiyu's root"),
            "{company:?}"
        );
        assert!(
            company[1].contains(&format!("adding {root} to that file")),
            "{company:?}"
        );

        let neither = files.outside_a_repo_said(|_| Some("/etc/company/ca.pem".to_owned()));
        assert!(
            !neither.iter().any(|line| line.contains("jiyu here")),
            "{neither:?}"
        );
        assert!(
            neither[0].starts_with("Start a dev server in this directory once"),
            "{neither:?}"
        );
        assert!(
            neither[2].contains("so Deno trusts that file's CAs"),
            "{neither:?}"
        );
        assert_eq!(neither.len(), 3, "{neither:?}");
    }

    #[test]
    fn a_shell_is_known_by_the_end_of_its_path_and_names_its_hook() {
        assert_eq!(Shell::from_name("/bin/zsh"), Some(Shell::Zsh));
        assert_eq!(Shell::from_name("/opt/homebrew/bin/bash"), Some(Shell::Bash));
        assert_eq!(Shell::from_name("fish"), Some(Shell::Fish));
        assert_eq!(Shell::from_name("/bin/sh"), None);
        let files = Files::new(Path::new("/d"));
        assert_eq!(files.hook(Shell::Zsh), Path::new("/d/ssr/hook.zsh"));
        assert_eq!(files.hook(Shell::Bash), Path::new("/d/ssr/hook.bash"));
        assert_eq!(files.hook(Shell::Fish), Path::new("/d/ssr/hook.fish"));
    }

    #[test]
    fn a_worktree_counts_once_and_directories_outside_git_count_too() {
        let roots = repo_roots(&[
            record(Some("/src/shop"), "/src/shop/apps/web"),
            record(Some("/src/shop"), "/src/shop/apps/api"),
            record(None, "/tmp/site"),
        ]);
        assert_eq!(roots, [PathBuf::from("/src/shop"), PathBuf::from("/tmp/site")]);
    }

    #[test]
    fn a_root_that_would_be_read_back_as_two_lines_is_left_out() {
        let data = tempfile::tempdir().unwrap();
        let files = Files::new(data.path());
        files
            .write_repos(&[
                record(None, "/tmp/site\n/Users"),
                record(Some("/src/shop"), "/src/shop/apps/web"),
            ])
            .unwrap();
        assert_eq!(fs::read_to_string(&files.repos).unwrap(), "/src/shop\n");
        assert!(!files.assigned_url_in(Path::new("/Users/someone/work")));
        assert!(!files.assigned_url_in(Path::new("/tmp/site")));
    }

    #[test]
    fn the_repositories_written_are_the_ones_a_shell_finds_itself_in() {
        let data = tempfile::tempdir().unwrap();
        let files = Files::new(data.path());
        files
            .write_repos(&[
                record(Some("/src/shop"), "/src/shop/apps/web"),
                record(None, "/tmp/site"),
            ])
            .unwrap();
        assert_eq!(
            fs::read_to_string(&files.repos).unwrap(),
            "/src/shop\n/tmp/site\n"
        );
        assert!(files.assigned_url_in(Path::new("/src/shop/apps/web")));
    }

    pub(super) fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn named(changes: &[Change]) -> Vec<&str> {
        changes.iter().map(|c| c.name.as_str()).collect()
    }

    pub(super) fn value<'c>(changes: &'c [Change], name: &str) -> Option<&'c str> {
        changes
            .iter()
            .find(|c| c.name == name)
            .expect("the variable is changed")
            .value
            .as_deref()
    }

    #[test]
    fn the_replacing_variables_go_only_where_jiyu_has_a_url() {
        let files = Files::new(Path::new("/d"));
        let outside = files.changes(false, env(&[]));
        assert_eq!(named(&outside), ["NODE_EXTRA_CA_CERTS", "DENO_CERT"]);

        let inside = files.changes(true, env(&[]));
        assert_eq!(value(&inside, "NODE_EXTRA_CA_CERTS"), Some("/d/ca/root.pem"));
        for name in REPLACING {
            assert_eq!(value(&inside, name), Some("/d/ssr/bundle.pem"), "{name}");
        }
    }

    #[test]
    fn a_value_the_user_already_had_is_left_alone() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(true, env(&[("NODE_EXTRA_CA_CERTS", "/corp.pem")]));
        assert!(!named(&changes).contains(&"NODE_EXTRA_CA_CERTS"), "{changes:?}");
        let empty = files.changes(true, env(&[("DENO_CERT", "")]));
        assert_eq!(value(&empty, "DENO_CERT"), Some("/d/ca/root.pem"));
    }

    #[test]
    fn what_a_replacing_variable_held_is_recorded_before_it_goes() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(true, env(&[("SSL_CERT_FILE", "/corp.pem")]));
        assert_eq!(value(&changes, "_JIYU_SAVED_SSL_CERT_FILE"), Some("/corp.pem"));
        assert_eq!(value(&changes, "SSL_CERT_FILE"), Some("/d/ssr/bundle.pem"));
        let bare = files.changes(true, env(&[]));
        assert_eq!(value(&bare, "_JIYU_SAVED_CURL_CA_BUNDLE"), None);
        let again = files.changes(
            true,
            env(&[
                ("SSL_CERT_FILE", "/d/ssr/bundle.pem"),
                ("_JIYU_SAVED_SSL_CERT_FILE", "/corp.pem"),
            ]),
        );
        assert!(!named(&again).contains(&"_JIYU_SAVED_SSL_CERT_FILE"), "{again:?}");
        assert!(!named(&again).contains(&"SSL_CERT_FILE"), "{again:?}");
    }

    #[test]
    fn a_bundle_inherited_from_inside_a_repository_is_given_back() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(
            false,
            env(&[
                ("SSL_CERT_FILE", "/d/ssr/bundle.pem"),
                ("_JIYU_SAVED_SSL_CERT_FILE", "/corp.pem"),
            ]),
        );
        assert_eq!(value(&changes, "SSL_CERT_FILE"), Some("/corp.pem"));
        assert_eq!(value(&changes, "_JIYU_SAVED_SSL_CERT_FILE"), None);
        let bare = files.changes(false, env(&[("CURL_CA_BUNDLE", "/d/ssr/bundle.pem")]));
        assert_eq!(value(&bare, "CURL_CA_BUNDLE"), None);
        let theirs = files.changes(false, env(&[("CURL_CA_BUNDLE", "/corp.pem")]));
        assert!(!named(&theirs).contains(&"CURL_CA_BUNDLE"), "{theirs:?}");
    }

    #[test]
    fn the_list_of_repositories_decides_and_a_sibling_is_not_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        assert!(!files.assigned_url_in(Path::new("/src/shop")));
        fs::create_dir_all(&files.dir).unwrap();
        fs::write(&files.repos, "  \n/src/shop\n\n/tmp/site\n").unwrap();
        assert!(files.assigned_url_in(Path::new("/src/shop")));
        assert!(files.assigned_url_in(Path::new("/src/shop/apps/web")));
        assert!(files.assigned_url_in(Path::new("/tmp/site")));
        assert!(!files.assigned_url_in(Path::new("/src/shop-2")));
        assert!(!files.assigned_url_in(Path::new("/src")));
        assert!(!files.assigned_url_in(Path::new("/elsewhere")));
    }

    #[test]
    fn the_files_jiyu_keeps_for_the_shell_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        files.write_repos(&[]).unwrap();
        files.write_hooks().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&files.dir), 0o700);
        assert_eq!(mode(&files.repos), 0o600);
        for shell in Shell::ALL {
            assert_eq!(mode(&files.hook(shell)), 0o600, "{}", shell.name());
        }
    }

    #[test]
    fn the_bundle_written_holds_the_systems_cas_and_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        fs::create_dir_all(files.root.parent().unwrap()).unwrap();
        fs::create_dir_all(&files.dir).unwrap();
        assert!(files.write_bundle().is_err(), "no root yet");

        let root = "-----BEGIN CERTIFICATE-----\nAAAABBBB\nCCCC\n-----END CERTIFICATE-----\n";
        fs::write(&files.root, root).unwrap();
        files.write_bundle().unwrap();
        assert!(files.bundle_holds_root());
        let bundle = fs::read_to_string(&files.bundle).unwrap();
        assert!(bundle.matches("BEGIN CERTIFICATE").count() > 1);
    }

    #[test]
    fn a_bundle_counts_as_current_only_while_it_holds_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        fs::create_dir_all(files.root.parent().unwrap()).unwrap();
        fs::create_dir_all(&files.dir).unwrap();
        let root = "-----BEGIN CERTIFICATE-----\nAAAABBBB\nCCCC\n-----END CERTIFICATE-----\n";
        let other = "-----BEGIN CERTIFICATE-----\nZZZZYYYY\n-----END CERTIFICATE-----\n";
        fs::write(&files.root, root).unwrap();
        assert!(!files.bundle_holds_root(), "no bundle yet");

        fs::write(&files.bundle, format!("{other}{root}")).unwrap();
        assert!(files.bundle_holds_root());
        fs::write(
            &files.bundle,
            "-----BEGIN CERTIFICATE-----\nAAAABBBBCCCC\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        assert!(files.bundle_holds_root(), "the same root wrapped differently");

        fs::write(&files.bundle, other).unwrap();
        assert!(
            !files.bundle_holds_root(),
            "a bundle from before the CA was renewed"
        );
    }

    #[test]
    fn ca_env_writes_the_changes_and_nothing_else() {
        let files = Files::new(Path::new("/d"));
        let sh = ca_env(&files.changes(true, env(&[])), Shell::Zsh, None);
        assert!(
            sh.contains("export NODE_EXTRA_CA_CERTS='/d/ca/root.pem'\n"),
            "{sh}"
        );
        assert!(sh.contains("export SSL_CERT_FILE='/d/ssr/bundle.pem'\n"), "{sh}");
        assert!(sh.contains("unset _JIYU_SAVED_SSL_CERT_FILE\n"), "{sh}");
        let fish = ca_env(&files.changes(true, env(&[])), Shell::Fish, None);
        assert!(fish.contains("set -gx DENO_CERT '/d/ca/root.pem'\n"), "{fish}");
        assert!(fish.contains("set -e _JIYU_SAVED_SSL_CERT_FILE\n"), "{fish}");
        let outside = ca_env(&files.changes(false, env(&[])), Shell::Zsh, Some(".localhost"));
        for name in REPLACING {
            assert!(!outside.contains(name), "{name} in {outside}");
        }
        assert!(!outside.contains(SAVED_PREFIX), "{outside}");
        assert_eq!(outside.lines().count(), ADDING.len() + proxy::BYPASS.len());
    }

    #[test]
    fn ca_env_carries_the_proxy_bypass_list_when_there_is_one() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(true, env(&[]));
        assert!(!ca_env(&changes, Shell::Zsh, None).contains("NO_PROXY"));
        let sh = ca_env(&changes, Shell::Zsh, Some(".internal.corp,.localhost"));
        assert!(
            sh.contains("export NO_PROXY='.internal.corp,.localhost'\n"),
            "{sh}"
        );
        assert!(
            sh.contains("export no_proxy='.internal.corp,.localhost'\n"),
            "{sh}"
        );
        let fish = ca_env(&changes, Shell::Fish, Some(".localhost"));
        assert!(fish.contains("set -gx NO_PROXY '.localhost'\n"), "{fish}");
        assert!(fish.contains("set -gx no_proxy '.localhost'\n"), "{fish}");
    }
}
