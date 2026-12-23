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
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::Context;
use jiyu_core::devcmd::DevCommands;
use jiyu_core::ignore::Ignore;
use jiyu_core::unknown::Unknown;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

// `Serialize` on the settings is for `tests/docs.rs`, which writes a
// settings table out to learn the keys this build reads and holds the
// guide to that list (docs/design/README.md, 文書とコードの一致). jiyu
// itself never writes the file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is a setting the user writes as true or false"
)]
pub struct Config {
    /// Takes effect with a CA made for it ([`crate::tld`]).
    pub tld: jiyu_core::tld::Tld,
    pub open_in_browser: bool,
    pub notifications: bool,
    /// False keeps jiyu's root CA out of the trust store (ADR 0029).
    pub trust: bool,
    /// True shares every URL on the local network under a `.local` name
    /// (ADR 0012).
    pub lan: bool,
    pub dev_commands: Vec<String>,
    pub disabled_presets: Vec<String>,
    pub ports: Ports,
    pub ignore: Ignore,
    pub logs: Logs,
    /// These live in the user's own file rather than the project's,
    /// because ADR 0016 asks for an approval only where the settings
    /// arrive with the clone. A key the user typed here is their own.
    pub projects: std::collections::BTreeMap<String, Project>,
    #[serde(flatten)]
    pub unknown: Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Project {
    pub rewrite: jiyu_core::rewrite::Rewrite,
    #[serde(flatten)]
    pub unknown: Unknown,
}

impl Config {
    pub fn commands(&self) -> DevCommands {
        DevCommands::new(&self.disabled_presets, &self.dev_commands)
    }

