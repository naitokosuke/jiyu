//! Keeping what the core publishes on disk, and reclaiming names whose
//! worktree is gone.

use std::collections::BTreeMap;
use std::time::Duration;

use jiyu_core::health::{History, Item};
use jiyu_core::registry::Presence;
use jiyu_core::table::Record;
use tokio::sync::{mpsc, watch};

use super::state;
use crate::store::Store;

/// How often kept names are checked for deleted worktrees, branches, and
/// directories. Each round asks Git about every stopped name, and a worktree
/// is deleted rarely; a URL kept a few minutes too long costs nothing, while
/// asking every 30 seconds showed up in the daemon's idle processor time.
const RECLAIM_INTERVAL: Duration = Duration::from_mins(5);

/// Writes the table whenever the core publishes new records. The watch
/// channel keeps only the latest records, so a burst of changes is written once.
pub async fn save_on_change(store: Store, mut records: watch::Receiver<Vec<Record>>) {
    while records.changed().await.is_ok() {
        let latest = records.borrow_and_update().clone();
        let store = store.clone();
        match tokio::task::spawn_blocking(move || store.save(latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(%err, "saving the assignments failed"),
            Err(err) => tracing::error!(%err, "saving the assignments panicked"),
        }
    }
}

/// Keeps the ports tied by hand on disk (ADR 0024).
///
/// The core owns them, so this is the only writer: two `jiyu register`
/// commands at once each ask the core, and the core answers one at a time.
pub async fn save_ports_on_change(mut ports: watch::Receiver<std::sync::Arc<crate::registered::Ports>>) {
    while ports.changed().await.is_ok() {
        let latest = crate::registered::Ports::clone(&ports.borrow_and_update());
        if let Err(err) = tokio::task::spawn_blocking(move || crate::registered::save(&latest)).await {
            tracing::error!(%err, "saving the tied ports panicked");
        }
    }
}

pub async fn save_approvals_on_change(
    mut approvals: watch::Receiver<std::sync::Arc<crate::approval::Approvals>>,
) {
    while approvals.changed().await.is_ok() {
        let latest = crate::approval::Approvals::clone(&approvals.borrow_and_update());
        match tokio::task::spawn_blocking(move || crate::approval::save(&latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(err = format!("{err:#}"), "saving the approvals failed"),
            Err(err) => tracing::error!(%err, "saving the approvals panicked"),
        }
    }
}

pub async fn save_choices_on_change(mut choices: watch::Receiver<std::collections::BTreeSet<Item>>) {
    while choices.changed().await.is_ok() {
        let latest = choices.borrow_and_update().clone();
        if let Err(err) = tokio::task::spawn_blocking(move || crate::choices::save(&latest)).await {
            tracing::error!(%err, "saving the choices panicked");
        }
    }
}

pub async fn save_history_on_change(mut history: watch::Receiver<BTreeMap<Item, History>>) {
    while history.changed().await.is_ok() {
        let latest = history.borrow_and_update().clone();
        match tokio::task::spawn_blocking(move || crate::choices::save_history(&latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(%err, "saving the health history failed"),
            Err(err) => tracing::error!(%err, "saving the health history panicked"),
        }
    }
}

/// Keeps the list of repositories with a URL, which the shell hook reads to
/// decide where the replacing CA variables apply (ADR 0009).
pub async fn write_repos_on_change(files: crate::ssr::Files, mut records: watch::Receiver<Vec<Record>>) {
    loop {
        let latest = records.borrow_and_update().clone();
        let files = files.clone();
        match tokio::task::spawn_blocking(move || files.write_repos(&latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(err = format!("{err:#}"), "writing the repository list failed"),
            Err(err) => tracing::error!(%err, "writing the repository list panicked"),
        }
        if records.changed().await.is_err() {
            return;
        }
    }
}

/// Periodically finds kept names whose worktree, branch, or directory was
/// deleted, and asks the core to reclaim them.
///
/// A place that is only out of reach — a drive unplugged, a volume that
/// dropped — is not deleted, and its names stay until it comes back
/// (ADR 0017, `jiyu_core::registry::Presence`).
pub async fn reclaim_deleted(core: mpsc::Sender<state::Incoming>, records: watch::Receiver<Vec<Record>>) {
    let mut tick = tokio::time::interval(RECLAIM_INTERVAL);
    loop {
        tick.tick().await;
        let stopped: Vec<Record> = records
            .borrow()
            .iter()
            .filter(|r| !r.entry.running)
            .cloned()
            .collect();
        let gone = tokio::task::spawn_blocking(move || {
            stopped
                .into_iter()
                .filter(|r| jiyu_detect::git::presence(&r.key, &r.entry) == Presence::Gone)
                .map(|r| r.key)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        if !gone.is_empty()
            && core
                .send(state::Msg::Reclaim { keys: gone }.into())
                .await
                .is_err()
        {
            return;
        }
    }
}
