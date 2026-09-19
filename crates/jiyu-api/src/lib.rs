//! Request and response types of the control API, shared by the daemon and the CLI.

use serde::{Deserialize, Serialize};

/// Version of the control API. It appears in every path as `/v{API_VERSION}/`.
pub const API_VERSION: u32 = 1;

pub const STATUS_PATH: &str = "/v1/status";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Version of the jiyu binary the daemon runs.
    pub daemon_version: String,
    pub api_version: u32,
}
