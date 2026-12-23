//! Output of `jiyu ls` and the choice made by `jiyu url`.

use std::fmt::Write;
use std::path::Path;

use jiyu_api::{ExcludedServer, Place, RunningServer, Servers, Whose};
use jiyu_core::health::{Item, Reach};
use jiyu_core::server::Placement;

pub fn ls(servers: &Servers, all: bool) -> String {
    ls_numbered(servers, all, None)
}

/// The running servers' URLs alone, for the end of `jiyu init`: it has
/// already said how each of its steps went, and the daemon's table can still
/// hold what it saw before them (#330).
pub fn urls(servers: &Servers) -> String {
    let rows: Vec<Row> = servers
        .running
        .iter()
        .map(|server| Row::new([server.url.clone()].into_iter().chain(place_cells(&server.place))))
        .collect();
    table(&rows)
}

/// Whoever else is listening on a held number. macOS lets a later
/// `SO_REUSEADDR` bind sit beside the reservation, and Node sets that flag
/// by default, so `vite --host` believes it has the port while every
/// loopback connection still lands on jiyu (ADR 0008). Nothing tells that
/// server anything is wrong, which is why jiyu has to.
pub fn coresident(servers: &Servers, port: u16) -> Option<&jiyu_api::ExcludedServer> {
    servers.excluded.iter().find(|server| server.port == port)
}

/// One line per declared port that is not simply jiyu's. A held one with
/// nothing beside it says nothing here: it is working, and `jiyu doctor`
/// is where working things are listed.
fn reserved_trouble(servers: &Servers) -> Vec<String> {
    servers
        .reserved
        .iter()
        .filter_map(|reserved| {
            let port = reserved.port;
            let project = &reserved.project;
            match &reserved.standing {
                jiyu_api::Standing::Held => coresident(servers, port).map(|other| {
                    format!(
                        "port {port} is held for `{project}`, and {} (pid {}) is listening on it \
                         too, so that server has no URL and nothing reaches it  \
                         → stop it listening on every interface (Vite: `server.host`, `--host`)",
                        other.process_name, other.pid
                    )
                }),
                jiyu_api::Standing::Taken { by: Some(holder) } => Some(format!(
                    "port {port} for `{project}` is held by {} (pid {}), not by jiyu  \
                     → run `jiyu port --take {port}` to take it",
                    holder.process_name, holder.pid
                )),
                jiyu_api::Standing::Taken { by: None } => Some(format!(
                    "port {port} for `{project}` belongs to another user on this machine  \
                     → run `jiyu doctor` to see what can be said about it"
                )),
                jiyu_api::Standing::Free => Some(format!(
                    "port {port} for `{project}` is free now, and jiyu does not hold it  \
                     → run `jiyu port --take {port}` to hold it"
                )),
                jiyu_api::Standing::Lost { to } => Some(format!(
                    "port {port} is declared by `{project}` and by `{to}`, and `{to}` has it  \
                     → give `{project}` a number of its own in `projects.{project}.rewrite` \
                     or in its project config's `unified_origin`"
                )),
            }
        })
        .collect()
}

