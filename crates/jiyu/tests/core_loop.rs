//! The loop around the core, which is the only part of it that touches
//! the world (docs/design/README.md, コアの一歩).
//!
//! What the step decides is tested where the step is, in
//! `jiyu_core::state`. What is tested here is that the loop carries the
//! decisions out: the history, the choices and the ties reach the
//! channels the rest of the daemon reads them from. A loop that published
//! none of them leaves `jiyu doctor` and detection reading what jiyu knew
//! before.

use std::time::Duration;

use jiyu::daemon::state::{self, Msg};
use jiyu_core::health::{Check, Health, Item};
use jiyu_core::registry::Registry;
use jiyu_core::table::Table;

/// Waits for the next value on `rx`, or gives up rather than hanging.
async fn changed<T: Clone + Send + Sync + 'static>(rx: &mut tokio::sync::watch::Receiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), rx.changed())
        .await
        .expect("the loop published within five seconds")
        .expect("the core is still running");
    rx.borrow_and_update().clone()
}

/// What a part of jiyu was found to be is published for `jiyu doctor` and
/// for the notifier, and only when it is news: a republish of the same
/// history would have the notifier looking again at what it has seen.
#[tokio::test]
async fn a_check_publishes_the_history_once() {
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut history = handles.health_history.clone();

    handles
        .tx
        .send(
            Msg::Health {
                item: Item::Trust,
                check: Check::Ok,
            }
            .into(),
        )
        .await
        .unwrap();
    let published = changed(&mut history).await;
    assert_eq!(
        published.get(&Item::Trust).map(|h| h.was_ok),
        Some(true),
        "the check reached the history"
    );

    // The same answer again is not news.
    handles
        .tx
        .send(
            Msg::Health {
                item: Item::Trust,
                check: Check::Ok,
            }
            .into(),
        )
        .await
        .unwrap();
    // Something that *is* news, sent after it, arrives first if the
    // republish was skipped as it should be.
    handles
        .tx
        .send(
            Msg::Health {
                item: Item::Notifications,
                check: Check::Ok,
            }
            .into(),
        )
        .await
        .unwrap();
    let published = changed(&mut history).await;
    assert!(
        published.contains_key(&Item::Notifications),
        "the next change is what woke the reader, not the repeat"
    );
}

/// A part the user turned down is published to whoever keeps the file of
/// choices, and the history goes with it: what the row says changed, and
/// `jiyu ls` reads the history rather than asking again.
#[tokio::test]
async fn turning_a_part_down_publishes_the_choice_and_the_history() {
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut choices = handles.choices.clone();
    let mut history = handles.health_history.clone();

    handles
        .tx
        .send(
            Msg::Health {
                item: Item::Notifications,
                check: Check::Failing {
                    cause: "macOS has not been asked yet".to_owned(),
                },
            }
            .into(),
        )
        .await
        .unwrap();
    let published = changed(&mut history).await;
    assert_eq!(published.get(&Item::Notifications).map(|h| h.was_ok), Some(false));

    handles
        .tx
        .send(
            Msg::Declined {
                items: vec![Item::Notifications],
                declined: true,
            }
            .into(),
        )
        .await
        .unwrap();
    let published = changed(&mut choices).await;
    assert!(
        published.contains(&Item::Notifications),
        "the choice was published"
    );
}

/// Ties reach detection through the same loop, which is how a port tied
/// by hand takes effect without a restart (ADR 0024).
#[tokio::test]
async fn tying_a_port_publishes_it_for_detection() {
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut ports = handles.tied_ports.clone();
    assert!(ports.borrow().ports.is_empty());

    handles
        .tx
        .send(
            Msg::Ports {
                change: jiyu_api::PortChange::Tie {
                    port: 5173,
                    dir: "/src/shop".into(),
                },
            }
            .into(),
        )
        .await
        .unwrap();
    let published = changed(&mut ports).await;
    assert_eq!(published.ports.len(), 1);
    assert_eq!(published.ports[0].port, 5173);
}
