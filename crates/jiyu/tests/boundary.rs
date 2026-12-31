use std::path::{Path, PathBuf};

const SHARED_WITH_THE_DAEMON: [&str; 20] = [
    "agent",
    "approval",
    "blocking",
    "browser",
    "ca",
    "choices",
    "config",
    "daemon",
    "elapsed",
    "home",
    "hosts",
    "listening",
    "logs",
    "registered",
    "runmark",
    "ssr",
    "standard_ports",
    "starts",
    "store",
    "tld",
];

const ENTRY: &str = "daemon::run";

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn shipped(source: &str) -> &str {
    source.split("#[cfg(test)]\nmod ").next().unwrap_or(source)
}

fn named_after<'a>(source: &'a str, prefix: &'a str) -> impl Iterator<Item = &'a str> {
    source.match_indices(prefix).map(move |(at, _)| {
        let rest = &source[at + prefix.len()..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        &rest[..end]
    })
}

fn crossings(file: &Path, source: &str, in_daemon: bool) -> Vec<String> {
    let source = shipped(source);
    if in_daemon {
        named_after(source, "crate::")
            .filter(|module| !SHARED_WITH_THE_DAEMON.contains(module))
            .map(|module| format!("{} names crate::{module}", file.display()))
            .collect()
    } else {
        ["crate::daemon::", "jiyu::daemon::"]
            .into_iter()
            .flat_map(|prefix| named_after(source, prefix))
            .filter(|item| format!("daemon::{item}") != ENTRY)
            .map(|item| format!("{} names daemon::{item}", file.display()))
            .collect()
    }
}

#[test]
fn the_daemon_and_the_commands_meet_only_in_modules_that_belong_to_neither() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let daemon = src.join("daemon");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let found: Vec<String> = files
        .iter()
        .flat_map(|file| {
            let source = std::fs::read_to_string(file).unwrap();
            crossings(
                file.strip_prefix(&src).unwrap(),
                &source,
                file.starts_with(&daemon),
            )
        })
        .collect();
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[test]
fn a_crossing_is_found_in_either_direction_and_tests_are_left_alone() {
    let command = "fn main() { crate::daemon::reserve::held_now(); jiyu::daemon::run(); }";
    assert_eq!(
        crossings(Path::new("doctor.rs"), command, false),
        ["doctor.rs names daemon::reserve"]
    );
    let daemon = "use crate::tld::Tld;\nfn f() { crate::doctor::run(); }\n#[cfg(test)]\nmod tests { use crate::ls::ls; }";
    assert_eq!(
        crossings(Path::new("daemon/health.rs"), daemon, true),
        ["daemon/health.rs names crate::doctor"]
    );
}
