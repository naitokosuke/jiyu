//! The global config file (requirements: 設定ファイル; ADR 0011).
//!
//! `config.toml` or `config.json` in the config directory. Every key is
//! optional; a missing file means the defaults. The daemon reads the file
//! again when it changes, so a setting takes effect without a restart,
//! except the fallback ports, which are bound once at start.
//!
//! A key jiyu does not read costs only that key: it is skipped, and named
//! in `jiyu doctor` and in the daemon's log ([`Config::unknown_keys`]).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::Context;
use jiyu_core::devcmd::DevCommands;
use jiyu_core::unknown::Unknown;
use serde::{Deserialize, Serialize};

// `Serialize` on the settings is for `tests/docs.rs`, which writes a
// settings table out to learn the keys this build reads and holds the
// guide to that list (docs/design/README.md, 文書とコードの一致). jiyu
// itself never writes the file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// Open a newly assigned URL in the browser (ADR 0018).
    pub open_in_browser: bool,
    /// Show a desktop notification for a newly assigned URL.
    pub notifications: bool,
    /// Commands that start a dev server, on top of the presets (ADR 0023).
    pub dev_commands: Vec<String>,
    /// Presets to turn off, written as they appear in `jiyu_core::devcmd::PRESETS`.
    pub disabled_presets: Vec<String>,
    pub ports: Ports,
    pub ignore: Ignore,
    pub logs: Logs,
    /// Settings that apply to one project, by its name (ADR 0017): the
    /// last label of its names before the TLD.
    ///
    /// These live in the user's own file rather than the project's,
    /// because ADR 0016 asks for an approval only where the settings
    /// arrive with the clone. A key the user typed here is their own.
    pub projects: std::collections::BTreeMap<String, Project>,
    #[serde(flatten)]
    pub unknown: Unknown,
}

/// What the user set for one project of theirs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Project {
    /// What this project's requests present to their upstream, for a dev
    /// API that only accepts one origin.
    pub rewrite: jiyu_core::rewrite::Rewrite,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Config {
    /// The commands that make a listening process a dev server.
    pub fn commands(&self) -> DevCommands {
        DevCommands::new(&self.disabled_presets, &self.dev_commands)
    }

    /// What each project's requests present to their upstream.
    pub fn rewrites(&self) -> jiyu_core::rewrite::Rewrites {
        jiyu_core::rewrite::Rewrites::new(
            self.projects
                .iter()
                .map(|(name, project)| (name.clone(), project.rewrite.clone()))
                .collect(),
        )
    }

    /// The keys in the file that this build does not read, each with the
    /// path a person would write it at.
    ///
    /// The global config used to refuse the whole file over one of these
    /// (`deny_unknown_fields`), and the daemon then kept the last good
    /// config: every other setting in the file stopped working, silently,
    /// until the next `jiyu doctor` (#169). The requirements list settings
    /// nothing reads yet, so the likeliest unknown key is one the user was
    /// told about, and losing their working settings is the worst of the
    /// three answers — worse than skipping the key, and worse than an error
    /// that names it. Skipping and naming is what is left.
    pub fn unknown_keys(&self) -> Vec<UnknownKey> {
        let nested = [
            ("ports", &self.ports.unknown),
            ("ignore", &self.ignore.unknown),
            ("logs", &self.logs.unknown),
        ];
        let mut keys: Vec<UnknownKey> = self.unknown.keys().map(UnknownKey::at).collect();
        for (table, unknown) in nested {
            keys.extend(unknown.keys().map(|key| UnknownKey::at(format!("{table}.{key}"))));
        }
        for (name, project) in &self.projects {
            keys.extend(
                project
                    .unknown
                    .keys()
                    .map(|key| UnknownKey::at(format!("projects.{name}.{key}"))),
            );
            keys.extend(
                project
                    .rewrite
                    .unknown
                    .keys()
                    .map(|key| UnknownKey::at(format!("projects.{name}.rewrite.{key}"))),
            );
        }
        keys
    }
}

/// A key the config file carried that jiyu does not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKey {
    /// The key as it would be written, such as `tld` or `ignore.patterns`.
    pub path: String,
    /// Where the setting stands, when this is one the requirements list
    /// and nothing reads yet.
    pub not_built: Option<&'static str>,
}

