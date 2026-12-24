//! The documents and the code are one list (docs/design/README.md,
//! 文書とコードの一致).
//!
//! What the requirements and the guide say the user can type, can write
//! in a settings file, can run in the playground, and can run jiyu on is
//! read out of clap, out of the settings types, out of `playground/` and
//! out of the verification records, and the two sides are compared. A
//! change to one side alone fails here, which is the point: a flag that
//! reached the binary and not the guide, or a guide that promised a
//! command the binary turned away, is what this replaces.
//!
//! Each test says every mismatch it found, not the first, so that one run
//! is enough to see what to change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use clap::CommandFactory;
use jiyu::approval::{self, Approvals};
use jiyu::args::Cli;
use jiyu::config::{Config, Project};
use jiyu_core::rewrite::Rewrite;
use jiyu_core::unknown::Unknown;

const REQUIREMENTS: &str = "docs/requirements.md";
const COMMANDS_GUIDE: &str = "docs/guide/commands.md";
const CONFIG_GUIDE: &str = "docs/guide/configuration.md";
const PROJECT_CONFIG_GUIDE: &str = "docs/guide/project-config.md";
const FRAMEWORKS_GUIDE: &str = "docs/guide/frameworks.md";
const TECH_NOTES: &str = "docs/tech-notes";
const PLAYGROUND: &str = "playground";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap_or_else(|err| panic!("reading {path}: {err}"))
}

fn section<'a>(text: &'a str, level: usize, title: &str) -> &'a str {
    let heading = format!("{} {title}", "#".repeat(level));
    let start = text
        .lines()
        .scan(0, |offset, line| {
            let at = *offset;
            *offset += line.len() + 1;
            Some((at, line))
        })
        .find(|(_, line)| *line == heading)
        .map_or_else(
            || panic!("no heading `{heading}`"),
            |(at, line)| at + line.len() + 1,
        );
    let rest = &text[start..];
    let end = rest
        .lines()
        .scan(0, |offset, line| {
            let at = *offset;
            *offset += line.len() + 1;
            Some((at, line))
        })
        .find(|(_, line)| heading_level(line).is_some_and(|l| l <= level))
        .map_or(rest.len(), |(at, _)| at);
    &rest[..end]
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.bytes().take_while(|b| *b == b'#').count();
    (hashes > 0 && line.as_bytes().get(hashes) == Some(&b' ')).then_some(hashes)
}

fn assert_none(what: &str, mismatches: &[String]) {
    assert!(
        mismatches.is_empty(),
        "{what} do not match:\n  {}",
        mismatches.join("\n  ")
    );
}

// ---------------------------------------------------------------------------
// The CLI

#[derive(Clone, Debug, PartialEq, Eq)]
struct Documented {
    path: Vec<String>,
    flags: Vec<DocFlag>,
    positionals: usize,
    built: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocFlag {
    name: String,
    short: bool,
    value: bool,
}

fn documented(text: &str) -> Vec<Documented> {
    let lines: Vec<&str> = text.lines().collect();
    let mut section_title = "";
    let mut commands = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some(title) = line.strip_prefix("## ") {
            section_title = title;
            continue;
        }
        let Some(heading) = line.strip_prefix("### ") else {
            continue;
        };
        assert!(
            heading.starts_with("jiyu "),
            "a command heading that is not one: `{heading}`"
        );
        let first_line = lines[i + 1..]
            .iter()
            .find(|l| !l.trim().is_empty())
            .copied()
            .unwrap_or("");
        let built = !(section_title.contains("まだ実装していない") || first_line.starts_with("まだ実装して"));
        commands.extend(parse_heading(heading, built));
    }
    commands
}

fn parse_heading(heading: &str, built: bool) -> Vec<Documented> {
    let heading = heading.replace("&lt;", "<").replace("&gt;", ">");
    let mut commands: Vec<Documented> = Vec::new();
    for part in heading.split(" / ") {
        let (words, groups) = words_and_groups(part);
        let path = if let Some(("jiyu", rest)) = words.split_first().map(|(w, r)| (w.as_str(), r)) {
            rest.iter().filter(|w| !w.starts_with('<')).cloned().collect()
        } else {
            // An alternative for the last word of the previous command.
            let previous = commands.last().expect("an alternative before any command");
            let mut path = previous.path.clone();
            path.pop();
            path.extend(words.iter().cloned());
            path
        };
        let mut flags = Vec::new();
        let mut positionals = words.iter().filter(|w| w.starts_with('<')).count();
        for group in groups {
            match parse_group(&group) {
                Some(flag) => flags.push(flag),
                None => positionals += 1,
            }
        }
        commands.push(Documented {
            path,
            flags,
            positionals,
            built,
        });
    }
    commands
}

