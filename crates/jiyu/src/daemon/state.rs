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
use std::time::{SystemTime, UNIX_EPOCH};

use jiyu_api::{Event, Servers};
use jiyu_core::health::{Health, History, Item, Notice};
use jiyu_core::ports::Ports;
use jiyu_core::registry::Registry;
pub use jiyu_core::state::{Announcement, Answer, Effects, Msg, NO_STANDARD_PORTS, Seen, State, TLD, url};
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
    Ask {
        msg: Msg,
        reply: oneshot::Sender<Answer>,
    },
}

impl From<Msg> for Incoming {
    fn from(msg: Msg) -> Self {
        Incoming::Plain(msg)
    }
}

pub struct Handles {
    pub tx: mpsc::Sender<Incoming>,
    /// Route snapshot the proxy reads on every request.
    pub routes: SharedRoutes,
    pub view: watch::Receiver<Arc<Servers>>,
    pub records: watch::Receiver<Vec<Record>>,
    pub health_history: watch::Receiver<BTreeMap<Item, History>>,
    /// The ports tied by hand, for detection to read and for one task to
    /// keep on disk.
    pub tied_ports: watch::Receiver<Arc<Ports>>,
    pub choices: watch::Receiver<std::collections::BTreeSet<Item>>,
    /// Everything that happens, for `jiyu watch`. A slow subscriber may miss
    /// events and should read the view again (docs/design/README.md).
    pub events: broadcast::Sender<Event>,
    /// First assignments, which must not be missed.
    pub announcements: mpsc::UnboundedReceiver<Announcement>,
    /// Parts of jiyu that worked and stopped, to be notified once.
    pub notices: mpsc::UnboundedReceiver<Notice>,
}

pub fn spawn(registry: Registry, health: Health) -> Handles {
    spawn_with(registry, health, Ports::default())
}

pub fn spawn_with(registry: Registry, health: Health, ports: Ports) -> Handles {
    let (tx, rx) = mpsc::channel(256);
    let state = State::new(registry, health, ports, alive);
    let routes = jiyu_proxy::routes::shared(state.routes());
    let (view_tx, view) = watch::channel(Arc::new(state.view()));
    let (records_tx, records) = watch::channel(state.registry().table().kept_records());
    let (history_tx, health_history) = watch::channel(state.health().history().clone());
    let (ports_tx, tied_ports) = watch::channel(Arc::new(state.ports().clone()));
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
        choices: choices_tx,
        events: events.clone(),
        announcements: announce_tx,
        notices: notice_tx,
    };
    tokio::spawn(run(state, rx, publish));
    Handles {
        tx,
        routes,
        view,
        records,
        health_history,
        tied_ports,
        choices,
        events,
        announcements,
        notices,
    }
}

/// Where the core publishes what it holds.
struct Publish {
    routes: SharedRoutes,
    view: watch::Sender<Arc<Servers>>,
    records: watch::Sender<Vec<Record>>,
    history: watch::Sender<BTreeMap<Item, History>>,
    /// The ties and the declined items, for detection to read and for one
    /// task to write to disk.
    ports: watch::Sender<Arc<Ports>>,
    choices: watch::Sender<std::collections::BTreeSet<Item>>,
    events: broadcast::Sender<Event>,
    announcements: mpsc::UnboundedSender<Announcement>,
    notices: mpsc::UnboundedSender<Notice>,
}

/// The loop around the step: takes a message, lets the step decide, and
/// carries out what it decided. Nothing here decides anything.
async fn run(mut state: State, mut rx: mpsc::Receiver<Incoming>, publish: Publish) {
    while let Some(incoming) = rx.recv().await {
        let (msg, reply) = match incoming {
            Incoming::Plain(msg) => (msg, None),
            Incoming::Ask { msg, reply } => (msg, Some(reply)),
        };
        let health_changed = matches!(msg, Msg::Health { .. });
        let effects = state.step(msg, now());
        if let (Some(reply), Some(answer)) = (reply, effects.answer) {
            let _ = reply.send(answer);
        }
        // Routing first; saving to disk must not delay it.
        publish.routes.publish(state.routes());
        publish.view.send_replace(Arc::new(state.view()));
        for announcement in effects.announcements {
            let _ = publish.announcements.send(announcement);
        }
        for notice in effects.notices {
            let _ = publish.notices.send(notice);
        }
        for event in effects.events {
            // No subscriber is fine.
            let _ = publish.events.send(event);
        }
        if effects.persist {
            publish
                .records
                .send_replace(state.registry().table().kept_records());
        }
        if health_changed || effects.choices_changed {
            publish.history.send_if_modified(|history| {
                let changed = history != state.health().history();
                *history = state.health().history().clone();
                changed
            });
        }
        if effects.choices_changed {
            publish.choices.send_replace(state.health().declined().clone());
        }
        if effects.ports_changed {
            publish.ports.send_replace(Arc::new(state.ports().clone()));
        }
    }
}

/// The ties as the control API reports them.
pub(crate) fn tied(ports: &Ports) -> Vec<jiyu_api::TiedPort> {
    jiyu_core::state::tied(ports)
}

/// Whether the process a name is being held for is still the one wearing
/// that pid. The microsecond it started is what makes the pair name one
/// process and no other, exactly as it does for the marks themselves
/// (ADR 0025).
fn alive(process: Process) -> bool {
    jiyu_platform::listen::started_at(process.pid) == Some(process.started_at)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_core::name::Origin;
    use jiyu_core::registry::Registry;
    use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
    use jiyu_core::table::{Key, Process, Slot, Table};

    use super::*;

    /// The core, driven the way [`run`] drives it, for the two tests below
    /// that are about what `jiyu ls` prints rather than about the step: the
    /// rest live with the step, in `jiyu_core::state`.
    fn state() -> State {
        State::new(
            Registry::new(Table::new()),
            Health::default(),
            Ports::default(),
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

    /// A name that has carried its suffix since it was made, and a URL that
    /// really did move, told apart — the list used to say the same words
    /// about both (#163).
    ///
    /// Two dev servers run in one directory, so the second is `main-2` from
    /// the moment it exists; the view taken before it appeared shows the
    /// plain name already on the other server's port, which is where it
    /// stays. Then both stop and one comes back on a port neither had. It
    /// takes the row last used here, which is the other one's, so whichever
    /// server this is, one of the two URLs a user had for them now leads to
    /// the guide page instead. Nothing says that happened, because nothing
    /// in the table can: a row keeps the name it was given (ADR 0017), and
    /// which of two servers in a directory this one is was the port's to
    /// say. Every line says only what is true of its own URL now.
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
        let out = crate::cli::ls(&view, false);
        assert!(
            out.contains("https://main-2.shop.localhost  shop  main  port 5174  pid 2  (main is taken)\n"),
            "{out}"
        );
        assert!(!out.contains("renamed"), "{out}");

        // Both stop, and one of them comes back on a port neither had.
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
        let out = crate::cli::ls(&view, false);
        assert!(out.contains("port 5175  pid 3  (main is taken)\n"), "{out}");
        assert!(!out.contains("renamed"), "{out}");
    }

    /// A plain name nothing holds any more is not called taken.
    ///
    /// The suffix stays, because the URL the user has stays (ADR 0017), but
    /// what it was given for has gone with the row that had the plain name.
    /// The difference between a row's name and the name it was built from
    /// never goes, so a line derived from it went on naming that URL for as
    /// long as the suffixed one existed (#163).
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
        let out = crate::cli::ls(&view, false);
        assert!(!out.contains("is taken"), "{out}");
    }
}
