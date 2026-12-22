use std::collections::BTreeMap;
use std::path::Path;

use jiyu::config::{self, Config, ProjectConfig};
use jiyu_core::ignore::Ignore;
use jiyu_core::rewrite::Rewrite;
use serde_json::json;

fn toml_value(text: &str) -> toml::Value {
    toml::from_str(text).expect("the expected settings are TOML")
}

fn read_global(name: &str, text: &str) -> Config {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(name), text).unwrap();
    config::load(dir.path()).unwrap_or_else(|err| panic!("{name} reads: {err:#}"))
}

const DEFAULTS: &str = r#"
tld = "localhost"
open_in_browser = true
notifications = true
trust = true
lan = false
dev_commands = []
disabled_presets = []

[ports]
http = 8480
https = 8443

[ignore]
ports = []
processes = []
patterns = []

[logs]
max_size = "1 MB"
rewrites = false
requests = false

[projects]
"#;

#[test]
fn the_global_defaults_are_pinned() {
    assert_eq!(
        toml::Value::try_from(Config::default()).unwrap(),
        toml_value(DEFAULTS)
    );
    assert_eq!(
        serde_json::to_value(Config::default()).unwrap(),
        json!({
            "tld": "localhost",
            "open_in_browser": true,
            "notifications": true,
            "trust": true,
            "lan": false,
            "dev_commands": [],
            "disabled_presets": [],
            "ports": {"http": 8480, "https": 8443},
            "ignore": {"ports": [], "processes": [], "patterns": []},
            "logs": {"max_size": "1 MB", "rewrites": false, "requests": false},
            "projects": {}
        })
    );
}

#[test]
fn an_empty_or_missing_global_file_is_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(config::load(dir.path()).unwrap(), Config::default());
    assert_eq!(read_global("config.toml", ""), Config::default());
    assert_eq!(read_global("config.json", "{}"), Config::default());
    assert_eq!(read_global("config.toml", DEFAULTS), Config::default());
}

fn every_setting() -> Config {
    Config {
        tld: "test".parse().unwrap(),
        open_in_browser: false,
        notifications: false,
        trust: false,
        lan: true,
        dev_commands: vec!["ruby server.rb".to_owned(), "./bin/server".to_owned()],
        disabled_presets: vec!["python -m http.server".to_owned()],
        ports: config::Ports {
            http: 9480,
            https: 9443,
            ..config::Ports::default()
        },
        ignore: Ignore {
            ports: vec![6006],
            processes: vec!["storybook".to_owned()],
            patterns: vec!["storybook dev".to_owned(), "mock-api * --watch".to_owned()],
            ..Ignore::default()
        },
        logs: config::Logs {
            max_size: "20 MB".parse().unwrap(),
            rewrites: true,
            requests: true,
            ..config::Logs::default()
        },
        projects: BTreeMap::from([(
            "shop".to_owned(),
            config::Project {
                rewrite: Rewrite {
                    origin: Some("http://localhost:1111".to_owned()),
                    referer: Some("http://localhost:1111/".to_owned()),
                    ..Rewrite::default()
                },
                ..config::Project::default()
            },
        )]),
        ..Config::default()
    }
}

#[test]
fn every_global_setting_reads_from_toml_and_json() {
    let toml = r#"
tld = ".test"
open_in_browser = false
notifications = false
trust = false
lan = true
dev_commands = ["ruby server.rb", "./bin/server"]
disabled_presets = ["python -m http.server"]

[ports]
http = 9480
https = 9443

[ignore]
ports = [6006]
processes = ["storybook"]
patterns = ["storybook dev", "mock-api * --watch"]

[logs]
max_size = "20MB"
rewrites = true
requests = true

[projects.shop.rewrite]
origin = "http://localhost:1111"
referer = "http://localhost:1111/"
"#;
    let from_toml = read_global("config.toml", toml);
    assert_eq!(from_toml, every_setting());
    assert!(from_toml.unknown_keys().is_empty());

    let json = json!({
        "tld": "test",
        "open_in_browser": false,
        "notifications": false,
        "trust": false,
        "lan": true,
        "dev_commands": ["ruby server.rb", "./bin/server"],
        "disabled_presets": ["python -m http.server"],
        "ports": {"http": 9480, "https": 9443},
        "ignore": {
            "ports": [6006],
            "processes": ["storybook"],
            "patterns": ["storybook dev", "mock-api * --watch"]
        },
        "logs": {"max_size": "20 MB", "rewrites": true, "requests": true},
        "projects": {
            "shop": {"rewrite": {"origin": "http://localhost:1111", "referer": "http://localhost:1111/"}}
        }
    });
    assert_eq!(read_global("config.json", &json.to_string()), every_setting());
    assert_eq!(serde_json::to_value(every_setting()).unwrap(), json);
}

