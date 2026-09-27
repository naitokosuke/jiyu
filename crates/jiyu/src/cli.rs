//! Output of `jiyu ls` and the choice made by `jiyu url`.

use std::fmt::Write;
use std::path::Path;

use jiyu_api::{Place, RunningServer, Servers};
use jiyu_core::health::{Item, Reach};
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
    let blocked = unreachable(servers);
    if let Some(blocked) = &blocked {
        let said = if blocked.at_the_head {
            &blocked.consequence
        } else {
            &blocked.with_cause
        };
        let _ = writeln!(out, "{said}");
    }
    // Nothing reaches these URLs, so there is nothing to list and the line
    // above stands in place of the list (#106). Where some client still
    // reaches them the list follows that line instead: the names are real
    // in Chrome, Firefox and Edge, and a user who reads only the head
    // cannot tell which of the two they are in (#193).
    if blocked.as_ref().is_none_or(|b| b.reach != Reach::Nobody) {
        if blocked.is_some() {
            out.push('\n');
        }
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

/// A degradation that has taken the URLs' reach away, and what to say
/// about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreachable {
    /// Who still reaches the URLs jiyu has handed out.
    pub reach: Reach,
    /// What has become of the URLs, for a caller that has already put the
    /// failing row on the screen.
    pub consequence: String,
    /// The same with that row's own words after it, for a caller that has
    /// not: `jiyu url` and `jiyu open` print one line and nothing else, so
    /// an agent reading it has no head line to look up at.
    pub with_cause: String,
    /// Whether the row is among the problems at the head of `jiyu ls`
    /// already. A row the user turned down in `jiyu init` is not: that
    /// choice is kept out of the problems there, and the consequence for
    /// their URLs is not.
    pub at_the_head: bool,
}

