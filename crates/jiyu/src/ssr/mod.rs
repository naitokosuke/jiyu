//! CA variables that make SSR runtimes trust jiyu's CA (ADR 0009).
//!
//! Variables that add to a runtime's default CAs point at jiyu's root and
//! are set everywhere: they change nothing for names outside jiyu's, which
//! the name constraints keep the root from vouching for (ADR 0015).
//! Variables that replace the default CAs point at a bundle of the system's
//! CAs plus jiyu's root, and are set only inside repositories where jiyu
//! assigned a URL, so other tools keep following the OS's CAs. What they
//! replace is kept, so it can be put back.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::Record;

pub mod hook;
pub mod proxy;
pub mod runtimes;

pub use hook::{
    Installed, Removed, install, is_installed, managed, not_sourced, shells_in_use, startup_file,
    startup_line, uninstall,
};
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

    /// Where home-manager takes the hook line, for when it owns the
    /// startup file and jiyu cannot add the line itself.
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
                    continue; // Already jiyu's, so there is nothing of the user's to record.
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

    /// It is not concatenated: after the registration the OS hands it back
    /// too, and it was in the bundle twice (#187).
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
        .filter(|root| root.parent().is_some())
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

pub const URL_VAR: &str = "JIYU_URL";

pub const NAME_VAR: &str = "JIYU_NAME";

const NAMING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

pub async fn run(command: &[String]) -> anyhow::Result<std::process::ExitCode> {
    use std::os::unix::process::CommandExt;

    let (program, args) = command
        .split_first()
        .context("give the command to run after `--`, as in `jiyu run -- pnpm dev`")?;
    let files = Files::locate()?;
    ensure(&files)?;
    let mut child = std::process::Command::new(program);
    child.args(args);
    let bypass = proxy::bypass_here(crate::tld::current().as_str());
    // A dev server that renames itself writes over the region holding both
    // its command line and its environment, and the marker below goes with
    // it — which is every Rails application, because Puma does this (#127).
    let line = command.join(" ");
    if let Err(err) = mark_this_run(&line) {
        #[allow(clippy::print_stderr, reason = "the CLI talks to the user on the terminal")]
        {
            eprintln!(
                "jiyu: could not leave a mark for this run ({err}); a server that renames itself may get no URL"
            );
        }
    }
    let named = name_this_run(line).await;
    let here = std::env::current_dir().unwrap_or_default();
    let assigned = named.is_some() || files.assigned_url_in(&here);
    let ca = files.changes(assigned, |name| std::env::var(name).ok());
    apply(&mut child, &child_env(bypass.as_deref(), named.as_ref(), ca));
    let err = child.exec();
    Err(not_run(program, err))
}

fn not_run(program: &str, err: std::io::Error) -> anyhow::Error {
    if err.kind() == std::io::ErrorKind::NotFound {
        if let Some(interpreter) = found(program).as_deref().and_then(interpreter_of) {
            return anyhow::anyhow!(
                "running {program}: it is there, but {interpreter}, the interpreter its first line \
                 names, is not; install it there or change that line"
            );
        }
        return anyhow::anyhow!(
            "running {program}: there is no such command; check its spelling, and that it is installed and on PATH"
        );
    }
    anyhow::Error::new(err).context(format!("running {program}"))
}

fn found(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(PathBuf::from(program)).filter(|path| path.is_file());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}

fn interpreter_of(path: &Path) -> Option<String> {
    use std::io::Read as _;

    let mut start = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(256)
        .read_to_end(&mut start)
        .ok()?;
    let line = start.strip_prefix(b"#!")?;
    let line = line.split(|&b| b == b'\n').next()?;
    let line = String::from_utf8_lossy(line);
    let interpreter = line.split([' ', '\t']).find(|word| !word.is_empty())?;
    (!Path::new(interpreter).exists()).then(|| interpreter.escape_debug().to_string())
}