fn words_and_groups(part: &str) -> (Vec<String>, Vec<String>) {
    let mut words = Vec::new();
    let mut groups = Vec::new();
    let mut rest = part;
    while let Some(open) = rest.find('[') {
        words.extend(rest[..open].split_whitespace().map(str::to_owned));
        let close = rest[open..].find(']').expect("a closing bracket") + open;
        groups.push(rest[open + 1..close].to_owned());
        rest = &rest[close + 1..];
    }
    words.extend(rest.split_whitespace().map(str::to_owned));
    (words, groups)
}

fn parse_group(group: &str) -> Option<DocFlag> {
    let mut tokens = group.split_whitespace();
    let first = tokens.next()?;
    let value = tokens.next().is_some_and(|t| t.starts_with('<'));
    if let Some(long) = first.strip_prefix("--") {
        if long.is_empty() {
            return None;
        }
        return Some(DocFlag {
            name: long.to_owned(),
            short: false,
            value,
        });
    }
    let short = first.strip_prefix('-')?;
    Some(DocFlag {
        name: short.to_owned(),
        short: true,
        value,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Built {
    path: Vec<String>,
    flags: Vec<BuiltFlag>,
    positionals: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BuiltFlag {
    long: Option<String>,
    short: Option<char>,
    value: bool,
}

impl BuiltFlag {
    fn spelled(&self) -> String {
        match (&self.long, self.short) {
            (Some(long), _) => format!("--{long}"),
            (None, Some(short)) => format!("-{short}"),
            (None, None) => "?".to_owned(),
        }
    }

    fn is(&self, flag: &DocFlag) -> bool {
        if flag.short {
            self.short.is_some_and(|s| s.to_string() == flag.name)
        } else {
            self.long.as_deref() == Some(flag.name.as_str())
        }
    }
}

fn built() -> Vec<Built> {
    fn walk(command: &clap::Command, path: &[String], out: &mut Vec<Built>) {
        for sub in command.get_subcommands() {
            // `help` is clap's own, added to every level.
            if sub.is_hide_set() || sub.get_name() == "help" {
                continue;
            }
            let mut path = path.to_vec();
            path.push(sub.get_name().to_owned());
            if sub.has_subcommands() {
                walk(sub, &path, out);
                continue;
            }
            let mut flags = Vec::new();
            let mut positionals = 0;
            for arg in sub.get_arguments() {
                if arg.is_hide_set() || matches!(arg.get_id().as_str(), "help" | "version") {
                    continue;
                }
                if arg.is_positional() {
                    positionals += 1;
                } else {
                    flags.push(BuiltFlag {
                        long: arg.get_long().map(str::to_owned),
                        short: arg.get_short(),
                        value: arg.get_action().takes_values(),
                    });
                }
            }
            out.push(Built {
                path,
                flags,
                positionals,
            });
        }
    }
    let mut command = Cli::command();
    command.build();
    let mut out = Vec::new();
    walk(&command, &[], &mut out);
    out
}

fn cli_mismatches(doc: &str, documented: &[Documented], built: &[Built]) -> Vec<String> {
    let mut out = Vec::new();
    for b in built {
        let name = format!("jiyu {}", b.path.join(" "));
        let Some(d) = documented.iter().find(|d| d.path == b.path) else {
            out.push(format!("{doc} has no heading for `{name}`"));
            continue;
        };
        if !d.built {
            out.push(format!("{doc} says `{name}` is not built, and clap has it"));
            continue;
        }
        if d.positionals != b.positionals {
            out.push(format!(
                "{doc}: `{name}` takes {} positional argument(s), the heading writes {}",
                b.positionals, d.positionals
            ));
        }
        for flag in &b.flags {
            let written: Vec<&DocFlag> = d.flags.iter().filter(|f| flag.is(f)).collect();
            match written.as_slice() {
                [] => out.push(format!(
                    "{doc}: `{name}` has `{}`, which the heading does not write",
                    flag.spelled()
                )),
                [one] if one.value != flag.value => out.push(format!(
                    "{doc}: `{}` on `{name}` {} a value, and the heading {}",
                    flag.spelled(),
                    if flag.value { "takes" } else { "takes no" },
                    if one.value { "writes one" } else { "writes none" }
                )),
                [_] => {}
                _ => out.push(format!(
                    "{doc}: the heading writes `{}` on `{name}` more than once",
                    flag.spelled()
                )),
            }
        }
        for flag in &d.flags {
            if !b.flags.iter().any(|f| f.is(flag)) {
                let dashes = if flag.short { "-" } else { "--" };
                out.push(format!(
                    "{doc}: the heading writes `{dashes}{}` on `{name}`, which clap does not have",
                    flag.name
                ));
            }
        }
    }
    for d in documented {
        let name = format!("jiyu {}", d.path.join(" "));
        let has = built.iter().any(|b| b.path == d.path);
        if d.built && !has {
            out.push(format!(
                "{doc} documents `{name}` as one that works, and clap has no such command"
            ));
        }
    }
    out
}

#[test]
fn the_cli_is_what_the_documents_say() {
    let built = built();
    assert!(
        built.iter().any(|b| b.path == ["ls"]),
        "clap has no `jiyu ls`; the walk is wrong"
    );

    let requirements = read(REQUIREMENTS);
    let mut mismatches = cli_mismatches(
        REQUIREMENTS,
        &documented(section(&requirements, 2, "CLI")),
        &built,
    );
    mismatches.extend(cli_mismatches(
        COMMANDS_GUIDE,
        &documented(&read(COMMANDS_GUIDE)),
        &built,
    ));
    assert_none("the CLI and the documents", &mismatches);
}

#[test]
fn a_heading_is_read_as_its_commands() {
    let commands = parse_heading(
        "jiyu register [&lt;port&gt;] / jiyu unregister [&lt;port&gt;] [--all]",
        true,
    );
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].path, ["register"]);
    assert_eq!(commands[0].positionals, 1);
    assert_eq!(commands[1].path, ["unregister"]);
    assert_eq!(commands[1].flags.len(), 1);

    let commands = parse_heading("jiyu daemon run / start / stop", true);
    let paths: Vec<_> = commands.iter().map(|c| c.path.join(" ")).collect();
    assert_eq!(paths, ["daemon run", "daemon start", "daemon stop"]);

    let commands = parse_heading("jiyu logs [-f] [-n <lines>]", true);
    assert_eq!(
        commands[0].flags,
        [
            DocFlag {
                name: "f".into(),
                short: true,
                value: false
            },
            DocFlag {
                name: "n".into(),
                short: true,
                value: true
            }
        ]
    );

    let commands = parse_heading("jiyu run [-- <command>]", true);
    assert_eq!(commands[0].positionals, 1);
    assert!(commands[0].flags.is_empty());
}

fn command_lines(text: &str) -> Vec<String> {
    let mut in_fence = false;
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        for span in line.split('`').skip(1).step_by(2) {
            for part in span.split("&&") {
                let part = part.trim().trim_end_matches('\\');
                if part == "jiyu" || part.starts_with("jiyu ") {
                    out.push(part.to_owned());
                }
            }
        }
    }
    out
}

fn command_line_mismatch(line: &str, cli: &clap::Command) -> Option<String> {
    let mut tokens = line.split_whitespace().skip(1).peekable();
    let mut command = cli;
    while let Some(sub) = tokens.peek().and_then(|word| command.find_subcommand(word)) {
        command = sub;
        tokens.next();
    }
    while let Some(token) = tokens.next() {
        if token == "--" {
            break;
        }
        let arg = if let Some(long) = token.strip_prefix("--") {
            let (name, inline) = long
                .split_once('=')
                .map_or((long, false), |(name, _)| (name, true));
            let arg = command.get_arguments().find(|a| a.get_long() == Some(name));
            if let Some(arg) = arg
                && !inline
                && arg.get_action().takes_values()
            {
                tokens.next();
            }
            arg
        } else if let Some(shorts) = token.strip_prefix('-').filter(|s| !s.is_empty()) {
            let mut found = None;
            for short in shorts.chars() {
                found = command.get_arguments().find(|a| a.get_short() == Some(short));
                if found.is_none() {
                    break;
                }
            }
            if found.is_some_and(|a| a.get_action().takes_values()) {
                tokens.next();
            }
            found
        } else if command.has_subcommands() {
            return Some(format!(
                "`{line}`: `{token}` is no subcommand of `{}`",
                command.get_name()
            ));
        } else {
            continue;
        };
        if arg.is_none() {
            return Some(format!("`{line}`: `{}` has no `{token}`", command.get_name()));
        }
    }
    None
}

#[test]
fn every_command_line_the_documents_write_is_one_clap_takes() {
    let mut cli = Cli::command();
    cli.build();
    let mut pages = vec![REQUIREMENTS.to_owned()];
    let guide = root().join("docs/guide");
    let mut guides: Vec<String> = std::fs::read_dir(&guide)
        .unwrap_or_else(|err| panic!("listing {}: {err}", guide.display()))
        .map(|entry| PathBuf::from(entry.expect("an entry").file_name()))
        .filter(|name| name.extension().is_some_and(|ext| ext == "md"))
        .map(|name| format!("docs/guide/{}", name.display()))
        .collect();
    guides.sort();
    pages.extend(guides);
    let mut seen = 0;
    let mut mismatches = Vec::new();
    for page in &pages {
        for line in command_lines(&read(page)) {
            seen += 1;
            if let Some(mismatch) = command_line_mismatch(&line, &cli) {
                mismatches.push(format!("{page}: {mismatch}"));
            }
        }
    }
    assert!(seen > 0, "no command line was found; the reading is wrong");
    assert_none("the command lines in the documents and clap", &mismatches);
}

#[test]
fn a_command_line_is_held_to_its_command() {
    let mut cli = Cli::command();
    cli.build();
    assert_eq!(
        command_lines("run `jiyu daemon stop && jiyu daemon start`, not `jiyu-doctor.<tld>`"),
        ["jiyu daemon stop", "jiyu daemon start"]
    );
    for good in [
        "jiyu",
        "jiyu --help",
        "jiyu port --take 4000",
        "jiyu logs -f -n 50",
        "jiyu register <port>",
        "jiyu run -- vite --port 3000",
        "jiyu daemon reload",
    ] {
        assert_eq!(command_line_mismatch(good, &cli), None, "{good}");
    }
    for bad in [
        "jiyu list",
        "jiyu ls --everything",
        "jiyu daemon restart",
        "jiyu logs -x",
    ] {
        assert!(command_line_mismatch(bad, &cli).is_some(), "{bad}");
    }
}

const README: &str = "README.md";

fn readme_commands(text: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            let line = line.strip_prefix("$ ").unwrap_or(line).trim();
            if line.starts_with("jiyu ") {
                commands.push(line.to_owned());
            }
            continue;
        }
        for (i, span) in line.split('`').enumerate() {
            if i % 2 == 1 && span.starts_with("jiyu ") {
                commands.push(span.to_owned());
            }
        }
    }
    commands
}

