//! Request and response types of the control API, shared by the daemon and the CLI.

use serde::{Deserialize, Serialize};

pub const API_VERSION: u32 = 1;

pub const STATUS_PATH: &str = "/v1/status";
pub const SERVERS_PATH: &str = "/v1/servers";
pub const EVENTS_PATH: &str = "/v1/events";
pub const PORTS_PATH: &str = "/v1/ports";
pub const CHOICES_PATH: &str = "/v1/choices";
pub const RESERVE_PATH: &str = "/v1/reserve";
pub const APPROVALS_PATH: &str = "/v1/approvals";
pub const LOG_PATH: &str = "/v1/log";
pub const LOG_FOLLOW_PATH: &str = "/v1/log/follow";
pub const TAKE_PATH: &str = "/v1/reserved/take";
/// The CORS refusals the proxy suspects now, the last one for each project
/// and API (ADR 0037).
pub const CORS_PATH: &str = "/v1/cors";

pub use jiyu_core::cors::{Reason as CorsReason, Refusal as CorsRefusal};

/// `jiyu port --take`. `stop` is the process the user agreed to stop, and
/// only that one: if another has the port by the time this arrives, the
/// daemon stops nothing and says who.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Take {
    pub port: u16,
    pub stop: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Taking {
    /// jiyu holds the port now.
    Held,
    /// Something still listens on it, and jiyu did not take it. `None` for a
    /// process of another user.
    InUse { by: Option<Holder> },
    /// No project's unified origin names this port.
    Undeclared,
}

/// On the API rather than read off disk so that a UI on another machine
/// can be swapped in (requirements: UI の分離; #202).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub path: Option<String>,
    pub lines: Vec<String>,
    pub previous: Option<String>,
}

/// The name cannot be read off the port, which nothing has opened yet, so
/// it is asked for against the mark the run is about to leave outside its
/// process (ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserve {
    pub process: jiyu_core::table::Process,
    pub dir: std::path::PathBuf,
    pub command: String,
}

/// Answered with the project's [`jiyu_core::approval::Standing`] once the
/// change is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approve {
    pub project: jiyu_core::approval::Project,
    /// The digest of the content one of jiyu's own commands wrote over;
    /// `None` for `jiyu setup`, where the user saw the content and agreed.
    #[serde(default)]
    pub rewritten_from: Option<String>,
}

pub use jiyu_core::view::{
    AddressChange, BranchNow, ChoiceChange, Event, ExcludedServer, HealthStatus, Holder, HostCheck, Network,
    Place, PortChange, Reapprove, Reserved, ReservedPort, RunningServer, Servers, Standing, StoppedName,
    TiedPort, UpgradeRefused,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub api_version: u32,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// So that a CLI can reach a daemon launchd does not hold: one started
    /// with `jiyu daemon run` is on this socket and nowhere else (#173).
    #[serde(default)]
    pub pid: Option<u32>,
    /// Where the browser `jiyu browser` starts sends its HTTPS; `None`
    /// while the daemon could not listen there (ADR 0039).
    #[serde(default)]
    pub browser_proxy: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub uptime_seconds: f64,
    pub cpu_seconds: f64,
    #[serde(default)]
    pub resident_memory_bytes: u64,
    pub peak_memory_bytes: u64,
}

impl Usage {
    #[must_use]
    pub fn cpu_share(&self) -> f64 {
        if self.uptime_seconds <= 0.0 {
            return 0.0;
        }
        self.cpu_seconds / self.uptime_seconds * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(uptime_seconds: f64, cpu_seconds: f64) -> Usage {
        Usage {
            uptime_seconds,
            cpu_seconds,
            resident_memory_bytes: 0,
            peak_memory_bytes: 0,
        }
    }

    #[test]
    fn the_cpu_share_is_cpu_time_over_uptime_in_percent() {
        assert!((usage(200.0, 1.0).cpu_share() - 0.5).abs() < f64::EPSILON);
        assert!((usage(10.0, 20.0).cpu_share() - 200.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_daemon_that_has_just_started_uses_no_cpu_share() {
        assert!(usage(0.0, 1.0).cpu_share().abs() < f64::EPSILON);
        assert!(usage(-1.0, 1.0).cpu_share().abs() < f64::EPSILON);
    }

    #[test]
    fn the_status_of_an_older_daemon_still_reads() {
        let status: Status = serde_json::from_str(r#"{"daemon_version":"0.0.9","api_version":1}"#).unwrap();
        assert_eq!(
            status,
            Status {
                daemon_version: "0.0.9".into(),
                api_version: API_VERSION,
                usage: None,
                pid: None,
                browser_proxy: None,
            }
        );

        let usage: Usage =
            serde_json::from_str(r#"{"uptime_seconds":1.0,"cpu_seconds":0.5,"peak_memory_bytes":7}"#)
                .unwrap();
        assert_eq!(usage.resident_memory_bytes, 0);
        assert_eq!(usage.peak_memory_bytes, 7);
    }

    #[test]
    fn taking_a_port_answers_with_its_kind_in_snake_case() {
        assert_eq!(
            serde_json::to_value(Taking::Held).unwrap(),
            serde_json::json!({"kind": "held"})
        );
        assert_eq!(
            serde_json::to_value(Taking::InUse { by: None }).unwrap(),
            serde_json::json!({"kind": "in_use", "by": null})
        );
        assert_eq!(
            serde_json::from_value::<Taking>(serde_json::json!({"kind": "undeclared"})).unwrap(),
            Taking::Undeclared
        );
        assert!(serde_json::from_value::<Taking>(serde_json::json!({"kind": "stolen"})).is_err());
    }

    #[test]
    fn an_approval_that_names_no_rewrite_is_one_the_user_read() {
        let approve: Approve = serde_json::from_value(serde_json::json!({
            "project": {"root": "/src/shop", "repository": null, "digest": "ab"}
        }))
        .unwrap();
        assert_eq!(approve.rewritten_from, None);
        assert_eq!(approve.project.root, std::path::Path::new("/src/shop"));
    }

    #[test]
    fn a_take_without_a_process_to_stop_round_trips() {
        let take = Take {
            port: 3000,
            stop: None,
        };
        let text = serde_json::to_string(&take).unwrap();
        assert_eq!(serde_json::from_str::<Take>(&text).unwrap(), take);
        assert!(serde_json::from_str::<Take>(r#"{"port":70000,"stop":null}"#).is_err());
    }
}
