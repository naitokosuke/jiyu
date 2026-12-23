//! Whether a listening process is a dev server, decided from what was
//! observed about it and nothing else (docs/design/README.md,
//! 開発サーバーの判定; ADR 0022, ADR 0023, ADR 0024).
//!
//! The facts are read by the detector, which makes the system calls; the
//! judgement is made here, where nothing is read. Two facts cost more than
//! the rest — what started the process, and what it was told to run — so
//! the judgement says when it needs them and decides the cheap cases
//! without them.

use std::fmt;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exclusion {
    OwnProcess,
    OtherUser,
    Docker,
    KnownService { name: String },
    Debugger { name: String },
    UnknownDirectory,
    OnReservedPort { project: String },
    Ignored { rule: String },
    IgnoredByProject { rule: String },
    NotRegistered { commands: Vec<String> },
    Renamed { title: String },
    Internal { command: String },
}

impl fmt::Display for Exclusion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exclusion::OwnProcess => write!(f, "the jiyu daemon itself"),
            Exclusion::OtherUser => write!(f, "owned by another user"),
            Exclusion::Docker => write!(
                f,
                "published by Docker, which names no project → tie the port with `jiyu register`"
            ),
            Exclusion::KnownService { name } => write!(
                f,
                "known non-HTTP service ({name}); an explicit start does not overrule this \
                 → tie the port with `jiyu register`"
            ),
            Exclusion::Debugger { name } => write!(f, "a debugger port ({name})"),
            Exclusion::UnknownDirectory => write!(f, "working directory could not be read"),
            // jiyu holds this number too, and a loopback connection goes
            // to the more specific bind, which is jiyu's (ADR 0008). A URL
            // for this server would reach jiyu instead, so there is none
            // to give and the line says what to change.
            Exclusion::OnReservedPort { project } => write!(
                f,
                "listening on the port held for the unified origin of `{project}`, which jiyu \
                 answers on, so this server is unreachable through it \
                 → stop it listening on every interface (Vite: `server.host`, `--host`), or take \
                 the port out of `projects.{project}.rewrite`"
            ),
            Exclusion::Ignored { rule } => write!(f, "ignored by the config ({rule})"),
            Exclusion::IgnoredByProject { rule } => write!(f, "ignored by the project config ({rule})"),
            Exclusion::NotRegistered { commands } => {
                write!(f, "not started by a command in `dev_commands`")?;
                if let Some(ran) = commands.first() {
                    write!(f, " (ran: {ran}")?;
                    if let Some(under) = commands.get(1) {
                        write!(f, ", under: {under}")?;
                    }
                    write!(f, ")")?;
                }
                write!(
                    f,
                    " → start it with `jiyu run -- <command>`, add the command to `dev_commands`, \
                     or tie the port with `jiyu register <port>`"
                )
            }
            Exclusion::Renamed { title } => write!(
                f,
                "does not say what it ran; it renamed itself \"{title}\" \
                 → start it with `jiyu run`, or tie the port with `jiyu register`"
            ),
            Exclusion::Internal { command } => write!(
                f,
                "a port the OS picked for a process `{command}` started below it, which it \
                 uses to reach its own processes → if this is the one to open, tie the port \
                 with `jiyu register`"
            ),
        }
    }
}

pub const DOCKER_PROCESSES: &[&str] = &[
    "com.docker.backend",
    "com.docker.vpnkit",
    "vpnkit",
    "docker-proxy",
];

/// Process names of services that are not HTTP. Probing some of them logs
/// warnings (Redis reports a possible attack), so they are never contacted.
pub const KNOWN_SERVICES: &[&str] = &[
    "postgres",
    "postmaster",
    "mysqld",
    "mariadbd",
    "redis-server",
    "valkey-server",
    "mongod",
    "memcached",
    "rabbitmq-server",
    "epmd",
    "rust-analyzer",
    "gopls",
    "sshd",
];

pub const KNOWN_SERVICE_PORTS: &[(u16, &str)] = &[
    (5432, "postgres"),
    (3306, "mysql"),
    (6379, "redis"),
    (27017, "mongodb"),
    (11211, "memcached"),
    (5672, "rabbitmq"),
    (15672, "rabbitmq management"),
    (25672, "rabbitmq distribution"),
    (4369, "epmd"),
];

