//! The loop around the core, and the only part of it that touches the
//! world (docs/design/README.md, コアの一歩).
//!
//! The core itself is [`jiyu_core::state`]: a step is a function of the
//! state and the message, and it returns what it decided as values. What
//! is here is a thin interpreter — the channel a message arrives on, the
//! clock, the read that says whether a process still wears its pid, and
//! the publishing of the snapshot, the view, the events and the records.
//! Nothing here decides anything.

use std::collections::BTreeMap;
use std::sync::Arc;

use jiyu_api::{Event, NotReserved, PortChange, Reserved, Servers, TiedPort};
use jiyu_core::approval::{Approvals, Project, Standing};
use jiyu_core::health::{Health, History, Item, Notice};
use jiyu_core::ports::Ports;
use jiyu_core::registry::Registry;
use jiyu_core::server::Placement;
pub use jiyu_core::state::{Announcement, Effects, Msg, NO_STANDARD_PORTS, Seen, State};
use jiyu_core::table::{Process, Record};
use jiyu_proxy::SharedRoutes;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

/// A message on its way to the core, carrying the way back for an answer
/// where one is waited for.
///
/// The channel is here rather than in [`Msg`] so that the core holds none:
/// the loop unwraps this and hands the step the message alone.
#[derive(Debug)]
pub enum Incoming {
    Plain(Msg),
    Ports {
        change: PortChange,
        reply: oneshot::Sender<Vec<TiedPort>>,
    },
    Approve {
        project: Project,
        rewritten_from: Option<String>,
        reply: oneshot::Sender<Standing>,
    },
    Reserve {
        mark: Process,
        command: String,
        placement: Box<Placement>,
        reply: oneshot::Sender<Result<Reserved, NotReserved>>,
    },
}

impl From<Msg> for Incoming {
    fn from(msg: Msg) -> Self {
        Incoming::Plain(msg)
    }
}