fn readme_mismatch(command: &str, built: &[Built]) -> Option<String> {
    let words: Vec<&str> = command.split_whitespace().skip(1).collect();
    let end = words.iter().position(|w| *w == "--").unwrap_or(words.len());
    let words = &words[..end];
    let Some(b) = built
        .iter()
        .filter(|b| b.path.len() <= words.len() && b.path.iter().zip(words).all(|(p, w)| p == w))
        .max_by_key(|b| b.path.len())
    else {
        return Some(format!(
            "{README} names `{command}`, and clap has no such command"
        ));
    };
    let unknown: Vec<&str> = words
        .iter()
        .filter(|w| w.starts_with('-'))
        .filter(|w| {
            !b.flags.iter().any(|f| match w.strip_prefix("--") {
                Some(long) => f.long.as_deref() == Some(long),
                None => w[1..].chars().eq(f.short),
            })
        })
        .copied()
        .collect();
    (!unknown.is_empty()).then(|| {
        format!(
            "{README} names `{command}`, and clap has no `{}` on it",
            unknown.join("`, `")
        )
    })
}

#[test]
fn the_readme_names_the_commands_that_exist() {
    let built = built();
    let commands = readme_commands(&read(README));
    let mut mismatches: Vec<String> = [
        "jiyu init",
        "jiyu ls",
        "jiyu open",
        "jiyu doctor",
        "jiyu doctor --fix",
        "jiyu ls --all",
        "jiyu logs",
    ]
    .iter()
    .filter(|needed| !commands.iter().any(|c| c == *needed))
    .map(|needed| format!("{README} does not name `{needed}`"))
    .collect();
    mismatches.extend(commands.iter().filter_map(|c| readme_mismatch(c, &built)));
    assert_none("the README and the CLI", &mismatches);
}

