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

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::Record;

/// Variables that add jiyu's root to the runtime's default CAs.
pub const ADDING: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "DENO_CERT"];

/// Variables that replace the runtime's default CAs.
pub const REPLACING: [&str; 3] = ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"];

/// Prefix of the variables where the hook keeps each replaced value, so it
/// can put it back when the shell leaves the repository, even in a shell
/// that inherited jiyu's value from its parent (as direnv's `DIRENV_DIFF`).
const SAVED_PREFIX: &str = "_JIYU_SAVED_";

/// Marks the line jiyu adds to a shell startup file.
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
            write_atomically(&self.hook(shell), &hook(self, shell))?;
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
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// `jiyu ca-env`: code that sets every variable, for `eval`.
pub fn ca_env(files: &Files, shell: Shell) -> String {
    let mut out = String::new();
    for (name, value) in files.variables() {
        let _ = match shell {
            Shell::Fish => writeln!(out, "set -gx {name} {}", quote(value)),
            Shell::Zsh | Shell::Bash => writeln!(out, "export {name}={}", quote(value)),
        };
    }
    out
}

/// The line added to a shell's startup file.
pub fn startup_line(files: &Files, shell: Shell) -> String {
    let hook = quote(&files.hook(shell));
    match shell {
        Shell::Fish => format!("test -r {hook}; and source {hook} {MARKER}"),
        Shell::Zsh | Shell::Bash => format!("[ -r {hook} ] && . {hook} {MARKER}"),
    }
}

