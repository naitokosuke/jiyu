use std::path::PathBuf;

use jiyu_core::name::Origin;
use jiyu_core::registry::{Behind, Registry};
use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
use jiyu_core::table::{Process, Table};
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

const PORTS: [u16; 2] = [5174, 5175];

fn placement() -> Placement {
    Placement {
        worktree: Some(PathBuf::from("/src/shop")),
        branch: Some("main".to_owned()),
        dir: PathBuf::from("/src/shop"),
        origin: Origin::Git {
            repo: "shop".to_owned(),
            branch: Some("main".to_owned()),
            worktree_dir: "shop".to_owned(),
            subdir: None,
        },
        device: None,
    }
}

fn process(pid: u32) -> Process {
    Process {
        pid,
        started_at: u64::from(pid),
    }
}

#[derive(Clone, Debug)]
struct Round {
    by_hand: Vec<usize>,
    listens: Option<usize>,
    stop: u8,
}

fn round() -> impl Strategy<Value = Round> {
    (
        proptest::collection::vec(0..PORTS.len(), 0..2),
        proptest::option::of(0..PORTS.len()),
        any::<u8>(),
    )
        .prop_map(|(by_hand, listens, stop)| Round {
            by_hand,
            listens,
            stop,
        })
}

fn up(registry: &mut Registry, pid: u32, port: usize, run: Option<Process>, now: u64) {
    registry
        .up(
            ServerId {
                pid,
                port: PORTS[port],
            },
            Behind {
                process: Some(process(pid)),
                run,
            },
            placement(),
            Upstream {
                addr: ([127, 0, 0, 1], PORTS[port]).into(),
                scheme: Scheme::Http,
            },
            "node".to_owned(),
            now,
        )
        .expect("room");
}

fn check(registry: &Registry, rounds: &[Round]) -> Result<(), TestCaseError> {
    for (id, running) in registry.running() {
        prop_assert!(
            registry.table().get(&running.key).is_some(),
            "{:?} runs on a row that is not in the table, after {:?}",
            id,
            rounds
        );
    }
    for (_, one) in registry.running() {
        for (_, other) in registry.running() {
            prop_assert!(
                one.key == other.key || one.name != other.name,
                "two rows answer on {:?}, after {:?}",
                one.name,
                rounds
            );
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn runs_that_borrow_a_row_leave_every_server_on_a_row_of_its_own(
        rounds in proptest::collection::vec(round(), 0..6),
    ) {
        let mut registry = Registry::new(Table::new());
        let mut pid = 1000u32;
        let mut now = 0u64;
        for (mark, round) in (1u32..).zip(&rounds) {
            now += 1;
            registry.reserve(process(mark), "pnpm dev".to_owned(), placement(), now).expect("room");
            check(&registry, &rounds)?;
            for &port in &round.by_hand {
                pid += 1;
                now += 1;
                up(&mut registry, pid, port, None, now);
                check(&registry, &rounds)?;
            }
            if let Some(port) = round.listens {
                pid += 1;
                now += 1;
                up(&mut registry, pid, port, Some(process(mark)), now);
                check(&registry, &rounds)?;
            }
            let running: Vec<ServerId> = registry.running().map(|(id, _)| *id).collect();
            for (n, id) in running.into_iter().enumerate() {
                if round.stop & (1 << (n % 8)) != 0 {
                    now += 1;
                    registry.down(id, now);
                    check(&registry, &rounds)?;
                }
            }
        }
    }
}
