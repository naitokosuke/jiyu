#![allow(
    clippy::print_stderr,
    reason = "a shell that is not installed is skipped, and the test says so"
)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use jiyu::ssr::{ADDING, Files, REPLACING, Shell, proxy, startup_line};
use jiyu::tld::Tld;

const ODD: &str = r#"it's "odd" $HOME `id` ü 日本 \\ \'"#;
const MINE: &str = r#"/certs/it's "mine" $PATH \\ \'.pem"#;
const THEIRS: &str = r#".corp,it's,"q",$x"#;
const OWN_NODE: &str = r#"/node's "own" $x.pem"#;
const SNAP: &str = "<snapshot>";

type Env = BTreeMap<String, String>;

struct Place {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    files: Files,
    shop: PathBuf,
    apps: PathBuf,
    beside: PathBuf,
    elsewhere: PathBuf,
}

impl Place {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let home = base.join(format!("home {ODD}"));
        let shop = base.join(format!("shop {ODD}"));
        let apps = shop.join(format!("apps {ODD}"));
        let beside = base.join(format!("shop {ODD}2"));
        let elsewhere = base.join(format!("elsewhere {ODD}"));
        for dir in [&home, &apps, &beside, &elsewhere] {
            fs::create_dir_all(dir).unwrap();
        }
        let made = Command::new(env!("CARGO_BIN_EXE_jiyu"))
            .arg("ca-cert")
            .current_dir(&elsewhere)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let files = Files::new(&home.join(".local/share/jiyu"));
        assert!(files.root.is_file(), "{}", files.root.display());
        fs::create_dir_all(files.bundle.parent().unwrap()).unwrap();
        fs::write(&files.bundle, "BUNDLE\n").unwrap();
        fs::write(&files.repos, format!("{}\n", shop.display())).unwrap();
        files.write_hooks().unwrap();
        for shell in Shell::ALL {
            let file = home.join(startup(shell));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, format!("{}\n", startup_line(&files, shell))).unwrap();
        }
        Self {
            _tmp: tmp,
            home,
            files,
            shop,
            apps,
            beside,
            elsewhere,
        }
    }

    fn root(&self) -> String {
        self.files.root.display().to_string()
    }

    fn bundle(&self) -> String {
        self.files.bundle.display().to_string()
    }

    fn session(
        &self,
        shell: Shell,
        program: &Path,
        dir: &Path,
        given: &[(&str, &str)],
        lines: &[&str],
    ) -> Vec<Env> {
        let snaps = tempfile::tempdir().unwrap();
        let mut taken = 0;
        let typed: Vec<String> = lines
            .iter()
            .map(|line| {
                if *line == SNAP {
                    taken += 1;
                    format!("/usr/bin/env -0 > '{}/{taken}'", snaps.path().display())
                } else {
                    (*line).to_owned()
                }
            })
            .collect();
        let jiyu = Path::new(env!("CARGO_BIN_EXE_jiyu")).parent().unwrap();
        let mut command = Command::new(program);
        command
            .current_dir(dir)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", jiyu.display()))
            .env("SHELL", program)
            .env("SHOP", &self.shop)
            .env("APPS", &self.apps)
            .env("BESIDE", &self.beside)
            .env("ELSEWHERE", &self.elsewhere)
            .env("BUNDLE", &self.files.bundle)
            .envs(given.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let typed_in = format!("{}\n", typed.join("\n"));
        match shell {
            Shell::Zsh => {
                command.args(["-f", "-i"]).stdin(Stdio::piped());
            }
            Shell::Bash => {
                command
                    .args(["--noprofile", "--norc", "-i"])
                    .stdin(Stdio::piped());
            }
            Shell::Fish => {
                let script = format!("{}\nemit fish_prompt\n", typed.join("\nemit fish_prompt\n"));
                command.args(["--no-config", "-c", &script]).stdin(Stdio::null());
            }
        }
        let mut child = command.spawn().unwrap();
        if let Some(mut input) = child.stdin.take() {
            input.write_all(typed_in.as_bytes()).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        let said = format!(
            "{} exited {:?}\n--- stdout\n{}--- stderr\n{}",
            shell.name(),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{said}");
        (1..=taken)
            .map(|n| {
                let raw = fs::read(snaps.path().join(n.to_string()))
                    .unwrap_or_else(|err| panic!("snapshot {n}: {err}\n{said}"));
                watched_in(&String::from_utf8(raw).unwrap())
            })
            .collect()
    }
}

fn startup(shell: Shell) -> &'static str {
    match shell {
        Shell::Zsh => ".zshenv",
        Shell::Bash => ".bashrc",
        Shell::Fish => ".config/fish/conf.d/jiyu.fish",
    }
}

fn start(shell: Shell) -> String {
    let file = startup(shell);
    match shell {
        Shell::Fish => format!(r#"source "$HOME/{file}""#),
        Shell::Zsh | Shell::Bash => format!(r#". "$HOME/{file}""#),
    }
}

fn watched() -> Vec<String> {
    ADDING
        .into_iter()
        .chain(REPLACING)
        .map(str::to_owned)
        .chain(REPLACING.map(|v| format!("_JIYU_SAVED_{v}")))
        .chain(proxy::BYPASS.map(str::to_owned))
        .collect()
}

fn watched_in(dump: &str) -> Env {
    let names = watched();
    dump.split('\0')
        .filter_map(|entry| entry.split_once('='))
        .filter(|(name, _)| names.iter().any(|n| n == name))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn each_shell(mut test: impl FnMut(Shell, &Path)) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for shell in Shell::ALL {
        let found = std::env::split_paths(&path)
            .map(|dir| dir.join(shell.name()))
            .find(|program| program.is_file());
        match found {
            Some(program) => test(shell, &program),
            None => eprintln!(
                "{} is not on PATH, so its code was not run; skipped",
                shell.name()
            ),
        }
    }
}

#[test]
fn the_hook_follows_cd_in_and_out_of_a_project() {
    let place = Place::new();
    let (root, bundle) = (place.root(), place.bundle());
    let list = format!("{THEIRS},{}", proxy::entry(jiyu::tld::current().as_str()));
    let outside = env(&[
        ("NODE_EXTRA_CA_CERTS", &root),
        ("DENO_CERT", &root),
        ("SSL_CERT_FILE", MINE),
        ("NO_PROXY", &list),
        ("no_proxy", &list),
    ]);
    let mut inside = outside.clone();
    inside.extend(env(&[
        ("SSL_CERT_FILE", &bundle),
        ("REQUESTS_CA_BUNDLE", &bundle),
        ("CURL_CA_BUNDLE", &bundle),
        ("_JIYU_SAVED_SSL_CERT_FILE", MINE),
    ]));

    each_shell(|shell, program| {
        let start = start(shell);
        let seen = place.session(
            shell,
            program,
            &place.elsewhere,
            &[("SSL_CERT_FILE", MINE), ("NO_PROXY", THEIRS)],
            &[
                &start,
                SNAP,
                r#"cd "$APPS""#,
                SNAP,
                r#"cd "$BESIDE""#,
                SNAP,
                r#"cd "$SHOP""#,
                SNAP,
                r#"cd "$ELSEWHERE""#,
                SNAP,
                r#"cd "$APPS""#,
                r#"rm -f "$BUNDLE""#,
                SNAP,
            ],
        );
        let expected = [&outside, &inside, &outside, &inside, &outside, &outside];
        for (step, (seen, expected)) in seen.iter().zip(expected).enumerate() {
            assert_eq!(seen, expected, "{} at snapshot {}", shell.name(), step + 1);
        }
        assert_eq!(seen.len(), expected.len(), "{}", shell.name());
        fs::write(&place.files.bundle, "BUNDLE\n").unwrap();
    });
}

#[test]
fn the_hook_keeps_both_bypass_lists_when_they_differ() {
    let place = Place::new();
    let root = place.root();
    let list = format!("{THEIRS},.intra,{}", proxy::entry(jiyu::tld::current().as_str()));
    let expected = env(&[
        ("NODE_EXTRA_CA_CERTS", &root),
        ("DENO_CERT", &root),
        ("NO_PROXY", &list),
        ("no_proxy", &list),
    ]);

    each_shell(|shell, program| {
        let start = start(shell);
        let seen = place.session(
            shell,
            program,
            &place.elsewhere,
            &[("NO_PROXY", THEIRS), ("no_proxy", ".intra")],
            &[&start, SNAP, r#"cd "$APPS""#, r#"cd "$ELSEWHERE""#, SNAP],
        );
        assert_eq!(seen[0], expected, "{} after the hook first runs", shell.name());
        assert_eq!(seen[1], expected, "{} after it runs again", shell.name());
    });
}

#[test]
fn a_shell_opened_inside_a_project_gives_the_variables_back_when_it_leaves() {
    let place = Place::new();
    let (root, bundle) = (place.root(), place.bundle());
    let entry = proxy::entry(jiyu::tld::current().as_str());
    let inherited = [
        ("NODE_EXTRA_CA_CERTS", OWN_NODE),
        ("SSL_CERT_FILE", bundle.as_str()),
        ("_JIYU_SAVED_SSL_CERT_FILE", MINE),
    ];
    let outside = env(&[
        ("NODE_EXTRA_CA_CERTS", OWN_NODE),
        ("DENO_CERT", &root),
        ("SSL_CERT_FILE", MINE),
        ("NO_PROXY", &entry),
        ("no_proxy", &entry),
    ]);
    let mut inside = outside.clone();
    inside.extend(env(&[
        ("SSL_CERT_FILE", &bundle),
        ("REQUESTS_CA_BUNDLE", &bundle),
        ("CURL_CA_BUNDLE", &bundle),
        ("_JIYU_SAVED_SSL_CERT_FILE", MINE),
    ]));

    each_shell(|shell, program| {
        let start = start(shell);
        let seen = place.session(
            shell,
            program,
            &place.apps,
            &inherited,
            &[&start, SNAP, r#"cd "$ELSEWHERE""#, SNAP, r#"cd "$SHOP""#, SNAP],
        );
        assert_eq!(
            seen,
            [inside.clone(), outside.clone(), inside.clone()],
            "{}",
            shell.name()
        );
    });
}

#[test]
fn eval_of_ca_env_sets_the_variables_and_puts_them_back() {
    let place = Place::new();
    let (root, bundle) = (place.root(), place.bundle());
    let list = format!("{THEIRS},{}", proxy::entry(Tld::default().as_str()));
    let outside = env(&[
        ("NODE_EXTRA_CA_CERTS", &root),
        ("DENO_CERT", &root),
        ("SSL_CERT_FILE", MINE),
        ("NO_PROXY", &list),
        ("no_proxy", &list),
    ]);
    let mut inside = outside.clone();
    inside.extend(env(&[
        ("SSL_CERT_FILE", &bundle),
        ("REQUESTS_CA_BUNDLE", &bundle),
        ("CURL_CA_BUNDLE", &bundle),
        ("_JIYU_SAVED_SSL_CERT_FILE", MINE),
    ]));
    let eval = r#"eval "$(jiyu ca-env)""#;

    each_shell(|shell, program| {
        let seen = place.session(
            shell,
            program,
            &place.apps,
            &[("SSL_CERT_FILE", MINE), ("NO_PROXY", THEIRS)],
            &[
                eval,
                SNAP,
                r#"cd "$BESIDE""#,
                eval,
                SNAP,
                r#"cd "$SHOP""#,
                eval,
                SNAP,
                r#"cd "$ELSEWHERE""#,
                eval,
                SNAP,
            ],
        );
        assert_eq!(
            seen,
            [inside.clone(), outside.clone(), inside.clone(), outside.clone()],
            "{}",
            shell.name()
        );
    });
}

#[test]
fn a_project_path_with_pattern_characters_is_compared_literally() {
    let place = Place::new();
    let (root, bundle) = (place.root(), place.bundle());
    let base = place.shop.parent().unwrap();
    let project = base.join("p*q?r[st]");
    let decoy = base.join("pXXqYrs");
    let starred = base.join("pXXq?r[st]");
    for dir in [project.join("apps"), decoy.join("apps"), starred.join("apps")] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(&place.files.repos, format!("{}\n", project.display())).unwrap();
    let entry = proxy::entry(jiyu::tld::current().as_str());
    let outside = env(&[
        ("NODE_EXTRA_CA_CERTS", &root),
        ("DENO_CERT", &root),
        ("SSL_CERT_FILE", MINE),
        ("NO_PROXY", &entry),
        ("no_proxy", &entry),
    ]);
    let mut inside = outside.clone();
    inside.extend(env(&[
        ("SSL_CERT_FILE", &bundle),
        ("REQUESTS_CA_BUNDLE", &bundle),
        ("CURL_CA_BUNDLE", &bundle),
        ("_JIYU_SAVED_SSL_CERT_FILE", MINE),
    ]));
    let given = [
        ("SSL_CERT_FILE", MINE),
        ("PROJECT", project.to_str().unwrap()),
        ("DECOY", decoy.to_str().unwrap()),
        ("STARRED", starred.to_str().unwrap()),
    ];

    each_shell(|shell, program| {
        let options: &[&str] = match shell {
            Shell::Zsh => &[
                "",
                "setopt GLOB_SUBST",
                "setopt GLOB_SUBST KSH_GLOB EXTENDED_GLOB",
            ],
            Shell::Bash | Shell::Fish => &[""],
        };
        for option in options {
            let start = start(shell);
            let seen = place.session(
                shell,
                program,
                &place.elsewhere,
                &given,
                &[
                    option,
                    &start,
                    r#"cd "$PROJECT/apps""#,
                    SNAP,
                    r#"cd "$DECOY""#,
                    SNAP,
                    r#"cd "$PROJECT""#,
                    SNAP,
                    r#"cd "$DECOY/apps""#,
                    SNAP,
                    r#"cd "$STARRED/apps""#,
                    SNAP,
                ],
            );
            assert_eq!(
                seen,
                [
                    inside.clone(),
                    outside.clone(),
                    inside.clone(),
                    outside.clone(),
                    outside.clone(),
                ],
                "{} with {option:?}",
                shell.name()
            );
        }
    });
}