/// 起動への非介在 states this as a closed list, so it is assembled in one
/// function rather than along the way: `run` applies what this returns and
/// changes nothing else, and [`admitted`] is the list itself, held against
/// this function by a test (ADR 0027).
///
/// Two kinds, and the requirement counts kinds rather than names:
///
/// - What corrects an outside default for jiyu's names alone — the bypass
///   list here (`bypass`, ADR 0026) and the CA variables (`ca`, ADR 0009).
///   These change how a client behaves, so each one is argued for
///   separately.
/// - What jiyu says about jiyu to a process it started itself — the marker
///   the daemon reads back (ADR 0023) and the name this run is being given,
///   which the process itself may read (ADR 0027). Neither changes anything
///   for a process that does not read it.
fn child_env(bypass: Option<&str>, named: Option<&jiyu_api::Reserved>, ca: Vec<Change>) -> Vec<Change> {
    let mut changes = Vec::new();
    // jiyu's own child, so this is not an interposition: the command the
    // user typed is unchanged, and the only thing said to it is that jiyu's
    // own names are not the proxy's business (ADR 0026).
    if let Some(list) = bypass {
        changes.extend(proxy::BYPASS.map(|name| Change::set(name, list)));
    }
    // Inherited by everything the command starts, so the daemon knows the
    // server it ends up listening on was meant as one (ADR 0023).
    changes.push(Change::set(jiyu_platform::listen::RUN_MARKER, "1"));
    // Set or taken out, never left as it came: a `jiyu run` inside a
    // `jiyu run` would otherwise leave the outer server's name in the inner
    // one's environment, which is the silent kind of wrong this is here to
    // end (ADR 0027).
    changes.push(match named {
        Some(reserved) => Change::set(URL_VAR, &reserved.url),
        None => Change::remove(URL_VAR),
    });
    changes.push(match named {
        Some(reserved) => Change::set(NAME_VAR, &reserved.host),
        None => Change::remove(NAME_VAR),
    });
    changes.extend(ca);
    changes
}

/// Whether 起動への非介在's list admits `name` in the child's environment.
///
/// The list is the requirement's, written out: a variable it does not name
/// has to go through the door ADR 0026 and ADR 0027 went through before it
/// can appear here (#184).
fn admitted(name: &str) -> bool {
    proxy::BYPASS.contains(&name)
        || ADDING.contains(&name)
        || REPLACING.contains(&name)
        || name
            .strip_prefix(SAVED_PREFIX)
            .is_some_and(|replaced| REPLACING.contains(&replaced))
        || name == jiyu_platform::listen::RUN_MARKER
        || name == URL_VAR
        || name == NAME_VAR
}

/// Puts `changes` in the environment the child will be started with.
///
/// The single door into that environment, so that [`admitted`] is a
/// question asked of all of it and not of whatever a reader remembers to
/// check (#184).
fn apply(child: &mut std::process::Command, changes: &[Change]) {
    for change in changes {
        debug_assert!(
            admitted(&change.name),
            "{} is not in 起動への非介在's list",
            change.name
        );
        match &change.value {
            Some(value) => child.env(&change.name, value),
            None => child.env_remove(&change.name),
        };
    }
}

/// Leaves the mark `jiyu run` is recognised by when the command it starts
/// loses the environment marker (`crate::runmark`).
fn mark_this_run(command: &str) -> anyhow::Result<()> {
    crate::runmark::Marks::located()?.mark_self(command)?;
    Ok(())
}

/// Asks the daemon for the name jiyu gives the dev server this run is about
/// to be, for [`child_env`] to tell the child.
///
/// The name cannot be worked out here: it is settled when a port is seen,
/// and two servers in one directory differ by nothing else. So the daemon
/// is asked to hold one against the mark this run just left, and hands it
/// to the port that turns up wearing it (#148).
///
/// `command` goes with the request because it is what the daemon has to
/// tell this run from the other dev server in the same directory before
/// either has a port (`jiyu_core::table::Entry::run`).
///
/// Where no name comes back, `None` is the answer rather than a guessed
/// one, and `child_env` takes the variables out. The command still runs —
/// it is the user's, not jiyu's — and a `process.env.JIYU_URL` that is
/// unset is a value a config can test, while a URL that reaches nothing is
/// one it cannot.
///
/// Whether a name came back answers a second question too: a name held for
/// this run is jiyu assigning a URL where it runs, which is what the
/// replacing CA variables are fenced to (`Files::changes`).
async fn name_this_run(command: String) -> Option<jiyu_api::Reserved> {
    let mark = crate::runmark::Marks::of_this_process()?; // No mark was left, so nothing can be held against one.
    let dir = std::env::current_dir().ok()?;
    let socket = jiyu_platform::paths::control_socket().ok()?;
    let asked = jiyu_api::Reserve {
        process: mark,
        dir,
        command,
    };
    let named = tokio::time::timeout(NAMING_TIMEOUT, crate::client::reserve(&socket, &asked)).await;
    match named {
        Ok(Ok(reserved)) => Some(reserved),
        // The daemon is the only thing that can name a dev server, so
        // without one there is no name to give. Said once, because a
        // config that reads the variable will otherwise fail further on
        // and blame itself.
        Ok(Err(err)) => {
            let why = match err.downcast_ref::<crate::client::NoAnswer>() {
                Some(no_answer) => format!("no jiyu daemon answers at {}", no_answer.socket().display()),
                None => crate::report::said(&err),
            };
            warn(&format!(
                "no {URL_VAR} for this run ({why}); `jiyu doctor` tells what is wrong"
            ));
            None
        }
        Err(_) => {
            warn(&format!(
                "no {URL_VAR} for this run: the daemon did not answer within {}s",
                NAMING_TIMEOUT.as_secs()
            ));
            None
        }
    }
}

