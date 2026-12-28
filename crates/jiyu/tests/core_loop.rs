use std::time::Duration;

use jiyu::daemon::state::{self, Msg};
use jiyu_core::health::{Check, Health, Item};
use jiyu_core::registry::Registry;
use jiyu_core::table::Table;

async fn changed<T: Clone + Send + Sync + 'static>(rx: &mut tokio::sync::watch::Receiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), rx.changed())
        .await
        .expect("the loop published within five seconds")
        .expect("the core is still running");
    rx.borrow_and_update().clone()
}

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

#[tokio::test]
async fn tying_a_port_publishes_it_for_detection() {
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut ports = handles.tied_ports.clone();
    assert!(ports.borrow().ports.is_empty());

    let (reply, answered) = tokio::sync::oneshot::channel();
    handles
        .tx
        .send(state::Incoming::Ports {
            change: jiyu_api::PortChange::Tie {
                port: 5173,
                dir: "/src/shop".into(),
            },
            reply,
        })
        .await
        .unwrap();
    assert_eq!(answered.await.unwrap().len(), 1);
    let published = changed(&mut ports).await;
    assert_eq!(published.ports.len(), 1);
    assert_eq!(published.ports[0].port, 5173);
}
