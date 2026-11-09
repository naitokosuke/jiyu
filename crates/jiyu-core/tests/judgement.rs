//! The order in which the facts about a listening process decide whether
//! it is a dev server (docs/design/README.md, 開発サーバーの判定), tried
//! over every combination of facts a generator can make.

use std::path::Path;

use jiyu_core::judge::{Exclusion, Facts, Judgement, Started, judge};
use proptest::prelude::*;

const NAMES: [&str; 6] = [
    "node",
    "postgres",
    "beam.smp",
    "docker-proxy",
    "ruby",
    "redis-server",
];
// 54952 is one the OS picked (`EPHEMERAL_PORTS`); the rest were chosen.
const PORTS: [u16; 7] = [5173, 5432, 4000, 9229, 3000, 15672, 54952];

#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "the facts are yes-or-no")]
struct AnyFacts {
    own_process: bool,
    own_user: bool,
    has_cwd: bool,
    name: usize,
    port: usize,
    reserved: bool,
    tied: bool,
    ignored: bool,
    started: Option<(bool, bool, bool, bool)>,
}

fn any_facts() -> impl Strategy<Value = AnyFacts> {
    (
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        0..NAMES.len(),
        0..PORTS.len(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        proptest::option::of((any::<bool>(), any::<bool>(), any::<bool>(), any::<bool>())),
    )
        .prop_map(
            |(own_process, own_user, has_cwd, name, port, reserved, tied, ignored, started)| AnyFacts {
                own_process,
                own_user,
                has_cwd,
                name,
                port,
                reserved,
                tied,
                ignored,
                started,
            },
        )
}

fn facts<'a>(any: &AnyFacts, commands: &'a [String]) -> Facts<'a> {
    Facts {
        own_process: any.own_process,
        own_user: any.own_user,
        cwd: any.has_cwd.then_some(Path::new("/src/shop")),
        process_name: NAMES[any.name],
        port: PORTS[any.port],
        reserved: any.reserved.then_some("shop"),
        tied: any.tied,
        ignored: any.ignored.then_some("port"),
        started: any.started.map(|(by_run, registered, renamed, below)| Started {
            by_run,
            registered: registered.then_some("pnpm dev"),
            below,
            renamed: renamed.then_some("puma"),
            commands,
        }),
    }
}

fn cheaply_excluded(any: &AnyFacts) -> bool {
    let cheap = AnyFacts {
        tied: false,
        started: None,
        ..*any
    };
    matches!(judge(&facts(&cheap, &[])), Judgement::Excluded(_))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// The two a tie cannot overrule: jiyu's own process, and a port jiyu
    /// answers on for a unified origin, where the URL the tie asks for
    /// would reach jiyu rather than the server (ADR 0008).
    #[test]
    fn a_tied_port_is_a_dev_server_whatever_else_is_true(any in any_facts()) {
        let tied = AnyFacts { own_process: false, reserved: false, tied: true, ..any };
        prop_assert_eq!(judge(&facts(&tied, &[])), Judgement::DevServer);
    }

    #[test]
    fn a_port_held_for_a_unified_origin_never_carries_a_dev_server(any in any_facts()) {
        let held = AnyFacts { reserved: true, ..any };
        let judgement = judge(&facts(&held, &[]));
        prop_assert!(matches!(judgement, Judgement::Excluded(_)), "{:?}", judgement);
        if !held.own_process {
            prop_assert_eq!(
                judgement,
                Judgement::Excluded(Exclusion::OnReservedPort { project: "shop".into() })
            );
        }
    }

    #[test]
    fn what_started_it_neither_lifts_nor_adds_a_cheap_exclusion(any in any_facts()) {
        let commands = vec!["node server.js".to_owned()];
        let untied = AnyFacts { tied: false, ..any };
        let without = AnyFacts { started: None, ..untied };
        let with = AnyFacts {
            started: Some(untied.started.unwrap_or((true, true, false, false))),
            ..untied
        };
        match judge(&facts(&without, &commands)) {
            Judgement::Excluded(reason) => {
                prop_assert_eq!(judge(&facts(&with, &commands)), Judgement::Excluded(reason));
            }
            Judgement::AskWhatStartedIt => {
                let cheaply = matches!(
                    judge(&facts(&with, &commands)),
                    Judgement::Excluded(
                        Exclusion::OwnProcess
                            | Exclusion::OtherUser
                            | Exclusion::UnknownDirectory
                            | Exclusion::Docker
                            | Exclusion::KnownService { .. }
                            | Exclusion::Debugger { .. }
                            | Exclusion::OnReservedPort { .. }
                            | Exclusion::Ignored { .. }
                    )
                );
                prop_assert!(!cheaply, "what started it made a cheap exclusion");
            }
            Judgement::DevServer => prop_assert!(false, "nothing cheap makes a dev server but a tie"),
        }
    }

    #[test]
    fn what_started_it_decides_the_rest(any in any_facts()) {
        let commands = vec!["node server.js".to_owned()];
        let untied = AnyFacts { tied: false, ..any };
        if cheaply_excluded(&untied) {
            return Ok(());
        }
        match untied.started {
            None => prop_assert_eq!(judge(&facts(&untied, &commands)), Judgement::AskWhatStartedIt),
            Some((by_run, registered, renamed, below)) => {
                let picked = jiyu_core::judge::EPHEMERAL_PORTS.contains(&PORTS[untied.port]);
                let expected = if registered && below && picked {
                    Judgement::Excluded(Exclusion::Internal { command: "pnpm dev".into() })
                } else if by_run || registered {
                    Judgement::DevServer
                } else if renamed {
                    Judgement::Excluded(Exclusion::Renamed { title: "puma".into() })
                } else {
                    Judgement::Excluded(Exclusion::NotRegistered { commands: commands.clone() })
                };
                prop_assert_eq!(judge(&facts(&untied, &commands)), expected);
            }
        }
    }

    /// What started the process says which of its ports is the dev
    /// server's: one the OS picked for a process the registered command
    /// started below itself is how its own processes reach each other, even
    /// under `jiyu run` (#274). The generator above seldom reaches this, so
    /// it is held here and the rest is left free.
    #[test]
    fn a_port_the_os_picked_below_a_registered_command_is_internal(
        any in any_facts(),
        by_run in any::<bool>(),
        renamed in any::<bool>(),
    ) {
        let below = AnyFacts {
            own_process: false,
            own_user: true,
            has_cwd: true,
            name: 0,
            port: PORTS.len() - 1,
            reserved: false,
            tied: false,
            ignored: false,
            started: Some((by_run, true, renamed, true)),
        };
        prop_assert_eq!(
            judge(&facts(&below, &[])),
            Judgement::Excluded(Exclusion::Internal { command: "pnpm dev".into() })
        );
        let itself = AnyFacts { started: Some((by_run, true, renamed, false)), ..below };
        prop_assert_eq!(judge(&facts(&itself, &[])), Judgement::DevServer);
        let chosen = AnyFacts { port: any.port % (PORTS.len() - 1), ..below };
        prop_assert!(
            !matches!(judge(&facts(&chosen, &[])), Judgement::Excluded(Exclusion::Internal { .. })),
            "port {}", PORTS[chosen.port]
        );
    }

    #[test]
    fn the_same_facts_get_the_same_judgement(any in any_facts()) {
        let commands = vec!["node server.js".to_owned()];
        prop_assert_eq!(judge(&facts(&any, &commands)), judge(&facts(&any, &commands)));
    }
}