#[allow(clippy::print_stderr, reason = "the CLI talks to the user on the terminal")]
fn warn(message: &str) {
    eprintln!("jiyu: {message}");
}

#[cfg(test)]
mod tests {
    use jiyu_core::name::Origin;
    use jiyu_core::table::{Entry, Holders, Key, Place};

    use super::*;

    #[test]
    fn a_command_that_is_not_there_is_named() {
        let said = format!(
            "{:#}",
            not_run("pnpx", std::io::Error::from(std::io::ErrorKind::NotFound))
        );
        assert!(said.starts_with("running pnpx: "), "{said}");
        assert!(said.contains("on PATH"), "{said}");
        let said = format!(
            "{:#}",
            not_run(
                "./dev",
                std::io::Error::from(std::io::ErrorKind::PermissionDenied)
            )
        );
        assert!(said.starts_with("running ./dev: "), "{said}");
    }

    fn script(dir: &Path, contents: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let source = dir.join("dev.txt");
        fs::write(&source, contents).unwrap();
        let script = dir.join("dev");
        let copied = std::process::Command::new("cp")
            .arg(&source)
            .arg(&script)
            .status()
            .unwrap();
        assert!(copied.success(), "cp {} {}", source.display(), script.display());
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn a_script_whose_interpreter_is_missing_is_not_called_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let script = script(tmp.path(), "#!/nonexistent/interp -w\nputs 1\n");
        let err = std::process::Command::new(&script).status().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let program = script.to_str().unwrap();
        let said = format!("{:#}", not_run(program, err));
        assert!(said.contains("/nonexistent/interp,"), "{said}");
        assert!(!said.contains("no such command"), "{said}");

        let gone = tmp.path().join("gone");
        let said = format!(
            "{:#}",
            not_run(
                gone.to_str().unwrap(),
                std::io::Error::from(std::io::ErrorKind::NotFound)
            )
        );
        assert!(said.contains("no such command"), "{said}");
    }

    #[test]
    fn a_script_with_crlf_line_endings_names_the_stray_carriage_return() {
        let tmp = tempfile::tempdir().unwrap();
        let script = script(tmp.path(), "#!/bin/sh\r\necho 1\r\n");
        let err = std::process::Command::new(&script).status().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let said = format!("{:#}", not_run(script.to_str().unwrap(), err));
        assert!(said.contains("/bin/sh\\r,"), "{said}");
        assert!(!said.contains("no such command"), "{said}");
    }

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

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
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