impl UnknownKey {
    fn at(path: impl Into<String>) -> Self {
        let path = path.into();
        let not_built = NOT_BUILT
            .iter()
            .find_map(|(key, stands)| (*key == path).then_some(*stands));
        Self { path, not_built }
    }
}

impl std::fmt::Display for UnknownKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.not_built {
            Some(stands) => write!(f, "`{}` is not built yet: {stands}", self.path),
            // A misspelling and a setting whose key nobody has decided on
            // land here together, and the reader is the one who can tell
            // them apart — so the line says where each answer is.
            None => write!(
                f,
                "`{}` is not a setting jiyu has; the guide lists the keys it reads, and the \
                 requirements mark the settings it does not read yet",
                self.path
            ),
        }
    }
}

/// Keys the requirements list (設定ファイル) whose name is settled but
/// whose reader is not written, so that writing one is answered with where
/// it stands rather than with "no such setting".
///
/// Only the two whose spelling the documents already fix are here: `tld` is
/// the key ADR 0002 promised, and `patterns` is the third member of a table
/// whose other two ([`Ignore`]) are read. For the rest of the unbuilt
/// settings — not registering with the trust store, publishing on the
/// network, Docker's ports — no key name has been decided, and guessing one
/// here would put a name in the user's mouth that nothing else in jiyu uses.
const NOT_BUILT: [(&str, &str); 2] = [
    (
        "tld",
        "every name still ends in `.localhost`, which the CA's name constraints, \
         the resolver and the DNS answers all assume (ADR 0002)",
    ),
    (
        "ignore.patterns",
        "`ignore` takes whole ports and whole process names, matched exactly",
    ),
];

/// A project's own settings, from `jiyu.toml` or `jiyu.json` at the root of
/// its worktree. Only the keys below are read; the rest of the project
/// settings belong to features that came later.
///
/// Both files now skip a key they do not read rather than refusing the
/// file. Only the global one names what it skipped: that file is the one
/// the user typed into, and a key that does nothing is theirs to fix. A
/// project file arrives with the clone, so its unread keys are as likely to
/// be a teammate's settings for a jiyu newer than this one, and a report
/// about a file the reader cannot change is noise.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub dev_commands: Vec<String>,
    /// The servers this project runs, by the label their URL should take:
    /// `web = 5173` for the worktree's own name, `api = 3000` for
    /// `api.<worktree name>` (ADR 0017).
    pub services: std::collections::BTreeMap<String, u16>,
}

/// The label a server on `port` should take, as the project declared it.
/// `Some(None)` means the worktree's own name, with no label of its own.
pub fn service_label(project: &ProjectConfig, port: u16) -> Option<Option<&str>> {
    let (name, _) = project.services.iter().find(|(_, p)| **p == port)?;
    Some((name != WEB_SERVICE).then_some(name.as_str()))
}

/// The declared service that takes the worktree's own name.
const WEB_SERVICE: &str = "web";

pub fn project_dev_commands(root: &Path) -> Vec<String> {
    project_config(root).dev_commands
}

/// The project's own settings, or the defaults when there is no file or it
/// cannot be read. A project's file must never stop the daemon.
pub fn project_config(root: &Path) -> ProjectConfig {
    let Located { path: Some(path), .. } = project_file(root) else {
        return ProjectConfig::default();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return ProjectConfig::default();
    };
    match parse::<ProjectConfig>(&path, &text) {
        Ok(project) => project,
        Err(err) => {
            tracing::warn!(file = %path.display(), err = format!("{err:#}"), "the project config could not be read");
            ProjectConfig::default()
        }
    }
}

fn project_file(root: &Path) -> Located {
    located(root.join("jiyu.toml"), root.join("jiyu.json"))
}

impl Default for Config {
    fn default() -> Self {
        Self {
            open_in_browser: true,
            dev_commands: Vec::new(),
            disabled_presets: Vec::new(),
            notifications: true,
            ports: Ports::default(),
            ignore: Ignore::default(),
            logs: Logs::default(),
            projects: std::collections::BTreeMap::new(),
            unknown: Unknown::default(),
        }
    }
}

