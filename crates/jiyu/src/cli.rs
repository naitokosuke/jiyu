//! Output of `jiyu ls` and the choice made by `jiyu url`.

use std::fmt::Write;
use std::path::Path;

use jiyu_api::{Place, RunningServer, Servers};
use jiyu_core::server::Placement;

/// Text of `jiyu ls`. URLs come first on each line so terminals can make
/// them clickable and they can be selected and copied as they are.
pub fn ls(servers: &Servers, all: bool) -> String {
    ls_numbered(servers, all, None)
}

fn ls_numbered(servers: &Servers, all: bool, mut picks: Option<&mut Picks>) -> String {
    let mut out = String::new();
    // Problems first, with the command that fixes each (requirements: 状態の確かめ方).
    // What the user turned down is their choice and is not repeated here.
    let problems: Vec<_> = servers.health.iter().filter(|h| !h.ok && !h.declined).collect();
    for problem in &problems {
        let cause = problem.cause.as_deref().unwrap_or("not working");
        let _ = write!(out, "! {}: {cause}", problem.item);
        if let Some(fix) = &problem.fix {
            let _ = write!(out, "  → run `{fix}`");
        }
        out.push('\n');
    }
    if !problems.is_empty() {
        out.push('\n');
    }
    if let Some(why) = no_urls(servers) {
        // In place of the list, not above it: the point is that there is
        // nothing to list, and a URL printed here would not work (#106).
        let _ = writeln!(out, "{why}");
    } else {
        if servers.running.is_empty() {
            out.push_str("No dev servers are running.\n");
        }
        for server in &servers.running {
            if let Some(picks) = picks.as_deref_mut() {
                let _ = write!(out, "[{}] ", picks.number(&server.url));
            }
            let _ = write!(
                out,
                "{}  {}  port {}  pid {}",
                server.url,
                describe(&server.place),
                server.port,
                server.pid
            );
            if let Some(more) = more_processes(server) {
                let _ = write!(out, "  {more}");
            }
            if let Some(other) = &server.collides_with {
                let _ = write!(out, "  ({} is taken)", first_label(other));
            }
            if let Some(now) = &server.branch_now {
                let _ = write!(out, "  {}", branch_now(now));
            }
            // The URL is listed and yet does not work, so the list has to
            // say so; the change to make is several lines, and belongs in
            // the report rather than in a listing (requirements: フレームワーク互換).
            if let Some(check) = &server.rejected {
                let _ = write!(
                    out,
                    "  ! {} turned this name away  → run `jiyu doctor`",
                    check.framework
                );
            }
            // The pages may well work while every WebSocket is dead, which
            // is a thing nobody notices from the outside, so the listing
            // says it even though the framework has no name here (#129).
            if let Some(refused) = server.refused_upgrade {
                let _ = write!(
                    out,
                    "  ! WebSocket refused ({})  → run `jiyu doctor`",
                    refused.status
                );
            }
            out.push('\n');
        }
    }
    if !all {
        return out;
    }

    if !servers.stopped.is_empty() {
        out.push_str("\nStopped:\n");
        for name in &servers.stopped {
            let _ = writeln!(out, "{}  {}", name.url, describe(&name.place));
        }
    }
    if !servers.excluded.is_empty() {
        out.push_str("\nNot assigned:\n");
        for server in &servers.excluded {
            let _ = writeln!(
                out,
                "port {}  pid {}  {}  {}",
                server.port, server.pid, server.process_name, server.reason
            );
        }
    }
    out
}

/// What jiyu says in place of a URL while it does not have ports 80 and
/// 443, and `None` while it does (ADR 0006).
///
/// The URL jiyu promises carries no port number, and on the fallback ports
/// nothing carries such a URL to the proxy, so every URL it could hand out
/// now would resolve to nothing. It says that instead, once, rather than
/// filling a list with names and letting the user find out one at a time
/// (requirements: 既知の制約とリスク).
///
/// A user who turned the standard ports down in `jiyu init` is told as
/// well: the degradation table keeps that choice out of the problems at
/// the top of `jiyu ls`, but the consequence for their URLs is the same.
pub fn no_urls(servers: &Servers) -> Option<&'static str> {
    let missing = servers.health.iter().any(|h| h.item == "standard ports" && !h.ok);
    missing.then_some(
        "jiyu has no URL to give while it does not have ports 80 and 443: a URL without a port \
         number would reach nothing. The names it has already given are kept. `jiyu doctor` says \
         what has the ports.",
    )
}

