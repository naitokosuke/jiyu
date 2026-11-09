//! The ignore list: the servers the user said should get no URL (ADR 0028).
//!
//! The same table is read from the global config and from a project's own
//! file. Ports and process names are compared whole; a pattern is looked
//! for in the command line, with `*` standing for anything.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Ignore {
    pub ports: Vec<u16>,
    pub processes: Vec<String>,
    pub patterns: Vec<String>,
    #[serde(flatten)]
    pub unknown: crate::unknown::Unknown,
}

impl Ignore {
    /// The entry that ignores this server, as `jiyu ls --all` names it.
    /// `command` is the server's command line as [`crate::devcmd::shown`]
    /// gives it, when it said one.
    pub fn rule_for(&self, port: u16, process_name: &str, command: Option<&str>) -> Option<String> {
        if self.ports.contains(&port) {
            return Some(format!("port {port}"));
        }
        if let Some(p) = self.processes.iter().find(|p| *p == process_name) {
            return Some(format!("process {p}"));
        }
        let command = command?;
        self.patterns
            .iter()
            .find(|p| matches(p, command))
            .map(|p| format!("pattern `{p}`"))
    }
}

/// Whether `line` contains `pattern`, where each `*` in the pattern stands
/// for any run of characters, none included. A blank pattern matches
/// nothing: it is a slip, and taken literally it would ignore every server.
pub fn matches(pattern: &str, line: &str) -> bool {
    if pattern.trim().is_empty() {
        return false;
    }
    let mut rest = line;
    for piece in pattern.split('*') {
        let Some(at) = rest.find(piece) else {
            return false;
        };
        rest = &rest[at + piece.len()..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_is_found_anywhere_in_the_line() {
        let line = "storybook dev -p 6006";
        for pattern in ["storybook", "dev -p", "6006", "story*6006", "*", "s*k d*"] {
            assert!(matches(pattern, line), "{pattern}");
        }
        for pattern in ["Storybook", "6006*storybook", "vite", "", "  "] {
            assert!(!matches(pattern, line), "{pattern}");
        }
    }

    #[test]
    fn a_port_then_a_process_then_a_pattern_names_the_entry() {
        let ignore = Ignore {
            ports: vec![6006],
            processes: vec!["storybook".to_owned()],
            patterns: vec!["mock-server".to_owned()],
            ..Ignore::default()
        };
        assert_eq!(
            ignore.rule_for(6006, "storybook", Some("mock-server")).as_deref(),
            Some("port 6006")
        );
        assert_eq!(
            ignore.rule_for(3000, "storybook", Some("mock-server")).as_deref(),
            Some("process storybook")
        );
        assert_eq!(
            ignore
                .rule_for(3000, "node", Some("mock-server --port 3000"))
                .as_deref(),
            Some("pattern `mock-server`")
        );
        assert_eq!(ignore.rule_for(3000, "node", None), None);
        assert_eq!(ignore.rule_for(3000, "node", Some("vite")), None);
    }
}