    pub fn rewrites(&self) -> jiyu_core::rewrite::Rewrites {
        jiyu_core::rewrite::Rewrites::new(
            self.projects
                .iter()
                .map(|(name, project)| (name.clone(), project.rewrite.clone()))
                .collect(),
        )
    }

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownKey {
    pub path: String,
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

/// Only a setting whose key the documents already fix belongs here; every
/// one of them is built now.
const NOT_BUILT: [(&str, &str); 0] = [];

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
    pub services: std::collections::BTreeMap<String, u16>,
    /// Needs no approval (ADR 0016): it can only take a URL away from the
    /// project's own servers.
    pub ignore: Ignore,
    /// Needs approval: it changes what the browser's requests show an API.
    /// Read only from [`crate::approval::approved`].
    pub unified_origin: jiyu_core::unified::UnifiedOrigin,
    /// Needs approval (ADR 0038): the `Origin` and `Referer` an API is
    /// shown, by the API as `jiyu cors` names it.
    pub rewrite: std::collections::BTreeMap<String, jiyu_core::rewrite::Rewrite>,
    /// Needs approval (ADR 0038).
    pub cors: Cors,
    /// Needs approval: the external API domains intercepted in the browser
    /// `jiyu browser` starts (ADR 0013, ADR 0039).
    pub intercept: Vec<String>,
    /// Needs approval (ADR 0041): the upstream URL each path prefix of the
    /// worktree's names goes to in place of the dev server.
    pub forward: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Cors {
    /// The APIs jiyu allows the pages it serves by CORS for.
    pub allow: Vec<String>,
}

impl ProjectConfig {
    /// The approved content of a project's config, as settings.
    pub fn of(file: &crate::approval::ProjectFile) -> Self {
        parse(&file.path, &file.text).unwrap_or_default()
    }

    /// What it sets for the rewrites, the CORS allowance and the forwards,
    /// for the proxy to use once it is approved (ADR 0038, ADR 0041).
    pub fn approved(&self) -> jiyu_core::rewrite::Approved {
        jiyu_core::rewrite::Approved {
            rewrites: self.rewrite.clone(),
            allow_cors: self.cors.allow.clone(),
            forwards: self.forward.clone(),
        }
    }

    /// Whether approving the config would turn something on.
    pub fn needs_approval(&self) -> bool {
        self.unified_origin.origin.is_some() || !self.approved().is_empty() || !self.intercept.is_empty()
    }
}

/// `text` with `origin` as the `origin` of `[rewrite.<api>]`, written so
/// that the rest of the file stays as it is. `None` when the result would
/// not read back so, for a file written in a way this does not follow.
pub fn with_origin(path: &Path, text: &str, api: &str, origin: &str) -> Option<String> {
    let written = if path.extension().is_some_and(|e| e == "json") {
        let mut value: serde_json::Value = if text.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(text).ok()?
        };
        value
            .as_object_mut()?
            .entry("rewrite")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()?
            .entry(api)
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()?
            .insert("origin".to_owned(), origin.into());
        serde_json::to_string_pretty(&value).ok()? + "\n"
    } else {
        toml_with_origin(text, api, origin)
    };
    let read: ProjectConfig = parse(path, &written).ok()?;
    let saved = read.rewrite.get(api)?.origin.as_deref();
    (saved == Some(origin)).then_some(written)
}

fn toml_with_origin(text: &str, api: &str, origin: &str) -> String {
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let bare = !api.is_empty()
        && api
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let header = format!("[rewrite.{}]", if bare { api.to_owned() } else { quoted(api) });
    let line = format!("origin = {}", quoted(origin));
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let table = |line: &str| line.split('#').next().unwrap_or("").trim().to_owned();
    if let Some(at) = lines.iter().position(|l| table(l) == header) {
        let end = lines[at + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map_or(lines.len(), |n| at + 1 + n);
        let existing = (at + 1..end).find(|&i| {
            lines[i]
                .trim_start()
                .strip_prefix("origin")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        });
        match existing {
            Some(i) => lines[i] = line,
            None => lines.insert(at + 1, line),
        }
    } else {
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(header);
        lines.push(line);
    }
    lines.join("\n") + "\n"
}

pub fn service_label(project: &ProjectConfig, port: u16) -> Option<Option<&str>> {
    let (name, _) = project.services.iter().find(|(_, p)| **p == port)?;
    Some((name != WEB_SERVICE).then_some(name.as_str()))
}

const WEB_SERVICE: &str = "web";

pub fn project_config(root: &Path) -> ProjectConfig {
    let Some((path, bytes)) = crate::projectfile::load(root) else {
        return ProjectConfig::default();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return ProjectConfig::default();
    };
    project_settings(&path, &text)
}

/// The defaults when the text does not read as a project config.
pub fn project_settings(path: &Path, text: &str) -> ProjectConfig {
    read_project_settings(path, text).unwrap_or_else(|err| {
        tracing::warn!(
            file = %path.display(),
            line = err.line,
            column = err.column,
            "the project config could not be read"
        );
        ProjectConfig::default()
    })
}

#[derive(Debug)]
pub struct Unreadable {
    line: usize,
    column: usize,
    why: String,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

pub fn read_project_settings(path: &Path, text: &str) -> Result<ProjectConfig, Unreadable> {
    if is_json(path) {
        serde_json::from_str(text).map_err(|err| Unreadable {
            line: err.line(),
            column: err.column(),
            why: err.to_string(),
        })
    } else {
        toml::from_str(text).map_err(|err| {
            let (line, column) = line_and_column(text, err.span().map_or(0, |span| span.start));
            Unreadable {
                line,
                column,
                why: format!("{} at line {line} column {column}", err.message().trim_end()),
            }
        })
    }
}

fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (
        before.matches('\n').count() + 1,
        before.get(line_start..).map_or(0, |l| l.chars().count()) + 1,
    )
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tld: jiyu_core::tld::Tld::default(),
            open_in_browser: true,
            dev_commands: Vec::new(),
            disabled_presets: Vec::new(),
            notifications: true,
            trust: true,
            lan: false,
            ports: Ports::default(),
            ignore: Ignore::default(),
            logs: Logs::default(),
            projects: std::collections::BTreeMap::new(),
            unknown: Unknown::default(),
        }
    }
}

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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Logs {
    pub max_size: Size,
    pub rewrites: bool,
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

/// The question this answers is what a person wants to find when they run
/// `jiyu logs` after something went wrong, not how much disk a megabyte
/// costs. Ordinary use writes on the order of 70 KB a day (202 KB over
/// three days on the machine in the report), so a megabyte is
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

#[derive(Debug, PartialEq, Eq)]
pub struct Located {
    pub path: Option<PathBuf>,
    pub ignored: Option<PathBuf>,
}

pub fn locate(dir: &Path) -> Located {
    located(dir.join("config.toml"), dir.join("config.json"))
}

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

pub fn load(dir: &Path) -> anyhow::Result<Config> {
    let Some(path) = locate(dir).path else {
        return Ok(Config::default());
    };
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(&path, &text).with_context(|| format!("reading {}", path.display()))
}

/// A file that cannot be read means the default; `jiyu doctor` names the
/// error on its `Config` line.
pub fn registers_trust() -> bool {
    dir()
        .ok()
        .and_then(|dir| load(&dir).ok())
        .is_none_or(|config| config.trust)
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path, text: &str) -> anyhow::Result<T> {
    if is_json(path) {
        Ok(serde_json::from_str(text)?)
    } else {
        Ok(toml::from_str(text)?)
    }
}

fn is_json(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
}

pub type Watched = watch::Receiver<Arc<Config>>;

const FOLLOW_EVERY: Duration = Duration::from_secs(1);

pub async fn follow(dir: PathBuf) -> anyhow::Result<(Watched, impl Future<Output = ()> + Send + 'static)> {
    follow_every(dir, FOLLOW_EVERY).await
}

pub(crate) async fn follow_every(
    dir: PathBuf,
    every: Duration,
) -> anyhow::Result<(Watched, impl Future<Output = ()> + Send + 'static)> {
    let reader = tokio::task::spawn_blocking(move || {
        if let Some(ignored) = locate(&dir).ignored {
            tracing::warn!(
                file = %ignored.display(),
                "this file is ignored because config.toml is beside it; move its settings into config.toml and remove it"
            );
        }
        Reader::new(dir)
    })
    .await?;
    let (publish, watched) = watch::channel(Arc::new(reader.config.clone()));
    let following = async move {
        let mut reader = reader;
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tick.tick().await;
            let read = tokio::task::spawn_blocking(move || {
                let changed = reader.refresh();
                (reader, changed)
            })
            .await;
            let Ok((read, changed)) = read else {
                tracing::error!("reading the config file panicked");
                return;
            };
            reader = read;
            if changed {
                publish.send_replace(Arc::new(reader.config.clone()));
            }
        }
    };
    Ok((watched, following))
}

pub fn read_once(dir: &Path) -> Watched {
    watch::channel(Arc::new(Reader::new(dir.to_owned()).config)).1
}

struct Reader {
    dir: PathBuf,
    stamp: Option<(PathBuf, SystemTime)>,
    config: Config,
}

impl Reader {
    fn new(dir: PathBuf) -> Self {
        let mut reader = Self {
            dir,
            stamp: None,
            config: Config::default(),
        };
        reader.refresh();
        reader
    }