/// URLs numbered for choosing in `jiyu watch`. A URL keeps its number for
/// the whole session, so a number the user read stays valid as servers come
/// and go.
#[derive(Debug, Default)]
pub struct Picks {
    urls: Vec<String>,
}

impl Picks {
    /// The number of `url`, giving it the next one if it has none.
    pub fn number(&mut self, url: &str) -> usize {
        if let Some(i) = self.urls.iter().position(|u| u == url) {
            i + 1
        } else {
            self.urls.push(url.to_owned());
            self.urls.len()
        }
    }

    pub fn get(&self, number: usize) -> Option<&str> {
        number
            .checked_sub(1)
            .and_then(|i| self.urls.get(i))
            .map(String::as_str)
    }
}

/// `jiyu ls` with each running URL numbered for choosing.
pub fn watch_list(servers: &Servers, picks: &mut Picks) -> String {
    ls_numbered(servers, false, Some(picks))
}

pub const WATCH_HELP: &str = "Type a number to copy that URL, o<number> to open it, l to list again.";

/// What the user typed in `jiyu watch`.
#[derive(Debug, PartialEq, Eq)]
pub enum WatchCommand {
    Copy(usize),
    Open(usize),
    List,
    Help,
}

pub fn watch_command(line: &str) -> Option<WatchCommand> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if line == "l" {
        return Some(WatchCommand::List);
    }
    if let Some(number) = line.strip_prefix('o') {
        return Some(match number.trim().parse() {
            Ok(n) => WatchCommand::Open(n),
            Err(_) => WatchCommand::Help,
        });
    }
    Some(match line.parse() {
        Ok(n) => WatchCommand::Copy(n),
        Err(_) => WatchCommand::Help,
    })
}

/// One line of `jiyu watch` for an event, with the URL's number when it
/// can be chosen.
pub fn watch_event_line(event: &jiyu_api::Event, picks: &mut Picks) -> String {
    match event {
        jiyu_api::Event::Assigned { url, .. } => format!("[{}] {}", picks.number(url), event_line(event)),
        _ => event_line(event),
    }
}

/// One line of `jiyu watch` for an event.
pub fn event_line(event: &jiyu_api::Event) -> String {
    use jiyu_api::Event;
    match event {
        Event::Assigned { url, first: true } => format!("+ {url}  (new)"),
        Event::Assigned { url, first: false } => format!("+ {url}"),
        Event::Stopped { url } => format!("- {url}  (stopped)"),
        Event::Reclaimed { url } => format!("x {url}  (removed: its worktree, branch, or directory is gone)"),
        Event::Problem { item, cause } => format!("! {item}: {cause}"),
        Event::Recovered { item } => format!("✓ {item} works again"),
    }
}

/// How many processes besides the one in the pid column hold this server's
/// port, when there are any.
///
/// One dev server is one line, whatever it forked: the pid is the process
/// that has held the port longest, and this says the others are there, so
/// that a reader who finds two processes under that port in `ps` knows the
/// line is not hiding a second server (#130). `--json` carries every pid.
fn more_processes(server: &RunningServer) -> Option<String> {
    match server.pids.len().saturating_sub(1) {
        0 => None,
        1 => Some("(+1 more process)".to_owned()),
        more => Some(format!("(+{more} more processes)")),
    }
}

/// The first label of a URL's host, which is the whole of what tells a
/// suffixed name from the plain one it was built from.
///
/// The list says `(api is taken)` rather than the URL that has it: the rest
/// of that URL is the same as this line's own, which is a few characters to
/// the left, and the line is read at a glance (#163).
fn first_label(url: &str) -> &str {
    let host = url.split_once("://").map_or(url, |(_, host)| host);
    host.split('.').next().unwrap_or(host)
}

/// What the worktree is on now, when the URL was named for another branch.
///
/// The line already says which branch the URL stands for, so this says only
/// what has changed, in the parenthetical the line uses for anything else
/// that is true of the URL but not part of its name.
fn branch_now(now: &jiyu_api::BranchNow) -> String {
    match now {
        jiyu_api::BranchNow::Branch { name } => format!("(now on {name})"),
        jiyu_api::BranchNow::Detached => "(now detached)".to_owned(),
    }
}