/// The hook script for `shell`.
pub fn hook(files: &Files, shell: Shell) -> String {
    let root = quote(&files.root);
    let bundle = quote(&files.bundle);
    let repos = quote(&files.repos);
    let adding = ADDING.join(" ");
    let replacing = REPLACING.join(" ");
    match shell {
        Shell::Zsh => format!(
            r"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
_jiyu_ca_env() {{
  local root={root} bundle={bundle} repos={repos} inside=0 dir v saved here
  for v in {adding}; do
    [[ -z ${{(P)v-}} && -r $root ]] && export $v=$root
  done
  if [[ -r $repos ]]; then
    here=${{PWD:A}}
    while IFS= read -r dir; do
      if [[ -n $dir && ( $here == $dir || $here == $dir/* ) ]]; then inside=1; break; fi
    done < $repos
  fi
  for v in {replacing}; do
    saved={SAVED_PREFIX}$v
    if (( inside )) && [[ -r $bundle ]]; then
      if [[ ${{(P)v-}} != $bundle ]]; then
        if [[ -n ${{(P)v+x}} ]]; then export $saved=${{(P)v}}; else unset $saved; fi
        export $v=$bundle
      fi
    elif [[ ${{(P)v-}} == $bundle ]]; then
      if [[ -n ${{(P)saved+x}} ]]; then export $v=${{(P)saved}}; else unset $v; fi
      unset $saved
    fi
  done
}}
autoload -Uz add-zsh-hook
add-zsh-hook chpwd _jiyu_ca_env
_jiyu_ca_env
"
        ),
        Shell::Bash => format!(
            r#"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
_jiyu_ca_env() {{
  local root={root} bundle={bundle} repos={repos} inside=0 dir v saved here
  for v in {adding}; do
    if [[ -z ${{!v-}} && -r $root ]]; then export "$v=$root"; fi
  done
  if [[ -r $repos ]]; then
    here=$(pwd -P)
    while IFS= read -r dir; do
      if [[ -n $dir && ( $here == "$dir" || $here == "$dir"/* ) ]]; then inside=1; break; fi
    done < "$repos"
  fi
  for v in {replacing}; do
    saved={SAVED_PREFIX}$v
    if (( inside )) && [[ -r $bundle ]]; then
      if [[ ${{!v-}} != "$bundle" ]]; then
        if declare -p "$v" >/dev/null 2>&1; then export "$saved=${{!v}}"; else unset "$saved"; fi
        export "$v=$bundle"
      fi
    elif [[ ${{!v-}} == "$bundle" ]]; then
      if declare -p "$saved" >/dev/null 2>&1; then export "$v=${{!saved}}"; else unset "$v"; fi
      unset "$saved"
    fi
  done
  _jiyu_ca_env_pwd=$PWD
}}
_jiyu_ca_env_prompt() {{ [[ $PWD == "${{_jiyu_ca_env_pwd-}}" ]] || _jiyu_ca_env; }}
case ";${{PROMPT_COMMAND-}};" in
  *";_jiyu_ca_env_prompt;"*) ;;
  *) PROMPT_COMMAND="_jiyu_ca_env_prompt${{PROMPT_COMMAND:+;$PROMPT_COMMAND}}" ;;
esac
_jiyu_ca_env
"#
        ),
        Shell::Fish => format!(
            r#"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
function _jiyu_ca_env --on-variable PWD
    set -l root {root}
    set -l bundle {bundle}
    set -l repos {repos}
    for v in {adding}
        if test -z "$$v"; and test -r $root
            set -gx $v $root
        end
    end
    set -l inside 0
    if test -r $repos
        set -l here (builtin pwd -P)
        while read -l dir
            if test -n "$dir"; and begin; test "$here" = "$dir"; or string match -q -- "$dir/*" "$here"; end
                set inside 1
                break
            end
        end < $repos
    end
    for v in {replacing}
        set -l saved {SAVED_PREFIX}$v
        if test $inside = 1; and test -r $bundle
            if test "$$v" != "$bundle"
                if set -q $v
                    set -gx $saved $$v
                else
                    set -e $saved
                end
                set -gx $v $bundle
            end
        else if test "$$v" = "$bundle"
            if set -q $saved
                set -gx $v $$saved
            else
                set -e $v
            end
            set -e $saved
        end
    end
end
_jiyu_ca_env
"#
        ),
    }
}

/// Makes sure the files the variables point at exist, for `jiyu run` and
/// `jiyu ca-env` when the daemon has not written them yet.
pub fn ensure(files: &Files) -> anyhow::Result<()> {
    crate::ca::ensure(&crate::ca::dir()?)?;
    if !files.bundle.is_file() {
        files.write_bundle()?;
    }
    Ok(())
}

/// `jiyu run -- <command>`: runs the command with every variable set, and
/// marks what it starts as a dev server (ADR 0023).
///
/// For a command jiyu has no registration for, and for launchers that do
/// not go through a shell (an IDE's run button).
pub fn run(command: &[String]) -> anyhow::Result<std::process::ExitCode> {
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
    // Inherited by everything the command starts, so the daemon knows the
    // server it ends up listening on was meant as one (ADR 0023).
    child.env(jiyu_platform::listen::RUN_MARKER, "1");
    // Replaces this process, so signals and the exit status are the command's own.
    let err = child.exec();
    Err(err).with_context(|| format!("running {program}"))
}

/// The startup file for `shell` in `home`, where the hook line goes.
pub fn startup_file(home: &Path, shell: Shell) -> PathBuf {
    match shell {
        // Read by every zsh, interactive or not, so agents' `zsh -c` get it.
        Shell::Zsh => std::env::var_os("ZDOTDIR")
            .map_or_else(|| home.to_owned(), PathBuf::from)
            .join(".zshenv"),
        Shell::Bash => home.join(".bashrc"),
        // A file of jiyu's own, read by every fish.
        Shell::Fish => home.join(".config/fish/conf.d/jiyu.fish"),
    }
}

/// Shells to set up: the login shell, and any other whose config exists.
pub fn shells_in_use(home: &Path) -> Vec<Shell> {
    let login = std::env::var("SHELL").ok().and_then(|s| Shell::from_name(&s));
    Shell::ALL
        .into_iter()
        .filter(|shell| {
            Some(*shell) == login
                || match shell {
                    Shell::Zsh => home.join(".zshrc").exists() || startup_file(home, *shell).exists(),
                    Shell::Bash => home.join(".bashrc").exists(),
                    Shell::Fish => home.join(".config/fish").is_dir(),
                }
        })
        .collect()
}

/// Whether the hook line is in `shell`'s startup file.
pub fn is_installed(home: &Path, shell: Shell) -> bool {
    fs::read_to_string(startup_file(home, shell)).is_ok_and(|text| text.contains(MARKER))
}

/// Adds the hook line to `shell`'s startup file, once.
pub fn install(files: &Files, home: &Path, shell: Shell) -> anyhow::Result<Installed> {
    let path = startup_file(home, shell);
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if text.contains(MARKER) {
        return Ok(Installed::Added(path));
    }
    // A symlink means another tool (home-manager, a dotfiles manager) owns
    // the file; writing through it would edit, or fail to edit, their copy.
    if let Some(target) = managed_link(&path, home) {
        return Ok(Installed::Managed {
            path,
            target,
            line: startup_line(files, shell),
        });
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&startup_line(files, shell));
    text.push('\n');
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(Installed::Added(path))
}

/// Where `path` really lives when it, or a directory between it and `home`,
/// is a symlink: GNU Stow links whole directories such as `~/.config/fish`
/// into a dotfiles repository, and home-manager links single files.
fn managed_link(path: &Path, home: &Path) -> Option<PathBuf> {
    if let Ok(target) = fs::read_link(path) {
        return Some(target);
    }
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d == home || !d.starts_with(home) {
            return None;
        }
        if let Ok(target) = fs::read_link(d) {
            return Some(target);
        }
        dir = d.parent();
    }
    None
}

/// What installing the hook line did.
#[derive(Debug, PartialEq, Eq)]
pub enum Installed {
    Added(PathBuf),
    /// The startup file is a symlink managed by another tool; the user adds
    /// `line` to its source.
    Managed {
        path: PathBuf,
        target: PathBuf,
        line: String,
    },
}

/// A runtime found on `PATH`, and why SSR in it may not trust jiyu's CA
/// through the variables (ADR 0009).
#[derive(Debug, PartialEq, Eq)]
pub struct Runtime {
    pub name: &'static str,
    pub version: String,
    pub problem: Option<String>,
}

/// The runtimes on `PATH` whose support depends on the version or that the
/// variables cannot reach, for `jiyu doctor`.
pub fn runtimes(trusted: bool) -> Vec<Runtime> {
    let mut found = Vec::new();
    if let Some(version) = version_of("bun", &["--version"]) {
        let problem = bun_problem(&version);
        found.push(Runtime {
            name: "Bun",
            version,
            problem,
        });
    }
    if let Some(output) = version_of("go", &["version"]) {
        let version = output
            .split_whitespace()
            .find_map(|w| w.strip_prefix("go"))
            .unwrap_or(&output)
            .to_owned();
        let problem = go_problem(&version, cfg!(target_os = "macos"), trusted);
        found.push(Runtime {
            name: "Go",
            version,
            problem,
        });
    }
    if let Some(output) = version_of("java", &["-version"]) {
        found.push(Runtime {
            name: "Java",
            version: output.lines().next().unwrap_or_default().to_owned(),
            problem: (!trusted).then(|| {
                "Java takes no CA variable; trust jiyu's CA with keytool, or with `jiyu trust` \
                 where Java reads the OS trust store"
                    .to_owned()
            }),
        });
    }
    found
}

fn version_of(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    // macOS ships stubs such as /usr/bin/java that fail when nothing is installed.
    if !output.status.success() {
        return None;
    }
    // `java -version` writes to stderr.
    let text = if output.stdout.is_empty() {
        output.stderr
    } else {
        output.stdout
    };
    Some(String::from_utf8_lossy(&text).trim().to_owned())
}

/// `(major, minor, patch)` from a version such as `1.3.2` or `1.27rc1`.
fn parse_version(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// Bun reads `NODE_EXTRA_CA_CERTS` fully from 1.2.3, and the 1.3 line lost
/// it until 1.3.2.
fn bun_problem(version: &str) -> Option<String> {
    let v = parse_version(version);
    let bad = v < (1, 2, 3) || ((1, 3, 0)..(1, 3, 2)).contains(&v);
    bad.then(|| format!("Bun {version} misses NODE_EXTRA_CA_CERTS; upgrade to 1.3.2 or later"))
}

/// Go on macOS ignores `SSL_CERT_FILE` before 1.27 and reads only the OS
/// trust store, so it trusts jiyu's CA only after `jiyu trust`.
fn go_problem(version: &str, macos: bool, trusted: bool) -> Option<String> {
    let old = parse_version(version) < (1, 27, 0);
    (macos && old && !trusted).then(|| {
        format!("Go {version} on macOS ignores SSL_CERT_FILE; run `jiyu trust` or use Go 1.27 or later")
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use jiyu_core::name::Origin;
    use jiyu_core::table::{Entry, Key};

    use super::*;

    fn files(dir: &Path) -> Files {
        let files = Files::new(dir);
        fs::create_dir_all(files.root.parent().unwrap()).unwrap();
        fs::write(&files.root, "ROOT\n").unwrap();
        fs::create_dir_all(files.bundle.parent().unwrap()).unwrap();
        fs::write(&files.bundle, "BUNDLE\n").unwrap();
        files.write_hooks().unwrap();
        files
    }

    fn record(worktree: Option<&str>, dir: &str) -> Record {
        let name = Origin::Plain { dir: "x".into() }.base_name();
        Record {
            key: Key {
                worktree: worktree.map(PathBuf::from),
                branch: None,
                dir: dir.into(),
                ordinal: 0,
            },
            entry: Entry {
                base: name.clone(),
                name,
                running: false,
                last_used: 0,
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
        let sh = ca_env(&files, Shell::Zsh);
        assert!(sh.contains("export NODE_EXTRA_CA_CERTS='/d/ca/root.pem'\n"));
        assert!(sh.contains("export SSL_CERT_FILE='/d/ssr/bundle.pem'\n"));
        assert!(ca_env(&files, Shell::Fish).contains("set -gx DENO_CERT '/d/ca/root.pem'\n"));
    }

    /// Runs `script` in `shell` with the hook sourced, starting in `dir`,
    /// and returns what it prints.
    fn run(shell: Shell, files: &Files, dir: &Path, env: &[(&str, &str)], script: &str) -> Option<String> {
        let hook = files.hook(shell);
        let (program, full) = match shell {
            Shell::Fish => ("fish", format!("source '{}'; {script}", hook.display())),
            _ => (shell.name(), format!(". '{}'; {script}", hook.display())),
        };
        let mut command = Command::new(program);
        command.arg("-c").arg(full).current_dir(dir).env_clear();
        command
            .env("HOME", dir)
            .env("PATH", std::env::var("PATH").unwrap_or_default());
        for (k, v) in env {
            command.env(k, v);
        }
        let output = command.output().ok()?;
        assert!(
            output.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_hook_sets_and_restores_the_variables() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let files = files(&data);
        let repo = tmp.path().join("shop");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(repo.join("apps")).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        // The daemon records physical paths; /var is a symlink on macOS.
        fs::write(
            &files.repos,
            format!("{}\n", repo.canonicalize().unwrap().display()),
        )
        .unwrap();
        let bundle = files.bundle.display().to_string();
        let root = files.root.display().to_string();

        for shell in Shell::ALL {
            let print = match shell {
                Shell::Fish => r#"echo "$NODE_EXTRA_CA_CERTS|$SSL_CERT_FILE""#,
                _ => r#"echo "$NODE_EXTRA_CA_CERTS|${SSL_CERT_FILE-unset}""#,
            };
            let unset = if shell == Shell::Fish { "" } else { "unset" };

            // Inside a repository with a URL: both kinds.
            let Some(inside) = run(shell, &files, &repo.join("apps"), &[], print) else {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            };
            assert_eq!(inside.trim(), format!("{root}|{bundle}"), "{}", shell.name());

            // Elsewhere: only the adding kind.
            let outside = run(shell, &files, &elsewhere, &[], print).unwrap();
            assert_eq!(outside.trim(), format!("{root}|{unset}"), "{}", shell.name());

            // Leaving the repository puts back the user's own value.
            // bash follows directory changes at the prompt, which `bash -c` never shows.
            let prompt = if shell == Shell::Bash {
                "_jiyu_ca_env_prompt; "
            } else {
                ""
            };
            let cd = format!("cd '{}'; {prompt}{print}", elsewhere.display());
            let back = run(shell, &files, &repo, &[("SSL_CERT_FILE", "/mine.pem")], &cd).unwrap();
            assert_eq!(back.trim(), format!("{root}|/mine.pem"), "{}", shell.name());

            // A shell that inherited jiyu's value outside a repository drops it.
            let inherited = run(
                shell,
                &files,
                &elsewhere,
                &[
                    ("SSL_CERT_FILE", &bundle),
                    ("_JIYU_SAVED_SSL_CERT_FILE", "/mine.pem"),
                ],
                print,
            )
            .unwrap();
            assert_eq!(inherited.trim(), format!("{root}|/mine.pem"), "{}", shell.name());

            // The user's own adding variable is left alone.
            let own = run(
                shell,
                &files,
                &elsewhere,
                &[("NODE_EXTRA_CA_CERTS", "/own.pem")],
                print,
            )
            .unwrap();
            assert!(own.starts_with("/own.pem|"), "{}", shell.name());
        }
    }

    #[test]
    fn installing_adds_one_line_once() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        fs::write(tmp.path().join(".bashrc"), "alias ll='ls -l'").unwrap();
        install(&files, tmp.path(), Shell::Bash).unwrap();
        install(&files, tmp.path(), Shell::Bash).unwrap();
        let text = fs::read_to_string(tmp.path().join(".bashrc")).unwrap();
        assert!(text.starts_with("alias ll='ls -l'\n[ -r "));
        assert_eq!(text.matches(MARKER).count(), 1);
        assert!(is_installed(tmp.path(), Shell::Bash));
        assert!(!is_installed(tmp.path(), Shell::Fish));
    }

    /// Found on a real Mac: home-manager links ~/.zshenv into the read-only
    /// Nix store.
    #[test]
    fn a_startup_file_managed_by_another_tool_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        let managed = tmp.path().join("store-zshenv");
        fs::write(&managed, "export EDITOR=vi\n").unwrap();
        std::os::unix::fs::symlink(&managed, tmp.path().join(".bashrc")).unwrap();
        let installed = install(&files, tmp.path(), Shell::Bash).unwrap();
        assert!(matches!(&installed, Installed::Managed { line, .. } if line.contains(MARKER)));
        assert_eq!(fs::read_to_string(&managed).unwrap(), "export EDITOR=vi\n");
    }

    /// GNU Stow links a whole directory into the dotfiles repository.
    #[test]
    fn a_linked_config_directory_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        let repo_fish = tmp.path().join("dotfiles/fish");
        fs::create_dir_all(&repo_fish).unwrap();
        fs::create_dir_all(tmp.path().join(".config")).unwrap();
        std::os::unix::fs::symlink(&repo_fish, tmp.path().join(".config/fish")).unwrap();
        let installed = install(&files, tmp.path(), Shell::Fish).unwrap();
        assert!(matches!(installed, Installed::Managed { .. }));
        assert!(!repo_fish.join("conf.d/jiyu.fish").exists());
    }

    #[test]
    fn bun_needs_1_2_3_and_not_the_early_1_3_releases() {
        assert!(bun_problem("1.2.2").is_some());
        assert!(bun_problem("1.2.3").is_none());
        assert!(bun_problem("1.3.1").is_some());
        assert!(bun_problem("1.3.2").is_none());
        assert!(bun_problem("1.4.2").is_none());
    }

    #[test]
    fn old_go_on_macos_needs_the_trust_store() {
        assert!(go_problem("1.26.7", true, false).is_some());
        assert!(go_problem("1.26.7", true, true).is_none());
        assert!(go_problem("1.27rc1", true, false).is_none());
        assert!(go_problem("1.26.7", false, false).is_none());
    }
}
