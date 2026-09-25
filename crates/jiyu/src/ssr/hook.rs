//! The shell hook that sets the CA variables, and adding it to a shell's
//! startup file (ADR 0009).

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{ADDING, Files, MARKER, REPLACING, SAVED_PREFIX, Shell, quote};

pub fn startup_line(files: &Files, shell: Shell) -> String {
    let hook = quote(&files.hook(shell));
    match shell {
        Shell::Fish => format!("test -r {hook}; and source {hook} {MARKER}"),
        Shell::Zsh | Shell::Bash => format!("[ -r {hook} ] && . {hook} {MARKER}"),
    }
}

/// The hook script for `shell`, which its startup file sources.
///
/// `_jiyu_ca_env` runs when the directory changes, which is the only thing
/// that can change the answer while jiyu is installed. One thing changes it
/// without the shell moving: jiyu going away. `jiyu uninstall` removes the
/// bundle, and a shell sitting inside a repository then holds
/// `CURL_CA_BUNDLE` and its two siblings on a file that is gone — which
/// curl answers with `(77) error setting certificate verify locations` for
/// *every* HTTPS request, jiyu's names or not (#173).
///
/// So `_jiyu_ca_stale` runs at each prompt and does the least that can
/// notice: it looks at the three variables, and only when one of them still
/// names the bundle does it ask the filesystem whether the bundle is there.
/// Measured on this Mac with zsh, 5000 runs: 11µs at a prompt outside a
/// repository, 19µs inside one, against 760µs for `_jiyu_ca_env` itself,
/// which reads the list of repositories every time. That is why the guard
/// is a separate function rather than the hook run at every prompt.
///
/// The proxy bypass list sits with the adding variables, set in every
/// directory (ADR 0026): like them it is a statement about jiyu's names
/// alone, and the shell an agent runs `curl` in is the one that has to
/// carry it. The list the user already had is kept and jiyu's entry
/// appended, once — the guard is a match on the entry, so a shell that
/// inherited it from its parent and then changed directory does not grow
/// the list a second time. Nothing has to undo it when jiyu goes away: an
/// entry for a TLD nothing answers costs a name lookup nobody makes,
/// unlike a `CURL_CA_BUNDLE` pointing at a file that is gone (#173).
pub fn script(files: &Files, shell: Shell) -> String {
    let root = quote(&files.root);
    let bundle = quote(&files.bundle);
    let repos = quote(&files.repos);
    let adding = ADDING.join(" ");
    let replacing = REPLACING.join(" ");
    let bypass = super::proxy::entry(crate::daemon::state::TLD);
    match shell {
        Shell::Zsh => format!(
            r#"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
_jiyu_ca_env() {{
  local root={root} bundle={bundle} repos={repos} inside=0 dir v saved here np
  for v in {adding}; do
    [[ -z ${{(P)v-}} && -r $root ]] && export $v=$root
  done
  np=${{NO_PROXY:-${{no_proxy-}}}}
  case ",$np," in
    *",{bypass},"*) ;;
    *) np=${{np:+$np,}}{bypass} ;;
  esac
  export NO_PROXY=$np no_proxy=$np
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
_jiyu_ca_stale() {{
  local bundle={bundle} v
  for v in {replacing}; do
    if [[ ${{(P)v-}} == $bundle ]]; then
      [[ -r $bundle ]] || _jiyu_ca_env
      return
    fi
  done
}}
autoload -Uz add-zsh-hook
add-zsh-hook chpwd _jiyu_ca_env
add-zsh-hook precmd _jiyu_ca_stale
_jiyu_ca_env
"#
        ),
        Shell::Bash => format!(
            r#"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
_jiyu_ca_env() {{
  local root={root} bundle={bundle} repos={repos} inside=0 dir v saved here np
  for v in {adding}; do
    if [[ -z ${{!v-}} && -r $root ]]; then export "$v=$root"; fi
  done
  np=${{NO_PROXY:-${{no_proxy-}}}}
  case ",$np," in
    *",{bypass},"*) ;;
    *) np=${{np:+$np,}}{bypass} ;;
  esac
  export NO_PROXY="$np" no_proxy="$np"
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
_jiyu_ca_env_prompt() {{
  if [[ $PWD != "${{_jiyu_ca_env_pwd-}}" ]]; then _jiyu_ca_env; return; fi
  local bundle={bundle} v
  for v in {replacing}; do
    if [[ ${{!v-}} == "$bundle" ]]; then
      [[ -r $bundle ]] || _jiyu_ca_env
      return
    fi
  done
}}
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
    set -l np $NO_PROXY
    if test -z "$np"
        set np $no_proxy
    end
    if not string match -q -- '*,{bypass},*' ",$np,"
        if test -z "$np"
            set np {bypass}
        else
            set np "$np,{bypass}"
        end
    end
    set -gx NO_PROXY $np
    set -gx no_proxy $np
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
function _jiyu_ca_stale --on-event fish_prompt
    set -l bundle {bundle}
    for v in {replacing}
        if test "$$v" = "$bundle"
            if not test -r $bundle
                _jiyu_ca_env
            end
            return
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

/// What removing the hook line did.
#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    /// The line was there and is gone; the file went with it when jiyu owned
    /// it and it held nothing else.
    Removed(PathBuf),
    /// The line was not there.
    NotThere,
    /// The startup file is a symlink managed by another tool; the user takes
    /// the line out of its source themselves.
    Managed { path: PathBuf, target: PathBuf },
}

/// Takes the hook line back out of `shell`'s startup file.
///
/// Only the marked line goes; everything else in the file is left as it is,
/// including a line the user wrote themselves that happens to look like it.
/// `~/.config/fish/conf.d/jiyu.fish` is jiyu's own file, so it is removed
/// rather than left empty.
pub fn uninstall(home: &Path, shell: Shell) -> anyhow::Result<Removed> {
    let path = startup_file(home, shell);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(Removed::NotThere);
    };
    if !text.contains(MARKER) {
        return Ok(Removed::NotThere);
    }
    if let Some(target) = managed_link(&path, home) {
        return Ok(Removed::Managed { path, target });
    }
    let kept: Vec<&str> = text.lines().filter(|line| !line.contains(MARKER)).collect();
    let ours = shell == Shell::Fish;
    if ours && kept.iter().all(|line| line.trim().is_empty()) {
        fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        return Ok(Removed::Removed(path));
    }
    let mut left = kept.join("\n");
    if !left.is_empty() {
        left.push('\n');
    }
    fs::write(&path, left).with_context(|| format!("writing {}", path.display()))?;
    Ok(Removed::Removed(path))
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

#[cfg(test)]
mod tests {
    use std::process::Command;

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

    /// A shell that was sitting in a repository when `jiyu uninstall`
    /// removed the bundle never changes directory, so nothing would run the
    /// hook again — and `CURL_CA_BUNDLE` on a file that is gone makes curl
    /// refuse every HTTPS request, jiyu's names or not (#173). The prompt is
    /// what the shell does next, so the prompt is where it is noticed.
    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_prompt_puts_the_variables_back_when_the_bundle_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let files = files(&data);
        let repo = tmp.path().join("shop");
        fs::create_dir_all(&repo).unwrap();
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
            // Whatever the shell itself runs before a prompt, so that the
            // test shows the hook is wired to it and not merely present.
            // fish's own handler for the event writes the greeting and the
            // terminal's working directory to stdout, which is not what is
            // being read here, so it is replaced with nothing.
            let prompt = match shell {
                Shell::Zsh => "for f in $precmd_functions; do $f; done",
                Shell::Bash => r#"eval "$PROMPT_COMMAND""#,
                Shell::Fish => "function __fish_on_interactive; end; emit fish_prompt",
            };
            let mine = [("SSL_CERT_FILE", "/mine.pem")];

            // The bundle is still there: the prompt changes nothing.
            fs::write(&files.bundle, "BUNDLE\n").unwrap();
            let script = format!("{prompt}; {print}");
            let Some(kept) = run(shell, &files, &repo, &mine, &script) else {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            };
            assert_eq!(kept.trim(), format!("{root}|{bundle}"), "{}", shell.name());

            // The bundle goes while the shell stays put: the user's own
            // value comes back rather than a path to nothing.
            let script = format!("rm -f '{bundle}'; {prompt}; {print}");
            let gone = run(shell, &files, &repo, &mine, &script).unwrap();
            assert_eq!(gone.trim(), format!("{root}|/mine.pem"), "{}", shell.name());

            // A shell that had no value of its own is left with none.
            fs::write(&files.bundle, "BUNDLE\n").unwrap();
            let bare = run(shell, &files, &repo, &[], &script).unwrap();
            let unset = if shell == Shell::Fish { "" } else { "unset" };
            assert_eq!(bare.trim(), format!("{root}|{unset}"), "{}", shell.name());
        }
    }

    /// The shell an agent runs `curl` in is the one that has to carry the
    /// bypass entry, so the hook sets it in every directory, keeps what
    /// the user already had, and writes both spellings (ADR 0026, #172).
    /// The environment each shell sees is stated by the test — `run` clears
    /// it — so a machine that happens to have a proxy configured cannot
    /// change the answer.
    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_hook_puts_jiyus_tld_in_the_proxy_bypass_list() {
        let tmp = tempfile::tempdir().unwrap();
        let files = files(&tmp.path().join("data"));
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let entry = super::super::proxy::entry(crate::daemon::state::TLD);

        for shell in Shell::ALL {
            let print = r#"echo "$NO_PROXY|$no_proxy""#;
            // Nothing set: jiyu's entry alone, in both spellings.
            let Some(bare) = run(shell, &files, &elsewhere, &[], print) else {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            };
            assert_eq!(bare.trim(), format!("{entry}|{entry}"), "{}", shell.name());

            // A company's own exceptions are what make its proxy usable,
            // so they are kept and jiyu's entry appended.
            let theirs = run(
                shell,
                &files,
                &elsewhere,
                &[("NO_PROXY", ".internal.corp,10.0.0.0/8")],
                print,
            )
            .unwrap();
            assert_eq!(
                theirs.trim(),
                format!(".internal.corp,10.0.0.0/8,{entry}|.internal.corp,10.0.0.0/8,{entry}"),
                "{}",
                shell.name()
            );

            // The lowercase spelling answers for the uppercase one, so a
            // shell that has only that one does not lose it.
            let lower = run(shell, &files, &elsewhere, &[("no_proxy", ".corp")], print).unwrap();
            assert_eq!(
                lower.trim(),
                format!(".corp,{entry}|.corp,{entry}"),
                "{}",
                shell.name()
            );

            // A shell that inherited the entry and then moved does not
            // grow the list a second time.
            let again = format!("cd '{}'; _jiyu_ca_env; {print}", elsewhere.display());
            let twice = run(shell, &files, &elsewhere, &[("NO_PROXY", &entry)], &again).unwrap();
            assert_eq!(twice.trim(), format!("{entry}|{entry}"), "{}", shell.name());
        }
    }

    /// The hook, `jiyu run` and `jiyu ca-env` answer the same question, so
    /// they have to answer it the same way: a user who moves between them
    /// otherwise keeps whichever answer came last, and the one that was
    /// wrong is the one nothing undoes (#187).
    ///
    /// The hook is the reference, because it is the route that can put back
    /// what it replaced. So the hook is run for real, and what
    /// `Files::changes` — which is all `jiyu run` and `jiyu ca-env` do —
    /// makes of the same directory and the same environment is compared
    /// against it, variable by variable.
    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_hook_and_the_other_two_routes_agree_about_every_variable() {
        let tmp = tempfile::tempdir().unwrap();
        let files = files(&tmp.path().join("data"));
        let repo = tmp.path().join("shop");
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(
            &files.repos,
            format!("{}\n", repo.canonicalize().unwrap().display()),
        )
        .unwrap();
        let bundle = files.bundle.display().to_string();
        let watched: Vec<String> = ADDING
            .into_iter()
            .chain(REPLACING)
            .map(str::to_owned)
            .chain(REPLACING.map(|v| format!("{SAVED_PREFIX}{v}")))
            .collect();

        // Nothing set; a corporate root in each kind; and jiyu's own value
        // inherited from a shell that was inside the repository.
        let environments: [&[(&str, &str)]; 4] = [
            &[],
            &[("NODE_EXTRA_CA_CERTS", "/corp.pem")],
            &[("SSL_CERT_FILE", "/corp.pem")],
            &[
                ("SSL_CERT_FILE", &bundle),
                ("_JIYU_SAVED_SSL_CERT_FILE", "/corp.pem"),
            ],
        ];
        for shell in Shell::ALL {
            // Every variable on one line, each followed by a bar, so an
            // unset one is an empty field rather than a missing one.
            let print = watched
                .iter()
                .map(|v| match shell {
                    Shell::Fish => format!("echo -n \"${v}|\""),
                    _ => format!("echo -n \"${{{v}-}}|\""),
                })
                .collect::<Vec<_>>()
                .join("; ");
            if run(shell, &files, &elsewhere, &[], "true").is_none() {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            }
            for (dir, assigned) in [(&repo, true), (&elsewhere, false)] {
                for given in environments {
                    let printed = run(shell, &files, dir, given, &print).unwrap();
                    let read = |name: &str| {
                        given
                            .iter()
                            .find(|(k, _)| *k == name)
                            .map(|(_, v)| (*v).to_owned())
                    };
                    let mut expected: Vec<String> =
                        watched.iter().map(|v| read(v).unwrap_or_default()).collect();
                    for change in files.changes(assigned, read) {
                        let at = watched
                            .iter()
                            .position(|v| *v == change.name)
                            .expect("a watched variable");
                        expected[at] = change.value.unwrap_or_default();
                    }
                    let theirs: Vec<String> = printed
                        .split('|')
                        .take(watched.len())
                        .map(str::to_owned)
                        .collect();
                    assert_eq!(
                        theirs,
                        expected,
                        "{} in {} with {given:?}: {watched:?}",
                        shell.name(),
                        dir.display()
                    );
                }
            }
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

    #[test]
    fn uninstalling_takes_back_the_line_and_leaves_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        fs::write(tmp.path().join(".bashrc"), "alias ll='ls -l'\n").unwrap();
        install(&files, tmp.path(), Shell::Bash).unwrap();

        let removed = uninstall(tmp.path(), Shell::Bash).unwrap();
        assert!(matches!(removed, Removed::Removed(_)));
        assert_eq!(
            fs::read_to_string(tmp.path().join(".bashrc")).unwrap(),
            "alias ll='ls -l'\n"
        );
        assert!(!is_installed(tmp.path(), Shell::Bash));
        // Running it again says there was nothing to remove, rather than failing.
        assert_eq!(uninstall(tmp.path(), Shell::Bash).unwrap(), Removed::NotThere);
    }

    /// `conf.d/jiyu.fish` holds nothing but jiyu's line, so it goes too.
    #[test]
    fn uninstalling_removes_the_file_jiyu_owns() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        fs::create_dir_all(tmp.path().join(".config/fish")).unwrap();
        install(&files, tmp.path(), Shell::Fish).unwrap();
        let path = startup_file(tmp.path(), Shell::Fish);
        assert!(path.exists());

        uninstall(tmp.path(), Shell::Fish).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn uninstalling_leaves_a_startup_file_managed_by_another_tool_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let managed = tmp.path().join("store-bashrc");
        fs::write(&managed, format!("export EDITOR=vi\n. hook {MARKER}\n")).unwrap();
        std::os::unix::fs::symlink(&managed, tmp.path().join(".bashrc")).unwrap();

        let removed = uninstall(tmp.path(), Shell::Bash).unwrap();
        assert!(matches!(removed, Removed::Managed { .. }));
        assert!(fs::read_to_string(&managed).unwrap().contains(MARKER));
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
}
