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
    use std::path::PathBuf;

    use jiyu_core::approval::Project;
    use jiyu_core::health::Item;
    use jiyu_core::table::Process;
    use proptest::prelude::*;
    use serde::de::DeserializeOwned;

    use super::*;

    fn path() -> impl Strategy<Value = PathBuf> {
        "\\PC{0,24}".prop_map(PathBuf::from)
    }

    fn port_change() -> impl Strategy<Value = PortChange> {
        prop_oneof![
            (any::<u16>(), path()).prop_map(|(port, dir)| PortChange::Tie { port, dir }),
            any::<u16>().prop_map(|port| PortChange::Untie { port }),
            path().prop_map(|dir| PortChange::UntieAll { dir }),
        ]
    }

    fn choice_change() -> impl Strategy<Value = ChoiceChange> {
        (
            proptest::collection::vec(proptest::sample::select(Item::ALL.to_vec()), 0..4),
            any::<bool>(),
        )
            .prop_map(|(items, declined)| ChoiceChange { items, declined })
    }

    fn reserve() -> impl Strategy<Value = Reserve> {
        (any::<u32>(), any::<u64>(), path(), "\\PC{0,30}").prop_map(|(pid, started_at, dir, command)| {
            Reserve {
                process: Process { pid, started_at },
                dir,
                command,
            }
        })
    }

    fn approve() -> impl Strategy<Value = Approve> {
        (
            path(),
            proptest::option::of(path()),
            "[0-9a-f]{0,64}",
            proptest::option::of("[0-9a-f]{64}"),
        )
            .prop_map(|(root, repository, digest, rewritten_from)| Approve {
                project: Project {
                    root,
                    repository,
                    digest,
                },
                rewritten_from,
            })
    }

    fn take() -> impl Strategy<Value = Take> {
        (any::<u16>(), proptest::option::of(any::<u32>())).prop_map(|(port, stop)| Take { port, stop })
    }

    fn round_trips<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
        request: &T,
    ) -> Result<(), TestCaseError> {
        let body = serde_json::to_vec(request).unwrap();
        prop_assert_eq!(&serde_json::from_slice::<T>(&body).unwrap(), request);
        Ok(())
    }

    fn decodes_without_panicking(body: &[u8]) {
        let _ = serde_json::from_slice::<PortChange>(body);
        let _ = serde_json::from_slice::<ChoiceChange>(body);
        let _ = serde_json::from_slice::<Reserve>(body);
        let _ = serde_json::from_slice::<Approve>(body);
        let _ = serde_json::from_slice::<Take>(body);
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

        #[test]
        fn every_request_the_cli_sends_is_decoded_as_it_was_sent(
            port_change in port_change(),
            choice_change in choice_change(),
            reserve in reserve(),
            approve in approve(),
            take in take(),
        ) {
            round_trips(&port_change)?;
            round_trips(&choice_change)?;
            round_trips(&reserve)?;
            round_trips(&approve)?;
            round_trips(&take)?;
        }

        #[test]
        fn any_body_is_decoded_or_refused_without_panicking(body in proptest::collection::vec(any::<u8>(), 0..128)) {
            decodes_without_panicking(&body);
        }

        #[test]
        fn a_request_cut_short_or_with_a_field_changed_is_decoded_or_refused(
            reserve in reserve(),
            cut in any::<proptest::sample::Index>(),
            replacement in "\\PC{0,8}",
        ) {
            let body = serde_json::to_string(&reserve).unwrap();
            let at = body.char_indices().map(|(i, _)| i).nth(cut.index(body.chars().count())).unwrap_or(0);
            decodes_without_panicking(&body.as_bytes()[..at]);
            decodes_without_panicking(format!("{}{replacement}{}", &body[..at], &body[at..]).as_bytes());
        }
    }
}