/// Where the proxy listens when it does not have ports 80 and 443.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Ports {
    pub http: u16,
    pub https: u16,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            http: 8480,
            https: 8443,
            unknown: Unknown::default(),
        }
    }
}

/// What the daemon does with its own log (requirements: 観測性).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Logs {
    /// How large the log may grow before what it holds is moved aside
    /// ([`crate::daemon::rotate`]).
    pub max_size: Size,
    /// Whether every request whose `Origin` or `Referer` was replaced is
    /// written to the log, with what the browser sent beside what the
    /// upstream was given (requirements: 設定と可視化).
    ///
    /// Off by default, because the rewrite now fires for every stylesheet,
    /// font, image and ordinary navigation of a project that has one, and
    /// a line for each would fill `max_size` in minutes. That a rewrite is
    /// in effect, and what it turns each header into, is in the log
    /// whatever this says: the proxy writes the first request of each shape
    /// by itself. This is for the other question — whether the rewrite
    /// reached one particular request — and it is answered without
    /// restarting anything, because the daemon reads the settings again
    /// while it runs.
    pub rewrites: bool,
    /// Whether every request the proxy carried is written to the log, one
    /// line each (requirements: 観測性).
    ///
    /// Off by default, and for what it costs the log rather than for what
    /// it costs a request: the request pays for the line whether or not it
    /// is written and the measurement cannot see it
    /// (`carrying_a_request_and_logging_it_stays_within_the_budget`),
    /// while a page load of a hundred requests writes 20 KB at 199 bytes a
    /// line, so the default `max_size` is 52 page loads
    /// (`crates/jiyu/tests/log_volume.rs`). That would take with it the
    /// days of daemon events that are what `jiyu logs` is usually opened
    /// for. What a user gets without asking is the requests that did not
    /// work, which is what they would be looking for; turning this on is
    /// worth raising `max_size` with it.
    pub requests: bool,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Default for Logs {
    fn default() -> Self {
        Self {
            max_size: Size(DEFAULT_LOG_SIZE),
            rewrites: false,
            requests: false,
            unknown: Unknown::default(),
        }
    }
}

/// The size the log may reach before what it holds is moved aside.
///
/// The question this answers is what a person wants to find when they run
/// `jiyu logs` after something went wrong, not how much disk a megabyte
/// costs. Ordinary use writes on the order of 70 KB a day (202 KB over
/// three days on the machine in the report), so a megabyte is
/// roughly two weeks: a problem noticed days after it started is still
/// answered by the current file alone, which is the case that matters,
/// while the file stays small enough to open and search at once. One
/// previous file is kept, so the log costs at most twice this on disk.
///
/// The requirements give the same megabyte (docs/requirements.md, 観測性,
/// amended by #88), and say what it is measured against: the daemon's own
/// events and the requests the proxy could not carry. Every request is a
/// setting ([`Logs::requests`]), and turning it on is what turns the two
/// weeks into an afternoon, so the two are one decision.
const DEFAULT_LOG_SIZE: u64 = 1024 * 1024;

/// A size as a person writes it, such as `"1 MB"` or `"512 KB"`.
///
/// The setting takes a written size rather than a count of bytes because
/// the question behind it is how much of the log to keep: `1048576` is
/// easy to mistype by a factor of ten and hard to read back, while
/// `"1 MB"` can be checked at a glance and says in the file itself what
/// unit was meant. The suffixes go up by 1024, the way a file's size is
/// usually meant; the difference from powers of a thousand is a few per
/// cent, and nothing this number decides is that precise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Size(u64);

impl Size {
    pub const fn bytes(self) -> u64 {
        self.0
    }
}

/// The suffixes a size may carry, largest first so that `MB` is never read
/// as a `B` with `M` left over.
const UNITS: [(&str, u64); 4] = [
    ("gb", 1024 * 1024 * 1024),
    ("mb", 1024 * 1024),
    ("kb", 1024),
    ("b", 1),
];