#[test]
fn the_project_defaults_are_pinned() {
    assert_eq!(
        toml::Value::try_from(ProjectConfig::default()).unwrap(),
        toml_value(
            r#"
dev_commands = []
intercept = []

[services]

[ignore]
ports = []
processes = []
patterns = []

[unified_origin]
route = "path"
paths = []
callbacks = []

[rewrite]

[cors]
allow = []

[forward]
"#
        )
    );
    assert_eq!(
        serde_json::to_value(ProjectConfig::default()).unwrap(),
        json!({
            "dev_commands": [],
            "services": {},
            "ignore": {"ports": [], "processes": [], "patterns": []},
            "unified_origin": {"origin": null, "route": "path", "paths": [], "callbacks": []},
            "rewrite": {},
            "cors": {"allow": []},
            "intercept": [],
            "forward": {}
        })
    );
}

#[test]
fn every_project_setting_reads_from_toml_and_json() {
    let toml = r#"
dev_commands = ["make serve"]
intercept = ["api.dev.example.com"]

[services]
web = 5173
api = 3000

[ignore]
ports = [6006]
processes = ["storybook"]
patterns = ["storybook dev"]

[unified_origin]
origin = "http://localhost:3000"
route = "domain"
paths = ["/api"]
callbacks = ["/callback"]

[rewrite.api]
origin = "http://localhost:3000"

[rewrite."/api"]
origin = "http://localhost:3000"
referer = "http://localhost:3000/"

[cors]
allow = ["api"]

[forward]
"/api" = "https://dev-api.example.com/api"
"#;
    let expected = json!({
        "dev_commands": ["make serve"],
        "services": {"api": 3000, "web": 5173},
        "ignore": {"ports": [6006], "processes": ["storybook"], "patterns": ["storybook dev"]},
        "unified_origin": {
            "origin": "http://localhost:3000",
            "route": "domain",
            "paths": ["/api"],
            "callbacks": ["/callback"]
        },
        "rewrite": {
            "/api": {"origin": "http://localhost:3000", "referer": "http://localhost:3000/"},
            "api": {"origin": "http://localhost:3000", "referer": null}
        },
        "cors": {"allow": ["api"]},
        "intercept": ["api.dev.example.com"],
        "forward": {"/api": "https://dev-api.example.com/api"}
    });
    let from_toml = config::project_settings(Path::new("/src/shop/jiyu.toml"), toml);
    assert_eq!(serde_json::to_value(&from_toml).unwrap(), expected);
    let from_json = config::project_settings(Path::new("/src/shop/jiyu.json"), &expected.to_string());
    assert_eq!(serde_json::to_value(&from_json).unwrap(), expected);
    assert!(from_toml.needs_approval());
}

#[test]
fn a_project_file_with_only_services_reads_with_the_rest_at_their_defaults() {
    let project = config::project_settings(Path::new("/src/shop/jiyu.toml"), "[services]\nweb = 5173\n");
    assert_eq!(project.services, BTreeMap::from([("web".to_owned(), 5173)]));
    assert!(!project.needs_approval());
    let mut expected = serde_json::to_value(ProjectConfig::default()).unwrap();
    expected["services"] = json!({"web": 5173});
    assert_eq!(serde_json::to_value(&project).unwrap(), expected);
}