    fn refresh(&mut self) -> bool {
        let path = locate(&self.dir).path;
        // The file the link finally points at, not just the link: home-manager
        // links the config into the Nix store, where every file's mtime is
        // the epoch, so only the target's path changes with the content.
        let stamp = path.as_ref().and_then(|p| {
            let target = std::fs::canonicalize(p).ok()?;
            let modified = std::fs::metadata(&target).and_then(|m| m.modified()).ok()?;
            Some((target, modified))
        });
        if self.stamp == stamp {
            return false;
        }
        self.stamp = stamp;
        match load(&self.dir) {
            Ok(config) => {
                let changed = config != self.config;
                if changed {
                    tracing::info!(?config, "config loaded");
                    // Once per edit, next to the line that says what was
                    // loaded, so that `jiyu logs` answers "why is my
                    // setting doing nothing" without waiting for a
                    // `jiyu doctor` the user has no reason to run.
                    for key in config.unknown_keys() {
                        tracing::warn!(
                            key = key.path,
                            file = %path.as_deref().unwrap_or(&self.dir).display(),
                            "a key in the config file is not read: {key}"
                        );
                    }
                }
                self.config = config;
                changed
            }
            Err(err) => {
                tracing::error!(
                    err = format!("{err:#}"),
                    "the config file has an error; keeping the last good config until the file is fixed"
                );
                false
            }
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
        assert_eq!(
            config.ignore.rule_for(9229, "node", None).as_deref(),
            Some("port 9229")
        );
        assert_eq!(config.ignore.rule_for(3000, "node", None), None);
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
        assert!(project_config(dir.path()).dev_commands.is_empty());
        std::fs::write(dir.path().join("jiyu.toml"), "dev_commands = [\"make serve\"]\n").unwrap();
        assert_eq!(project_config(dir.path()).dev_commands, ["make serve"]);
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

        assert_eq!(service_label(&project, 5173), Some(None));
        assert_eq!(service_label(&project, 3000), Some(Some("api")));
        assert_eq!(service_label(&project, 4000), None);
    }

    #[test]
    fn what_needs_approval_is_read_by_the_api() {
        let project = project_settings(
            Path::new("jiyu.toml"),
            "[rewrite.api]\norigin = \"http://localhost:3000\"\n[rewrite.\"/api\"]\nreferer = \"http://localhost:3000/\"\n\
             [cors]\nallow = [\"api\"]\n",
        );
        assert!(project.needs_approval());
        let approved = project.approved();
        assert_eq!(
            approved.rewrites["api"].origin.as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            approved.rewrites["/api"].referer.as_deref(),
            Some("http://localhost:3000/")
        );
        assert_eq!(approved.allow_cors, ["api"]);
        assert!(!project_settings(Path::new("jiyu.toml"), "[services]\nweb = 5173\n").needs_approval());

        let forward = project_settings(
            Path::new("jiyu.toml"),
            "[forward]\n\"/api\" = \"https://dev-api.example.com\"\n",
        );
        assert!(forward.needs_approval(), "a forward sends requests elsewhere");
        assert_eq!(forward.approved().forwards["/api"], "https://dev-api.example.com");
    }

    #[test]
    fn an_origin_is_written_in_and_the_rest_of_the_file_kept() {
        let toml = Path::new("jiyu.toml");
        let origin = "http://localhost:3000";
        assert_eq!(
            with_origin(toml, "", "api", origin).as_deref(),
            Some("[rewrite.api]\norigin = \"http://localhost:3000\"\n")
        );
        assert_eq!(
            with_origin(toml, "# the team's\n[services]\nweb = 5173\n", "/api", origin).as_deref(),
            Some(
                "# the team's\n[services]\nweb = 5173\n\n[rewrite.\"/api\"]\norigin = \"http://localhost:3000\"\n"
            )
        );
        assert_eq!(
            with_origin(
                toml,
                "[rewrite.api] # dev API\nreferer = \"x\"\norigin = \"http://localhost:5173\"\n[cors]\nallow = [\"api\"]\n",
                "api",
                origin
            )
            .as_deref(),
            Some(
                "[rewrite.api] # dev API\nreferer = \"x\"\norigin = \"http://localhost:3000\"\n[cors]\nallow = [\"api\"]\n"
            )
        );
        assert_eq!(
            with_origin(toml, "", "fix-cart_api", origin).as_deref(),
            Some("[rewrite.fix-cart_api]\norigin = \"http://localhost:3000\"\n"),
            "a name TOML takes bare is written bare"
        );
        assert_eq!(
            with_origin(
                toml,
                "[services]\nweb = 5173\n[rewrite.api]\nreferer = \"x\"\n",
                "api",
                origin
            )
            .as_deref(),
            Some(
                "[services]\nweb = 5173\n[rewrite.api]\norigin = \"http://localhost:3000\"\nreferer = \"x\"\n"
            ),
            "a table without an origin gets one under its header"
        );
        assert_eq!(
            with_origin(toml, "rewrite = { api = { origin = \"x\" } }\n", "api", origin),
            None,
            "written in a way a line cannot be added to"
        );

        let json = Path::new("jiyu.json");
        let written = with_origin(json, "{\"services\": {\"web\": 5173}}", "api", origin).unwrap();
        let read = project_settings(json, &written);
        assert_eq!(read.rewrite["api"].origin.as_deref(), Some(origin));
        assert_eq!(read.services["web"], 5173);
    }

    #[test]
    fn an_origin_goes_under_a_rewrite_table_that_has_none_yet() {
        assert_eq!(
            with_origin(
                Path::new("jiyu.toml"),
                "[rewrite.api]\nreferer = \"x\"\n\n[cors]\nallow = [\"api\"]\n",
                "api",
                "http://localhost:3000"
            )
            .as_deref(),
            Some(
                "[rewrite.api]\norigin = \"http://localhost:3000\"\nreferer = \"x\"\n\n[cors]\nallow = [\"api\"]\n"
            )
        );
    }

    #[test]
    fn a_json_config_that_is_empty_gets_the_origin_and_one_of_another_shape_is_left_alone() {
        let json = Path::new("jiyu.json");
        let origin = "http://localhost:3000";
        let written = with_origin(json, "  \n", "api", origin).unwrap();
        assert_eq!(
            project_settings(json, &written).rewrite["api"].origin.as_deref(),
            Some(origin)
        );

        for theirs in [
            "[]",
            "{\"rewrite\": []}",
            "{\"rewrite\": {\"api\": 1}}",
            "{\"services\": ",
        ] {
            assert_eq!(with_origin(json, theirs, "api", origin), None, "{theirs}");
        }
    }

    #[test]
    fn a_project_config_that_does_not_parse_declares_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jiyu.toml"), "[services]\nweb = \"five\"\n").unwrap();
        let config = project_config(dir.path());
        assert!(config.services.is_empty());
        assert!(config.dev_commands.is_empty());
    }