    fn value<'c>(changes: &'c [Change], name: &str) -> Option<&'c str> {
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
        // An empty value is not a value: it is what a shell leaves behind.
        let empty = files.changes(true, env(&[("DENO_CERT", "")]));
        assert_eq!(value(&empty, "DENO_CERT"), Some("/d/ca/root.pem"));
    }

    #[test]
    fn what_a_replacing_variable_held_is_recorded_before_it_goes() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(true, env(&[("SSL_CERT_FILE", "/corp.pem")]));
        assert_eq!(value(&changes, "_JIYU_SAVED_SSL_CERT_FILE"), Some("/corp.pem"));
        assert_eq!(value(&changes, "SSL_CERT_FILE"), Some("/d/ssr/bundle.pem"));
        // Nothing there before means the record has to go, not stay: a
        // stale one would be restored over a variable that had no value.
        let bare = files.changes(true, env(&[]));
        assert_eq!(value(&bare, "_JIYU_SAVED_CURL_CA_BUNDLE"), None);
        // Already jiyu's: there is nothing of the user's to record, and
        // recording jiyu's own value is how the hook would put the bundle
        // back when it should have removed it.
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
        // With nothing recorded, the variable goes rather than keeping a
        // path the user never chose.
        let bare = files.changes(false, env(&[("CURL_CA_BUNDLE", "/d/ssr/bundle.pem")]));
        assert_eq!(value(&bare, "CURL_CA_BUNDLE"), None);
        // Someone else's value is not jiyu's to touch.
        let theirs = files.changes(false, env(&[("CURL_CA_BUNDLE", "/corp.pem")]));
        assert!(!named(&theirs).contains(&"CURL_CA_BUNDLE"), "{theirs:?}");
    }

    #[test]
    fn the_list_of_repositories_decides_and_a_sibling_is_not_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        assert!(!files.assigned_url_in(Path::new("/src/shop")));
        fs::create_dir_all(&files.dir).unwrap();
        fs::write(&files.repos, "/src/shop\n/tmp/site\n").unwrap();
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

    fn reserved() -> jiyu_api::Reserved {
        jiyu_api::Reserved {
            url: "https://laravel.main.shop.localhost".to_owned(),
            host: "laravel.main.shop.localhost".to_owned(),
        }
    }

    const FOUND: [&[(&str, &str)]; 3] = [
        &[],
        &[
            ("NODE_EXTRA_CA_CERTS", "/corp.pem"),
            ("SSL_CERT_FILE", "/corp.pem"),
        ],
        &[
            ("SSL_CERT_FILE", "/d/ssr/bundle.pem"),
            ("_JIYU_SAVED_SSL_CERT_FILE", "/corp.pem"),
        ],
    ];

    fn every_name() -> std::collections::BTreeSet<String> {
        let files = Files::new(Path::new("/d"));
        let mut names = std::collections::BTreeSet::new();
        let mut every_ca = Vec::new();
        for found in FOUND {
            for assigned in [true, false] {
                every_ca.push(files.changes(assigned, env(found)));
            }
        }
        for ca in every_ca {
            for bypass in [None, Some(".localhost")] {
                for named in [None, Some(reserved())] {
                    let mut child = std::process::Command::new("true");
                    apply(&mut child, &child_env(bypass, named.as_ref(), ca.clone()));
                    let set = child.get_envs();
                    names.extend(set.map(|(name, _)| name.to_string_lossy().into_owned()));
                }
            }
        }
        names
    }

    #[test]
    fn run_puts_only_the_variables_the_requirements_name_in_the_child() {
        let names = every_name();
        for name in &names {
            assert!(admitted(name), "{name} is not in 起動への非介在's list");
        }
        let listed: std::collections::BTreeSet<String> = proxy::BYPASS
            .into_iter()
            .chain(ADDING)
            .chain(REPLACING)
            .map(str::to_owned)
            .chain(REPLACING.map(|name| format!("{SAVED_PREFIX}{name}")))
            .chain([
                jiyu_platform::listen::RUN_MARKER.to_owned(),
                URL_VAR.to_owned(),
                NAME_VAR.to_owned(),
            ])
            .collect();
        assert_eq!(names, listed);
        // The list is closed, not a function that says yes: a variable of
        // the same family that nothing has argued for is refused.
        assert!(!admitted("JIYU_PORT"));
        assert!(!admitted("VITE_JIYU_URL"));
        assert!(!admitted("_JIYU_SAVED_NODE_EXTRA_CA_CERTS"));
    }

    #[test]
    fn the_name_is_either_this_runs_own_or_taken_out() {
        let with = child_env(None, Some(&reserved()), Vec::new());
        assert_eq!(value(&with, URL_VAR), Some("https://laravel.main.shop.localhost"));
        assert_eq!(value(&with, NAME_VAR), Some("laravel.main.shop.localhost"));
        let without = child_env(None, None, Vec::new());
        assert_eq!(value(&without, URL_VAR), None);
        assert_eq!(value(&without, NAME_VAR), None);
        // The marker is not conditional on a name: what it is read for is
        // the port that turns up, which a run without a name still has.
        assert_eq!(value(&without, jiyu_platform::listen::RUN_MARKER), Some("1"));
    }
}
