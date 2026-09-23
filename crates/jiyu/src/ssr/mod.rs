//! CA variables that make SSR runtimes trust jiyu's CA (ADR 0009).
//!
//! Variables that add to a runtime's default CAs point at jiyu's root and
//! are set everywhere: they change nothing for names outside jiyu's, which
//! the name constraints keep the root from vouching for (ADR 0015).
//! Variables that replace the default CAs point at a bundle of the system's
//! CAs plus jiyu's root, and are set only inside repositories where jiyu
//! assigned a URL, so other tools keep following the OS's CAs.
//!
//! Shells get them from a hook that `jiyu init` sources from their startup
//! files. The hook is plain shell: it reads the list of repositories the
//! daemon writes, so starting a shell never runs jiyu.
//!
//! Those same three routes — the hook, `jiyu run`, and `jiyu ca-env` —
//! carry one variable that is not about CAs at all: the proxy bypass
//! list, so that a proxy configured in the environment does not take
//! jiyu's names somewhere that has never heard of them (`proxy`,
//! ADR 0026).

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

/// Prefix of the variables where the hook keeps each replaced value, so it
/// can put it back when the shell leaves the repository, even in a shell
/// that inherited jiyu's value from its parent (as direnv's `DIRENV_DIFF`).
const SAVED_PREFIX: &str = "_JIYU_SAVED_";

