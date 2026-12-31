use jiyu_api::Servers;

use crate::cli::title_of;
use crate::ls::ls_numbered;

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
    use jiyu_api::{Event, Reclaim};
    match event {
        Event::Assigned { url, first: true } => format!("+ {url}  (new)"),
        Event::Assigned { url, first: false } => format!("+ {url}"),
        Event::Stopped { url } => format!("- {url}  (stopped)"),
        Event::Reclaimed {
            url,
            why: Some(Reclaim::PlaceGone),
        } => format!("x {url}  (removed: its worktree, branch, or directory is gone)"),
        Event::Reclaimed {
            url,
            why: Some(Reclaim::OverTheLimit),
        } => format!(
            "x {url}  (removed to make room: the least recently used stopped URL past the ones jiyu keeps)"
        ),
        Event::Reclaimed { url, why: None } => format!("x {url}  (removed)"),
        Event::Problem { item, cause } => format!("! {}: {cause}", title_of(item)),
        Event::Recovered { item } => format!("✓ {} works again", title_of(item)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::fixtures::monorepo;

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
            "! Trust: untrusted"
        );
        assert_eq!(
            event_line(&Event::Reclaimed {
                url: url(),
                why: Some(jiyu_api::Reclaim::PlaceGone)
            }),
            "x https://main.shop.localhost  (removed: its worktree, branch, or directory is gone)"
        );
        let over = event_line(&Event::Reclaimed {
            url: url(),
            why: Some(jiyu_api::Reclaim::OverTheLimit),
        });
        assert!(!over.contains("is gone"), "{over}");
        assert!(over.contains("to make room"), "{over}");
        assert_eq!(
            event_line(&Event::Reclaimed {
                url: url(),
                why: None
            }),
            "x https://main.shop.localhost  (removed)",
            "an older daemon does not say why"
        );
        assert_eq!(
            event_line(&Event::Recovered { item: "trust".into() }),
            "✓ Trust works again"
        );
    }

    #[test]
    fn an_open_command_without_a_number_asks_for_help() {
        assert_eq!(watch_command("o"), Some(WatchCommand::Help));
        assert_eq!(watch_command("ofirst"), Some(WatchCommand::Help));
        assert_eq!(watch_command("-1"), Some(WatchCommand::Help));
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
        assert_eq!(problem, "! Trust: gone");
    }

    #[test]
    fn events_missed_are_counted_before_the_list_is_shown_again() {
        let said = |missed| lagged_line(jiyu_api::Lagged { missed });
        assert!(said(1).contains("missed 1 event;"), "{}", said(1));
        assert!(said(2).contains("missed 2 events;"), "{}", said(2));
    }
}
