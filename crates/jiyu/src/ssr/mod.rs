//! CA variables that make SSR runtimes trust jiyu's CA (ADR 0009).
//!
//! Variables that add to a runtime's default CAs point at jiyu's root and
//! are set everywhere: they change nothing for names outside jiyu's, which
//! the name constraints keep the root from vouching for (ADR 0015).
//! Variables that replace the default CAs point at a bundle of the system's
//! CAs plus jiyu's root, and are set only inside repositories where jiyu
//! assigned a URL, so other tools keep following the OS's CAs. What they
//! replace is kept, so it can be put back.
//!
//! Shells get them from a hook that `jiyu init` sources from their startup
//! files. The hook is plain shell: it reads the list of repositories the
//! daemon writes, so starting a shell never runs jiyu. `jiyu run` and
//! `jiyu ca-env` ask the same question of the same list (`Files::changes`),
//! because a user who mixes the routes would otherwise get whichever
//! answer came last (#187).
//!
//! Those same three routes — the hook, `jiyu run`, and `jiyu ca-env` —
//! carry one variable that is not about CAs at all: the proxy bypass
//! list, so that a proxy configured in the environment does not take
//! jiyu's names somewhere that has never heard of them (`proxy`,
//! ADR 0026).
//!
//! `jiyu run` alone carries two more, and they are a different kind of
//! thing: `JIYU_URL` and `JIYU_NAME` tell the process jiyu started the name
//! jiyu is giving it, which changes nothing for a process that does not
//! read them (ADR 0027). What the whole of that environment may be is
//! [`admitted`], held against [`child_env`] by a test (#184).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::Record;

pub mod hook;
pub mod proxy;
pub mod runtimes;

pub use hook::{
    Installed, Removed, install, is_installed, shells_in_use, startup_file, startup_line, uninstall,
};
pub use runtimes::{Runtime, runtimes};

/// Variables that add jiyu's root to the runtime's default CAs.
pub const ADDING: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "DENO_CERT"];

/// Variables that replace the runtime's default CAs.
pub const REPLACING: [&str; 3] = ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"];

/// Prefix of the variables where each replaced value is kept, so it can be
/// put back when the shell leaves the repository, even in a shell that
/// inherited jiyu's value from its parent (as direnv's `DIRENV_DIFF`).
///
/// All three routes write it. `jiyu ca-env` cannot undo anything itself —
/// its output is `export`, which outlives the directory it was run in — so
/// the hook is what undoes it later, and it can only do that from what is
/// recorded here (#187).
const SAVED_PREFIX: &str = "_JIYU_SAVED_";

/// Marks the line jiyu adds to a shell startup file.
///
/// The wording is how an installed line is recognised again, so it stays
/// as it is even though the hook now carries the proxy bypass list too
/// (ADR 0026): changing it would leave every line already in a startup
/// file unrecognised, and `jiyu init` would add a second one.
pub const MARKER: &str = "# added by jiyu init (SSR CA variables)";

/// One change the CA variables need in an environment.
///
/// Taking a variable out is as much of an answer as setting one: a shell
/// that carries jiyu's bundle where jiyu has no URL has to lose it, or every
/// tool it starts keeps following jiyu's CA list instead of the OS's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub name: String,
    /// The value to set, or `None` to take the variable out.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
}

