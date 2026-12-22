use jiyu_api::Servers;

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
            "! trust: untrusted"
        );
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
        assert_eq!(problem, "! trust: gone");
    }
}
