//! Reclaiming the names of worktrees that were deleted.
//!
//! A place that is only out of reach — a drive unplugged — is not deleted,
//! and its names stay until it comes back (ADR 0017). What is checked here
//! is the round that asks: that it asks at all, that it asks only about
//! names it would take away, and that it says nothing when there are none.

use std::path::Path;
use std::time::Duration;

use jiyu::daemon::{records, state};
use jiyu_core::health::Health;
use jiyu_core::name::Origin;
use jiyu_core::registry::Registry;
use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
use jiyu_core::state::{Msg, Seen, State};
use jiyu_core::table::{Record, Table};
use tokio::sync::{mpsc, watch};

/// One stopped row for a dev server that ran in `dir`, as the core would
/// have written it.
fn stopped_row(dir: &Path) -> Vec<Record> {
    let mut state = State::new(
        Registry::new(Table::new()),
        Health::default(),
        jiyu_core::ports::Ports::default(),
        |_| true,
    );
    let id = ServerId { pid: 1, port: 5173 };
    state.step(
        Msg::Up {
            id,
            seen: Box::new(Seen {
                placement: Placement {
                    worktree: Some(dir.to_path_buf()),
                    branch: Some("main".to_owned()),
                    dir: dir.to_path_buf(),
                    origin: Origin::Plain {
                        dir: "shop".to_owned(),
                    },
                    device: None,
                },
                upstream: Upstream {
                    addr: ([127, 0, 0, 1], 5173).into(),
                    scheme: Scheme::Http,
                },
                process_name: "node".to_owned(),
                process: None,
                run: None,
            }),
            announce: false,
        },
        1,
    );
    state.step(Msg::Down { id }, 2);
    let kept = state.registry().table().kept_records();
    assert_eq!(kept.len(), 1, "one stopped row to ask about");
    kept
}

#[tokio::test(start_paused = true)]
async fn a_deleted_worktree_has_its_name_asked_for() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    std::fs::create_dir(&dir).unwrap();
    let kept = stopped_row(&dir);
    let key = kept[0].key.clone();

    // Deleted, with the temporary directory it was under still mounted:
    // gone, not out of reach.
    std::fs::remove_dir(&dir).unwrap();

    let (tx, mut rx) = mpsc::channel(8);
    let (_records_tx, records_rx) = watch::channel(kept);
    tokio::spawn(records::reclaim_deleted(tx, records_rx));

    let asked = tokio::time::timeout(Duration::from_secs(30), rx.recv())
        .await
        .expect("a round ran")
        .expect("the core was asked");
    match asked {
        state::Incoming::Plain(Msg::Reclaim { keys }) => assert_eq!(keys, vec![key]),
        other => panic!("the round asks for the deleted name, not {other:?}"),
    }
}

/// A place that is still there is not asked about. A round that asked
/// anyway would hand the core an empty list every five minutes, and the
/// core would answer it by walking its whole table for nothing.
#[tokio::test(start_paused = true)]
async fn a_worktree_that_is_still_there_is_not_asked_about() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("shop");
    std::fs::create_dir(&dir).unwrap();
    let kept = stopped_row(&dir);

    let (tx, mut rx) = mpsc::channel(8);
    let (_records_tx, records_rx) = watch::channel(kept);
    tokio::spawn(records::reclaim_deleted(tx, records_rx));

    // Two rounds' worth of the clock, with nothing to find in either.
    tokio::time::sleep(Duration::from_mins(11)).await;
    assert!(
        rx.try_recv().is_err(),
        "nothing was deleted, so the core was asked nothing"
    );
}
