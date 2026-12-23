use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::{AbortHandle, Id, JoinSet};

pub const SAVE_WITHIN: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Stop(watch::Receiver<bool>);

impl Stop {
    pub async fn asked(&mut self) {
        let _ = self.0.wait_for(|stop| *stop).await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    pub name: &'static str,
    pub panicked: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    RunsForever,
    MayFinish,
    Saves,
}

struct Task {
    name: &'static str,
    kind: Kind,
    abort: AbortHandle,
}

pub struct Tasks {
    set: JoinSet<()>,
    named: HashMap<Id, Task>,
    stop: watch::Sender<bool>,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            set: JoinSet::new(),
            named: HashMap::new(),
            stop: watch::channel(false).0,
        }
    }
}

impl Tasks {
    pub fn spawn(&mut self, name: &'static str, task: impl Future<Output = ()> + Send + 'static) {
        self.add(name, Kind::RunsForever, task);
    }

    pub fn spawn_may_finish(&mut self, name: &'static str, task: impl Future<Output = ()> + Send + 'static) {
        self.add(name, Kind::MayFinish, task);
    }

    pub fn spawn_saver<F>(&mut self, name: &'static str, saver: impl FnOnce(Stop) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let task = saver(Stop(self.stop.subscribe()));
        self.add(name, Kind::Saves, task);
    }

    fn add(&mut self, name: &'static str, kind: Kind, task: impl Future<Output = ()> + Send + 'static) {
        let abort = self.set.spawn(task);
        self.named.insert(abort.id(), Task { name, kind, abort });
    }

    pub async fn failed(&mut self) -> Ended {
        loop {
            let Some(joined) = self.set.join_next_with_id().await else {
                return std::future::pending().await;
            };
            let (id, panicked) = match joined {
                Ok((id, ())) => (id, false),
                Err(err) => (err.id(), err.is_panic()),
            };
            let Some(task) = self.named.remove(&id) else {
                continue;
            };
            if panicked || task.kind != Kind::MayFinish {
                return Ended {
                    name: task.name,
                    panicked,
                };
            }
            tracing::debug!(task = task.name, "finished its work");
        }
    }

    pub async fn stop(self, within: Duration) {
        let Self {
            mut set,
            mut named,
            stop,
        } = self;
        stop.send_replace(true);
        for task in named.values().filter(|task| task.kind != Kind::Saves) {
            task.abort.abort();
        }
        let drained = tokio::time::timeout(within, async {
            while let Some(joined) = set.join_next_with_id().await {
                if let Err(err) = joined
                    && err.is_panic()
                {
                    let name = named.remove(&err.id()).map_or("unknown", |task| task.name);
                    tracing::error!(task = name, "{name} panicked while the daemon was stopping");
                }
            }
        })
        .await;
        if drained.is_err() {
            tracing::error!(
                within_seconds = within.as_secs(),
                "jiyu stopped before every record was saved; the last change before the stop may be \
                 missing after the restart, so check `jiyu ls` and approve or register again if needed"
            );
        }
    }
}

pub async fn off_the_runtime<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
        Err(_) => std::future::pending().await,
    }
}

pub async fn joined(handle: tokio::task::JoinHandle<()>) {
    if let Err(err) = handle.await
        && err.is_panic()
    {
        std::panic::resume_unwind(err.into_panic());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_task_that_panics_is_noticed_by_its_name() {
        let mut tasks = Tasks::default();
        tasks.spawn("waits", std::future::pending());
        tasks.spawn("panics", async { panic!("on purpose") });
        assert_eq!(
            tasks.failed().await,
            Ended {
                name: "panics",
                panicked: true
            }
        );
    }

    #[tokio::test]
    async fn a_panic_off_the_runtime_or_in_a_joined_task_is_noticed_as_a_panic() {
        let mut tasks = Tasks::default();
        tasks.spawn("waits", std::future::pending());
        tasks.spawn("reads", async {
            off_the_runtime(|| -> u8 { panic!("on purpose") }).await;
        });
        assert_eq!(
            tasks.failed().await,
            Ended {
                name: "reads",
                panicked: true
            }
        );

        let mut tasks = Tasks::default();
        tasks.spawn("waits", std::future::pending());
        tasks.spawn(
            "keeps the state",
            joined(tokio::spawn(async { panic!("on purpose") })),
        );
        assert_eq!(
            tasks.failed().await,
            Ended {
                name: "keeps the state",
                panicked: true
            }
        );
        assert_eq!(off_the_runtime(|| 7).await, 7);
    }

    #[tokio::test]
    async fn a_task_that_returns_is_noticed_unless_it_may_finish() {
        let mut tasks = Tasks::default();
        tasks.spawn_may_finish("done", async {});
        tasks.spawn("returns", async {
            tokio::task::yield_now().await;
        });
        assert_eq!(
            tasks.failed().await,
            Ended {
                name: "returns",
                panicked: false
            }
        );
    }

    #[tokio::test]
    async fn stopping_waits_for_the_savers_and_aborts_the_rest() {
        let mut tasks = Tasks::default();
        let (saved, mut seen) = tokio::sync::oneshot::channel();
        tasks.spawn("waits", std::future::pending());
        tasks.spawn_saver("saves", |mut stop| async move {
            stop.asked().await;
            let _ = saved.send(());
        });
        tasks.stop(SAVE_WITHIN).await;
        assert!(seen.try_recv().is_ok());
    }
}