#[test]
fn a_readme_command_is_checked_against_clap() {
    let built = built();
    assert_eq!(readme_mismatch("jiyu ls --all", &built), None);
    assert_eq!(readme_mismatch("jiyu daemon run", &built), None);
    assert_eq!(readme_mismatch("jiyu run -- pnpm dev", &built), None);
    assert!(readme_mismatch("jiyu ls --everything", &built).is_some());
    assert!(readme_mismatch("jiyu repair", &built).is_some());
    assert_eq!(
        readme_commands("Run `jiyu ls` or `cargo run`\n```text\n$ jiyu open\n```\n"),
        ["jiyu ls", "jiyu open"]
    );
}

#[test]
fn the_readme_installs_jiyu_before_it_runs_jiyu_init() {
    let readme = read(README);
    let install = readme
        .find("cargo install --locked --path crates/jiyu")
        .expect("README.md shows how to build jiyu from source");
    let init = readme.find("jiyu init").expect("README.md names `jiyu init`");
    assert!(
        install < init,
        "README.md names `jiyu init` before it shows how to install jiyu"
    );
}

// ---------------------------------------------------------------------------
// The settings files

fn key_paths(value: &toml::Value, prefix: &str, out: &mut BTreeSet<String>) {
    match value {
        toml::Value::Table(table) => {
            assert!(
                !table.is_empty(),
                "`{prefix}` is an empty table, which says nothing about its keys"
            );
            for (key, value) in table {
                let key = if prefix == "projects" { "*" } else { key.as_str() };
                let path = if prefix.is_empty() {
                    key.to_owned()
                } else {
                    format!("{prefix}.{key}")
                };
                key_paths(value, &path, out);
            }
        }
        _ => {
            out.insert(prefix.to_owned());
        }
    }
}