impl std::str::FromStr for Size {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        let lower = text.to_ascii_lowercase();
        let (count, unit) = UNITS
            .iter()
            .find_map(|(suffix, unit)| Some((lower.strip_suffix(suffix)?, *unit)))
            .ok_or_else(|| format!("`{text}` has no unit; write a size such as \"1 MB\""))?;
        // Whole numbers only. A fraction would have to be rounded, and the
        // smaller unit says the same thing without anyone having to know
        // which way it rounds.
        let count: u64 = count.trim().parse().map_err(|_| {
            format!("`{text}` is not a whole number of B, KB, MB, or GB; for a fraction use the smaller unit, such as \"1536 KB\"")
        })?;
        let bytes = count
            .checked_mul(unit)
            .ok_or_else(|| format!("`{text}` is larger than any disk"))?;
        if bytes == 0 {
            return Err("a limit of zero would empty the log at every check".to_owned());
        }
        Ok(Self(bytes))
    }
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl Serialize for Size {
    /// The size in the largest unit that divides it, so that what was
    /// read as `"1MB"` is written as `"1 MB"` and not as a count of bytes
    /// the reader would refuse.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (suffix, unit) = UNITS
            .iter()
            .find(|(_, unit)| self.0.is_multiple_of(*unit))
            .copied()
            .unwrap_or(("b", 1));
        serializer.collect_str(&format_args!("{} {}", self.0 / unit, suffix.to_ascii_uppercase()))
    }
}

/// Listening processes that never get a URL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Ignore {
    pub ports: Vec<u16>,
    /// Process names, matched exactly.
    pub processes: Vec<String>,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Ignore {
    /// The rule that ignores a process, for showing why it got no URL.
    pub fn rule_for(&self, port: u16, process_name: &str) -> Option<String> {
        if self.ports.contains(&port) {
            return Some(format!("port {port}"));
        }
        self.processes
            .iter()
            .find(|p| *p == process_name)
            .map(|p| format!("process {p}"))
    }
}

/// The config file in use, and any other one beside it that is ignored.
#[derive(Debug, PartialEq, Eq)]
pub struct Located {
    pub path: Option<PathBuf>,
    pub ignored: Option<PathBuf>,
}

/// Finds the config file in `dir`: `config.toml` first, then `config.json`.
/// With both present, the JSON file is ignored (ADR 0011).
pub fn locate(dir: &Path) -> Located {
    located(dir.join("config.toml"), dir.join("config.json"))
}

/// The TOML file if it is there, else the JSON one; with both, the JSON
/// file is reported as ignored (ADR 0011).
fn located(toml: PathBuf, json: PathBuf) -> Located {
    match (toml.is_file(), json.is_file()) {
        (true, true) => Located {
            path: Some(toml),
            ignored: Some(json),
        },
        (true, false) => Located {
            path: Some(toml),
            ignored: None,
        },
        (false, true) => Located {
            path: Some(json),
            ignored: None,
        },
        (false, false) => Located {
            path: None,
            ignored: None,
        },
    }
}

pub fn dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::config_dir()?)
}

/// Reads the config. No file gives the defaults; a file that cannot be
/// read is an error naming it.
pub fn load(dir: &Path) -> anyhow::Result<Config> {
    let Some(path) = locate(dir).path else {
        return Ok(Config::default());
    };
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(&path, &text).with_context(|| format!("reading {}", path.display()))
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path, text: &str) -> anyhow::Result<T> {
    if path.extension().is_some_and(|e| e == "json") {
        Ok(serde_json::from_str(text)?)
    } else {
        Ok(toml::from_str(text)?)
    }
}

/// The config as the daemon sees it, read again when the file changes.
///
/// A file that cannot be read keeps the last good config, so a half-saved
/// edit does not turn everything back to the defaults.
pub struct Live {
    dir: PathBuf,
    state: Mutex<LiveState>,
}

struct LiveState {
    stamp: Option<(PathBuf, SystemTime)>,
    config: Config,
}

impl Live {
    pub fn new(dir: PathBuf) -> Self {
        let live = Self {
            dir,
            state: Mutex::new(LiveState {
                stamp: None,
                config: Config::default(),
            }),
        };
        live.refresh();
        live
    }

    pub fn get(&self) -> Config {
        self.refresh();
        self.state
            .lock()
            .expect("the config lock is not poisoned")
            .config
            .clone()
    }

