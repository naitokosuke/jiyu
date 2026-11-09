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
                write!(f, "not started by a registered command")?;
                if let Some(ran) = commands.first() {
                    write!(f, " (ran: {ran}")?;
                    if let Some(under) = commands.get(1) {
                        write!(f, ", under: {under}")?;
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Exclusion::Renamed { title } => write!(
                f,
                "does not say what it ran; it renamed itself \"{title}\" \
                 → start it with `jiyu run`, or tie the port with `jiyu register`"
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Started<'a> {
    pub by_run: bool,
    pub registered: Option<&'a str>,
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
/// then does what started the process count: a `jiyu run` or a registered
/// command makes a dev server, a process that renamed itself says so, and
/// the rest are not registered.
pub fn judge(facts: &Facts<'_>) -> Judgement {
    if facts.own_process {
        return Judgement::Excluded(Exclusion::OwnProcess);
    }
    // Before the tie, because a tie cannot be honoured here: the name it
    // asks for would route to the port jiyu itself answers on.
    if let Some(project) = facts.reserved {
        return Judgement::Excluded(Exclusion::OnReservedPort {
            project: project.to_owned(),
        });
    }
    if facts.tied {
        return Judgement::DevServer;
    }
    if let Some(exclusion) = cheap_exclusion(facts) {
        return Judgement::Excluded(exclusion);
    }
    let Some(started) = &facts.started else {
        return Judgement::AskWhatStartedIt;
    };
    if started.by_run || started.registered.is_some() {
        return Judgement::DevServer;
    }
    if let Some(title) = started.renamed {
        return Judgement::Excluded(Exclusion::Renamed {
            title: title.to_owned(),
        });
    }
    Judgement::Excluded(Exclusion::NotRegistered {
        commands: started.commands.to_vec(),
    })
}

fn cheap_exclusion(facts: &Facts<'_>) -> Option<Exclusion> {
    if !facts.own_user {
        return Some(Exclusion::OtherUser);
    }
    if facts.cwd.is_none() {
        return Some(Exclusion::UnknownDirectory);
    }
    if DOCKER_PROCESSES.contains(&facts.process_name) {
        return Some(Exclusion::Docker);
    }
    if KNOWN_SERVICES.contains(&facts.process_name) {
        return Some(Exclusion::KnownService {
            name: facts.process_name.to_owned(),
        });
    }
    if let Some((_, name)) = KNOWN_SERVICE_PORTS.iter().find(|(port, _)| *port == facts.port) {
        return Some(Exclusion::KnownService {
            name: (*name).to_owned(),
        });
    }
    if let Some((_, name)) = DEBUGGER_PORTS.iter().find(|(port, _)| *port == facts.port) {
        return Some(Exclusion::Debugger {
            name: (*name).to_owned(),
        });
    }
    if let Some(rule) = facts.ignored {
        return Some(Exclusion::Ignored {
            rule: rule.to_owned(),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
