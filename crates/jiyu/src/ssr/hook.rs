//! The shell hook that sets the CA variables, and adding it to a shell's
//! startup file (ADR 0009).

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{ADDING, Files, MARKER, REPLACING, SAVED_PREFIX, Shell, quote};

pub fn startup_line(files: &Files, shell: Shell) -> String {
    let hook = quote(&files.hook(shell), shell);
    match shell {
        Shell::Fish => format!("test -r {hook}; and source {hook} {MARKER}"),
        Shell::Zsh | Shell::Bash => format!("[ -r {hook} ] && . {hook} {MARKER}"),
    }
}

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
pub fn script(files: &Files, shell: Shell) -> String {
    let root = quote(&files.root, shell);
    let bundle = quote(&files.bundle, shell);
    let repos = quote(&files.repos, shell);
    let adding = ADDING.join(" ");
    let replacing = REPLACING.join(" ");
    let tld = crate::tld::current().as_str();
    let bypass = super::proxy::entry(tld);
    match shell {
        Shell::Zsh => format!(
            r#"# jiyu: CA variables for SSR (ADR 0009). Written by jiyu; edits are overwritten.
_jiyu_ca_env() {{
  local root={root} bundle={bundle} repos={repos} inside=0 dir v saved here np
  for v in {adding}; do
    if [[ -r $root ]]; then
      [[ -z ${{(P)v-}} ]] && export $v=$root
    elif [[ ${{(P)v-}} == "$root" ]]; then
      unset $v
    fi
  done
  np=${{NO_PROXY-}}
  if [[ -n ${{no_proxy-}} && $no_proxy != "$np" ]]; then np=${{np:+$np,}}$no_proxy; fi
  case ",${{np// /}}," in
    *",*,"*|*",{tld},"*|*",{bypass},"*) ;;
    *)
      np=${{np:+$np,}}{bypass}
      export NO_PROXY=$np no_proxy=$np
      ;;
  esac
  if [[ -r $repos ]]; then
    here=${{PWD:A}}
    while IFS= read -r dir; do
      if [[ -n $dir && ( $here == "$dir" || $here == "$dir"/* ) ]]; then inside=1; break; fi
    done < $repos
  fi
  for v in {replacing}; do
    saved={SAVED_PREFIX}$v
    if (( inside )) && [[ -r $bundle ]]; then
      if [[ ${{(P)v-}} != "$bundle" ]]; then
        if [[ -n ${{(P)v+x}} ]]; then export $saved=${{(P)v}}; else unset $saved; fi
        export $v=$bundle
      fi
    elif [[ ${{(P)v-}} == "$bundle" ]]; then
      if [[ -n ${{(P)saved+x}} ]]; then export $v=${{(P)saved}}; else unset $v; fi
      unset $saved
    fi
  done
}}
_jiyu_ca_stale() {{
  local root={root} bundle={bundle} v
  for v in {adding}; do
    if [[ ${{(P)v-}} == "$root" ]]; then
      [[ -r $root ]] || _jiyu_ca_env
      break
    fi
  done
  for v in {replacing}; do
    if [[ ${{(P)v-}} == "$bundle" ]]; then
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
    if [[ -r $root ]]; then
      if [[ -z ${{!v-}} ]]; then export "$v=$root"; fi
    elif [[ ${{!v-}} == "$root" ]]; then
      unset "$v"
    fi
  done
  np=${{NO_PROXY-}}
  if [[ -n ${{no_proxy-}} && $no_proxy != "$np" ]]; then np=${{np:+$np,}}$no_proxy; fi
  case ",${{np// /}}," in
    *",*,"*|*",{tld},"*|*",{bypass},"*) ;;
    *)
      np=${{np:+$np,}}{bypass}
      export NO_PROXY="$np" no_proxy="$np"
      ;;
  esac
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
  local root={root} bundle={bundle} v
  for v in {adding}; do
    if [[ ${{!v-}} == "$root" ]]; then
      [[ -r $root ]] || _jiyu_ca_env
      break
    fi
  done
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
        if test -r $root
            if test -z "$$v"
                set -gx $v $root
            end
        else if test "$$v" = "$root"
            set -e $v
        end
    end
    set -l np $NO_PROXY
    if test -n "$no_proxy"; and test "$no_proxy" != "$np"
        if test -z "$np"
            set np $no_proxy
        else
            set np "$np,$no_proxy"
        end
    end
    set -l listed (string split -- , "$np" | string trim)
    if not contains -- '*' $listed; and not contains -- {tld} $listed; and not contains -- {bypass} $listed
        if test -z "$np"
            set np {bypass}
        else
            set np "$np,{bypass}"
        end
        set -gx NO_PROXY $np
        set -gx no_proxy $np
    end
    set -l inside 0
    if test -r $repos
        set -l here (builtin pwd -P)
        while read -l dir
            if test -n "$dir"; and begin; test "$here" = "$dir"; or test (string sub -l (string length -- "$dir/") -- "$here") = "$dir/"; end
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
    set -l root {root}
    set -l bundle {bundle}
    for v in {adding}
        if test "$$v" = "$root"
            if not test -r $root
                _jiyu_ca_env
            end
            break
        end
    end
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

pub fn startup_file(home: &Path, shell: Shell) -> PathBuf {
    match shell {
        Shell::Zsh => zshenv(home, std::env::var_os("ZDOTDIR")),
        Shell::Bash => home.join(".bashrc"),
        Shell::Fish => home.join(".config/fish/conf.d/jiyu.fish"),
    }
}

fn zshenv(home: &Path, zdotdir: Option<std::ffi::OsString>) -> PathBuf {
    zdotdir
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| home.to_owned(), PathBuf::from)
        .join(".zshenv")
}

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

pub fn not_sourced(missing: &[&str]) -> String {
    let verb = if missing.len() == 1 { "does" } else { "do" };
    format!(
        "{} {verb} not source jiyu's hook, so SSR there does not trust jiyu's CA",
        missing.join(", ")
    )
}

pub fn is_installed(home: &Path, shell: Shell) -> bool {
    read(&startup_file(home, shell)).is_ok_and(|bytes| bytes.is_some_and(|b| holds_marker(&b)))
}

pub fn install(files: &Files, home: &Path, shell: Shell) -> anyhow::Result<Installed> {
    let path = startup_file(home, shell);
    let mut bytes = read(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .unwrap_or_default();
    if holds_marker(&bytes) {
        return Ok(Installed::Added(path));
    }
    if let Some(target) = managed_link(&path, home) {
        return Ok(Installed::Managed {
            path,
            target,
            line: startup_line(files, shell),
        });
    }
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(startup_line(files, shell).as_bytes());
    bytes.push(b'\n');
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    replace(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
    Ok(Installed::Added(path))
}

fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn holds_marker(bytes: &[u8]) -> bool {
    bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes())
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.jiyu-{}", std::process::id()));
    let mode = match fs::metadata(path) {
        Ok(meta) => meta.permissions().mode() & 0o7777,
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0o644,
        Err(err) => return Err(err),
    };
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    Removed(PathBuf),
    NotThere,
    /// The startup file is a symlink managed by another tool; the user takes
    /// the line out of its source themselves.
    Managed {
        path: PathBuf,
        target: PathBuf,
    },
}

/// Takes the hook line back out of `shell`'s startup file.
///
/// Only the marked line goes; everything else in the file is left as it is,
/// including a line the user wrote themselves that happens to look like it.
/// `~/.config/fish/conf.d/jiyu.fish` is jiyu's own file, so it is removed
/// rather than left empty.
pub fn uninstall(home: &Path, shell: Shell) -> anyhow::Result<Removed> {
    let path = startup_file(home, shell);
    let Some(bytes) = read(&path).with_context(|| format!("reading {}", path.display()))? else {
        return Ok(Removed::NotThere);
    };
    if !holds_marker(&bytes) {
        return Ok(Removed::NotThere);
    }
    if let Some(target) = managed_link(&path, home) {
        return Ok(Removed::Managed { path, target });
    }
    let kept: Vec<u8> = bytes
        .split_inclusive(|b| *b == b'\n')
        .filter(|line| !holds_marker(line))
        .flatten()
        .copied()
        .collect();
    let ours = shell == Shell::Fish;
    if ours && kept.iter().all(u8::is_ascii_whitespace) {
        fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        return Ok(Removed::Removed(path));
    }
    replace(&path, &kept).with_context(|| format!("writing {}", path.display()))?;
    Ok(Removed::Removed(path))
}

/// Where `shell`'s startup file really lives, when another tool manages it.
pub fn managed(home: &Path, shell: Shell) -> Option<PathBuf> {
    managed_link(&startup_file(home, shell), home)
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
    #[test]
    fn an_empty_zdotdir_does_not_make_the_startup_file_relative() {
        let home = Path::new("/home/ada");
        assert_eq!(zshenv(home, None), Path::new("/home/ada/.zshenv"));
        assert_eq!(zshenv(home, Some("".into())), Path::new("/home/ada/.zshenv"));
        assert_eq!(
            zshenv(home, Some("/etc/ada".into())),
            Path::new("/etc/ada/.zshenv")
        );
    }

    #[test]
    fn the_verb_agrees_with_how_many_shells_lack_the_hook() {
        assert_eq!(
            super::not_sourced(&["bash"]),
            "bash does not source jiyu's hook, so SSR there does not trust jiyu's CA"
        );
        assert_eq!(
            super::not_sourced(&["bash", "fish"]),
            "bash, fish do not source jiyu's hook, so SSR there does not trust jiyu's CA"
        );
    }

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

            let Some(inside) = run(shell, &files, &repo.join("apps"), &[], print) else {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            };
            assert_eq!(inside.trim(), format!("{root}|{bundle}"), "{}", shell.name());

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

            fs::write(&files.bundle, "BUNDLE\n").unwrap();
            let bare = run(shell, &files, &repo, &[], &script).unwrap();
            let unset = if shell == Shell::Fish { "" } else { "unset" };
            assert_eq!(bare.trim(), format!("{root}|{unset}"), "{}", shell.name());
        }
    }

    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_prompt_lets_go_of_the_adding_variables_when_the_root_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let files = files(&tmp.path().join("data"));
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let root = files.root.display().to_string();

        for shell in Shell::ALL {
            let prompt = match shell {
                Shell::Zsh => "for f in $precmd_functions; do $f; done",
                Shell::Bash => r#"eval "$PROMPT_COMMAND""#,
                Shell::Fish => "function __fish_on_interactive; end; emit fish_prompt",
            };
            let print = r#"echo "$NODE_EXTRA_CA_CERTS|$DENO_CERT""#;

            fs::write(&files.root, "ROOT\n").unwrap();
            let Some(set) = run(shell, &files, &elsewhere, &[], &format!("{prompt}; {print}")) else {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            };
            assert_eq!(set.trim(), format!("{root}|{root}"), "{}", shell.name());

            let script = format!("rm -f '{root}'; {prompt}; {print}");
            let gone = run(shell, &files, &elsewhere, &[], &script).unwrap();
            assert_eq!(gone.trim(), "|", "{}", shell.name());

            fs::write(&files.root, "ROOT\n").unwrap();
            let mine = [("NODE_EXTRA_CA_CERTS", "/mine.pem")];
            let kept = run(shell, &files, &elsewhere, &mine, &script).unwrap();
            assert_eq!(kept.trim(), "/mine.pem|", "{}", shell.name());
        }
    }

    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_hook_puts_jiyus_tld_in_the_proxy_bypass_list() {
        let tmp = tempfile::tempdir().unwrap();
        let files = files(&tmp.path().join("data"));
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let entry = super::super::proxy::entry(crate::tld::current().as_str());

        for shell in Shell::ALL {
            let print = r#"echo "$NO_PROXY|$no_proxy""#;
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
            let twice = run(
                shell,
                &files,
                &elsewhere,
                &[("NO_PROXY", &entry), ("no_proxy", &entry)],
                &again,
            )
            .unwrap();
            assert_eq!(twice.trim(), format!("{entry}|{entry}"), "{}", shell.name());
        }
    }

    #[test]
    #[allow(clippy::print_stderr, reason = "says which shells the test skipped")]
    fn the_hook_leaves_a_list_that_already_lets_jiyus_names_past_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let files = files(&tmp.path().join("data"));
        let elsewhere = tmp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let tld = crate::tld::current().as_str();
        let entry = super::super::proxy::entry(tld);

        for shell in Shell::ALL {
            let print = r#"echo "$NO_PROXY|$no_proxy""#;
            if run(shell, &files, &elsewhere, &[], "true").is_none() {
                eprintln!("{} is not installed; skipped", shell.name());
                continue;
            }
            for list in [
                "*".to_owned(),
                tld.to_owned(),
                entry.clone(),
                format!(".corp, {entry}"),
                format!("{tld},.corp"),
            ] {
                assert_eq!(
                    super::super::proxy::bypass(Some(&list), tld),
                    None,
                    "the other routes leave {list:?} alone too"
                );
                let upper = run(shell, &files, &elsewhere, &[("NO_PROXY", &list)], print).unwrap();
                assert_eq!(
                    upper.trim_end(),
                    format!("{list}|"),
                    "{} with {list:?}",
                    shell.name()
                );
                let lower = run(shell, &files, &elsewhere, &[("no_proxy", &list)], print).unwrap();
                assert_eq!(
                    lower.trim_end(),
                    format!("|{list}"),
                    "{} with {list:?}",
                    shell.name()
                );
            }
        }
    }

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
        assert_eq!(uninstall(tmp.path(), Shell::Bash).unwrap(), Removed::NotThere);
    }

    #[test]
    fn installing_keeps_every_byte_of_a_file_that_is_not_utf8() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        let path = tmp.path().join(".bashrc");
        let original = b"export EDITOR=vim\r\n# \x93\xfa\x96\x7b\r\nalias ll='ls -l'".to_vec();
        fs::write(&path, &original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        install(&files, tmp.path(), Shell::Bash).unwrap();
        let installed = fs::read(&path).unwrap();
        let line = format!("\n{}\n", startup_line(&files, Shell::Bash));
        assert_eq!(installed, [original.as_slice(), line.as_bytes()].concat());
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
        assert!(is_installed(tmp.path(), Shell::Bash));

        install(&files, tmp.path(), Shell::Bash).unwrap();
        assert_eq!(fs::read(&path).unwrap(), installed);
    }

    #[test]
    fn uninstalling_keeps_every_other_byte_and_line_ending() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".bashrc");
        let before = b"export EDITOR=vim\r\n# \x93\xfa\r\n".to_vec();
        let after = b"alias ll='ls -l'\r\n".to_vec();
        let ours = format!(". hook {MARKER}\n");
        fs::write(
            &path,
            [before.as_slice(), ours.as_bytes(), after.as_slice()].concat(),
        )
        .unwrap();

        assert!(is_installed(tmp.path(), Shell::Bash));
        assert!(matches!(
            uninstall(tmp.path(), Shell::Bash).unwrap(),
            Removed::Removed(_)
        ));
        assert_eq!(fs::read(&path).unwrap(), [before, after].concat());
        assert!(!is_installed(tmp.path(), Shell::Bash));
    }

    #[test]
    fn a_startup_file_that_cannot_be_read_is_an_error_and_is_left_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        let path = tmp.path().join(".bashrc");
        fs::create_dir(&path).unwrap();

        assert!(install(&files, tmp.path(), Shell::Bash).is_err());
        assert!(uninstall(tmp.path(), Shell::Bash).is_err());
        assert!(!is_installed(tmp.path(), Shell::Bash));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn installing_leaves_no_temporary_file_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let files = Files::new(tmp.path());
        install(&files, tmp.path(), Shell::Bash).unwrap();
        uninstall(tmp.path(), Shell::Bash).unwrap();
        let names: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [".bashrc"]);
    }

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