fn ls_numbered(servers: &Servers, all: bool, mut picks: Option<&mut Picks>) -> String {
    let mut out = String::new();
    let problems: Vec<_> = servers.health.iter().filter(|h| !h.ok && !h.declined).collect();
    for problem in &problems {
        let cause = problem.cause.as_deref().unwrap_or("not working");
        let _ = write!(out, "! {}: {cause}", problem.item);
        if let Some(fix) = &problem.fix {
            let _ = write!(out, "  → run `{fix}`");
        }
        out.push('\n');
    }
    // Beside the degradation table rather than in it: a unified origin is
    // one project's own setting, and only the ports jiyu could not hold
    // are worth a line (ADR 0008).
    let unheld = reserved_trouble(servers);
    for line in &unheld {
        let _ = writeln!(out, "! {line}");
    }
    for project in &servers.reapprove {
        let _ = writeln!(
            out,
            "! {} changed since it was approved, so what it sets that needs approval is off  \
             → run `jiyu setup` in {}",
            project.file, project.root
        );
    }
    for project in &servers.unapproved {
        let _ = writeln!(
            out,
            "! {} sets what needs approval, so it is off until you approve it  \
             → run `jiyu setup` in {}",
            project.file, project.root
        );
    }
    if !problems.is_empty()
        || !unheld.is_empty()
        || !servers.reapprove.is_empty()
        || !servers.unapproved.is_empty()
    {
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
    let shared = sharing(servers);
    if let Some(network) = shared {
        let _ = writeln!(out, "{}", shared_line(network, crate::daemon::starts::now()));
        out.push('\n');
    }
    if blocked.as_ref().is_none_or(|b| b.reach != Reach::Nobody) {
        if blocked.is_some() {
            out.push('\n');
        }
        if servers.running.is_empty() {
            out.push_str("No dev servers are running.\n");
        }
        let mut rows = Vec::new();
        for server in &servers.running {
            let url = match picks.as_deref_mut() {
                Some(picks) => format!("[{}] {}", picks.number(&server.url), server.url),
                None => server.url.clone(),
            };
            let mut row = Row::new(
                [url]
                    .into_iter()
                    .chain(place_cells(&server.place))
                    .chain([format!("port {}", server.port), format!("pid {}", server.pid)]),
            );
            if let Some(more) = more_processes(server) {
                row.notes.push(more);
            }
            if let (Some(_), Some(url)) = (shared, &server.network_url) {
                row.notes.push(format!("shared as {url}"));
            }
            if let Some(other) = &server.collides_with {
                row.notes.push(format!("({} is taken)", first_label(other)));
            }
            if let Some(now) = &server.branch_now {
                row.notes.push(branch_now(now));
            }
            if let Some(check) = &server.rejected {
                row.notes.push(format!(
                    "! {} turned this name away  → run `jiyu doctor`",
                    check.framework
                ));
            }
            if let Some(refused) = server.refused_upgrade {
                row.notes.push(format!(
                    "! WebSocket refused ({})  → run `jiyu doctor`",
                    refused.status
                ));
            }
            rows.push(row);
        }
        out.push_str(&table(&rows));
    }
    if !all {
        return out;
    }

    if !servers.stopped.is_empty() {
        out.push_str("\nStopped:\n");
        let rows: Vec<Row> = servers
            .stopped
            .iter()
            .map(|name| Row::new([name.url.clone()].into_iter().chain(place_cells(&name.place))))
            .collect();
        out.push_str(&table(&rows));
    }
    if !servers.excluded.is_empty() {
        out.push_str("\nNot assigned:\n");
        let rows: Vec<Row> = servers
            .excluded
            .iter()
            .filter(|server| server.whose == Whose::User)
            .map(|server| {
                let mut row = Row::new([
                    format!("port {}", server.port),
                    format!("pid {}", server.pid),
                    server.process_name.clone(),
                ]);
                row.notes.push(server.reason.clone());
                row
            })
            .collect();
        out.push_str(&table(&rows));
        if let Some(line) = not_shown(&servers.excluded) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

fn not_shown(excluded: &[ExcludedServer]) -> Option<String> {
    let count = |whose| excluded.iter().filter(|server| server.whose == whose).count();
    let (own, system) = (count(Whose::Jiyu), count(Whose::System));
    let parts: Vec<String> = [
        (own, format!("{own} of jiyu's own")),
        (system, format!("{system} outside your home and Git repositories")),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(_, part)| part)
    .collect();
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "+{} not shown: {}  → `jiyu ls --json` lists them",
        own + system,
        parts.join(", ")
    ))
}

/// The URLs are shared only while the row for it is not failing; a failing
/// one is at the head of the list with its cause instead.
pub fn sharing(servers: &Servers) -> Option<&jiyu_api::Network> {
    let failing = servers
        .health_of(Item::Network)
        .is_some_and(|row| !row.ok && !row.declined);
    servers.network.as_ref().filter(|_| !failing)
}

pub fn shared_line(network: &jiyu_api::Network, now: u64) -> String {
    let mut line = if network.addresses.is_empty() {
        "Shared on the local network, but this machine is on none right now".to_owned()
    } else {
        format!(
            "Shared on the local network at {}; a device that trusts `jiyu ca-cert --lan` opens \
             these without a warning",
            network.addresses.join(", ")
        )
    };
    if let Some(changed) = &network.changed {
        let _ = write!(
            line,
            " (the address was {} until {})",
            changed.from.join(", "),
            crate::daemon::starts::ago(now.saturating_sub(changed.at))
        );
    }
    line
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreachable {
    pub reach: Reach,
    pub consequence: String,
    pub with_cause: String,
    pub at_the_head: bool,
}

/// The question is asked of the degradation table, and each row answers
/// for itself ([`Item::reach_when_broken`]). It used to be asked of a list
/// of item names kept here, holding one name; `name resolution` joined the
/// table two days before the list was found to be a list, and until then
/// `jiyu ls` printed every URL of a machine that resolved none of them and
/// `jiyu url` handed an agent one and exited 0 (#193).
///
/// The browsers that resolve names themselves do it for `.localhost` only,
/// so under another TLD (ADR 0032) the names they would reach are none.
pub fn unreachable(servers: &Servers) -> Option<Unreachable> {
    let browsers_resolve = servers
        .running
        .iter()
        .map(|s| &s.url)
        .chain(servers.stopped.iter().map(|s| &s.url))
        .all(|url| url.ends_with(".localhost"));
    let (reach, row) = servers
        .health
        .iter()
        .filter(|h| !h.ok)
        .filter_map(|h| Item::from_name(&h.item).map(|item| (item.reach_when_broken(), h)))
        .map(|(reach, h)| match reach {
            Reach::OwnResolverBrowsers if !browsers_resolve => (Reach::Nobody, h),
            reach => (reach, h),
        })
        .max_by_key(|(reach, _)| *reach)?;
    let cause = row.cause.as_deref().unwrap_or("not working");
    let item = &row.item;
    let consequence = match reach {
        Reach::Everyone => return None,
        Reach::OwnResolverBrowsers => format!(
            "Only Chrome, Firefox, and Edge reach these URLs while {item} is not working: they \
             resolve the names themselves, and nothing else here does. `jiyu doctor` says what \
             would make them resolve again."
        ),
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

#[derive(Debug, Default)]
pub struct Picks {
    urls: Vec<String>,
}

impl Picks {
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

pub fn watch_list(servers: &Servers, picks: &mut Picks) -> String {
    ls_numbered(servers, false, Some(picks))
}

pub const WATCH_HELP: &str = "Type a number to copy that URL, o<number> to open it, l to list again.";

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

pub fn watch_event_line(event: &jiyu_api::Event, picks: &mut Picks) -> String {
    match event {
        jiyu_api::Event::Assigned { url, .. } => format!("[{}] {}", picks.number(url), event_line(event)),
        _ => event_line(event),
    }
}

pub fn lagged_line(lagged: jiyu_api::Lagged) -> String {
    let missed = lagged.missed;
    let events = if missed == 1 { "event" } else { "events" };
    format!("Fell behind and missed {missed} {events}; the list as it is now:")
}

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

fn more_processes(server: &RunningServer) -> Option<String> {
    match server.pids.len().saturating_sub(1) {
        0 => None,
        1 => Some("(+1 more process)".to_owned()),
        more => Some(format!("(+{more} more processes)")),
    }
}

/// The list says `(api is taken)` rather than the URL that has it: the rest
/// of that URL is the same as this line's own, which is a few characters to
/// the left, and the line is read at a glance (#163).
fn first_label(url: &str) -> &str {
    let host = url.split_once("://").map_or(url, |(_, host)| host);
    host.split('.').next().unwrap_or(host)
}

fn branch_now(now: &jiyu_api::BranchNow) -> String {
    match now {
        jiyu_api::BranchNow::Branch { name } => format!("(now on {name})"),
        jiyu_api::BranchNow::Detached => "(now detached)".to_owned(),
    }
}

fn place_cells(place: &Place) -> [String; 2] {
    match (&place.worktree, &place.branch) {
        (Some(_), branch) => [
            place.repo.as_deref().unwrap_or("-").to_owned(),
            branch.as_deref().unwrap_or("(detached)").to_owned(),
        ],
        (None, _) => [place.dir.clone(), String::new()],
    }
}

struct Row {
    cells: Vec<String>,
    notes: Vec<String>,
}

impl Row {
    fn new(cells: impl IntoIterator<Item = String>) -> Self {
        Self {
            cells: cells.into_iter().collect(),
            notes: Vec::new(),
        }
    }
}

fn table(rows: &[Row]) -> String {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (column, cell) in row.cells.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(column) {
                Some(widest) => *widest = (*widest).max(width),
                None => widths.push(width),
            }
        }
    }
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (column, cell) in row.cells.iter().enumerate() {
            if column > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            let pad = widths[column].saturating_sub(cell.chars().count());
            line.extend(std::iter::repeat_n(' ', pad));
        }
        for note in &row.notes {
            line.push_str("  ");
            line.push_str(note);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
pub enum UrlChoice {
    Urls(Vec<String>),
    StoppedOnly(Vec<String>),
    Ambiguous(Vec<String>),
    Nothing,
}

/// Without `all`, the server whose working directory is `here.dir` wins.
/// Failing that, the server at the worktree root; failing that, the only
/// server.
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

    use jiyu_api::StoppedName;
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
            network_url: None,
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

    fn shared_monorepo(network: jiyu_api::Network) -> Servers {
        let mut servers = monorepo();
        servers.running[0].network_url = Some("https://main-shop.local".to_owned());
        servers.running[1].network_url = Some("https://api-main-shop.local".to_owned());
        servers.network = Some(network);
        servers
    }

    #[test]
    fn ls_says_the_urls_are_shared_and_puts_each_shared_url_on_its_row() {
        let out = ls(
            &shared_monorepo(jiyu_api::Network {
                addresses: vec!["192.168.1.5".to_owned()],
                changed: None,
            }),
            false,
        );
        assert!(
            out.starts_with(
                "Shared on the local network at 192.168.1.5; a device that trusts `jiyu ca-cert --lan`"
            ),
            "{out}"
        );
        let main = out
            .lines()
            .find(|l| l.starts_with("https://main.shop.localhost"))
            .unwrap();
        assert!(main.ends_with("shared as https://main-shop.local"), "{main}");

        assert!(
            !ls(&monorepo(), false).contains("shared"),
            "nothing is said while it is off"
        );
    }

    #[test]
    fn ls_says_the_address_changed() {
        let network = jiyu_api::Network {
            addresses: vec!["192.168.1.9".to_owned()],
            changed: Some(jiyu_api::AddressChange {
                from: vec!["192.168.1.5".to_owned()],
                at: 1_000,
            }),
        };
        let line = shared_line(&network, 1_000 + 300);
        assert!(line.contains("at 192.168.1.9"), "{line}");
        assert!(line.contains("was 192.168.1.5 until 5 minutes ago"), "{line}");
    }

    #[test]
    fn ls_does_not_call_the_urls_shared_while_sharing_fails() {
        let mut servers = shared_monorepo(jiyu_api::Network::default());
        servers.health = vec![jiyu_api::HealthStatus {
            item: Item::Network.name().to_owned(),
            ok: false,
            cause: Some("macOS has not let jiyu use the local network".to_owned()),
            fix: Some(Item::Network.fix().to_owned()),
            declined: false,
            lost: false,
        }];
        let out = ls(&servers, false);
        assert!(
            out.starts_with("! local network: macOS has not let jiyu use the local network"),
            "{out}"
        );
        assert!(!out.contains("Shared on"), "{out}");
        assert!(!out.contains("shared as"), "{out}");
    }

    #[test]
    fn sharing_stops_only_while_its_row_fails_and_was_not_declined() {
        let mut servers = shared_monorepo(jiyu_api::Network::default());
        servers.health = vec![broken(Item::Network, true)];
        assert!(sharing(&servers).is_some(), "a declined row is not a failure");
        servers.health[0].declined = false;
        servers.health[0].ok = true;
        assert!(sharing(&servers).is_some(), "a working row is not a failure");
        servers.health[0].ok = false;
        assert!(sharing(&servers).is_none());
    }

    fn reserved(port: u16, project: &str, standing: jiyu_api::Standing) -> jiyu_api::ReservedPort {
        jiyu_api::ReservedPort {
            port,
            project: project.into(),
            standing,
        }
    }

    #[test]
    fn a_held_port_says_nothing_and_the_rest_say_what_to_do() {
        let servers = Servers {
            reserved: vec![
                reserved(3000, "shop", jiyu_api::Standing::Held),
                reserved(
                    4000,
                    "docs",
                    jiyu_api::Standing::Taken {
                        by: Some(jiyu_api::Holder {
                            pid: 812,
                            process_name: "caddy".into(),
                        }),
                    },
                ),
                reserved(
                    3000,
                    "admin",
                    jiyu_api::Standing::Lost {
                        to: "shop".to_owned(),
                    },
                ),
            ],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(
            !out.contains("3000 for `shop`"),
            "a held port is not a problem: {out}"
        );
        assert!(out.contains("caddy (pid 812)"), "{out}");
        assert!(out.contains("jiyu port --take 4000"), "{out}");
        assert!(out.contains("`admin` and by `shop`, and `shop` has it"), "{out}");
        assert!(out.contains("projects.admin.rewrite"), "{out}");
    }

    #[test]
    fn a_project_to_approve_alone_still_sets_the_list_apart() {
        let project = || jiyu_api::Reapprove {
            root: "/src/shop".into(),
            file: "/src/shop/jiyu.toml".into(),
        };
        let reapprove = Servers {
            reapprove: vec![project()],
            ..Servers::default()
        };
        assert_eq!(
            ls(&reapprove, false),
            "! /src/shop/jiyu.toml changed since it was approved, so what it sets that needs \
             approval is off  → run `jiyu setup` in /src/shop\n\nNo dev servers are running.\n"
        );
        let unapproved = Servers {
            unapproved: vec![project()],
            ..Servers::default()
        };
        assert_eq!(
            ls(&unapproved, false),
            "! /src/shop/jiyu.toml sets what needs approval, so it is off until you approve it  \
             → run `jiyu setup` in /src/shop\n\nNo dev servers are running.\n"
        );
    }

    #[test]
    fn nothing_declared_leaves_the_list_as_it_was() {
        assert_eq!(ls(&Servers::default(), false), "No dev servers are running.\n");
    }

    /// The failure ADR 0008 exists to make visible: the dev server bound
    /// the number anyway, believes it listens, and nothing reaches it.
    #[test]
    fn a_server_beside_a_held_port_is_named_in_the_plain_list() {
        let servers = Servers {
            reserved: vec![reserved(3000, "shop", jiyu_api::Standing::Held)],
            excluded: vec![ExcludedServer {
                pid: 77,
                port: 3000,
                process_name: "node".into(),
                reason: "listening on the port held for the unified origin of `shop`".into(),
                whose: Whose::User,
            }],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(out.contains("node (pid 77)"), "{out}");
        assert!(out.contains("server.host"), "the way out is on the line: {out}");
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

    fn monorepo_stopped() -> Servers {
        Servers {
            stopped: vec![
                stopped("https://main.shop.localhost", "/src/shop"),
                stopped("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        }
    }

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

    #[test]
    fn urls_leaves_the_problems_to_ls() {
        let servers = Servers {
            health: vec![broken(Item::Notifications, false)],
            ..monorepo()
        };
        let out = urls(&servers);
        assert_eq!(
            out,
            "https://main.shop.localhost      shop  main\n\
             https://api.main.shop.localhost  shop  main\n"
        );
        assert!(!out.contains('!'));
    }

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

        assert!(ls(&monorepo(), false).contains("https://"));
    }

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

    #[test]
    fn under_another_tld_names_that_do_not_resolve_reach_nobody() {
        let servers = Servers {
            running: vec![running("https://main.shop.test", "/src/shop")],
            health: vec![broken(Item::NameResolution, false)],
            ..Servers::default()
        };
        let blocked = unreachable(&servers).expect("the names do not resolve");
        assert_eq!(blocked.reach, Reach::Nobody);
        assert!(!ls(&servers, false).contains("Chrome"));
    }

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
        assert_eq!(
            event_line(&Event::Reclaimed { url: url() }),
            "x https://main.shop.localhost  (removed: its worktree, branch, or directory is gone)"
        );
        assert_eq!(
            event_line(&Event::Recovered { item: "trust".into() }),
            "✓ trust works again"
        );
    }

    #[test]
    fn an_open_command_without_a_number_asks_for_help() {
        assert_eq!(watch_command("o"), Some(WatchCommand::Help));
        assert_eq!(watch_command("ofirst"), Some(WatchCommand::Help));
        assert_eq!(watch_command("-1"), Some(WatchCommand::Help));
    }

    #[test]
    fn sharing_on_no_network_says_so() {
        let line = shared_line(&jiyu_api::Network::default(), 0);
        assert_eq!(
            line,
            "Shared on the local network, but this machine is on none right now"
        );
    }

    #[test]
    fn a_port_another_user_holds_points_at_doctor() {
        let servers = Servers {
            reserved: vec![reserved(4000, "docs", jiyu_api::Standing::Taken { by: None })],
            ..Servers::default()
        };
        let out = ls(&servers, false);
        assert!(
            out.contains("port 4000 for `docs` belongs to another user on this machine"),
            "{out}"
        );
        assert!(out.contains("run `jiyu doctor`"), "{out}");
    }

    #[test]
    fn ls_puts_urls_first_and_shows_more_with_all() {
        let mut servers = monorepo();
        servers.excluded.push(ExcludedServer {
            pid: 9,
            port: 5432,
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
            whose: Whose::User,
        });

        let short = ls(&servers, false);
        assert!(short.starts_with("https://main.shop.localhost      shop  main  port 5173"));
        assert!(!short.contains("postgres"));
        assert!(ls(&servers, true).contains("Not assigned:\nport 5432  pid 9  postgres"));
    }

    #[test]
    fn ls_lines_up_each_sections_columns_and_puts_the_notes_after_them() {
        let mut servers = monorepo();
        servers
            .running
            .push(running("https://docs.localhost", "/src/docs"));
        servers.running[2].place.worktree = None;
        servers.running[0].pid = 8519;
        servers.running[0].branch_now = Some(jiyu_api::BranchNow::Branch { name: "fix".into() });
        servers.running[1].port = 4000;
        servers.running[1].pids = vec![1, 2];
        servers.stopped = vec![stopped("https://old.shop.localhost", "/src/shop")];
        servers.excluded = vec![
            ExcludedServer {
                pid: 8519,
                port: 3001,
                process_name: "node".into(),
                reason: "not started by a dev command (ran: node server.js)".into(),
                whose: Whose::User,
            },
            ExcludedServer {
                pid: 9,
                port: 5432,
                process_name: "postgres".into(),
                reason: "known non-HTTP service (postgres)".into(),
                whose: Whose::User,
            },
        ];
        assert_eq!(
            ls(&servers, true),
            "https://main.shop.localhost      shop       main  port 5173  pid 8519  (now on fix)\n\
             https://api.main.shop.localhost  shop       main  port 4000  pid 1     (+1 more process)\n\
             https://docs.localhost           /src/docs        port 5173  pid 1\n\
             \n\
             Stopped:\n\
             https://old.shop.localhost  shop  main\n\
             \n\
             Not assigned:\n\
             port 3001  pid 8519  node      not started by a dev command (ran: node server.js)\n\
             port 5432  pid 9     postgres  known non-HTTP service (postgres)\n"
        );
    }

    fn excluded(pid: u32, port: u16, process_name: &str, reason: &str, whose: Whose) -> ExcludedServer {
        ExcludedServer {
            pid,
            port,
            process_name: process_name.into(),
            reason: reason.into(),
            whose,
        }
    }

    #[test]
    fn ls_all_folds_jiyus_own_listeners_and_system_services_into_one_line() {
        let mut servers = monorepo();
        servers.excluded = vec![
            excluded(
                717,
                49152,
                "rapportd",
                "not started by a dev command",
                Whose::System,
            ),
            excluded(
                737,
                5000,
                "ControlCenter",
                "not started by a dev command",
                Whose::System,
            ),
            excluded(1014, 443, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(1014, 8481, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(1014, 80, "jiyu", "the jiyu daemon itself", Whose::Jiyu),
            excluded(4242, 3001, "node", "not started by a dev command", Whose::User),
        ];

        let out = ls(&servers, true);
        let section = out.split_once("Not assigned:\n").expect("the section is there").1;
        assert_eq!(
            section,
            "port 3001  pid 4242  node  not started by a dev command\n\
             +5 not shown: 3 of jiyu's own, 2 outside your home and Git repositories  \
             → `jiyu ls --json` lists them\n"
        );
    }

    #[test]
    fn ls_all_says_what_it_left_out_when_nothing_else_is_unassigned() {
        let mut servers = monorepo();
        servers.excluded = vec![excluded(1014, 443, "jiyu", "the jiyu daemon itself", Whose::Jiyu)];
        assert!(
            ls(&servers, true)
                .ends_with("\nNot assigned:\n+1 not shown: 1 of jiyu's own  → `jiyu ls --json` lists them\n")
        );

        servers.excluded = vec![excluded(9, 5000, "ControlCenter", "x", Whose::System)];
        assert!(ls(&servers, true).ends_with(
            "\nNot assigned:\n+1 not shown: 1 outside your home and Git repositories  \
             → `jiyu ls --json` lists them\n"
        ));
    }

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
        assert!(!ls(&monorepo(), false).contains("is taken"));
    }

    #[test]
    fn ls_says_when_several_processes_hold_one_port() {
        let mut servers = monorepo();
        servers.running[0].pids = vec![8519, 8623];
        servers.running[0].pid = 8519;
        servers.running[1].pids = vec![1, 2, 3];

        let out = ls(&servers, false);
        assert!(out.contains("port 5173  pid 8519  (+1 more process)\n"), "{out}");
        assert!(out.contains("(+2 more processes)\n"), "{out}");
        assert!(!ls(&monorepo(), false).contains("more process"));
    }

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

    #[test]
    fn watch_numbers_every_url_it_offers() {
        let mut picks = Picks::default();
        let listed = watch_list(&monorepo(), &mut picks);
        assert!(listed.contains("[1]"), "{listed}");
        assert!(listed.contains("[2]"), "{listed}");
        assert!(listed.contains("https://main.shop.localhost"), "{listed}");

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