    fn refresh(&self) {
        let path = locate(&self.dir).path;
        // The file the link finally points at, not just the link: home-manager
        // links the config into the Nix store, where every file's mtime is
        // the epoch, so only the target's path changes with the content.
        let stamp = path.as_ref().and_then(|p| {
            let target = std::fs::canonicalize(p).ok()?;
            let modified = std::fs::metadata(&target).and_then(|m| m.modified()).ok()?;
            Some((target, modified))
        });
        let mut state = self.state.lock().expect("the config lock is not poisoned");
        if state.stamp == stamp {
            return;
        }
        state.stamp = stamp;
        match load(&self.dir) {
            Ok(config) => {
                if config != state.config {
                    tracing::info!(?config, "config loaded");
                    // Once per edit, next to the line that says what was
                    // loaded, so that `jiyu logs` answers "why is my
                    // setting doing nothing" without waiting for a
                    // `jiyu doctor` the user has no reason to run.
                    for key in config.unknown_keys() {
                        tracing::warn!(key = key.path, "a key in the config file is not read: {key}");
                    }
                }
                state.config = config;
            }
            Err(err) => tracing::error!(
                err = format!("{err:#}"),
                "the config file has an error; keeping the last good config"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_optional() {
        let config: Config = toml::from_str("open_in_browser = false\n[ignore]\nports = [9229]\n").unwrap();
        assert!(!config.open_in_browser);
        assert!(config.notifications);
        assert_eq!(config.ports, Ports::default());
        assert_eq!(config.logs.max_size.bytes(), 1024 * 1024);
        assert_eq!(config.ignore.rule_for(9229, "node").as_deref(), Some("port 9229"));
        assert_eq!(config.ignore.rule_for(3000, "node"), None);
    }

    #[test]
    fn registered_commands_come_from_the_config_and_the_project() {
        let config: Config =
            toml::from_str("dev_commands = [\"ruby server.rb\"]\ndisabled_presets = [\"cargo run\"]\n")
                .unwrap();
        let commands = config.commands();
        let ruby = [vec!["ruby".to_owned(), "server.rb".to_owned()]];
        assert_eq!(commands.find(&ruby), Some("ruby server.rb"));
        assert_eq!(commands.find(&[vec!["cargo".to_owned(), "run".to_owned()]]), None);

        let dir = tempfile::tempdir().unwrap();
        assert!(project_dev_commands(dir.path()).is_empty());
        std::fs::write(dir.path().join("jiyu.toml"), "dev_commands = [\"make serve\"]\n").unwrap();
        assert_eq!(project_dev_commands(dir.path()), ["make serve"]);
    }

    #[test]
    fn a_project_declares_which_of_its_servers_takes_which_label() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("jiyu.toml"),
            "[services]\nweb = 5173\napi = 3000\n",
        )
        .unwrap();
        let project = project_config(dir.path());

        // `web` takes the worktree's own name, with no label of its own.
        assert_eq!(service_label(&project, 5173), Some(None));
        assert_eq!(service_label(&project, 3000), Some(Some("api")));
        // A port the project says nothing about is named as ever.
        assert_eq!(service_label(&project, 4000), None);
    }

    #[test]
    fn a_project_that_declares_nothing_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(service_label(&project_config(dir.path()), 5173), None);
    }

