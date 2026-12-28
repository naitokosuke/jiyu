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
pub const CORS_PATH: &str = "/v1/cors";

pub use jiyu_core::cors::{Reason as CorsReason, Refusal as CorsRefusal};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Take {
    pub port: u16,
    pub stop: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Taking {
    Held,
    InUse { by: Option<Holder> },
    Undeclared,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    pub path: Option<String>,
    pub lines: Vec<String>,
    pub previous: Option<String>,
    pub end: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserve {
    pub process: jiyu_core::table::Process,
    pub dir: std::path::PathBuf,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approve {
    pub project: jiyu_core::approval::Project,
    #[serde(default)]
    pub rewritten_from: Option<String>,
}

pub use jiyu_core::view::{
    AddressChange, BranchNow, ChoiceChange, Event, ExcludedServer, HealthStatus, Holder, HostCheck, Network,
    NotReserved, Place, PortChange, Reapprove, Reclaim, Reserved, ReservedPort, RunningServer, Servers,
    Standing, StoppedName, TiedPort, UpgradeRefused, Whose,
};

pub const LAGGED_EVENT: &str = "lagged";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lagged {
    pub missed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Streamed {
    Event(Event),
    Lagged(Lagged),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub api_version: u32,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub pid: Option<u32>,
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