fn toml_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        match (&mut current, line.trim_end()) {
            (None, "```toml") => current = Some(String::new()),
            (Some(block), "```") => blocks.push(std::mem::take(block)),
            (Some(block), _) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, _) => {}
        }
        if line.trim_end() == "```" {
            current = None;
        }
    }
    blocks
}

fn read_keys() -> BTreeSet<String> {
    let mut config = Config::default();
    config.projects.insert(
        "shop".to_owned(),
        Project {
            rewrite: Rewrite {
                origin: Some("http://localhost:1111".to_owned()),
                referer: Some("http://localhost:1111/".to_owned()),
                unknown: Unknown::default(),
            },
            unknown: Unknown::default(),
        },
    );
    let value = toml::Value::try_from(&config).expect("the settings serialize");
    let mut keys = BTreeSet::new();
    key_paths(&value, "", &mut keys);
    keys
}

fn documented_keys() -> BTreeSet<String> {
    let guide = read(CONFIG_GUIDE);
    let blocks = toml_blocks(&guide);
    assert!(!blocks.is_empty(), "{CONFIG_GUIDE} has no toml example");
    let mut keys = BTreeSet::new();
    for block in &blocks {
        let config: Config = toml::from_str(block).unwrap_or_else(|err| {
            panic!("an example in {CONFIG_GUIDE} does not read as a settings file: {err}\n{block}")
        });
        let unknown: Vec<String> = config.unknown_keys().into_iter().map(|k| k.path).collect();
        assert!(
            unknown.is_empty(),
            "an example in {CONFIG_GUIDE} writes keys this build skips: {}",
            unknown.join(", ")
        );
        let table: toml::Value =
            toml::from_str(block).expect("an example that read as settings reads as a table");
        key_paths(&table, "", &mut keys);
    }
    keys
}

#[test]
fn the_global_settings_are_what_the_guide_writes() {
    let read = read_keys();
    let documented = documented_keys();
    let mut mismatches = Vec::new();
    for key in read.difference(&documented) {
        mismatches.push(format!(
            "`{key}` is read, and no example in {CONFIG_GUIDE} writes it"
        ));
    }
    for key in documented.difference(&read) {
        mismatches.push(format!("{CONFIG_GUIDE} writes `{key}`, which is not read"));
    }
    assert_none("the global settings and the guide", &mismatches);
}

fn project_value(text: &str) -> toml::Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("jiyu.toml"), text).unwrap();
    let mut approvals = Approvals::default();
    approvals.approve(approval::read(dir.path()).expect("a project file").project, 1);
    let approved = approval::approved(&approvals, dir.path()).expect("approved as it reads");
    let mut value = toml::Value::try_from(jiyu::config::project_config(dir.path()))
        .expect("the project settings serialize");
    let toml::Value::Table(gated) =
        toml::Value::try_from(approved.settings()).expect("the approved settings serialize")
    else {
        panic!("the approved settings are a table");
    };
    value.as_table_mut().expect("a table").extend(gated);
    value
}

#[test]
fn the_project_settings_are_what_the_guide_lists() {
    let guide = read(PROJECT_CONFIG_GUIDE);
    let listed: BTreeSet<String> = section(&guide, 2, "いま書ける項目")
        .split('`')
        .skip(1)
        .step_by(2)
        .map(|code| code.trim_matches(|c| c == '[' || c == ']').to_owned())
        .collect();
    let value = project_value("");
    let read: BTreeSet<String> = value.as_table().expect("a table").keys().cloned().collect();
    let mut mismatches = Vec::new();
    for key in read.difference(&listed) {
        mismatches.push(format!(
            "`{key}` is read from a project file, and {PROJECT_CONFIG_GUIDE} does not list it"
        ));
    }
    for key in listed.difference(&read) {
        mismatches.push(format!("{PROJECT_CONFIG_GUIDE} lists `{key}`, which is not read"));
    }
    assert_none("the project settings and the guide", &mismatches);
}

fn codes(text: &str) -> Vec<String> {
    text.split('`').skip(1).step_by(2).map(str::to_owned).collect()
}

fn at<'a>(value: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(value, |value, key| value.get(key))
}