/// Where the CA variables' files live.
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

    /// Whether jiyu has assigned a URL in a repository `dir` is inside,
    /// which is where the replacing variables apply (ADR 0009).
    ///
    /// The same file and the same question as the hook's, so that the three
    /// routes cannot disagree about one directory. The daemon writes
    /// physical paths and `current_dir` gives one, so neither side has to
    /// resolve links. `starts_with` compares whole components, so a sibling
    /// named `shop-2` is not inside `shop`.
    pub fn assigned_url_in(&self, dir: &Path) -> bool {
        let Ok(list) = fs::read_to_string(&self.repos) else {
            return false;
        };
        list.lines()
            .filter(|line| !line.is_empty())
            .any(|root| dir.starts_with(root))
    }

    /// What the CA variables need changed in an environment, as `jiyu run`
    /// and `jiyu ca-env` change it.
    ///
    /// `assigned` says whether jiyu has a URL for where this is going, which
    /// is what fences the replacing variables; `read` stands in for the
    /// environment the changes are going into. Reading the real environment
    /// in a test is what made a check pass on macOS and fail in CI (#162),
    /// and this is a function of an environment, so the same mistake is one
    /// line away.
    ///
    /// The rules are the hook's, because a user who mixes the routes must
    /// not get a different answer from whichever ran last (#187):
    ///
    /// - An adding variable is set only where there is nothing to lose. A
    ///   machine that carries a corporate root in `NODE_EXTRA_CA_CERTS`
    ///   has it there for a reason, and Node reads one file, so writing
    ///   jiyu's path over it would stop the company's own dev API
    ///   verifying — a name that is not jiyu's, which is the one thing
    ///   these variables promise not to touch.
    /// - A replacing variable is set only where jiyu has a URL, and what it
    ///   replaced is recorded under [`SAVED_PREFIX`] for the hook to put
    ///   back. Where jiyu has no URL, one still naming jiyu's bundle is put
    ///   back from that record, which is what a shell needs when it
    ///   inherited the value from a parent that was inside a repository.
    pub fn changes(&self, assigned: bool, read: impl Fn(&str) -> Option<String>) -> Vec<Change> {
        // The files both kinds point at are made by `ensure` before any of
        // this is used, so their existence is not asked about again here —
        // unlike in the hook, which runs in shells jiyu never started.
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

    /// Writes the bundle of the system's CAs and jiyu's root. Made again at
    /// every daemon start so it follows the OS's CAs.
    ///
    /// jiyu's root is named separately because the OS only knows about it
    /// once `jiyu trust` has registered it, and SSR has to work before that.
    /// It is not concatenated: after the registration the OS hands it back
    /// too, and it was in the bundle twice (#187).
    pub fn write_bundle(&self) -> anyhow::Result<()> {
        let anchors = jiyu_platform::trust::system_certificates().context("reading the system's CAs")?;
        let root =
            fs::read_to_string(&self.root).with_context(|| format!("reading {}", self.root.display()))?;
        write_atomically(&self.bundle, &jiyu_platform::trust::bundle(&anchors, &root))
    }

    /// Writes the repositories where replacing variables apply.
    pub fn write_repos(&self, records: &[Record]) -> anyhow::Result<()> {
        let mut text = String::new();
        for root in repo_roots(records) {
            let _ = writeln!(text, "{}", root.display());
        }
        write_atomically(&self.repos, &text)
    }

    /// Writes the hook scripts for every shell. The daemon does this at
    /// start, so a new jiyu brings its new hook without editing startup files.
    pub fn write_hooks(&self) -> anyhow::Result<()> {
        for shell in Shell::ALL {
            write_atomically(&self.hook(shell), &hook::script(self, shell))?;
        }
        Ok(())
    }
}

/// Worktree roots, or directories outside Git, with a URL, most specific
/// last is not needed: the hook only asks whether the working directory is
/// inside any of them.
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
    let dir = path.parent().expect("the file has a directory");
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Single-quotes `path` for sh, zsh, bash, and fish.
fn quote(path: &Path) -> String {
    quoted(&path.to_string_lossy())
}

/// Single-quotes `text` for sh, zsh, bash, and fish.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `jiyu ca-env`: code that makes `changes` and nothing else, for `eval`.
///
/// `bypass` is the value the proxy bypass variables take in the shell this
/// is about to be evaluated in (ADR 0026), or `None` when jiyu's names
/// already skip the proxy. It is worked out by the caller, from that
/// shell's own environment: `jiyu ca-env` is the shell's child, so the
/// list it inherits is the list `eval` will replace, and appending to it
/// here keeps the output literal rather than shell that has to re-read the
/// variable. The changes come from the caller for the same reason — they
/// are about the shell's own environment and its own directory.
pub fn ca_env(changes: &[Change], shell: Shell, bypass: Option<&str>) -> String {
    let bypassed = bypass
        .into_iter()
        .flat_map(|list| proxy::BYPASS.map(|name| Change::set(name, list)));
    let mut out = String::new();
    for change in changes.iter().cloned().chain(bypassed) {
        let name = &change.name;
        let _ = match (change.value, shell) {
            (Some(value), Shell::Fish) => writeln!(out, "set -gx {name} {}", quoted(&value)),
            (Some(value), _) => writeln!(out, "export {name}={}", quoted(&value)),
            (None, Shell::Fish) => writeln!(out, "set -e {name}"),
            (None, _) => writeln!(out, "unset {name}"),
        };
    }
    out
}

