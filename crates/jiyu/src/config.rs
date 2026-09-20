//! The global config file (requirements: 設定ファイル; ADR 0011).
//!
//! `config.toml` or `config.json` in the config directory. Every key is
//! optional; a missing file means the defaults. The daemon reads the file
//! again when it changes, so a setting takes effect without a restart,
//! except the fallback ports, which are bound once at start.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::Context;
use jiyu_core::devcmd::DevCommands;
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
    /// Settings that apply to one project, by its name (ADR 0017): the
    /// last label of its names before the TLD.
    pub projects: std::collections::BTreeMap<String, Project>,
}

/// What the user set for one project of theirs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    /// What this project's requests present to their upstream, for a dev
    /// API that only accepts one origin.
    pub rewrite: jiyu_core::rewrite::Rewrite,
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
}

/// A project's own settings, from `jiyu.toml` or `jiyu.json` at the root of
/// its worktree. Only the keys below are read; the rest of the project
/// settings belong to features that came later.
#[derive(Debug, Default, Deserialize)]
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
            projects: std::collections::BTreeMap::new(),
        }
    }
}

/// Where the proxy listens when it does not have ports 80 and 443.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ports {
    pub http: u16,
    pub https: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self {
            http: 8480,
            https: 8443,
        }
    }
}

/// Listening processes that never get a URL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ignore {
    pub ports: Vec<u16>,
    /// Process names, matched exactly.
    pub processes: Vec<String>,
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

    #[test]
    fn a_misspelled_key_is_an_error() {
        assert!(toml::from_str::<Config>("open_in_brwser = false").is_err());
    }

    #[test]
    fn json_works_too() {
        let path = Path::new("config.json");
        let config: Config = parse(
            path,
            r#"{"notifications": false, "ignore": {"processes": ["storybook"]}}"#,
        )
        .unwrap();
        assert!(!config.notifications);
        assert_eq!(
            config.ignore.rule_for(6006, "storybook").as_deref(),
            Some("process storybook")
        );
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