    #[test]
    fn a_project_that_declares_nothing_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(service_label(&project_config(dir.path()), 5173), None);
    }

    #[test]
    fn unknown_keys_in_a_project_config_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("jiyu.toml"),
            "dev_commands = [\"./bin/server\"]\n[unified_origin]\nvalue = \"http://localhost:3000\"\n",
        )
        .unwrap();
        assert_eq!(project_config(dir.path()).dev_commands, ["./bin/server"]);
    }

    #[test]
    fn a_line_for_every_request_is_off_until_it_is_asked_for() {
        assert!(!Config::default().logs.rewrites);
        assert!(!Config::default().logs.requests);
        let config: Config = toml::from_str("[logs]\nrewrites = true\nrequests = true\n").unwrap();
        assert!(config.logs.rewrites);
        assert!(config.logs.requests);
        assert_eq!(config.logs.max_size, Logs::default().max_size);
    }

    #[test]
    fn the_log_limit_is_written_as_a_size() {
        let config: Config = toml::from_str("[logs]\nmax_size = \"20 MB\"\n").unwrap();
        assert_eq!(config.logs.max_size.bytes(), 20 * 1024 * 1024);

        for text in ["512kb", "512 KB", " 512 Kb "] {
            assert_eq!(text.parse::<Size>().unwrap().bytes(), 512 * 1024, "{text}");
        }
        assert_eq!("4096b".parse::<Size>().unwrap().bytes(), 4096);
        assert_eq!("2GB".parse::<Size>().unwrap().bytes(), 2 * 1024 * 1024 * 1024);
    }

    #[test]
    fn a_size_without_a_unit_or_past_a_disk_is_an_error() {
        for text in ["1048576", "1.5 MB", "MB", "", "0 MB", "99999999999 GB"] {
            assert!(text.parse::<Size>().is_err(), "{text}");
        }
        assert!(toml::from_str::<Config>("[logs]\nmax_size = 1048576\n").is_err());
    }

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

    #[test]
    fn the_tld_is_read_and_only_one_no_site_can_have() {
        let config: Config = toml::from_str("tld = \".test\"\n").unwrap();
        assert!(config.unknown_keys().is_empty(), "{:?}", config.unknown_keys());
        let written = toml::Value::try_from(&config).unwrap();
        assert_eq!(written["tld"].as_str(), Some("test"));
        assert!(toml::from_str::<Config>("tld = \"com\"\n").is_err());
        assert!(toml::from_str::<Config>("tld = \"local\"\n").is_err());
    }

    #[test]
    fn sharing_on_the_network_is_off_until_it_is_asked_for() {
        assert!(!Config::default().lan);
        let config: Config = toml::from_str("lan = true\n").unwrap();
        assert!(config.lan);
        assert!(config.unknown_keys().is_empty());
    }

    #[test]
    fn both_ignore_lists_take_patterns() {
        let config: Config = toml::from_str("[ignore]\npatterns = [\"storybook\"]\n").unwrap();
        assert!(config.unknown_keys().is_empty());
        assert_eq!(
            config
                .ignore
                .rule_for(6006, "node", Some("storybook dev -p 6006"))
                .as_deref(),
            Some("pattern `storybook`")
        );

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("jiyu.toml"),
            "[ignore]\nports = [6006]\npatterns = [\"mock-api\"]\n",
        )
        .unwrap();
        let project = project_config(dir.path());
        assert_eq!(project.ignore.ports, [6006]);
        assert_eq!(project.ignore.patterns, ["mock-api"]);
    }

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
            r#"{"notifications": false, "opne_in_browser": true, "ignore": {"processes": ["storybook"]}}"#,
        )
        .unwrap();
        assert!(!config.notifications);
        assert_eq!(
            config.ignore.rule_for(6006, "storybook", None).as_deref(),
            Some("process storybook")
        );
        let named = config.unknown_keys();
        assert_eq!(named.len(), 1, "{named:?}");
        assert_eq!(named[0].path, "opne_in_browser");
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
        let mut live = Reader::new(dir.path().to_owned());
        assert!(!live.get().notifications);

        std::fs::write(&path, "notifications = ").unwrap();
        bump_mtime(&path);
        assert!(!live.get().notifications);

        std::fs::write(&path, "open_in_browser = false").unwrap();
        bump_mtime(&path);
        let config = live.get();
        assert!(config.notifications && !config.open_in_browser);
    }

    #[test]
    fn a_key_jiyu_does_not_read_does_not_send_the_daemon_back_to_the_last_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false").unwrap();
        let mut live = Reader::new(dir.path().to_owned());
        assert!(!live.get().notifications);

        std::fs::write(&path, "notifcations = true\nopen_in_browser = false\n").unwrap();
        bump_mtime(&path);
        let config = live.get();
        assert!(!config.open_in_browser, "the new file is in effect");
        assert!(
            config.notifications,
            "and the setting it dropped went back to its default"
        );
        assert_eq!(
            config.unknown_keys().first().map(|k| k.path.clone()),
            Some("notifcations".to_owned())
        );
    }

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
        let mut live = Reader::new(config_dir);
        assert!(!live.get().notifications);

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(store.join("b.toml"), &link).unwrap();
        assert!(live.get().notifications);
    }

    impl Reader {
        fn get(&mut self) -> Config {
            self.refresh();
            self.config.clone()
        }
    }

    #[tokio::test]
    async fn a_part_sees_an_edit_through_changed_without_polling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "notifications = false").unwrap();
        let (mut watched, following) = follow_every(dir.path().to_owned(), Duration::from_millis(10))
            .await
            .unwrap();
        let following = tokio::spawn(following);
        assert!(!watched.borrow_and_update().notifications);

        std::fs::write(&path, "notifications = true").unwrap();
        bump_mtime(&path);
        tokio::time::timeout(Duration::from_secs(10), watched.changed())
            .await
            .expect("the edit is published")
            .unwrap();
        assert!(watched.borrow_and_update().notifications);

        std::fs::write(&path, "notifications = ").unwrap();
        bump_mtime(&path);
        let broken = tokio::time::timeout(Duration::from_millis(200), watched.changed()).await;
        assert!(broken.is_err(), "a file that does not parse publishes nothing");
        assert!(watched.borrow().notifications, "and the last good config stays");
        following.abort();
    }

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

    #[test]
    fn the_detector_reads_no_project_config_through_a_symlink_a_fifo_or_above_the_limit() {
        use crate::projectfile::tests::{fifo, link_to, oversized};
        let elsewhere = tempfile::tempdir().unwrap();
        let theirs = elsewhere.path().join("jiyu.toml");
        std::fs::write(&theirs, "dev_commands = [\"make serve\"]\n").unwrap();
        let linked = tempfile::tempdir().unwrap();
        link_to(linked.path(), "jiyu.toml", &theirs);
        assert!(project_config(linked.path()).dev_commands.is_empty());
        let piped = tempfile::tempdir().unwrap();
        fifo(&piped.path().join("jiyu.toml"));
        assert!(project_config(piped.path()).dev_commands.is_empty());
        let large = tempfile::tempdir().unwrap();
        oversized(&large.path().join("jiyu.toml"));
        assert!(project_config(large.path()).dev_commands.is_empty());
    }

    #[test]
    fn a_parse_error_is_placed_by_line_and_column() {
        assert_eq!(line_and_column("a = 1\nsecret here\n", 6), (2, 1));
        assert_eq!(line_and_column("a = 1\nb = é x\n", 13), (2, 7));
        assert_eq!(line_and_column("x", 0), (1, 1));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    const UNIT_NAMES: [&str; 4] = ["B", "KB", "MB", "GB"];

    fn quoted(text: &str) -> String {
        serde_json::to_string(text).unwrap()
    }

    fn toml_value() -> impl Strategy<Value = String> {
        prop_oneof![
            any::<bool>().prop_map(|b| b.to_string()),
            any::<i64>().prop_map(|n| n.to_string()),
            "\\PC{0,12}".prop_map(|s| quoted(&s)),
            prop::collection::vec("\\PC{0,8}", 0..3).prop_map(|items| format!(
                "[{}]",
                items.iter().map(|s| quoted(s)).collect::<Vec<_>>().join(", ")
            )),
            ("[a-z_]{1,8}", "\\PC{0,8}").prop_map(|(key, value)| format!("{{ {key} = {} }}", quoted(&value))),
        ]
    }

    fn toml_file(
        tables: &'static [&'static str],
        keys: &'static [&'static str],
    ) -> impl Strategy<Value = String> {
        prop::collection::vec(
            (
                prop::sample::select(tables),
                prop::sample::select(keys),
                toml_value(),
            ),
            0..6,
        )
        .prop_map(|lines| {
            lines
                .iter()
                .flat_map(|(table, key, value)| [*table, "\n", *key, " = ", value.as_str(), "\n"])
                .collect()
        })
    }

    fn config_file() -> impl Strategy<Value = String> {
        toml_file(
            &[
                "",
                "[logs]",
                "[ports]",
                "[ignore]",
                "[projects.shop]",
                "[projects.shop.rewrite]",
            ],
            &[
                "tld",
                "open_in_browser",
                "trust",
                "lan",
                "dev_commands",
                "disabled_presets",
                "max_size",
                "requests",
                "ports",
                "processes",
                "origin",
                "rewrite",
                "unheard_of",
            ],
        )
    }

    fn project_file() -> impl Strategy<Value = String> {
        toml_file(
            &[
                "",
                "[services]",
                "[rewrite.api]",
                "[cors]",
                "[forward]",
                "[unified_origin]",
            ],
            &[
                "dev_commands",
                "web",
                "origin",
                "referer",
                "allow",
                "intercept",
                "\"/api\"",
                "paths",
                "unheard_of",
            ],
        )
    }

    fn same_rest(before: &ProjectConfig, after: &ProjectConfig, api: &str) -> bool {
        let others = |config: &ProjectConfig| {
            config
                .rewrite
                .iter()
                .filter(|(name, _)| *name != api)
                .map(|(name, rewrite)| (name.clone(), rewrite.clone()))
                .collect::<Vec<_>>()
        };
        let mine = |config: &ProjectConfig| {
            config
                .rewrite
                .get(api)
                .map_or_default(|rewrite| (rewrite.referer.clone(), rewrite.unknown.clone()))
        };
        before.dev_commands == after.dev_commands
            && before.services == after.services
            && before.ignore == after.ignore
            && before.unified_origin == after.unified_origin
            && before.cors.allow == after.cors.allow
            && before.intercept == after.intercept
            && before.forward == after.forward
            && others(before) == others(after)
            && mine(before) == mine(after)
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_size_is_read_as_its_count_of_its_unit_whatever_the_spacing_and_case(
            count in any::<u64>(),
            unit in 0..UNIT_NAMES.len(),
            lower in any::<bool>(),
            space in " {0,2}",
            pad in " {0,2}",
        ) {
            let (_, bytes) = UNITS[UNITS.len() - 1 - unit];
            let name = if lower { UNIT_NAMES[unit].to_ascii_lowercase() } else { UNIT_NAMES[unit].to_owned() };
            let read = format!("{pad}{count}{space}{name}{pad}").parse::<Size>();
            match count.checked_mul(bytes).filter(|bytes| *bytes != 0) {
                Some(bytes) => prop_assert_eq!(read.map(Size::bytes), Ok(bytes)),
                None => prop_assert!(read.is_err()),
            }
        }

        #[test]
        fn any_written_size_is_read_as_more_than_nothing_or_refused(text in "\\PC{0,16}") {
            if let Ok(size) = text.parse::<Size>() {
                prop_assert!(size.bytes() > 0);
            }
        }

        #[test]
        fn a_size_is_written_as_a_size_that_reads_back_the_same(bytes in 1u64..) {
            let written = serde_json::to_value(Size(bytes)).unwrap();
            prop_assert_eq!(written.as_str().unwrap().parse::<Size>(), Ok(Size(bytes)));
        }

        #[test]
        fn any_global_config_is_read_or_refused_without_panicking(text in config_file()) {
            if let Ok(config) = parse::<Config>(Path::new("config.toml"), &text) {
                let _ = config.unknown_keys();
                let _ = config.commands();
                let _ = config.rewrites();
            }
            let _ = parse::<Config>(Path::new("config.json"), &text);
        }

        #[test]
        fn any_project_config_is_read_or_defaulted_without_panicking(text in project_file()) {
            let project = project_settings(Path::new("jiyu.toml"), &text);
            let _ = project.needs_approval();
            let _ = project_settings(Path::new("jiyu.json"), &text);
        }

        #[test]
        fn an_origin_written_into_a_project_config_keeps_the_rest_of_it(
            text in project_file(),
            api in prop_oneof![Just("api".to_owned()), "(\\PC|\\n|\\\\){0,10}"],
            origin in "(\\PC|\\n|\\\\){0,24}",
        ) {
            let toml = Path::new("jiyu.toml");
            let Ok(before) = parse::<ProjectConfig>(toml, &text) else {
                return Ok(());
            };
            if let Some(written) = with_origin(toml, &text, &api, &origin) {
                let after: ProjectConfig = parse(toml, &written).unwrap();
                prop_assert!(same_rest(&before, &after, &api), "{text:?} became {written:?}");
            }
        }

        #[test]
        fn an_origin_is_always_written_into_a_project_config_that_has_no_rewrite(
            api in "\\PC{0,10}",
            origin in "\\PC{0,24}",
            json in any::<bool>(),
        ) {
            let path = Path::new(if json { "jiyu.json" } else { "jiyu.toml" });
            let text = if json { "{\"services\": {\"web\": 5173}}" } else { "[services]\nweb = 5173\n" };
            let written = with_origin(path, text, &api, &origin);
            prop_assert!(written.is_some(), "{api:?} {origin:?}");
            let read = project_settings(path, &written.unwrap());
            prop_assert_eq!(read.services.get("web"), Some(&5173));
        }
    }
}