/// Marks the line jiyu adds to a shell startup file.
///
/// The wording is how an installed line is recognised again, so it stays
/// as it is even though the hook now carries the proxy bypass list too
/// (ADR 0026): changing it would leave every line already in a startup
/// file unrecognised, and `jiyu init` would add a second one.
pub const MARKER: &str = "# added by jiyu init (SSR CA variables)";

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

    /// Every variable and its value, as `jiyu run` and `jiyu ca-env` set them.
    pub fn variables(&self) -> Vec<(&'static str, &Path)> {
        ADDING
            .iter()
            .map(|v| (*v, self.root.as_path()))
            .chain(REPLACING.iter().map(|v| (*v, self.bundle.as_path())))
            .collect()
    }

    /// Writes the bundle of the system's CAs and jiyu's root. Made again at
    /// every daemon start so it follows the OS's CAs.
    pub fn write_bundle(&self) -> anyhow::Result<()> {
        let mut pem = jiyu_platform::trust::system_certificates().context("reading the system's CAs")?;
        if !pem.ends_with('\n') {
            pem.push('\n');
        }
        pem.push_str(
            &fs::read_to_string(&self.root).with_context(|| format!("reading {}", self.root.display()))?,
        );
        write_atomically(&self.bundle, &pem)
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
        .map(|r| r.key.worktree.clone().unwrap_or_else(|| r.key.dir.clone()))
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

/// `jiyu ca-env`: code that sets every variable, for `eval`.
///
/// `bypass` is the value the proxy bypass variables take in the shell this
/// is about to be evaluated in (ADR 0026), or `None` when jiyu's names
/// already skip the proxy. It is worked out by the caller, from that
/// shell's own environment: `jiyu ca-env` is the shell's child, so the
/// list it inherits is the list `eval` will replace, and appending to it
/// here keeps the output literal rather than shell that has to re-read the
/// variable.
pub fn ca_env(files: &Files, shell: Shell, bypass: Option<&str>) -> String {
    let mut out = String::new();
    let variables = files.variables().into_iter().map(|(n, v)| (n, quote(v)));
    let bypassed = bypass
        .into_iter()
        .flat_map(|list| proxy::BYPASS.map(|name| (name, quoted(list))));
    for (name, value) in variables.chain(bypassed) {
        let _ = match shell {
            Shell::Fish => writeln!(out, "set -gx {name} {value}"),
            Shell::Zsh | Shell::Bash => writeln!(out, "export {name}={value}"),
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
    for (name, value) in files.variables() {
        child.env(name, value);
    }
    // jiyu's own child, so this is not an interposition: the command the
    // user typed is unchanged, and the only thing said to it is that
    // jiyu's own names are not the proxy's business (ADR 0026). Read from
    // this process, which is the environment the child would otherwise
    // inherit, so the user's own exceptions survive.
    if let Some(list) = proxy::bypass_here(crate::daemon::state::TLD) {
        for name in proxy::BYPASS {
            child.env(name, &list);
        }
    }
    // Inherited by everything the command starts, so the daemon knows the
    // server it ends up listening on was meant as one (ADR 0023).
    child.env(jiyu_platform::listen::RUN_MARKER, "1");
    // A dev server that renames itself writes over the region holding both
    // its command line and its environment, and the marker above goes with
    // it — which is every Rails application, because Puma does this (#127).
    // So the same thing is said once more outside the process, for the pid
    // this one is about to become.
    // The one line that says which dev server this run is about to be: the
    // mark records it, and the name is held against it (#148).
    let line = command.join(" ");
    if let Err(err) = mark_this_run(&line) {
        // The marker above still covers most of what `jiyu run` starts, so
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
    name_this_run(&mut child, line).await;
    // Replaces this process, so signals and the exit status are the command's own.
    let err = child.exec();
    Err(err).with_context(|| format!("running {program}"))
}

/// Leaves the mark `jiyu run` is recognised by when the command it starts
/// loses the environment marker (`crate::runmark`).
fn mark_this_run(command: &str) -> anyhow::Result<()> {
    crate::runmark::Marks::located()?.mark_self(command)?;
    Ok(())
}

/// Tells the child the name jiyu gives the dev server it is about to be.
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
/// Where no name comes back, the variables are cleared rather than guessed
/// at. The command still runs — it is the user's, not jiyu's — and a
/// `process.env.JIYU_URL` that is unset is a value a config can test,
/// while a URL that reaches nothing is one it cannot. Clearing matters as
/// much as setting: a `jiyu run` inside a `jiyu run` would otherwise leave
/// the outer server's name in the inner one's environment, which is the
/// silent kind of wrong this is here to end.
async fn name_this_run(child: &mut std::process::Command, command: String) {
    child.env_remove(URL_VAR);
    child.env_remove(NAME_VAR);
    let Some(mark) = crate::runmark::Marks::of_this_process() else {
        return; // No mark was left, so nothing can be held against one.
    };
    let Ok(dir) = std::env::current_dir() else {
        return;
    };
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return;
    };
    let asked = jiyu_api::Reserve {
        process: mark,
        dir,
        command,
    };
    let named = tokio::time::timeout(NAMING_TIMEOUT, crate::client::reserve(&socket, &asked)).await;
    match named {
        Ok(Ok(reserved)) => {
            child.env(URL_VAR, &reserved.url);
            child.env(NAME_VAR, &reserved.host);
        }
        // The daemon is the only thing that can name a dev server, so
        // without one there is no name to give. Said once, because a
        // config that reads the variable will otherwise fail further on
        // and blame itself.
        Ok(Err(err)) => warn(&format!(
            "no {URL_VAR} for this run ({err:#}); `jiyu doctor` tells what is wrong"
        )),
        Err(_) => warn(&format!(
            "no {URL_VAR} for this run: the daemon did not answer within {}s",
            NAMING_TIMEOUT.as_secs()
        )),
    }
}

#[allow(clippy::print_stderr, reason = "the CLI talks to the user on the terminal")]
fn warn(message: &str) {
    eprintln!("jiyu: {message}");
}

#[cfg(test)]
mod tests {
    use jiyu_core::name::Origin;
    use jiyu_core::table::{Entry, Key};

    use super::*;
    fn record(worktree: Option<&str>, dir: &str) -> Record {
        let name = Origin::Plain { dir: "x".into() }.base_name();
        Record {
            key: Key {
                worktree: worktree.map(PathBuf::from),
                branch: None,
                dir: dir.into(),
                slot: jiyu_core::table::Slot::Port(0),
            },
            entry: Entry {
                base: name.clone(),
                name,
                running: false,
                last_used: 0,
                processes: Vec::new(),
                run: None,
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

    #[test]
    fn ca_env_sets_every_variable() {
        let files = Files::new(Path::new("/d"));
        let sh = ca_env(&files, Shell::Zsh, None);
        assert!(sh.contains("export NODE_EXTRA_CA_CERTS='/d/ca/root.pem'\n"));
        assert!(sh.contains("export SSL_CERT_FILE='/d/ssr/bundle.pem'\n"));
        assert!(ca_env(&files, Shell::Fish, None).contains("set -gx DENO_CERT '/d/ca/root.pem'\n"));
    }

    /// The bypass list is the caller's answer, not this function's, so a
    /// shell whose names already skip the proxy gets no line for it and
    /// one whose do not gets both spellings of the same value (ADR 0026).
    #[test]
    fn ca_env_carries_the_proxy_bypass_list_when_there_is_one() {
        let files = Files::new(Path::new("/d"));
        assert!(!ca_env(&files, Shell::Zsh, None).contains("NO_PROXY"));
        let sh = ca_env(&files, Shell::Zsh, Some(".internal.corp,.localhost"));
        assert!(
            sh.contains("export NO_PROXY='.internal.corp,.localhost'\n"),
            "{sh}"
        );
        assert!(
            sh.contains("export no_proxy='.internal.corp,.localhost'\n"),
            "{sh}"
        );
        let fish = ca_env(&files, Shell::Fish, Some(".localhost"));
        assert!(fish.contains("set -gx NO_PROXY '.localhost'\n"), "{fish}");
        assert!(fish.contains("set -gx no_proxy '.localhost'\n"), "{fish}");
    }
}