/// `repo  branch`, or the directory outside Git.
fn describe(place: &Place) -> String {
    match (&place.worktree, &place.branch) {
        (Some(_), branch) => {
            let repo = place.repo.as_deref().unwrap_or("-");
            let branch = branch.as_deref().unwrap_or("(detached)");
            format!("{repo}  {branch}")
        }
        (None, _) => place.dir.clone(),
    }
}

/// What `jiyu url` prints for a shell in `here`.
#[derive(Debug, PartialEq, Eq)]
pub enum UrlChoice {
    Urls(Vec<String>),
    /// Nothing runs here; these are the names kept for this place.
    StoppedOnly(Vec<String>),
    /// Several servers run here and none matches the working directory.
    Ambiguous(Vec<String>),
    Nothing,
}

/// Picks the URLs for the worktree (or plain directory) of `here`.
///
/// Without `all`, the server whose working directory is `here.dir` wins.
/// Failing that, the server at the worktree root; failing that, the only
/// server.
pub fn url(servers: &Servers, here: &Placement, all: bool) -> UrlChoice {
    let belongs = |place: &Place| match &here.worktree {
        Some(worktree) => place.worktree.as_deref() == Some(path_str(worktree).as_str()),
        None => place.dir == path_str(&here.dir),
    };
    let running: Vec<&RunningServer> = servers.running.iter().filter(|s| belongs(&s.place)).collect();

    if running.is_empty() {
        let stopped: Vec<String> = servers
            .stopped
            .iter()
            .filter(|n| belongs(&n.place))
            .map(|n| n.url.clone())
            .collect();
        return if stopped.is_empty() {
            UrlChoice::Nothing
        } else {
            UrlChoice::StoppedOnly(stopped)
        };
    }
    if all {
        return UrlChoice::Urls(running.iter().map(|s| s.url.clone()).collect());
    }

    let here_dir = path_str(&here.dir);
    let root = here.worktree.as_deref().map(path_str);
    let pick = running
        .iter()
        .find(|s| s.place.dir == here_dir)
        .or_else(|| running.iter().find(|s| Some(&s.place.dir) == root.as_ref()))
        .or_else(|| (running.len() == 1).then(|| &running[0]));
    match pick {
        Some(server) => UrlChoice::Urls(vec![server.url.clone()]),
        None => UrlChoice::Ambiguous(running.iter().map(|s| s.url.clone()).collect()),
    }
}