pub struct Handles {
    pub tx: mpsc::Sender<Incoming>,
    pub routes: SharedRoutes,
    pub view: watch::Receiver<Arc<Servers>>,
    pub records: watch::Receiver<Vec<Record>>,
    pub health_history: watch::Receiver<BTreeMap<Item, History>>,
    pub tied_ports: watch::Receiver<Arc<Ports>>,
    pub approvals: watch::Receiver<Arc<Approvals>>,
    pub choices: watch::Receiver<std::collections::BTreeSet<Item>>,
    /// Everything that happens, for `jiyu watch`. A slow subscriber may miss
    /// events and should read the view again (docs/design/README.md).
    pub events: broadcast::Sender<Event>,
    pub announcements: mpsc::UnboundedReceiver<Announcement>,
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

pub fn spawn(registry: Registry, health: Health) -> Handles {
    spawn_with(
        registry,
        health,
        Ports::default(),
        Approvals::default(),
        jiyu_core::tld::Tld::default(),
    )
}

pub fn spawn_with(
    registry: Registry,
    health: Health,
    ports: Ports,
    approvals: Approvals,
    tld: jiyu_core::tld::Tld,
) -> Handles {
    let (handles, actor) = actor(registry, health, ports, approvals, tld);
    tokio::spawn(actor);
    handles
}

pub fn actor(
    registry: Registry,
    health: Health,
    ports: Ports,
    approvals: Approvals,
    tld: jiyu_core::tld::Tld,
) -> (Handles, impl Future<Output = ()> + Send + 'static) {
    let (tx, rx) = mpsc::channel(256);
    let state = State::new(registry, health, ports, approvals, alive).with_tld(tld);
    let routes = jiyu_proxy::routes::shared(state.routes());
    let (view_tx, view) = watch::channel(Arc::new(state.view()));
    let (records_tx, records) = watch::channel(state.registry().table().kept_records());
    let (history_tx, health_history) = watch::channel(state.health().history().clone());
    let (ports_tx, tied_ports) = watch::channel(Arc::new(state.ports().clone()));
    let (approvals_tx, approvals) = watch::channel(Arc::new(state.approvals().clone()));
    let (choices_tx, choices) = watch::channel(state.health().declined().clone());
    let (events, _) = broadcast::channel(256);
    let (announce_tx, announcements) = mpsc::unbounded_channel();
    let (notice_tx, notices) = mpsc::unbounded_channel();
    let publish = Publish {
        routes: routes.clone(),
        view: view_tx,
        records: records_tx,
        history: history_tx,
        ports: ports_tx,
        approvals: approvals_tx,
        choices: choices_tx,
        events: events.clone(),
        announcements: announce_tx,
        notices: notice_tx,
    };
    let handles = Handles {
        tx,
        routes,
        view,
        records,
        health_history,
        tied_ports,
        approvals,
        choices,
        events,
        announcements,
        notices,
    };
    (handles, run(state, rx, publish))
}

struct Publish {
    routes: SharedRoutes,
    view: watch::Sender<Arc<Servers>>,
    records: watch::Sender<Vec<Record>>,
    history: watch::Sender<BTreeMap<Item, History>>,
    ports: watch::Sender<Arc<Ports>>,
    approvals: watch::Sender<Arc<Approvals>>,
    choices: watch::Sender<std::collections::BTreeSet<Item>>,
    events: broadcast::Sender<Event>,
    announcements: mpsc::UnboundedSender<Announcement>,
    notices: mpsc::UnboundedSender<Notice>,
}

/// The loop around the step: takes a message, lets the step decide, and
/// carries out what it decided. Nothing here decides anything.
async fn run(mut state: State, mut rx: mpsc::Receiver<Incoming>, publish: Publish) {
    while let Some(incoming) = rx.recv().await {
        let now = super::starts::now();
        match incoming {
            Incoming::Plain(msg) => {
                let health_changed = matches!(msg, Msg::Health { .. });
                let effects = state.step(msg, now);
                publish.after(&state, effects, health_changed);
            }
            Incoming::Ports { change, reply } => {
                let _ = reply.send(state.change_ports(change));
                publish.after(&state, Effects::default(), false);
                publish.ports.send_replace(Arc::new(state.ports().clone()));
            }
            Incoming::Approve {
                project,
                rewritten_from,
                reply,
            } => {
                let _ = reply.send(state.approve(&project, rewritten_from.as_deref(), now));
                publish.after(&state, Effects::default(), false);
                publish.approvals.send_if_modified(|approvals| {
                    let changed = **approvals != *state.approvals();
                    *approvals = Arc::new(state.approvals().clone());
                    changed
                });
            }
            Incoming::Reserve {
                mark,
                command,
                placement,
                reply,
            } => {
                let (reserved, effects) = state.reserve(mark, command, *placement, now);
                let _ = reply.send(reserved);
                publish.after(&state, effects, false);
            }
        }
    }
}

impl Publish {
    fn after(&self, state: &State, effects: Effects, health_changed: bool) {
        // Routing first; saving to disk must not delay it.
        self.routes.publish(state.routes());
        self.view.send_replace(Arc::new(state.view()));
        for announcement in effects.announcements {
            let _ = self.announcements.send(announcement);
        }
        for notice in effects.notices {
            let _ = self.notices.send(notice);
        }
        for event in effects.events {
            let _ = self.events.send(event);
        }
        if effects.persist {
            self.records.send_replace(state.registry().table().kept_records());
        }
        if health_changed || effects.choices_changed {
            self.history.send_if_modified(|history| {
                let changed = history != state.health().history();
                *history = state.health().history().clone();
                changed
            });
        }
        if effects.choices_changed {
            self.choices.send_replace(state.health().declined().clone());
        }
    }
}

/// Whether the process a name is being held for is still the one wearing
/// that pid. The microsecond it started is what makes the pair name one
/// process and no other, exactly as it does for the marks themselves
/// (ADR 0025).
pub(super) fn alive(process: Process) -> bool {
    jiyu_platform::listen::started_at(process.pid) == Some(process.started_at)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_core::name::Origin;
    use jiyu_core::registry::Registry;
    use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
    use jiyu_core::table::{Key, Process, Slot, Table};

    use super::*;

    fn state() -> State {
        State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
            Approvals::default(),
            |_| true,
        )
    }