    /// A project config also carries settings for features that came later;
    /// reading the commands must not fail on them.
    #[test]
    fn unknown_keys_in_a_project_config_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("jiyu.toml"),
            "dev_commands = [\"./bin/server\"]\n[unified_origin]\nvalue = \"http://localhost:3000\"\n",
        )
        .unwrap();
        assert_eq!(project_dev_commands(dir.path()), ["./bin/server"]);
    }

    /// Neither of the line-per-request logs is on until it is asked for,
    /// and asking is one key each: a line for every stylesheet, font and
    /// image would fill the limit below in an afternoon
    /// (`crates/jiyu/tests/log_volume.rs`).
    #[test]
    fn a_line_for_every_request_is_off_until_it_is_asked_for() {
        assert!(!Config::default().logs.rewrites);
        assert!(!Config::default().logs.requests);
        let config: Config = toml::from_str("[logs]\nrewrites = true\nrequests = true\n").unwrap();
        assert!(config.logs.rewrites);
        assert!(config.logs.requests);
        // Asking for either says nothing about the limit.
        assert_eq!(config.logs.max_size, Logs::default().max_size);
    }

    #[test]
    fn the_log_limit_is_written_as_a_size() {
        let config: Config = toml::from_str("[logs]\nmax_size = \"20 MB\"\n").unwrap();
        assert_eq!(config.logs.max_size.bytes(), 20 * 1024 * 1024);

        // The spacing and the case are the user's to choose.
        for text in ["512kb", "512 KB", " 512 Kb "] {
            assert_eq!(text.parse::<Size>().unwrap().bytes(), 512 * 1024, "{text}");
        }
        assert_eq!("4096b".parse::<Size>().unwrap().bytes(), 4096);
        assert_eq!("2GB".parse::<Size>().unwrap().bytes(), 2 * 1024 * 1024 * 1024);
    }

    /// A size that cannot be read is an error naming it, which the daemon
    /// reports while keeping the last good config, rather than a number
    /// nobody meant.
    #[test]
    fn a_size_without_a_unit_or_past_a_disk_is_an_error() {
        for text in ["1048576", "1.5 MB", "MB", "", "0 MB", "99999999999 GB"] {
            assert!(text.parse::<Size>().is_err(), "{text}");
        }
        assert!(toml::from_str::<Config>("[logs]\nmax_size = 1048576\n").is_err());
    }

    /// The file the user typed the key into holds every other setting they
    /// rely on, and a daemon that refuses the file turns all of them off
    /// at once. The key is skipped and named instead (#169).
    #[test]
    fn a_key_jiyu_does_not_read_costs_only_that_key() {
        let config: Config = toml::from_str(
            "open_in_brwser = false\nnotifications = false\ndev_commands = [\"./bin/server\"]\n",
        )
        .unwrap();
        assert!(config.open_in_browser, "the misspelling set nothing");
        assert!(!config.notifications, "the keys beside it are still read");
        assert_eq!(config.dev_commands, ["./bin/server"]);

        let named = config.unknown_keys();
        assert_eq!(named.len(), 1, "{named:?}");
        assert_eq!(named[0].path, "open_in_brwser");
        assert_eq!(named[0].not_built, None);
        assert!(
            named[0].to_string().contains("is not a setting jiyu has"),
            "{}",
            named[0]
        );
    }

    /// A key the requirements list is not the same mistake as a
    /// misspelling: the user read it in jiyu's own documents, so the answer
    /// is where the setting stands, not that no such setting exists.
    #[test]
    fn a_key_the_requirements_list_says_it_is_not_built_yet() {
        let config: Config =
            toml::from_str("tld = \"test\"\n[ignore]\npatterns = [\"*-storybook\"]\n").unwrap();
        let named = config.unknown_keys();
        let paths: Vec<&str> = named.iter().map(|k| k.path.as_str()).collect();
        assert_eq!(paths, ["tld", "ignore.patterns"]);
        for key in &named {
            assert!(key.not_built.is_some(), "{key:?}");
            assert!(key.to_string().contains("is not built yet"), "{key}");
        }
        assert!(named[0].to_string().contains(".localhost"), "{}", named[0]);
    }

    /// Every table of the file, not only its top level: a key inside
    /// `[logs]` or `[projects.<name>.rewrite]` used to fail the whole file
    /// just as `tld` did.
    #[test]
    fn an_unknown_key_in_a_nested_table_is_named_with_its_path() {
        let config: Config = toml::from_str(
            "[ports]\nhttp = 9480\nhttp3 = 9443\n\
             [logs]\ndestination = \"~/jiyu.log\"\n\
             [projects.shop]\nintercept = []\n\
             [projects.shop.rewrite]\norgin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        assert_eq!(config.ports.http, 9480, "the table's own keys still parse");
        assert_eq!(config.ports.https, Ports::default().https);
        let paths: Vec<String> = config.unknown_keys().into_iter().map(|k| k.path).collect();
        assert_eq!(
            paths,
            [
                "ports.http3",
                "logs.destination",
                "projects.shop.intercept",
                "projects.shop.rewrite.orgin"
            ]
        );
    }

    #[test]
    fn a_config_jiyu_reads_whole_has_nothing_to_name() {
        let config: Config = toml::from_str(
            "open_in_browser = false\n[ignore]\nprocesses = [\"storybook\"]\n[projects.shop.rewrite]\norigin = \"http://localhost:1111\"\n",
        )
        .unwrap();
        assert!(config.unknown_keys().is_empty());
        assert_eq!(
            config
                .rewrites()
                .for_host("fix-cart.shop.localhost")
                .and_then(|r| r.origin.as_deref()),
            Some("http://localhost:1111")
        );
    }

    #[test]
    fn json_works_too() {
        let path = Path::new("config.json");
        let config: Config = parse(
            path,
            r#"{"notifications": false, "tld": "test", "ignore": {"processes": ["storybook"]}}"#,
        )
        .unwrap();
        assert!(!config.notifications);
        assert_eq!(
            config.ignore.rule_for(6006, "storybook").as_deref(),
            Some("process storybook")
        );
        // The JSON file loses no more to an unknown key than the TOML one.
        let named = config.unknown_keys();
        assert_eq!(named.len(), 1, "{named:?}");
        assert_eq!(named[0].path, "tld");
    }

    #[test]
    fn toml_wins_over_json_and_json_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        assert_eq!(locate(dir.path()).path, Some(dir.path().join("config.json")));
        std::fs::write(dir.path().join("config.toml"), "").unwrap();
        let located = locate(dir.path());
        assert_eq!(located.path, Some(dir.path().join("config.toml")));
        assert_eq!(located.ignored, Some(dir.path().join("config.json")));
    }

    #[test]
    fn the_daemon_keeps_the_last_good_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false").unwrap();
        let live = Live::new(dir.path().to_owned());
        assert!(!live.get().notifications);

        std::fs::write(&path, "notifications = ").unwrap();
        bump_mtime(&path);
        assert!(!live.get().notifications);

        std::fs::write(&path, "open_in_browser = false").unwrap();
        bump_mtime(&path);
        let config = live.get();
        assert!(config.notifications && !config.open_in_browser);
    }

    /// Keeping the last good config is for a file that cannot be read at
    /// all. A key jiyu does not read is not that: the edit beside it takes
    /// effect, and the key is named in the log and in `jiyu doctor`.
    #[test]
    fn a_key_jiyu_does_not_read_does_not_send_the_daemon_back_to_the_last_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false").unwrap();
        let live = Live::new(dir.path().to_owned());
        assert!(!live.get().notifications);

        std::fs::write(&path, "tld = \"test\"\nopen_in_browser = false\n").unwrap();
        bump_mtime(&path);
        let config = live.get();
        assert!(!config.open_in_browser, "the new file is in effect");
        assert!(
            config.notifications,
            "and the setting it dropped went back to its default"
        );
        assert_eq!(
            config.unknown_keys().first().map(|k| k.path.clone()),
            Some("tld".to_owned())
        );
    }

    /// home-manager switches a config by pointing the link at another file in
    /// the Nix store, where every file has the same mtime.
    #[test]
    fn a_relinked_config_is_read_again_even_with_the_same_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        std::fs::create_dir(&store).unwrap();
        let epoch = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        for (name, text) in [
            ("a.toml", "notifications = false"),
            ("b.toml", "notifications = true"),
        ] {
            let path = store.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(epoch)
                .unwrap();
        }
        let config_dir = dir.path().join("jiyu");
        std::fs::create_dir(&config_dir).unwrap();
        let link = config_dir.join("config.toml");
        std::os::unix::fs::symlink(store.join("a.toml"), &link).unwrap();
        let live = Live::new(config_dir);
        assert!(!live.get().notifications);

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(store.join("b.toml"), &link).unwrap();
        assert!(live.get().notifications);
    }

    /// Filesystems with coarse timestamps may not see two quick writes as
    /// different.
    fn bump_mtime(path: &Path) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(rand_secs());
        file.set_modified(later).unwrap();
    }

    fn rand_secs() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(10);
        N.fetch_add(10, Ordering::Relaxed)
    }
}