#[test]
fn the_example_settings_are_the_defaults() {
    let guide = read(CONFIG_GUIDE);
    let blocks = toml_blocks(&guide);
    let block = blocks
        .iter()
        .find(|block| block.lines().any(|line| line.starts_with("tld = ")))
        .expect("an example writes the top-level keys");
    let example: Config = toml::from_str(block).expect("the example reads as settings");
    let example = toml::Value::try_from(&example).expect("the settings serialize");
    let default = toml::Value::try_from(Config::default()).expect("the settings serialize");
    let mut written = BTreeSet::new();
    key_paths(
        &toml::from_str(block).expect("the example reads as a table"),
        "",
        &mut written,
    );
    let mut compared = 0;
    let mut mismatches = Vec::new();
    for key in written.iter().filter(|key| !key.starts_with("projects.")) {
        let Some(default) = at(&default, key) else {
            continue;
        };
        if default.is_array() {
            continue;
        }
        compared += 1;
        let example = at(&example, key);
        if example != Some(default) {
            mismatches.push(format!(
                "{CONFIG_GUIDE} writes `{key}` as {}, and its default is {default}",
                example.map_or_else(|| "nothing".to_owned(), ToString::to_string)
            ));
        }
    }
    assert!(compared > 0, "no example value was compared; the walk is wrong");
    assert_none("the example settings and the defaults", &mismatches);
}

#[test]
fn the_presets_are_what_the_guides_list() {
    let presets: BTreeSet<String> = jiyu_core::devcmd::PRESETS
        .iter()
        .map(|p| (*p).to_owned())
        .collect();
    let guide = read(CONFIG_GUIDE);
    let listed: BTreeSet<String> = guide
        .lines()
        .skip_while(|line| !line.starts_with("最初から登録してある preset は"))
        .skip(1)
        .skip_while(|line| line.is_empty())
        .take_while(|line| line.starts_with('*') || line.starts_with("  *"))
        .filter(|line| line.starts_with("  *"))
        .flat_map(codes)
        .collect();
    let mut mismatches = Vec::new();
    for preset in presets.difference(&listed) {
        mismatches.push(format!(
            "`{preset}` is a preset, and {CONFIG_GUIDE} does not list it"
        ));
    }
    for command in listed.difference(&presets) {
        mismatches.push(format!(
            "{CONFIG_GUIDE} lists `{command}` as a preset, which it is not"
        ));
    }
    let frameworks = read(FRAMEWORKS_GUIDE);
    let table: Vec<String> = section(&frameworks, 2, "起動のコマンド")
        .lines()
        .filter(|line| line.starts_with("| ") && !line.starts_with("| 種類"))
        .flat_map(codes)
        .collect();
    assert!(!table.is_empty(), "{FRAMEWORKS_GUIDE} has no table of presets");
    for command in table.iter().filter(|c| !presets.contains(*c)) {
        mismatches.push(format!(
            "{FRAMEWORKS_GUIDE} lists `{command}` as a preset, which it is not"
        ));
    }
    assert_none("the presets and the guides", &mismatches);
}

fn numbers_after(text: &str, opening: &str) -> Vec<u16> {
    let (_, rest) = text
        .split_once(opening)
        .unwrap_or_else(|| panic!("no `{opening}` in the text"));
    let inside = rest.split_once(')').map_or(rest, |(inside, _)| inside);
    inside
        .split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .map(|n| n.parse().expect("a port"))
        .collect()
}

#[test]
fn the_ports_left_out_without_a_setting_are_the_code() {
    let guide = read(CONFIG_GUIDE);
    let mut mismatches = Vec::new();
    let written: BTreeSet<u16> = numbers_after(&guide, "デバッガのポート (").into_iter().collect();
    let debugger: BTreeSet<u16> = jiyu_core::judge::DEBUGGER_PORTS
        .iter()
        .map(|(port, _)| *port)
        .collect();
    if written != debugger {
        mismatches.push(format!(
            "{CONFIG_GUIDE} writes the debugger ports {written:?}, and the code leaves out {debugger:?}"
        ));
    }
    let written = numbers_after(&guide, "OS が選んだポート (");
    let ephemeral = jiyu_core::judge::EPHEMERAL_PORTS;
    if !written
        .windows(2)
        .any(|pair| pair == [*ephemeral.start(), *ephemeral.end()])
    {
        mismatches.push(format!(
            "{CONFIG_GUIDE} writes the ports the OS picks as {written:?}, and the code has {ephemeral:?}"
        ));
    }
    assert_none("the ports left out and the guide", &mismatches);
}

