use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{ADDING, Change, Files, REPLACING, SAVED_PREFIX, ensure, proxy};

const URL_VAR: &str = "JIYU_URL";

const NAME_VAR: &str = "JIYU_NAME";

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
    let line = command.join(" ");
    if let Err(err) = mark_this_run(&line) {
        warn(&format!(
            "could not leave a mark for this run ({err}); a server that renames itself may get no URL"
        ));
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

fn child_env(bypass: Option<&str>, named: Option<&jiyu_api::Reserved>, ca: Vec<Change>) -> Vec<Change> {
    let mut changes = Vec::new();
    if let Some(list) = bypass {
        changes.extend(proxy::BYPASS.map(|name| Change::set(name, list)));
    }
    changes.push(Change::set(jiyu_platform::listen::RUN_MARKER, "1"));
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

fn mark_this_run(command: &str) -> anyhow::Result<()> {
    crate::runmark::Marks::located()?.mark_self(command)?;
    Ok(())
}

async fn name_this_run(command: String) -> Option<jiyu_api::Reserved> {
    let mark = crate::runmark::Marks::of_this_process()?;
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
    use super::super::tests::{env, value};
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
        assert_eq!(value(&without, jiyu_platform::listen::RUN_MARKER), Some("1"));
    }
}