pub fn ensure(files: &Files) -> anyhow::Result<()> {
    crate::ca::ensure(&crate::ca::dir()?)?;
    if !files.bundle.is_file() {
        files.write_bundle()?;
    }
    Ok(())
}

/// The whole origin of the dev server this run is about to start:
/// `https://laravel.main.shop.localhost`. What goes into Vite's
/// `server.origin` and into an asset tag.
pub const URL_VAR: &str = "JIYU_URL";

/// The host alone, for a config that builds its own URL or adds the name to
/// an allowlist.
pub const NAME_VAR: &str = "JIYU_NAME";

/// How long `jiyu run` waits for the daemon to name the server it is about
/// to start.
///
/// The daemon answers over a Unix socket on this machine, so this is not a
/// budget: it is the bound on how long a daemon that has stopped answering
/// may hold up a command that is the user's, not jiyu's.
const NAMING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// `jiyu run -- <command>`: runs the command with every variable set, tells
/// it the name jiyu gives it, and marks what it starts as a dev server
/// (ADR 0023).
///
/// For a command jiyu has no registration for, and for launchers that do
/// not go through a shell (an IDE's run button).
pub async fn run(command: &[String]) -> anyhow::Result<std::process::ExitCode> {
    use std::os::unix::process::CommandExt;

    let (program, args) = command
        .split_first()
        .context("give the command to run after `--`, as in `jiyu run -- pnpm dev`")?;
    let files = Files::locate()?;
    ensure(&files)?;
    let mut child = std::process::Command::new(program);
    child.args(args);
    // Read from this process, which is the environment the child would
    // otherwise inherit, so the user's own exceptions survive (ADR 0026).
    let bypass = proxy::bypass_here(crate::daemon::state::TLD);
    // A dev server that renames itself writes over the region holding both
    // its command line and its environment, and the marker below goes with
    // it — which is every Rails application, because Puma does this (#127).
    // So the same thing is said once more outside the process, for the pid
    // this one is about to become.
    // The one line that says which dev server this run is about to be: the
    // mark records it, and the name is held against it (#148).
    let line = command.join(" ");
    if let Err(err) = mark_this_run(&line) {
        // The marker below still covers most of what `jiyu run` starts, so
        // this is worth a line on the way past rather than a refusal to run
        // the command the user asked for.
        #[allow(clippy::print_stderr, reason = "the CLI talks to the user on the terminal")]
        {
            eprintln!(
                "jiyu: could not leave a mark for this run ({err}); a server that renames itself may get no URL"
            );
        }
    }
    // After the mark, because the name is held against it: the daemon gives
    // the name to whichever port later turns up wearing that mark (#148).
    let named = name_this_run(line).await;
    // The CA variables are asked for last, because whether the replacing kind
    // belongs here is a question the daemon has just answered: a name held for
    // this run is jiyu assigning a URL to this directory, which is the fence's
    // own criterion (ADR 0009), and it is a better answer than the list of
    // repositories, which cannot yet know about a first run. Where no name
    // came back there is no jiyu URL for an SSR call to reach either, so the
    // adding variables and the bypass list are the whole of what is useful
    // (#187).
    let here = std::env::current_dir().unwrap_or_default();
    let assigned = named.is_some() || files.assigned_url_in(&here);
    let ca = files.changes(assigned, |name| std::env::var(name).ok());
    apply(&mut child, &child_env(bypass.as_deref(), named.as_ref(), ca));
    // Replaces this process, so signals and the exit status are the command's own.
    let err = child.exec();
    Err(err).with_context(|| format!("running {program}"))
}

