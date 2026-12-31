pub mod agent;
pub mod approval;
pub mod args;
pub mod ask;
pub mod blocking;
pub mod browser;
pub mod ca;
pub mod choices;
pub mod cli;
pub mod client;
pub mod commands;
pub mod config;
pub mod cors;
pub mod daemon;
pub mod daemon_status;
pub mod doctor;
pub mod elapsed;
mod escape;
pub mod hosts;
pub mod init;
pub mod listening;
pub mod logs;
pub mod ls;
pub mod notifications;
pub mod port;
pub mod projectfile;
pub mod provenance;
pub mod registered;
pub mod report;
pub mod runmark;
pub mod setup;
pub mod silence;
pub mod ssr;
pub mod standard_ports;
pub mod starts;
pub mod store;
pub mod tld;
pub mod uninstall;
pub mod update;
pub mod url;
pub mod watch;

pub(crate) fn home() -> anyhow::Result<std::path::PathBuf> {
    std::env::home_dir().ok_or_else(|| anyhow::anyhow!("the home directory is unknown; set HOME to it"))
}
