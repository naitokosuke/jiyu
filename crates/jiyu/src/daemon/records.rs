//! Keeping what the core publishes on disk, and reclaiming names whose
//! worktree is gone.

use std::collections::BTreeMap;
use std::time::Duration;

use jiyu_core::health::{History, Item};
use jiyu_core::registry::Presence;
use jiyu_core::table::Record;
use tokio::sync::{mpsc, watch};

use super::state;
use super::tasks::Stop;
use crate::store::Store;

/// How often kept names are checked for deleted worktrees, branches, and
/// directories. Each round asks Git about every stopped name, and a worktree
/// is deleted rarely; a URL kept a few minutes too long costs nothing, while
/// asking every 30 seconds showed up in the daemon's idle processor time.
const RECLAIM_INTERVAL: Duration = Duration::from_mins(5);

/// Writes the table whenever the core publishes new records. The watch
/// channel keeps only the latest records, so a burst of changes is written once.
pub async fn save_on_change(store: Store, records: watch::Receiver<Vec<Record>>, stop: Stop) {
    save_each(
        records,
        stop,
        move |latest| store.save(latest),
        "saving the assignments failed",
        "saving the assignments panicked",
    )
    .await;
}

/// Keeps the ports tied by hand on disk (ADR 0024).
///
/// The core owns them, so this is the only writer: two `jiyu register`
/// commands at once each ask the core, and the core answers one at a time.
pub async fn save_ports_on_change(
    ports: watch::Receiver<std::sync::Arc<crate::registered::Ports>>,
    stop: Stop,
) {
    save_each(
        ports,
        stop,
        |latest| crate::registered::save(&latest),
        "saving the tied ports failed",
        "saving the tied ports panicked",
    )
    .await;
}

pub async fn save_approvals_on_change(
    path: std::path::PathBuf,
    approvals: watch::Receiver<std::sync::Arc<crate::approval::Approvals>>,
    stop: Stop,
) {
    save_each(
        approvals,
        stop,
        move |latest| crate::store::write_json(&path, &*latest),
        "saving the approvals failed",
        "saving the approvals panicked",
    )
    .await;
}

pub async fn save_choices_on_change(choices: watch::Receiver<std::collections::BTreeSet<Item>>, stop: Stop) {
    save_each(
        choices,
        stop,
        |latest| crate::choices::save(&latest),
        "saving the choices failed",
        "saving the choices panicked",
    )
    .await;
}

pub async fn save_history_on_change(history: watch::Receiver<BTreeMap<Item, History>>, stop: Stop) {
    save_each(
        history,
        stop,
        |latest| crate::choices::save_history(&latest),
        "saving the health history failed",
        "saving the health history panicked",
    )
    .await;
}

/// Keeps the list of repositories with a URL, which the shell hook reads to
/// decide where the replacing CA variables apply (ADR 0009).
pub async fn write_repos_on_change(
    files: crate::ssr::Files,
    mut records: watch::Receiver<Vec<Record>>,
    stop: Stop,
) {
    records.mark_changed();
    save_each(
        records,
        stop,
        move |latest| files.write_repos(&latest),
        "writing the repository list failed",
        "writing the repository list panicked",
    )
    .await;
}

async fn save_each<T, E>(
    mut latest: watch::Receiver<T>,
    mut stop: Stop,
    save: impl Fn(T) -> Result<(), E> + Clone + Send + 'static,
    failed: &'static str,
    panicked: &'static str,
) where
    T: Clone + Send + Sync + 'static,
    E: std::fmt::Display + Send + 'static,
{
    loop {
        tokio::select! {
            biased;
            changed = latest.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            () = stop.asked() => return,
        }
        let value = latest.borrow_and_update().clone();
        let save = save.clone();
        match tokio::task::spawn_blocking(move || save(value)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(
                err = format!("{err:#}"),
                "{failed}; it is written again at the next change, once what the error names is fixed"
            ),
            Err(err) => tracing::error!(%err, "{panicked}"),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::approval::{Approvals, Project};
    use crate::daemon::tasks::{Ended, SAVE_WITHIN, Tasks};

    #[tokio::test]
    async fn a_save_that_fails_or_panics_does_not_stop_the_next_one() {
        let (publish, latest) = watch::channel(0u32);
        let (seen_tx, mut seen) = mpsc::unbounded_channel();
        let mut tasks = Tasks::default();
        tasks.spawn_saver("saving", |stop| {
            save_each(
                latest,
                stop,
                move |value: u32| {
                    seen_tx.send(value).unwrap();
                    match value {
                        1 => Err("the disk is full"),
                        2 => panic!("a save that panics"),
                        _ => Ok(()),
                    }
                },
                "saving failed",
                "saving panicked",
            )
        });

        for value in 1..=3 {
            publish.send(value).unwrap();
            assert_eq!(seen.recv().await, Some(value));
        }
        drop(publish);
        assert_eq!(
            tasks.failed().await,
            Ended {
                name: "saving",
                panicked: false
            },
            "the saving loop ends when nothing publishes any more"
        );
        assert_eq!(seen.recv().await, None);
    }

    #[tokio::test]
    async fn an_approval_published_just_before_the_stop_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
        let (publish, approvals) = watch::channel(Arc::new(Approvals::default()));
        let mut tasks = Tasks::default();
        let saved = path.clone();
        tasks.spawn_saver("approvals", |stop| {
            save_approvals_on_change(saved, approvals, stop)
        });
        let project = Project {
            root: dir.path().to_owned(),
            repository: None,
            digest: "abc".to_owned(),
        };
        let mut approved = Approvals::default();
        approved.apply(project.clone(), None, 1);
        publish.send_replace(Arc::new(approved));
        tasks.stop(SAVE_WITHIN).await;
        assert!(crate::approval::load_from(&path).approves(&project));
    }
}