/// The whole of what `jiyu run` puts in the child's environment.
///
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
            warn(&format!(
                "no {URL_VAR} for this run ({err:#}); `jiyu doctor` tells what is wrong"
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
    fn a_worktree_counts_once_and_directories_outside_git_count_too() {
        let roots = repo_roots(&[
            record(Some("/src/shop"), "/src/shop/apps/web"),
            record(Some("/src/shop"), "/src/shop/apps/api"),
            record(None, "/tmp/site"),
        ]);
        assert_eq!(roots, [PathBuf::from("/src/shop"), PathBuf::from("/tmp/site")]);
    }

    /// The environment is stated here rather than read: a test that reads
    /// the real one passes on macOS and fails in CI (#162).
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

    /// `export` is for the whole shell, so the variables that replace the
    /// CA list go only where jiyu has a URL — otherwise every tool the
    /// shell starts stops following the OS's CAs, wherever it is run
    /// (ADR 0009, #187). Outside, the adding kind is the whole answer.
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

    /// The reason anyone has `NODE_EXTRA_CA_CERTS` set is a corporate root,
    /// and Node reads one file: writing jiyu's path over it would stop the
    /// company's own dev API verifying, which is a name that is not jiyu's.
    #[test]
    fn a_value_the_user_already_had_is_left_alone() {
        let files = Files::new(Path::new("/d"));
        let changes = files.changes(true, env(&[("NODE_EXTRA_CA_CERTS", "/corp.pem")]));
        assert!(!named(&changes).contains(&"NODE_EXTRA_CA_CERTS"), "{changes:?}");
        // An empty value is not a value: it is what a shell leaves behind.
        let empty = files.changes(true, env(&[("DENO_CERT", "")]));
        assert_eq!(value(&empty, "DENO_CERT"), Some("/d/ca/root.pem"));
    }

    /// A replacing variable is overwritten, so what it held is recorded for
    /// the hook to put back — `jiyu ca-env` cannot undo its own `export`,
    /// and the guard that saves a shell from a bundle that is gone restores
    /// from this record (#173, #187).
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

    /// A shell that inherited jiyu's bundle from a parent inside a
    /// repository is outside one now, so it gets its own value back — the
    /// same undoing the hook does on leaving, from the same record.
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

    /// The list the hook reads, read the same way: whole components, so a
    /// sibling directory whose name starts with a repository's is outside it.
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
        // Outside a repository with a URL the output names the adding kind
        // and the bypass variables, and nothing that replaces a CA list.
        let outside = ca_env(&files.changes(false, env(&[])), Shell::Zsh, Some(".localhost"));
        for name in REPLACING {
            assert!(!outside.contains(name), "{name} in {outside}");
        }
        assert!(!outside.contains(SAVED_PREFIX), "{outside}");
        assert_eq!(outside.lines().count(), ADDING.len() + proxy::BYPASS.len());
    }

    /// The bypass list is the caller's answer, not this function's, so a
    /// shell whose names already skip the proxy gets no line for it and
    /// one whose do not gets both spellings of the same value (ADR 0026).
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

    /// The environments a `jiyu run` can find itself in: nothing of the
    /// user's, a corporate root and bundle, and jiyu's own bundle inherited
    /// from a parent. Each answers `Files::changes` differently.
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

    /// Every variable `jiyu run` may put in the child's environment, over
    /// every combination of answers it can get.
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
                    // Through a real `Command`, so the assertion is about
                    // the environment the child would be started with.
                    let mut child = std::process::Command::new("true");
                    apply(&mut child, &child_env(bypass, named.as_ref(), ca.clone()));
                    let set = child.get_envs();
                    names.extend(set.map(|(name, _)| name.to_string_lossy().into_owned()));
                }
            }
        }
        names
    }

    /// 起動への非介在 states what `jiyu run` may put in the child's
    /// environment as a closed list, and the list is the only thing that
    /// decides the next variable. So it is held here rather than by whoever
    /// reads the diff: a name that is not in it has to go through the door
    /// ADR 0026 and ADR 0027 went through first (#184).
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

    /// The name is set from the daemon's answer and taken out when there is
    /// none, never left as it came: a `jiyu run` inside a `jiyu run` would
    /// otherwise hand the inner server the outer one's name, and a config
    /// reading it cannot tell a stale name from its own (ADR 0027).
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