fn project_sample(key: &str) -> Option<&'static str> {
    Some(match key {
        "services" => "[services]\nweb = 5173\n",
        "dev_commands" => "dev_commands = [\"make serve\"]\n",
        "ignore" => "[ignore]\nports = [6006]\n",
        "unified_origin" => "[unified_origin]\norigin = \"http://localhost:3000\"\n",
        "rewrite" => "[rewrite.api]\norigin = \"http://localhost:3000\"\n",
        "cors" => "[cors]\nallow = [\"api\"]\n",
        "intercept" => "intercept = [\"api.dev.example.com\"]\n",
        "forward" => "[forward]\n\"/api\" = \"https://dev-api.example.com\"\n",
        _ => return None,
    })
}

#[test]
fn the_project_settings_that_need_approval_are_what_the_guide_says() {
    let guide = read(PROJECT_CONFIG_GUIDE);
    let default = project_value("");
    let mut mismatches = Vec::new();
    for line in section(&guide, 2, "いま書ける項目")
        .lines()
        .filter(|l| l.starts_with("* "))
    {
        let Some(key) = codes(line)
            .last()
            .map(|c| c.trim_matches(|c| c == '[' || c == ']').to_owned())
        else {
            continue;
        };
        let Some(sample) = project_sample(&key) else {
            mismatches.push(format!(
                "this test has no sample of `{key}` to check its approval with"
            ));
            continue;
        };
        let value = project_value(sample);
        assert_ne!(
            value.get(&key),
            default.get(&key),
            "the sample of `{key}` sets nothing"
        );
        let said = line.contains("承認が要る");
        if approval::needs_approval(Path::new("jiyu.toml"), sample) != said {
            mismatches.push(format!(
                "{PROJECT_CONFIG_GUIDE} says `{key}` {} approval, and it {}",
                if said { "needs" } else { "needs no" },
                if said { "does not" } else { "does" }
            ));
        }
    }
    assert_none(
        "the project settings that need approval and the guide",
        &mismatches,
    );
}

// ---------------------------------------------------------------------------
// The frameworks

const VERIFIED: &[(&str, &[&str])] = &[
    ("Vite", &["node/apps/web"]),
    ("Next.js", &["node/apps/nextjs"]),
    ("Nuxt", &["node/apps/nuxt"]),
    ("SvelteKit", &["node/apps/sveltekit"]),
    ("Astro", &["node/apps/astro"]),
    ("Remix", &["node/apps/react-router"]),
    ("Rails", &["rails"]),
    ("Laravel", &["laravel"]),
    ("Laravel の Vite", &["laravel"]),
    ("FastAPI", &["fastapi"]),
    ("Django", &["django"]),
    ("Phoenix", &["phoenix"]),
    ("Bun の `Bun.serve`", &["node/apps/api"]),
    (
        "Rust、Go、Ruby、Python の標準的な HTTP サーバー",
        &["rust", "go", "ruby", "python"],
    ),
    (
        "開発サーバーを止めてから起動し直したときの案内ページと、起動を検知した時点での自動の読み込み直し",
        &[],
    ),
];

fn playground_servers() -> BTreeSet<String> {
    fn dirs(path: &Path) -> impl Iterator<Item = String> {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .unwrap_or_else(|err| panic!("listing {}: {err}", path.display()))
            .map(|entry| entry.expect("an entry"))
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names.into_iter()
    }
    let playground = root().join(PLAYGROUND);
    let mut servers: BTreeSet<String> = dirs(&playground).filter(|name| name != "node").collect();
    servers.extend(dirs(&playground.join("node/apps")).map(|name| format!("node/apps/{name}")));
    servers
}

#[test]
fn the_verified_frameworks_are_the_playground() {
    let guide = read(FRAMEWORKS_GUIDE);
    let listed: Vec<String> = section(&guide, 2, "検証済みのもの")
        .lines()
        .filter_map(|line| line.strip_prefix("* "))
        .map(|item| {
            // An item is a sentence that names what was verified first: "Nuxt (4.5.2) では、…",
            // "Rust、Go、Ruby、Python の標準的な HTTP サーバーでは、…", "…の読み込み直しも確認しました。"
            let end = [" (", "では", "は、", "も確認"]
                .iter()
                .filter_map(|mark| item.find(mark))
                .min()
                .unwrap_or(item.len());
            item[..end].trim().to_owned()
        })
        .collect();
    let table: BTreeMap<&str, &[&str]> = VERIFIED.iter().copied().collect();
    let mut mismatches = Vec::new();
    for item in &listed {
        if !table.contains_key(item.as_str()) {
            mismatches.push(format!("{FRAMEWORKS_GUIDE} lists `{item}`, which the table in this test does not place in {PLAYGROUND}/"));
        }
    }
    for (item, _) in VERIFIED {
        if !listed.iter().any(|l| l == item) {
            mismatches.push(format!(
                "the table in this test has `{item}`, which {FRAMEWORKS_GUIDE} does not list"
            ));
        }
    }
    let placed: BTreeSet<String> = VERIFIED
        .iter()
        .flat_map(|(_, dirs)| dirs.iter().map(|d| (*d).to_owned()))
        .collect();
    let servers = playground_servers();
    for dir in servers.difference(&placed) {
        mismatches.push(format!(
            "{PLAYGROUND}/{dir} is a dev server no item of {FRAMEWORKS_GUIDE} is verified with"
        ));
    }
    for dir in placed.difference(&servers) {
        mismatches.push(format!(
            "the table in this test names {PLAYGROUND}/{dir}, which does not exist"
        ));
    }
    assert_none("the verified frameworks and the playground", &mismatches);
}

