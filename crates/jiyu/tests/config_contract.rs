use std::collections::BTreeMap;
use std::path::Path;

use jiyu::approval::{self, Approvals, ApprovedSettings};
use jiyu::config::{self, Config, ProjectConfig};
use jiyu_core::ignore::Ignore;
use jiyu_core::rewrite::Rewrite;
use serde_json::json;

fn toml_value(text: &str) -> toml::Value {
    toml::from_str(text).expect("the expected settings are TOML")
}

fn read_approved_project(name: &str, text: &str) -> (ProjectConfig, ApprovedSettings) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(name), text).unwrap();
    let mut approvals = Approvals::default();
    approvals.approve(approval::read(dir.path()).expect("a project file").project, 1);
    let approved = approval::approved(&approvals, dir.path()).expect("approved as it reads");
    (config::project_config(dir.path()), approved.settings())
}

fn project_toml((open, gated): &(ProjectConfig, ApprovedSettings)) -> toml::Value {
    let mut value = toml::Value::try_from(open).unwrap();
    let toml::Value::Table(gated) = toml::Value::try_from(gated).unwrap() else {
        panic!("the approved settings are a table");
    };
    value.as_table_mut().unwrap().extend(gated);
    value
}

fn project_json((open, gated): &(ProjectConfig, ApprovedSettings)) -> serde_json::Value {
    let mut value = serde_json::to_value(open).unwrap();
    let serde_json::Value::Object(gated) = serde_json::to_value(gated).unwrap() else {
        panic!("the approved settings are an object");
    };
    value.as_object_mut().unwrap().extend(gated);
    value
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
    let defaults = read_approved_project("jiyu.toml", "");
    assert_eq!(
        project_toml(&defaults),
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
        project_json(&defaults),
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
    assert_eq!(project_json(&read_approved_project("jiyu.toml", toml)), expected);
    assert_eq!(
        project_json(&read_approved_project("jiyu.json", &expected.to_string())),
        expected
    );
    assert!(approval::needs_approval(Path::new("/src/shop/jiyu.toml"), toml));
}

#[test]
fn a_project_file_with_only_services_reads_with_the_rest_at_their_defaults() {
    let text = "[services]\nweb = 5173\n";
    let project = config::project_settings(Path::new("/src/shop/jiyu.toml"), text);
    assert_eq!(project.services, BTreeMap::from([("web".to_owned(), 5173)]));
    assert!(!approval::needs_approval(Path::new("/src/shop/jiyu.toml"), text));
    let mut expected = project_json(&read_approved_project("jiyu.toml", ""));
    expected["services"] = json!({"web": 5173});
    assert_eq!(project_json(&read_approved_project("jiyu.toml", text)), expected);
}

#[test]
fn what_setup_summarizes_is_exactly_what_needs_approval() {
    let path = Path::new("/src/shop/jiyu.toml");
    for text in [
        "",
        "[services]\nweb = 5173\n",
        "intercept = [\"api.dev.example.com\"]\n",
        "[unified_origin]\norigin = \"http://localhost:3000\"\n",
        "[unified_origin]\npaths = [\"/api\"]\ncallbacks = [\"/callback\"]\n",
        "[rewrite.api]\norigin = \"http://localhost:3000\"\n",
        "[rewrite.api]\nreferer = \"http://localhost:3000/\"\n",
        "[rewrite.api]\n",
        "[cors]\nallow = [\"api\"]\n",
        "[forward]\n\"/api\" = \"https://dev-api.example.com/api\"\n",
    ] {
        let summary = approval::summary(path, text).expect("a project config");
        assert_eq!(
            summary.is_empty(),
            !approval::needs_approval(path, text),
            "{text:?}"
        );
    }
}