pub const DEBUGGER_PORTS: &[(u16, &str)] = &[
    (9229, "node --inspect"),
    (9230, "node --inspect-brk"),
    (6499, "node worker thread"),
];

/// The ports macOS picks from when a process binds port 0
/// (`net.inet.ip.portrange.first` to `last`, IANA's dynamic range). A dev
/// server tells the user a port it chose; one the OS picked is how the
/// processes it started find each other (ADR 0023, #274).
pub const EPHEMERAL_PORTS: std::ops::RangeInclusive<u16> = 49152..=65535;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Started<'a> {
    pub by_run: bool,
    pub registered: Option<&'a str>,
    /// The registered command is an ancestor's, not this process's own: the
    /// command started this process below itself.
    pub below: bool,
    pub renamed: Option<&'a str>,
    pub commands: &'a [String],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts<'a> {
    pub own_process: bool,
    pub own_user: bool,
    pub cwd: Option<&'a Path>,
    pub process_name: &'a str,
    pub port: u16,
    /// The project whose unified origin holds this port, when one does
    /// ([`crate::reserve`]).
    pub reserved: Option<&'a str>,
    pub tied: bool,
    pub ignored: Option<&'a str>,
    pub started: Option<Started<'a>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Judgement {
    DevServer,
    Excluded(Exclusion),
    AskWhatStartedIt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule<'a> {
    DevServer,
    AskWhatStartedIt,
    OwnProcess,
    OnReservedPort(&'a str),
    OtherUser,
    UnknownDirectory,
    Docker,
    KnownService(&'a str),
    Debugger(&'a str),
    Ignored(&'a str),
    Internal(&'a str),
    Renamed(&'a str),
    NotRegistered(&'a [String]),
}

pub fn judge(facts: &Facts<'_>) -> Judgement {
    let exclusion = match rule(facts) {
        Rule::DevServer => return Judgement::DevServer,
        Rule::AskWhatStartedIt => return Judgement::AskWhatStartedIt,
        Rule::OwnProcess => Exclusion::OwnProcess,
        Rule::OnReservedPort(project) => Exclusion::OnReservedPort {
            project: project.to_owned(),
        },
        Rule::OtherUser => Exclusion::OtherUser,
        Rule::UnknownDirectory => Exclusion::UnknownDirectory,
        Rule::Docker => Exclusion::Docker,
        Rule::KnownService(name) => Exclusion::KnownService {
            name: name.to_owned(),
        },
        Rule::Debugger(name) => Exclusion::Debugger {
            name: name.to_owned(),
        },
        Rule::Ignored(rule) => Exclusion::Ignored {
            rule: rule.to_owned(),
        },
        Rule::Internal(command) => Exclusion::Internal {
            command: command.to_owned(),
        },
        Rule::Renamed(title) => Exclusion::Renamed {
            title: title.to_owned(),
        },
        Rule::NotRegistered(commands) => Exclusion::NotRegistered {
            commands: commands.to_vec(),
        },
    };
    Judgement::Excluded(exclusion)
}

/// Decides whether the process the facts describe is a dev server
/// (ADR 0022: 明示、登録、推測の順).
///
/// The daemon's own process first, then a port held for a unified origin:
/// jiyu answers on that number itself, so a URL for anything else
/// listening there would reach jiyu, and not even a tie can make one
/// (ADR 0008). A port tied by hand decides the rest: the user said this
/// port is theirs (ADR 0024). Then the facts that cost nothing to read —
/// another user's process, a directory that could not be read, Docker, the
/// known services by name and by port, the debugger ports, the ignore
/// list — each exclude on their own, and none of them is
/// overruled by what started the process: nothing on the lists names
/// anything but one service, and letting a start through would send a
/// probe to a database and log a possible attack in Redis (#151). Only
/// then does what started the process count: a port the OS picked for a
/// process a registered command started below itself is internal to that
/// command, which tells the user a port it chose (#274); otherwise a
/// `jiyu run` or a registered command makes a dev server, a process that
/// renamed itself says so, and the rest are not registered.
fn rule<'a>(facts: &Facts<'a>) -> Rule<'a> {
    if facts.own_process {
        return Rule::OwnProcess;
    }
    // Before the tie, because a tie cannot be honoured here: the name it
    // asks for would route to the port jiyu itself answers on.
    if let Some(project) = facts.reserved {
        return Rule::OnReservedPort(project);
    }
    if facts.tied {
        return Rule::DevServer;
    }
    if let Some(exclusion) = cheap_exclusion(facts) {
        return exclusion;
    }
    let Some(started) = &facts.started else {
        return Rule::AskWhatStartedIt;
    };
    if let Some(command) = started.registered
        && started.below
        && EPHEMERAL_PORTS.contains(&facts.port)
    {
        return Rule::Internal(command);
    }
    if started.by_run || started.registered.is_some() {
        return Rule::DevServer;
    }
    if let Some(title) = started.renamed {
        return Rule::Renamed(title);
    }
    Rule::NotRegistered(started.commands)
}

pub fn never_the_users(
    exclusion: Option<&Exclusion>,
    cwd: Option<&Path>,
    home: Option<&Path>,
    in_repository: impl FnOnce(&Path) -> bool,
) -> bool {
    if matches!(exclusion, Some(Exclusion::OwnProcess | Exclusion::OtherUser)) {
        return true;
    }
    match (cwd, home) {
        (Some(cwd), Some(home)) => !cwd.starts_with(home) && !in_repository(cwd),
        _ => false,
    }
}

fn cheap_exclusion<'a>(facts: &Facts<'a>) -> Option<Rule<'a>> {
    if !facts.own_user {
        return Some(Rule::OtherUser);
    }
    if facts.cwd.is_none() {
        return Some(Rule::UnknownDirectory);
    }
    if DOCKER_PROCESSES.contains(&facts.process_name) {
        return Some(Rule::Docker);
    }
    if KNOWN_SERVICES.contains(&facts.process_name) {
        return Some(Rule::KnownService(facts.process_name));
    }
    if let Some((_, name)) = KNOWN_SERVICE_PORTS.iter().find(|(port, _)| *port == facts.port) {
        return Some(Rule::KnownService(name));
    }
    if let Some((_, name)) = DEBUGGER_PORTS.iter().find(|(port, _)| *port == facts.port) {
        return Some(Rule::Debugger(name));
    }
    if let Some(rule) = facts.ignored {
        return Some(Rule::Ignored(rule));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jiyu_itself_and_other_users_are_never_the_users_server() {
        let home = Some(Path::new("/Users/a"));
        let cwd = Some(Path::new("/Users/a/src/shop"));
        assert!(never_the_users(Some(&Exclusion::OwnProcess), cwd, home, |_| true));
        assert!(never_the_users(Some(&Exclusion::OtherUser), None, home, |_| true));
    }

    #[test]
    fn a_process_outside_home_and_every_repository_is_never_the_users_server() {
        let home = Some(Path::new("/Users/a"));
        let not_registered = Exclusion::NotRegistered {
            commands: vec!["rapportd".into()],
        };
        assert!(never_the_users(
            Some(&not_registered),
            Some(Path::new("/")),
            home,
            |_| false
        ));
        assert!(never_the_users(
            None,
            Some(Path::new("/usr/libexec")),
            home,
            |_| false
        ));
        assert!(never_the_users(
            Some(&not_registered),
            Some(Path::new("/Users/ab")),
            home,
            |_| false
        ));
    }

    #[test]
    fn a_process_in_home_or_in_a_repository_or_unplaced_may_be_the_users() {
        let home = Some(Path::new("/Users/a"));
        let not_registered = Exclusion::NotRegistered {
            commands: vec!["node server.js".into()],
        };
        let mut asked = false;
        assert!(!never_the_users(
            Some(&not_registered),
            Some(Path::new("/Users/a/src/shop")),
            home,
            |_| {
                asked = true;
                false
            }
        ));
        assert!(!asked, "a directory in home needs no repository lookup");
        assert!(!never_the_users(
            Some(&not_registered),
            Some(Path::new("/workspace/shop")),
            home,
            |dir| dir == Path::new("/workspace/shop")
        ));
        assert!(!never_the_users(
            Some(&Exclusion::UnknownDirectory),
            None,
            home,
            |_| false
        ));
        assert!(!never_the_users(
            Some(&not_registered),
            Some(Path::new("/")),
            None,
            |_| false
        ));
    }

    fn plain(name: &'static str, port: u16) -> Facts<'static> {
        Facts {
            own_process: false,
            own_user: true,
            cwd: Some(Path::new("/src/shop")),
            process_name: name,
            port,
            reserved: None,
            tied: false,
            ignored: None,
            started: None,
        }
    }

    #[test]
    fn a_server_on_a_port_held_for_a_unified_origin_gets_no_url() {
        let mut facts = plain("node", 3000);
        facts.reserved = Some("shop");
        facts.tied = true;
        facts.started = Some(Started {
            by_run: true,
            ..Started::default()
        });
        let Judgement::Excluded(exclusion) = judge(&facts) else {
            panic!("a URL here would reach jiyu, not this server");
        };
        assert_eq!(
            exclusion,
            Exclusion::OnReservedPort {
                project: "shop".into()
            }
        );
        let said = exclusion.to_string();
        assert!(said.contains("`shop`"), "{said}");
        assert!(said.contains('→'), "the line carries the way out: {said}");
    }

    #[test]
    fn jiyus_own_listener_on_that_port_is_still_its_own() {
        let mut facts = plain("jiyu", 3000);
        facts.own_process = true;
        facts.reserved = Some("shop");
        assert_eq!(judge(&facts), Judgement::Excluded(Exclusion::OwnProcess));
    }

    #[test]
    fn a_tied_port_is_a_dev_server_whatever_else_is_true() {
        let mut facts = plain("postgres", 5432);
        facts.tied = true;
        facts.own_user = false;
        facts.ignored = Some("port 5432");
        assert_eq!(judge(&facts), Judgement::DevServer);
    }

    #[test]
    fn the_cheap_facts_decide_before_what_started_it_is_read() {
        assert_eq!(judge(&plain("node", 5173)), Judgement::AskWhatStartedIt);
        assert_eq!(
            judge(&plain("postgres", 5432)),
            Judgement::Excluded(Exclusion::KnownService {
                name: "postgres".into()
            })
        );
        let mut started_anyway = plain("redis-server", 6379);
        started_anyway.started = Some(Started {
            by_run: true,
            ..Started::default()
        });
        assert!(matches!(
            judge(&started_anyway),
            Judgement::Excluded(Exclusion::KnownService { .. })
        ));
    }

    #[test]
    fn what_started_it_decides_the_rest() {
        let commands = vec!["node server.js".to_owned()];
        let mut facts = plain("node", 5173);
        facts.started = Some(Started {
            by_run: false,
            registered: None,
            below: false,
            renamed: None,
            commands: &commands,
        });
        assert_eq!(
            judge(&facts),
            Judgement::Excluded(Exclusion::NotRegistered {
                commands: commands.clone()
            })
        );
        facts.started = Some(Started {
            registered: Some("node server.js"),
            commands: &commands,
            ..Started::default()
        });
        assert_eq!(judge(&facts), Judgement::DevServer);
        facts.started = Some(Started {
            renamed: Some("puma 6.4 (tcp://0.0.0.0:3000) [shop]"),
            commands: &commands,
            ..Started::default()
        });
        assert!(matches!(
            judge(&facts),
            Judgement::Excluded(Exclusion::Renamed { .. })
        ));
    }

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// Judges each listening socket as the detector would: the lineage's
    /// first match against the presets says what started it, and whether
    /// that was the listener itself (`below` is false) or an ancestor.
    fn judged(sockets: &[(&'static str, u16, usize, &[Vec<String>])]) -> Vec<(u16, Judgement)> {
        let presets = crate::devcmd::DevCommands::new(&[], &[]);
        sockets
            .iter()
            .map(|&(name, port, listener_step, lineage)| {
                let matched = presets.find_at(lineage);
                let mut facts = plain(name, port);
                facts.started = Some(Started {
                    registered: matched.map(|(_, command)| command),
                    below: matched.is_some_and(|(step, _)| step != listener_step),
                    ..Started::default()
                });
                (port, judge(&facts))
            })
            .collect()
    }

    /// `wrangler dev` 4.156.0 with its defaults, read with `ps` and `lsof`
    /// on the author's Mac (#274). It prints `Ready on
    /// http://localhost:8787`; that port is the one `workerd` was told to
    /// listen on. Wrangler's own Node.js process listens on two ports it
    /// hands to the `workerd` processes on their command lines, and the
    /// second `workerd` was told port 0 for everything it opens.
    #[test]
    fn one_wrangler_dev_gets_one_url_for_the_port_it_prints() {
        let shell = words("/bin/zsh -c ./node_modules/.bin/wrangler dev");
        let wrangler = words("node ./node_modules/.bin/wrangler dev");
        let cli = words(
            "/nix/store/jgyjf44yzvph1ds7hyixlkjj9spzb3w1-nodejs-slim-26.13.0/bin/node --no-warnings \
             /src/hello-worker/node_modules/wrangler/wrangler-dist/cli.js dev",
        );
        let proxy = words(
            "/src/hello-worker/node_modules/@cloudflare/workerd-darwin-arm64/bin/workerd serve --binary \
             --experimental --socket-addr=entry=localhost:8787 \
             --external-addr=loopback=127.0.0.1:54947 --control-fd=3 -",
        );
        let user = words(
            "/src/hello-worker/node_modules/@cloudflare/workerd-darwin-arm64/bin/workerd serve --binary \
             --experimental --socket-addr=entry=127.0.0.1:0 \
             --external-addr=loopback=127.0.0.1:54949 --control-fd=3 - \
             --inspector-addr=127.0.0.1:0 --debug-port=127.0.0.1:0",
        );
        let of_cli = [cli.clone(), wrangler.clone(), shell.clone()];
        let of_proxy = [proxy, cli.clone(), wrangler.clone(), shell.clone()];
        let of_user = [user, cli, wrangler, shell];
        let judged = judged(&[
            ("node", 54947, 0, &of_cli),
            ("node", 54949, 0, &of_cli),
            ("workerd", 8787, 0, &of_proxy),
            ("workerd", 9230, 0, &of_proxy),
            ("workerd", 54952, 0, &of_user),
            ("workerd", 54953, 0, &of_user),
            ("workerd", 54955, 0, &of_user),
        ]);

        let urls: Vec<u16> = judged
            .iter()
            .filter(|(_, judgement)| *judgement == Judgement::DevServer)
            .map(|(port, _)| *port)
            .collect();
        assert_eq!(urls, [8787], "{judged:#?}");
        let internal = Judgement::Excluded(Exclusion::Internal {
            command: "wrangler dev".into(),
        });
        for (port, judgement) in &judged {
            match port {
                8787 => {}
                9230 => assert!(matches!(
                    judgement,
                    Judgement::Excluded(Exclusion::Debugger { .. })
                )),
                _ => assert_eq!(*judgement, internal, "port {port}"),
            }
        }
        let Judgement::Excluded(said) = &internal else {
            unreachable!()
        };
        let said = said.to_string();
        assert!(said.contains("`wrangler dev`") && said.contains('→'), "{said}");
    }

    /// The other dev servers in `playground/node`, read the same way, each
    /// keep the one port they listen on (#274). `next dev` listens in a
    /// child that writes `next-server (v16.3.5)` over its command line, so
    /// the lineage starts at the parent; Nuxt, Vite and Astro listen in the
    /// process the command line names, and their children listen on none.
    #[test]
    fn a_dev_server_listening_below_its_command_on_a_port_it_chose_keeps_its_url() {
        let next = [words(
            "node /src/shop/apps/nextjs/node_modules/.bin/../next/dist/bin/next dev -p 3005",
        )];
        let nuxt = [words(
            "node /src/shop/apps/nuxt/node_modules/.bin/../nuxt/bin/nuxt.mjs dev",
        )];
        let vite = [words(
            "node /src/shop/apps/sveltekit/node_modules/.bin/../vite/bin/vite.js dev",
        )];
        let astro = [words(
            "node /src/shop/apps/astro/node_modules/.bin/../astro/astro.js dev",
        )];
        let judged = judged(&[
            // The listener is `next-server`, which left no command line.
            ("node", 3005, usize::MAX, &next),
            ("node", 3002, 0, &nuxt),
            ("node", 3004, 0, &vite),
            ("node", 4321, 0, &astro),
        ]);
        assert!(
            judged
                .iter()
                .all(|(_, judgement)| *judgement == Judgement::DevServer),
            "{judged:#?}"
        );
    }

    #[test]
    fn only_a_registered_command_below_the_listener_makes_a_picked_port_internal() {
        let mut facts = plain("node", 54952);
        facts.started = Some(Started {
            registered: Some("node server.js"),
            ..Started::default()
        });
        assert_eq!(
            judge(&facts),
            Judgement::DevServer,
            "the command itself listens there"
        );
        facts.started = Some(Started {
            by_run: true,
            below: true,
            ..Started::default()
        });
        assert_eq!(
            judge(&facts),
            Judgement::DevServer,
            "nothing registered started it"
        );
        facts.started = Some(Started {
            registered: Some("pnpm dev"),
            below: true,
            ..Started::default()
        });
        assert_eq!(
            judge(&facts),
            Judgement::Excluded(Exclusion::Internal {
                command: "pnpm dev".into()
            })
        );
        facts.port = *EPHEMERAL_PORTS.start() - 1;
        assert_eq!(
            judge(&facts),
            Judgement::DevServer,
            "a port below the range was chosen"
        );
        facts.port = *EPHEMERAL_PORTS.end();
        assert!(matches!(
            judge(&facts),
            Judgement::Excluded(Exclusion::Internal { .. })
        ));
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    const NAMES: [&str; 4] = ["node", "docker-proxy", "postgres", "redis-server"];

    fn any_name() -> &'static str {
        let index: usize = kani::any();
        kani::assume(index < NAMES.len());
        NAMES[index]
    }

    fn any_option<T>(value: T) -> Option<T> {
        kani::any::<bool>().then_some(value)
    }

    fn any_started() -> Started<'static> {
        Started {
            by_run: kani::any(),
            registered: any_option("vite"),
            below: kani::any(),
            renamed: any_option("puma"),
            commands: &[],
        }
    }

    fn any_facts() -> Facts<'static> {
        Facts {
            own_process: kani::any(),
            own_user: kani::any(),
            cwd: any_option(Path::new("/src/shop")),
            process_name: any_name(),
            port: kani::any(),
            reserved: any_option("shop"),
            tied: kani::any(),
            ignored: any_option("port"),
            started: any_option(any_started()),
        }
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn the_order_is_own_process_then_reserved_then_tied() {
        let facts = any_facts();
        let decided = rule(&facts);

        if facts.own_process {
            assert_eq!(decided, Rule::OwnProcess);
        } else if facts.reserved.is_some() {
            assert_eq!(decided, Rule::OnReservedPort("shop"));
        } else if facts.tied {
            assert_eq!(decided, Rule::DevServer);
        }
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn the_cheap_facts_are_not_overruled_by_what_started_it() {
        let mut facts = any_facts();
        facts.started = None;
        let unread = rule(&facts);
        facts.started = any_option(any_started());
        let read = rule(&facts);

        match unread {
            Rule::AskWhatStartedIt => {
                assert_eq!(facts.started.is_none(), read == Rule::AskWhatStartedIt);
            }
            _ => {
                assert_eq!(std::mem::discriminant(&read), std::mem::discriminant(&unread));
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn what_started_it_decides_the_rest() {
        let mut facts = any_facts();
        facts.started = None;
        kani::assume(rule(&facts) == Rule::AskWhatStartedIt);
        let started = any_started();
        facts.started = Some(started.clone());
        let decided = rule(&facts);

        let internal = started.registered.is_some() && started.below && EPHEMERAL_PORTS.contains(&facts.port);
        if internal {
            assert_eq!(decided, Rule::Internal("vite"));
        } else if started.by_run || started.registered.is_some() {
            assert_eq!(decided, Rule::DevServer);
        } else if started.renamed.is_some() {
            assert_eq!(decided, Rule::Renamed("puma"));
        } else {
            assert_eq!(decided, Rule::NotRegistered(&[]));
        }
    }

    #[kani::proof]
    #[kani::unwind(14)]
    fn an_internal_port_is_one_the_os_picked_below_a_registered_command() {
        let facts = any_facts();
        if let Rule::Internal(command) = rule(&facts) {
            let started = facts.started.unwrap();
            assert_eq!(started.registered, Some(command));
            assert!(started.below);
            assert!(EPHEMERAL_PORTS.contains(&facts.port));
        }
    }
}