/// What stands between the URLs jiyu has handed out and the clients that
/// would use them, and `None` while every client reaches every URL.
///
/// The question is asked of the degradation table, and each row answers
/// for itself ([`Item::reach_when_broken`]). It used to be asked of a list
/// of item names kept here, holding one name; `name resolution` joined the
/// table two days before the list was found to be a list, and until then
/// `jiyu ls` printed every URL of a machine that resolved none of them and
/// `jiyu url` handed an agent one and exited 0 (#193).
///
/// A user who turned the standard ports down in `jiyu init` is told as
/// well: the degradation table keeps that choice out of the problems at
/// the top of `jiyu ls`, but the consequence for their URLs is the same.
pub fn unreachable(servers: &Servers) -> Option<Unreachable> {
    // The worst of the failing rows, because one thing is said and it has
    // to be true of all of them.
    let (reach, row) = servers
        .health
        .iter()
        .filter(|h| !h.ok)
        .filter_map(|h| Item::from_name(&h.item).map(|item| (item.reach_when_broken(), h)))
        .max_by_key(|(reach, _)| *reach)?;
    let cause = row.cause.as_deref().unwrap_or("not working");
    let item = &row.item;
    let consequence = match reach {
        // Trust is the example 「一つの機能の縮退がほかの機能の稼働を妨げな
        // い」 names: the URL reaches the dev server, and the browser warns
        // about what answers on it.
        Reach::Everyone => return None,
        // Not a suppression. On such a machine the ADR's degradation is to
        // those three browsers, so a list of URLs that work in them is
        // worth more than no list — as long as it says who they work for
        // (ADR 0003).
        Reach::OwnResolverBrowsers => format!(
            "Only Chrome, Firefox, and Edge reach these URLs while {item} is not working: they \
             resolve the names themselves, and nothing else here does. `jiyu doctor` says what \
             would make them resolve again."
        ),
        // Said once, rather than filling a list with names and letting the
        // user find out one at a time (requirements: 既知の制約とリスク).
        Reach::Nobody => format!(
            "jiyu has no URL to give while {item} is not working: every URL it could hand out \
             now would reach nothing. The names it has already given are kept. `jiyu doctor` \
             says what is wrong."
        ),
    };
    Some(Unreachable {
        reach,
        with_cause: format!("{consequence}\n{item}: {cause}"),
        consequence,
        at_the_head: !row.declined,
    })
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
///
/// The names kept for a stopped dev server are picked the same way, by the
/// same [`nearest`]. They were picked by the worktree alone, so `jiyu url`
/// in `apps/api` of a monorepo whose servers are all stopped answered with
/// all seven packages' URLs and left an agent no way to tell which was its
/// own — while the same command one dev server later answers with one
/// (#192, requirements: jiyu url).
pub fn url(servers: &Servers, here: &Placement, all: bool) -> UrlChoice {
    let belongs = |place: &Place| match &here.worktree {
        Some(worktree) => place.worktree.as_deref() == Some(path_str(worktree).as_str()),
        None => place.dir == path_str(&here.dir),
    };
    let running: Vec<&RunningServer> = servers.running.iter().filter(|s| belongs(&s.place)).collect();

    if running.is_empty() {
        let stopped: Vec<&jiyu_api::StoppedName> =
            servers.stopped.iter().filter(|n| belongs(&n.place)).collect();
        if stopped.is_empty() {
            return UrlChoice::Nothing;
        }
        return UrlChoice::StoppedOnly(match nearest(&stopped, here, |n| &n.place) {
            Some(name) if !all => vec![name.url.clone()],
            // Nothing here is this directory's own, so all of them are said,
            // as the running branch says all of an ambiguous worktree's.
            _ => stopped.iter().map(|n| n.url.clone()).collect(),
        });
    }
    if all {
        return UrlChoice::Urls(running.iter().map(|s| s.url.clone()).collect());
    }
    match nearest(&running, here, |s| &s.place) {
        Some(server) => UrlChoice::Urls(vec![server.url.clone()]),
        None => UrlChoice::Ambiguous(running.iter().map(|s| s.url.clone()).collect()),
    }
}

/// The one of `items` that belongs to where the user is standing: the one
/// placed in the working directory, failing that the one at the worktree
/// root, failing that the only one there is.
fn nearest<'a, T>(items: &[&'a T], here: &Placement, place: impl Fn(&T) -> &Place) -> Option<&'a T> {
    let here_dir = path_str(&here.dir);
    let root = here.worktree.as_deref().map(path_str);
    items
        .iter()
        .find(|item| place(item).dir == here_dir)
        .or_else(|| items.iter().find(|item| Some(&place(item).dir) == root.as_ref()))
        .or_else(|| (items.len() == 1).then(|| &items[0]))
        .copied()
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
            device: None,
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

    fn stopped(url: &str, dir: &str) -> StoppedName {
        StoppedName {
            url: url.into(),
            place: place(dir),
            last_used: 1,
        }
    }

    /// The monorepo of the test above with every dev server stopped, which
    /// is the shape of a worktree the user was in yesterday.
    fn monorepo_stopped() -> Servers {
        Servers {
            stopped: vec![
                stopped("https://main.shop.localhost", "/src/shop"),
                stopped("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        }
    }

    /// An agent in `apps/api` used to be handed every package's stopped URL
    /// and no way to tell which was its own, while the same command one dev
    /// server later answered with one (#192).
    #[test]
    fn url_prefers_the_stopped_name_of_the_working_directory() {
        assert_eq!(
            url(&monorepo_stopped(), &here("/src/shop/apps/api"), false),
            UrlChoice::StoppedOnly(vec!["https://api.main.shop.localhost".into()])
        );
        // The same steps as the running branch: the worktree root for a
        // directory that has no name of its own…
        assert_eq!(
            url(&monorepo_stopped(), &here("/src/shop/docs"), false),
            UrlChoice::StoppedOnly(vec!["https://main.shop.localhost".into()])
        );
        // …and all of them for `--all`.
        let UrlChoice::StoppedOnly(all) = url(&monorepo_stopped(), &here("/src/shop"), true) else {
            panic!("the names of the worktree")
        };
        assert_eq!(all.len(), 2);
    }

    /// Nothing to prefer is still worth saying in full: the user asked what
    /// this worktree keeps, and these are the names it keeps.
    #[test]
    fn url_names_every_stopped_url_when_none_is_this_directorys() {
        let servers = Servers {
            stopped: vec![
                stopped("https://web.main.shop.localhost", "/src/shop/apps/web"),
                stopped("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        };
        let UrlChoice::StoppedOnly(urls) = url(&servers, &here("/src/shop"), false) else {
            panic!("the names of the worktree")
        };
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn url_reports_stopped_names_when_nothing_runs() {
        let servers = Servers {
            stopped: vec![stopped("https://main.shop.localhost", "/src/shop")],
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

    /// One failing row of the degradation table, as the control API sends
    /// it. The causes are the ones the daemon writes
    /// (`daemon::serve_http`, `daemon::health::resolution_check`), so that
    /// what the tests below read is what a user reads.
    fn broken(item: Item, declined: bool) -> jiyu_api::HealthStatus {
        let cause = match item {
            Item::StandardPorts => "launchd did not hand over ports 80 and 443, so jiyu can give out no URLs",
            Item::NameResolution => {
                "*.localhost does not resolve to loopback; Safari, curl, and SSR reach no URL of \
                 jiyu's"
            }
            _ => "not working",
        };
        jiyu_api::HealthStatus {
            item: item.name().to_owned(),
            ok: false,
            cause: Some(cause.to_owned()),
            fix: (!declined).then(|| item.fix().to_owned()),
            declined,
            lost: false,
        }
    }

    /// Names that resolve to nothing are worse than no list at all, so the
    /// list says why there is none (#106).
    #[test]
    fn ls_says_jiyu_has_no_url_to_give_while_the_standard_ports_are_missing() {
        let out = ls(
            &Servers {
                health: vec![broken(Item::StandardPorts, false)],
                ..monorepo()
            },
            false,
        );
        assert!(!out.contains("https://"), "{out}");
        assert!(out.contains("ports 80 and 443"), "{out}");
        assert!(out.contains("The names it has already given are kept"), "{out}");
        assert!(!out.contains("No dev servers are running"), "{out}");

        // Turning the ports down in `jiyu init` keeps the item out of the
        // problems at the top, but the URLs are gone all the same — and
        // the cause comes with the consequence, because nothing above it
        // carries the cause on this screen.
        let declined = ls(
            &Servers {
                health: vec![broken(Item::StandardPorts, true)],
                ..monorepo()
            },
            false,
        );
        assert!(!declined.contains("https://"), "{declined}");
        assert!(declined.contains("ports 80 and 443"), "{declined}");

        // Nothing changes while the ports are there.
        assert!(ls(&monorepo(), false).contains("https://"));
    }

    /// `jiyu ls` used to print every URL of a machine that resolved none
    /// of them, because the one row it asked about was the ports (#193).
    ///
    /// The list stays, because Chrome, Firefox and Edge resolve these
    /// names themselves and the URLs are real there (ADR 0003) — but it
    /// no longer reads like the list on a healthy machine.
    #[test]
    fn ls_says_who_reaches_the_urls_while_the_names_do_not_resolve() {
        let out = ls(
            &Servers {
                health: vec![broken(Item::NameResolution, false)],
                ..monorepo()
            },
            false,
        );
        assert!(
            out.contains("https://"),
            "the URLs are still worth listing: {out}"
        );
        assert!(
            out.contains("Only Chrome, Firefox, and Edge reach these URLs"),
            "{out}"
        );
        // The row is at the head already, so the consequence does not say
        // the cause over again: the clients that get nothing are named
        // once on this screen.
        assert_eq!(out.matches("Safari, curl, and SSR").count(), 1, "{out}");
    }

    /// Which degradations take the URLs away and which leave them,
    /// answered for every row there is: the bug was a row whose failure
    /// cost the URLs their reach and which nothing asked about, so the
    /// test walks the table rather than naming the rows it expects (#193).
    ///
    /// It drives the failure from the table and not from the machine. This
    /// Mac resolves `*.localhost` natively and could only be made to stop
    /// by writing `/etc/resolver`, and the CI's Linux answers differently
    /// again, which is how #162 broke there.
    #[test]
    fn every_row_that_costs_the_urls_their_reach_stops_jiyu_handing_one_out() {
        assert_eq!(unreachable(&monorepo()), None, "a healthy table hands out URLs");
        for item in Item::ALL {
            let servers = Servers {
                health: vec![broken(item, false)],
                ..monorepo()
            };
            let blocked = unreachable(&servers);
            match item.reach_when_broken() {
                // `jiyu url` prints the URL and exits 0, which is what
                // 「一つの機能の縮退がほかの機能の稼働を妨げない」 asks.
                Reach::Everyone => assert_eq!(blocked, None, "{}", item.name()),
                // `jiyu url` prints this and fails instead: what reads it
                // is an agent, and an agent is none of the three browsers.
                reach => {
                    let blocked = blocked.unwrap_or_else(|| {
                        panic!(
                            "{} failing means no URL of jiyu's reaches what reads `jiyu url`, so \
                             it must not print one and exit 0 (#193)",
                            item.name(),
                        )
                    });
                    assert_eq!(blocked.reach, reach);
                    assert!(blocked.with_cause.contains(item.name()), "{blocked:?}");
                }
            }
        }
    }

    /// Two rows failing at once are one thing to say, and it is the worse
    /// of the two: a machine with neither its ports nor its names has no
    /// URL for anyone, not a URL for Chrome.
    #[test]
    fn the_worst_failing_row_is_the_one_the_list_speaks_for() {
        let servers = Servers {
            health: vec![
                broken(Item::NameResolution, false),
                broken(Item::StandardPorts, false),
                broken(Item::Trust, false),
            ],
            ..monorepo()
        };
        let blocked = unreachable(&servers).expect("the ports are gone");
        assert_eq!(blocked.reach, Reach::Nobody);
        assert!(!ls(&servers, false).contains("https://"));
    }

    /// A row a newer daemon reports and this jiyu has no name for is not
    /// read as a reason to stop handing out URLs: it is read as nothing,
    /// which is what it was before that daemon existed.
    #[test]
    fn a_row_this_jiyu_does_not_know_takes_no_url_away() {
        let servers = Servers {
            health: vec![jiyu_api::HealthStatus {
                item: "quantum entanglement".into(),
                ok: false,
                cause: Some("spooky".into()),
                fix: None,
                declined: false,
                lost: false,
            }],
            ..monorepo()
        };
        assert_eq!(unreachable(&servers), None);
        assert!(ls(&servers, false).contains("https://"));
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

    /// `jiyu url` answers for the worktree the caller is in, which is the
    /// whole of what an agent asks it (requirements: エージェントが動作確認
    /// する). A server in another worktree is another worktree's.
    #[test]
    fn url_answers_for_this_worktree_and_no_other() {
        let mut elsewhere = running("https://main.blog.localhost", "/src/blog");
        elsewhere.place.worktree = Some("/src/blog".into());
        elsewhere.place.repo = Some("blog".into());
        let servers = Servers {
            running: vec![running("https://main.shop.localhost", "/src/shop"), elsewhere],
            ..Servers::default()
        };

        assert_eq!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::Urls(vec!["https://main.shop.localhost".into()])
        );

        let mut in_blog = here("/src/blog");
        in_blog.worktree = Some(PathBuf::from("/src/blog"));
        assert_eq!(
            url(&servers, &in_blog, false),
            UrlChoice::Urls(vec!["https://main.blog.localhost".into()])
        );
    }

    /// Outside Git there is no worktree to match on, so the working
    /// directory is the whole of what says which server is this one. A dev
    /// server in a plain directory is named all the same (`Origin::Plain`).
    #[test]
    fn url_outside_git_answers_for_this_directory() {
        let plain = |url: &str, dir: &str| {
            let mut server = running(url, dir);
            server.place.worktree = None;
            server.place.repo = None;
            server.place.branch = None;
            server
        };
        let servers = Servers {
            running: vec![
                plain("https://site.localhost", "/tmp/site"),
                plain("https://other.localhost", "/tmp/other"),
            ],
            ..Servers::default()
        };
        let here = |dir: &str| Placement {
            worktree: None,
            branch: None,
            dir: PathBuf::from(dir),
            origin: Origin::Plain {
                dir: dir.rsplit('/').next().unwrap_or(dir).to_owned(),
            },
            device: None,
        };

        assert_eq!(
            url(&servers, &here("/tmp/site"), false),
            UrlChoice::Urls(vec!["https://site.localhost".into()])
        );
        assert_eq!(
            url(&servers, &here("/tmp/other"), false),
            UrlChoice::Urls(vec!["https://other.localhost".into()])
        );
        assert_eq!(url(&servers, &here("/tmp/neither"), false), UrlChoice::Nothing);
    }

    /// `--all` is what shows the names kept for servers that are not
    /// running, and opening one of those is how a user gets back to a
    /// stopped dev server (`jiyu open`, ADR 0018).
    #[test]
    fn stopped_names_are_listed_under_all_and_not_otherwise() {
        let servers = Servers {
            running: vec![running("https://main.shop.localhost", "/src/shop")],
            stopped: vec![StoppedName {
                url: "https://old.shop.localhost".into(),
                place: place("/src/shop"),
                last_used: 0,
            }],
            ..Servers::default()
        };

        let plain = ls(&servers, false);
        assert!(!plain.contains("Stopped"), "{plain}");
        assert!(!plain.contains("old.shop.localhost"), "{plain}");

        let all = ls(&servers, true);
        assert!(all.contains("Stopped:"), "{all}");
        assert!(all.contains("https://old.shop.localhost"), "{all}");
    }

    /// The number beside a URL is what the user types to copy or open it,
    /// so a line for a URL that has one has to carry it — in the list and
    /// in the events that arrive after it.
    #[test]
    fn watch_numbers_every_url_it_offers() {
        let mut picks = Picks::default();
        let listed = watch_list(&monorepo(), &mut picks);
        assert!(listed.contains("[1]"), "{listed}");
        assert!(listed.contains("[2]"), "{listed}");
        assert!(listed.contains("https://main.shop.localhost"), "{listed}");

        // A URL already listed keeps the number it was given.
        let line = watch_event_line(
            &jiyu_api::Event::Assigned {
                url: "https://main.shop.localhost".into(),
                first: false,
            },
            &mut picks,
        );
        assert_eq!(
            line,
            format!(
                "[{}] + https://main.shop.localhost",
                picks.number("https://main.shop.localhost")
            )
        );
        assert!(line.starts_with("[1] "), "{line}");

        // An event about no URL of its own is not numbered.
        let problem = watch_event_line(
            &jiyu_api::Event::Problem {
                item: "trust".into(),
                cause: "gone".into(),
            },
            &mut picks,
        );
        assert_eq!(problem, "! trust: gone");
    }
}