// ---------------------------------------------------------------------------
// Compatibility

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Machine {
    macos: String,
    build: String,
}

fn machines(text: &str) -> BTreeSet<Machine> {
    let mut out = BTreeSet::new();
    for (at, _) in text.match_indices("macOS ") {
        let rest = &text[at + "macOS ".len()..];
        let version: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let Some(rest) = rest[version.len()..].strip_prefix(" (ビルド ") else {
            continue;
        };
        let build: String = rest.chars().take_while(|c| *c != ')').collect();
        if !version.is_empty() && !build.is_empty() {
            out.insert(Machine {
                macos: version,
                build,
            });
        }
    }
    out
}

const ARCHITECTURES: [&str; 2] = ["Apple Silicon", "Intel"];

fn architectures(text: &str) -> BTreeSet<&'static str> {
    ARCHITECTURES.into_iter().filter(|a| text.contains(a)).collect()
}

fn records() -> Vec<(String, String)> {
    let dir = root().join(TECH_NOTES);
    let mut records: Vec<(String, String)> = std::fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("listing {}: {err}", dir.display()))
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| {
            name.strip_prefix("verification-")
                .and_then(|rest| rest.strip_suffix(".md"))
                .is_some_and(|date| date.len() == 7 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
        })
        .map(|name| {
            let text = read(&format!("{TECH_NOTES}/{name}"));
            (name, text)
        })
        .collect();
    records.sort();
    records
}

#[test]
fn the_verified_machines_are_the_records() {
    let requirements = read(REQUIREMENTS);
    let compatibility = section(&requirements, 3, "互換性");
    let claimed: Vec<&str> = compatibility
        .lines()
        .filter(|line| line.contains("確かめた範囲は"))
        .collect();
    assert!(
        !claimed.is_empty(),
        "{REQUIREMENTS} does not say what was verified"
    );
    let claimed_text = claimed.join("\n");
    let claimed_machines = machines(&claimed_text);
    let claimed_architectures = architectures(&claimed_text);
    let counted: Option<usize> = claimed.iter().find_map(|line| {
        let (before, _) = line.split_once(" 台")?;
        before.rsplit(' ').next()?.parse().ok()
    });

    let records = records();
    assert!(!records.is_empty(), "no verification record in {TECH_NOTES}");
    let mut recorded_machines = BTreeSet::new();
    let mut recorded_architectures = BTreeSet::new();
    for (name, text) in &records {
        let environment = section(text, 2, "環境");
        let machines = machines(environment);
        assert!(
            !machines.is_empty(),
            "{TECH_NOTES}/{name} names no machine under 環境"
        );
        recorded_machines.extend(machines);
        recorded_architectures.extend(architectures(environment));
    }

    let mut mismatches = Vec::new();
    for m in claimed_machines.difference(&recorded_machines) {
        mismatches.push(format!(
            "{REQUIREMENTS} says macOS {} (ビルド {}) was verified, and no record was written on it",
            m.macos, m.build
        ));
    }
    for m in recorded_machines.difference(&claimed_machines) {
        mismatches.push(format!(
            "a record was written on macOS {} (ビルド {}), and {REQUIREMENTS} does not count it",
            m.macos, m.build
        ));
    }
    for a in claimed_architectures.difference(&recorded_architectures) {
        mismatches.push(format!(
            "{REQUIREMENTS} says {a} was verified, and no record was written on one"
        ));
    }
    for a in recorded_architectures.difference(&claimed_architectures) {
        mismatches.push(format!(
            "a record was written on {a}, and {REQUIREMENTS} does not say so"
        ));
    }
    if let Some(counted) = counted
        && counted != recorded_machines.len()
    {
        mismatches.push(format!(
            "{REQUIREMENTS} counts {counted} machine(s), and the records were written on {}",
            recorded_machines.len()
        ));
    }
    assert_none("the verified machines and the records", &mismatches);
}

#[test]
fn a_machine_is_read_from_its_build() {
    let found = machines("macOS 26.5.2 と 27.0 で確かめ、macOS 27.0 (ビルド 26A428) の 1 台で通した");
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [Machine {
            macos: "27.0".into(),
            build: "26A428".into()
        }]
    );
}