    fn up_on(pid: u32, port: u16, branch: &str) -> Msg {
        Msg::Up {
            id: ServerId { pid, port },
            seen: Box::new(Seen {
                placement: Placement {
                    worktree: Some(PathBuf::from("/src/shop")),
                    branch: Some(branch.into()),
                    dir: PathBuf::from("/src/shop"),
                    origin: Origin::Git {
                        repo: "shop".into(),
                        branch: Some(branch.into()),
                        worktree_dir: "shop".into(),
                        subdir: None,
                    },
                    device: None,
                },
                upstream: Upstream {
                    addr: ([127, 0, 0, 1], port).into(),
                    scheme: Scheme::Http,
                },
                process_name: "node".into(),
                process: Some(Process {
                    pid,
                    started_at: u64::from(pid),
                }),
                run: None,
            }),
            announce: true,
        }
    }

    #[test]
    fn a_suffixed_url_says_what_is_taken_and_a_url_that_moves_claims_no_history() {
        let mut state = state();
        state.step(up_on(1, 5173, "main"), 1);
        let before = state.view();
        assert_eq!(before.running.len(), 1);
        assert_eq!(before.running[0].url, "https://main.shop.localhost");
        assert_eq!(before.running[0].port, 5173);

        state.step(up_on(2, 5174, "main"), 2);
        let view = state.view();
        assert_eq!(view.running[1].url, "https://main-2.shop.localhost");
        assert_eq!(
            view.running[1].collides_with.as_deref(),
            Some("https://main.shop.localhost"),
            "the plain name is the other server's, and was before this row existed"
        );
        let out = crate::ls::ls(&view, false);
        assert!(
            out.contains("https://main-2.shop.localhost  shop  main  port 5174  pid 2  (main is taken)\n"),
            "{out}"
        );
        assert!(!out.contains("renamed"), "{out}");

        state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 5173 },
            },
            3,
        );
        state.step(
            Msg::Down {
                id: ServerId { pid: 2, port: 5174 },
            },
            4,
        );
        state.step(up_on(3, 5175, "main"), 5);

        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(
            view.running[0].url, "https://main-2.shop.localhost",
            "the row last used in this place"
        );
        assert_eq!(view.stopped.len(), 1);
        assert_eq!(
            view.stopped[0].url, "https://main.shop.localhost",
            "the other row kept its name; nothing was renamed"
        );
        let out = crate::ls::ls(&view, false);
        assert!(out.contains("port 5175  pid 3  (main is taken)\n"), "{out}");
        assert!(!out.contains("renamed"), "{out}");
    }

    #[test]
    fn a_suffixed_url_says_nothing_once_the_plain_name_is_free_again() {
        let mut state = state();
        state.step(up_on(1, 5173, "main"), 1);
        state.step(up_on(2, 5174, "main"), 2);
        state.step(
            Msg::Down {
                id: ServerId { pid: 1, port: 5173 },
            },
            3,
        );
        let plain = Key {
            place: jiyu_core::table::Place {
                worktree: Some(PathBuf::from("/src/shop")),
                branch: Some("main".into()),
                dir: PathBuf::from("/src/shop"),
            },
            slot: Slot::Port(5173),
        };
        assert!(state.step(Msg::Reclaim { keys: vec![plain] }, 4).persist);

        let view = state.view();
        assert_eq!(view.running.len(), 1);
        assert_eq!(
            view.running[0].url, "https://main-2.shop.localhost",
            "the URL keeps the suffix it was given"
        );
        assert_eq!(view.running[0].collides_with, None);
        let out = crate::ls::ls(&view, false);
        assert!(!out.contains("is taken"), "{out}");
    }
}