fn path_str(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_api::{ExcludedServer, StoppedName};
    use jiyu_core::name::Origin;

    use super::*;

    fn place(dir: &str) -> Place {
        Place {
            worktree: Some("/src/shop".into()),
            repo: Some("shop".into()),
            branch: Some("main".into()),
            dir: dir.into(),
        }
    }

    fn running(url: &str, dir: &str) -> RunningServer {
        RunningServer {
            url: url.into(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            place: place(dir),
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".into(),
        }
    }

    fn here(dir: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from(dir),
            origin: Origin::Plain { dir: String::new() },
        }
    }

    fn monorepo() -> Servers {
        Servers {
            running: vec![
                running("https://main.shop.localhost", "/src/shop"),
                running("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        }
    }

    #[test]
    fn url_prefers_the_server_in_the_working_directory() {
        let urls = url(&monorepo(), &here("/src/shop/apps/api"), false);
        assert_eq!(
            urls,
            UrlChoice::Urls(vec!["https://api.main.shop.localhost".into()])
        );
    }

    #[test]
    fn url_falls_back_to_the_worktree_root() {
        let urls = url(&monorepo(), &here("/src/shop/docs"), false);
        assert_eq!(urls, UrlChoice::Urls(vec!["https://main.shop.localhost".into()]));
    }

    #[test]
    fn url_all_lists_every_server_in_the_worktree() {
        let UrlChoice::Urls(urls) = url(&monorepo(), &here("/src/shop"), true) else {
            panic!()
        };
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn url_without_a_root_server_is_ambiguous() {
        let servers = Servers {
            running: vec![
                running("https://web.main.shop.localhost", "/src/shop/apps/web"),
                running("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        };
        assert!(matches!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::Ambiguous(_)
        ));
    }

    #[test]
    fn url_reports_stopped_names_when_nothing_runs() {
        let servers = Servers {
            stopped: vec![StoppedName {
                url: "https://main.shop.localhost".into(),
                place: place("/src/shop"),
                last_used: 1,
            }],
            ..Servers::default()
        };
        assert_eq!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::StoppedOnly(vec!["https://main.shop.localhost".into()])
        );
        assert_eq!(
            url(&Servers::default(), &here("/src/shop"), false),
            UrlChoice::Nothing
        );
    }

    #[test]
    fn ls_starts_with_problems_but_not_declined_items() {
        let health = |item: &str, declined: bool| jiyu_api::HealthStatus {
            item: item.into(),
            ok: false,
            cause: Some(format!("{item} is broken")),
            fix: (!declined).then(|| "jiyu trust".to_owned()),
            declined,
            lost: false,
        };
        let servers = Servers {
            health: vec![health("trust", false), health("start at login", true)],
            ..monorepo()
        };
        let out = ls(&servers, false);
        assert!(out.starts_with("! trust: trust is broken  → run `jiyu trust`\n\nhttps://"));
        assert!(!out.contains("start at login"));
    }

    /// Names that resolve to nothing are worse than no list at all, so the
    /// list says why there is none (#106).
    #[test]
    fn ls_says_jiyu_has_no_url_to_give_while_the_standard_ports_are_missing() {
        let ports = |declined: bool| jiyu_api::HealthStatus {
            item: "standard ports".into(),
            ok: false,
            cause: Some("launchd did not hand over ports 80 and 443".into()),
            fix: (!declined).then(|| "jiyu doctor --fix".to_owned()),
            declined,
            lost: false,
        };
        let out = ls(
            &Servers {
                health: vec![ports(false)],
                ..monorepo()
            },
            false,
        );
        assert!(!out.contains("https://"), "{out}");
        assert!(out.contains("ports 80 and 443"), "{out}");
        assert!(out.contains("The names it has already given are kept"), "{out}");
        assert!(!out.contains("No dev servers are running"), "{out}");

        // Turning the ports down in `jiyu init` keeps the item out of the
        // problems at the top, but the URLs are gone all the same.
        let declined = ls(
            &Servers {
                health: vec![ports(true)],
                ..monorepo()
            },
            false,
        );
        assert!(!declined.contains("https://"), "{declined}");
        assert!(declined.contains("ports 80 and 443"), "{declined}");

        // Nothing changes while the ports are there.
        assert!(ls(&monorepo(), false).contains("https://"));
    }

    #[test]
    fn watch_lines_say_what_happened() {
        use jiyu_api::Event;
        let url = || "https://main.shop.localhost".to_owned();
        assert_eq!(
            event_line(&Event::Assigned {
                url: url(),
                first: true
            }),
            "+ https://main.shop.localhost  (new)"
        );
        assert_eq!(
            event_line(&Event::Stopped { url: url() }),
            "- https://main.shop.localhost  (stopped)"
        );
        assert_eq!(
            event_line(&Event::Problem {
                item: "trust".into(),
                cause: "untrusted".into()
            }),
            "! trust: untrusted"
        );
    }

    #[test]
    fn ls_puts_urls_first_and_shows_more_with_all() {
        let mut servers = monorepo();
        servers.excluded.push(ExcludedServer {
            pid: 9,
            port: 5432,
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
        });

        let short = ls(&servers, false);
        assert!(short.starts_with("https://main.shop.localhost  shop  main  port 5173"));
        assert!(!short.contains("postgres"));
        assert!(ls(&servers, true).contains("Not assigned:\nport 5432  pid 9  postgres"));
    }

    /// A numbered suffix is something that is true of the URL now — another
    /// name here has the plain one — and not something that happened to it.
    /// The line used to read `(renamed from https://api.main.shop.localhost)`
    /// on a URL that had never been anything else (#163).
    #[test]
    fn ls_says_which_name_a_suffixed_url_could_not_have() {
        let mut servers = monorepo();
        servers.running[1].url = "https://api-2.main.shop.localhost".into();
        servers.running[1].collides_with = Some("https://api.main.shop.localhost".into());

        let out = ls(&servers, false);
        assert!(out.contains("https://api-2.main.shop.localhost"), "{out}");
        assert!(out.contains("(api is taken)"), "{out}");
        assert!(!out.contains("renamed"), "{out}");
        // Only the first label differs, and the rest of the name is on the
        // same line already.
        assert!(
            !out.contains("(https://api.main.shop.localhost is taken)"),
            "{out}"
        );
        // The plain name is the ordinary case and says nothing extra.
        assert!(!ls(&monorepo(), false).contains("is taken"));
    }

    /// One dev server is one line even when it holds its port with several
    /// processes, and the line says how many there are, so that the pid is
    /// not read as the only process under that port (#130).
    #[test]
    fn ls_says_when_several_processes_hold_one_port() {
        let mut servers = monorepo();
        servers.running[0].pids = vec![8519, 8623];
        servers.running[0].pid = 8519;
        servers.running[1].pids = vec![1, 2, 3];

        let out = ls(&servers, false);
        assert!(out.contains("port 5173  pid 8519  (+1 more process)\n"), "{out}");
        assert!(out.contains("(+2 more processes)\n"), "{out}");
        // One process is the ordinary case and says nothing extra.
        assert!(!ls(&monorepo(), false).contains("more process"));
    }

    /// A URL that is listed and does not work has to say so where it is
    /// listed; the change to make is several lines and lives in `jiyu
    /// doctor` (requirements: フレームワーク互換).
    #[test]
    fn ls_says_when_the_dev_server_turned_the_name_away() {
        let mut servers = monorepo();
        servers.running[0].rejected = Some(jiyu_api::HostCheck {
            framework: "Vite".into(),
            file: "vite.config.ts (or .js, .mjs)".into(),
            diff: "+    allowedHosts: [..., '.localhost'],".into(),
        });
        let out = ls(&servers, false);
        assert!(
            out.contains("! Vite turned this name away  → run `jiyu doctor`"),
            "{out}"
        );
        assert!(
            !out.contains("allowedHosts"),
            "the diff belongs in the report: {out}"
        );
    }

    /// Here the URL works and every WebSocket under it does not, which is
    /// a thing nobody notices from outside, so the listing says it even
    /// though there is no framework to name (#129).
    #[test]
    fn ls_says_when_the_dev_server_refused_a_websocket() {
        let mut servers = monorepo();
        servers.running[0].refused_upgrade = Some(jiyu_api::UpgradeRefused { status: 404 });
        let out = ls(&servers, false);
        assert!(
            out.contains("! WebSocket refused (404)  → run `jiyu doctor`"),
            "{out}"
        );
    }

    /// The URL keeps the branch it was named for, so the line has to say
    /// when the worktree has moved on (requirements: URL の割り当て).
    #[test]
    fn ls_says_when_the_worktree_is_on_another_branch() {
        let mut servers = monorepo();
        servers.running[0].branch_now = Some(jiyu_api::BranchNow::Branch {
            name: "fix/cart".into(),
        });
        servers.running[1].branch_now = Some(jiyu_api::BranchNow::Detached);

        let out = ls(&servers, false);
        assert!(
            out.contains("shop  main  port 5173  pid 1  (now on fix/cart)\n"),
            "{out}"
        );
        assert!(out.contains("(now detached)\n"), "{out}");
    }

    #[test]
    fn a_url_keeps_its_number_for_the_session() {
        let mut picks = Picks::default();
        assert_eq!(picks.number("https://a.localhost"), 1);
        assert_eq!(picks.number("https://b.localhost"), 2);
        assert_eq!(picks.number("https://a.localhost"), 1);
        assert_eq!(picks.get(2), Some("https://b.localhost"));
        assert_eq!(picks.get(0), None);
        assert_eq!(picks.get(3), None);
    }

    #[test]
    fn reads_watch_commands() {
        assert_eq!(watch_command("2"), Some(WatchCommand::Copy(2)));
        assert_eq!(watch_command("o2"), Some(WatchCommand::Open(2)));
        assert_eq!(watch_command(" o 2 "), Some(WatchCommand::Open(2)));
        assert_eq!(watch_command("l"), Some(WatchCommand::List));
        assert_eq!(watch_command("x"), Some(WatchCommand::Help));
        assert_eq!(watch_command(""), None);
    }
}
