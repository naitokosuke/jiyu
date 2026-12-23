use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use jiyu_core::rewrite::Rewrite;
use jiyu_core::unified::{Route, UnifiedOrigin};
use serde::{Deserialize, Serialize};

use super::ProjectFile;
use crate::config::{is_json, parse};

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Gated {
    unified_origin: UnifiedOrigin,
    rewrite: BTreeMap<String, Rewrite>,
    cors: Cors,
    intercept: Vec<String>,
    forward: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Cors {
    allow: Vec<String>,
}

impl Gated {
    fn read(path: &Path, text: &str) -> Self {
        parse(path, text).unwrap_or_default()
    }

    fn proxy(&self) -> jiyu_core::rewrite::Approved {
        jiyu_core::rewrite::Approved {
            rewrites: self.rewrite.clone(),
            allow_cors: self.cors.allow.clone(),
            forwards: self.forward.clone(),
        }
    }

    fn turns_something_on(&self) -> bool {
        self.unified_origin.origin.is_some() || !self.proxy().is_empty() || !self.intercept.is_empty()
    }
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct ApprovedSettings(Gated);

impl ApprovedSettings {
    pub(super) fn of(file: &ProjectFile) -> Self {
        Self(Gated::read(&file.path, &file.text))
    }

    pub fn unified_origin(&self) -> &UnifiedOrigin {
        &self.0.unified_origin
    }

    pub fn intercept(&self) -> &[String] {
        &self.0.intercept
    }

    pub fn proxy(&self) -> jiyu_core::rewrite::Approved {
        self.0.proxy()
    }
}

pub fn needs_approval(path: &Path, text: &str) -> bool {
    Gated::read(path, text).turns_something_on()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    UnifiedOrigin,
    Interception,
    Forwards,
    Rewrites,
    Cors,
}

pub fn summary(path: &Path, text: &str) -> Result<Vec<(Kind, Vec<String>)>, crate::config::Unreadable> {
    let gated: Gated = crate::config::read_strict(path, text)?;
    let mut kinds = Vec::new();
    let unified = &gated.unified_origin;
    if let Some(origin) = &unified.origin {
        let route = match unified.route {
            Route::Path => "path",
            Route::Domain => "domain",
        };
        let mut entries = vec![format!("origin {origin}"), format!("route {route}")];
        entries.extend(unified.paths.iter().map(|path| format!("path {path}")));
        entries.extend(
            unified
                .callbacks
                .iter()
                .map(|callback| format!("callback {callback}")),
        );
        kinds.push((Kind::UnifiedOrigin, entries));
    }
    if !gated.intercept.is_empty() {
        kinds.push((Kind::Interception, gated.intercept.clone()));
    }
    if !gated.forward.is_empty() {
        let entries = gated
            .forward
            .iter()
            .map(|(path, to)| format!("{path} -> {to}"))
            .collect();
        kinds.push((Kind::Forwards, entries));
    }
    let rewrites: Vec<String> = gated
        .rewrite
        .iter()
        .filter(|(_, rewrite)| !rewrite.is_empty())
        .map(|(api, rewrite)| rewrite_entry(api, rewrite))
        .collect();
    if !rewrites.is_empty() {
        kinds.push((Kind::Rewrites, rewrites));
    }
    if !gated.cors.allow.is_empty() {
        kinds.push((Kind::Cors, gated.cors.allow.clone()));
    }
    Ok(kinds)
}

fn rewrite_entry(api: &str, rewrite: &Rewrite) -> String {
    let mut entry = api.to_owned();
    if let Some(origin) = &rewrite.origin {
        let _ = write!(entry, ": Origin {origin}");
    }
    if let Some(referer) = &rewrite.referer {
        let separator = if rewrite.origin.is_some() { "," } else { ":" };
        let _ = write!(entry, "{separator} Referer {referer}");
    }
    entry
}

pub fn with_origin(path: &Path, text: &str, api: &str, origin: &str) -> Option<String> {
    let written = if is_json(path) {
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
    let read: Gated = parse(path, &written).ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_needs_approval_is_read_by_the_api() {
        let toml = Path::new("jiyu.toml");
        let text = "[rewrite.api]\norigin = \"http://localhost:3000\"\n[rewrite.\"/api\"]\nreferer = \"http://localhost:3000/\"\n\
                    [cors]\nallow = [\"api\"]\n";
        assert!(needs_approval(toml, text));
        let approved = Gated::read(toml, text).proxy();
        assert_eq!(
            approved.rewrites["api"].origin.as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            approved.rewrites["/api"].referer.as_deref(),
            Some("http://localhost:3000/")
        );
        assert_eq!(approved.allow_cors, ["api"]);
        assert!(!needs_approval(toml, "[services]\nweb = 5173\n"));

        let forward = "[forward]\n\"/api\" = \"https://dev-api.example.com\"\n";
        assert!(
            needs_approval(toml, forward),
            "a forward sends requests elsewhere"
        );
        assert_eq!(
            Gated::read(toml, forward).proxy().forwards["/api"],
            "https://dev-api.example.com"
        );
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
        assert_eq!(
            Gated::read(json, &written).rewrite["api"].origin.as_deref(),
            Some(origin)
        );
        assert_eq!(
            crate::config::project_settings(json, &written).services["web"],
            5173
        );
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
            Gated::read(json, &written).rewrite["api"].origin.as_deref(),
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
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;
    use crate::config::ProjectConfig;
    use crate::config::properties::project_file;

    fn same_rest(before: &(ProjectConfig, Gated), after: &(ProjectConfig, Gated), api: &str) -> bool {
        let others = |gated: &Gated| {
            gated
                .rewrite
                .iter()
                .filter(|(name, _)| *name != api)
                .map(|(name, rewrite)| (name.clone(), rewrite.clone()))
                .collect::<Vec<_>>()
        };
        let mine = |gated: &Gated| {
            gated
                .rewrite
                .get(api)
                .map_or_default(|rewrite| (rewrite.referer.clone(), rewrite.unknown.clone()))
        };
        let ((open, gated), (open_after, gated_after)) = (before, after);
        open.dev_commands == open_after.dev_commands
            && open.services == open_after.services
            && open.ignore == open_after.ignore
            && gated.unified_origin == gated_after.unified_origin
            && gated.cors.allow == gated_after.cors.allow
            && gated.intercept == gated_after.intercept
            && gated.forward == gated_after.forward
            && others(gated) == others(gated_after)
            && mine(gated) == mine(gated_after)
    }

    fn both(path: &Path, text: &str) -> Option<(ProjectConfig, Gated)> {
        Some((parse(path, text).ok()?, parse(path, text).ok()?))
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn an_origin_written_into_a_project_config_keeps_the_rest_of_it(
            text in project_file(),
            api in prop_oneof![Just("api".to_owned()), "(\\PC|\\n|\\\\){0,10}"],
            origin in "(\\PC|\\n|\\\\){0,24}",
        ) {
            let toml = Path::new("jiyu.toml");
            let Some(before) = both(toml, &text) else {
                return Ok(());
            };
            if let Some(written) = with_origin(toml, &text, &api, &origin) {
                let after = both(toml, &written).unwrap();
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
            let read = crate::config::project_settings(path, &written.unwrap());
            prop_assert_eq!(read.services.get("web"), Some(&5173));
        }

        #[test]
        fn any_project_config_is_asked_whether_it_needs_approval_without_panicking(text in project_file()) {
            let _ = needs_approval(Path::new("jiyu.toml"), &text);
            let _ = needs_approval(Path::new("jiyu.json"), &text);
        }
    }
}
