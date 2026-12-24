//! `jiyu hosts add / remove`: the names jiyu has given out, written into
//! the hosts file one by one, for a machine where neither the OS nor the
//! resolver file makes them resolve (ADR 0003).
//!
//! Every new name needs another `sudo`, which is why this is only ever done
//! when the user asks for it (requirements: 権限境界).
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::collections::BTreeSet;
use std::process::ExitCode;

use jiyu_platform::hosts::HostsFile;

use crate::init::Asker;
use crate::{client, silence};

pub async fn add() -> anyhow::Result<ExitCode> {
    let tld = crate::tld::current();
    let hosts = HostsFile::system();
    if crate::doctor::checks::resolves(tld.as_str()) {
        println!(
            "*.{tld} already resolves to loopback here, so {} needs none of jiyu's names.",
            hosts.path().display()
        );
        return Ok(ExitCode::SUCCESS);
    }
    let socket = jiyu_platform::paths::control_socket()?;
    let servers = client::servers(&socket).await.map_err(silence::explained)?;
    add_step(&Asker::new(false), &hosts, tld, &assigned(&servers))?;
    Ok(ExitCode::SUCCESS)
}

pub fn remove() -> anyhow::Result<ExitCode> {
    remove_step(&Asker::new(false), &HostsFile::system())?;
    Ok(ExitCode::SUCCESS)
}

/// What the hosts file does for the names jiyu has given out, for the
/// name resolution row of `jiyu doctor` and of the daemon. Nothing at all
/// while jiyu has written no line there; otherwise the names it lacks,
/// which are the ones Safari, curl, and SSR still cannot reach.
pub(crate) fn lacking<'a>(
    registered: &BTreeSet<String>,
    assigned: impl IntoIterator<Item = &'a str>,
) -> Option<Vec<String>> {
    if registered.is_empty() {
        return None;
    }
    let mut lacking: Vec<String> = assigned
        .into_iter()
        .filter(|name| !registered.contains(*name))
        .map(str::to_owned)
        .collect();
    lacking.sort();
    Some(lacking)
}

/// The cause for names that do not resolve while some of them are in the
/// hosts file.
pub(crate) fn lacking_cause(tld: crate::tld::Tld, lacking: &[String]) -> String {
    const SHOWN: usize = 3;
    let shown = lacking.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    let named = match lacking.len().saturating_sub(SHOWN) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    };
    format!(
        "*.{tld} does not resolve to loopback by itself, and {} has jiyu's names but not {named}, \
         which {} cannot reach; `jiyu hosts add` writes them",
        jiyu_platform::hosts::PATH,
        left_out(tld)
    )
}

/// Who cannot reach a name that does not resolve: everyone but the browsers
/// that resolve `*.localhost` themselves (ADR 0003).
pub(crate) fn left_out(tld: crate::tld::Tld) -> &'static str {
    if tld.browsers_resolve() {
        "Safari, curl, and SSR"
    } else {
        "browsers, curl, and SSR"
    }
}

/// Stopped names too: `jiyu open` hands them out, and the guide page that
/// answers on them is reached by name like any other.
pub(crate) fn assigned(servers: &jiyu_api::Servers) -> BTreeSet<String> {
    let hosts = servers
        .running
        .iter()
        .map(jiyu_api::RunningServer::host)
        .chain(servers.stopped.iter().map(jiyu_api::StoppedName::host));
    hosts.map(str::to_owned).collect()
}

fn add_step(
    ask: &Asker,
    hosts: &HostsFile,
    tld: crate::tld::Tld,
    assigned: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let path = hosts.path().display();
    if assigned.is_empty() {
        println!("jiyu has given out no names yet; run this again once it has.");
        return Ok(());
    }
    let have = hosts.registered()?;
    let new: BTreeSet<String> = assigned.difference(&have).cloned().collect();
    if new.is_empty() {
        println!("Every name jiyu has given out is already in {path}.");
        return Ok(());
    }
    println!("These lines would go at the end of {path}:\n");
    for name in &new {
        print!("{}", jiyu_platform::hosts::lines(name));
    }
    println!();
    if !ask.yes("Add them? sudo will ask for your password.")? {
        println!("{}", nothing_written(tld));
        return Ok(());
    }
    hosts.add(&new)?;
    println!(
        "✓ Added {} to {path}. Names jiyu gives out from now on are not in it; \
         `jiyu hosts add` adds them when they come.",
        count(new.len())
    );
    Ok(())
}

/// Also the step of `jiyu uninstall` that takes these lines back.
pub(crate) fn remove_step(ask: &Asker, hosts: &HostsFile) -> anyhow::Result<()> {
    let path = hosts.path().display();
    let names = hosts.registered()?;
    if names.is_empty() {
        println!("- {path} has no lines of jiyu's; nothing to remove.");
        return Ok(());
    }
    let shown: Vec<&str> = names.iter().map(String::as_str).collect();
    if !ask.yes(&format!(
        "Take jiyu's lines for {} ({}) out of {path}? sudo will ask for your password.",
        count(names.len()),
        shown.join(", ")
    ))? {
        println!("- Kept. {path} still sends those names to loopback.");
        return Ok(());
    }
    hosts.remove()?;
    println!("✓ Took jiyu's lines out of {path}.");
    Ok(())
}

fn nothing_written(tld: crate::tld::Tld) -> String {
    format!(
        "- Nothing written, so {} still cannot reach these names.",
        left_out(tld)
    )
}

fn count(names: usize) -> String {
    match names {
        1 => "1 name".to_owned(),
        n => format!("{n} names"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unattended() -> Asker {
        Asker { assume_yes: true }
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn the_names_are_the_hosts_of_every_url_running_or_stopped() {
        let place = jiyu_api::Place {
            worktree: None,
            repo: None,
            branch: None,
            dir: "/w".into(),
        };
        let servers = jiyu_api::Servers {
            running: vec![jiyu_api::RunningServer {
                url: "https://main.shop.localhost".into(),
                collides_with: None,
                branch_now: None,
                rejected: None,
                refused_upgrade: None,
                network_url: None,
                place: place.clone(),
                pid: 1,
                pids: vec![1],
                port: 5173,
                process_name: "node".into(),
            }],
            stopped: vec![jiyu_api::StoppedName {
                url: "https://fix.shop.localhost".into(),
                place,
                last_used: 1,
            }],
            ..jiyu_api::Servers::default()
        };
        assert_eq!(
            assigned(&servers),
            names(&["fix.shop.localhost", "main.shop.localhost"])
        );
    }

    #[test]
    fn the_hosts_file_counts_only_once_jiyu_has_written_to_it() {
        let none = BTreeSet::new();
        assert_eq!(lacking(&none, ["main.shop.localhost"]), None);

        let some = names(&["main.shop.localhost"]);
        assert_eq!(lacking(&some, ["main.shop.localhost"]), Some(vec![]));
        assert_eq!(lacking(&some, []), Some(vec![]));
        assert_eq!(
            lacking(
                &some,
                ["z.shop.localhost", "main.shop.localhost", "a.shop.localhost"]
            ),
            Some(vec!["a.shop.localhost".to_owned(), "z.shop.localhost".to_owned()])
        );
    }

    #[test]
    fn the_cause_names_a_few_of_what_is_missing_and_how_to_add_them() {
        let few = lacking_cause(crate::tld::Tld::LOCALHOST, &["a.localhost".to_owned()]);
        assert!(few.contains("not a.localhost,"), "{few}");
        assert!(few.contains("`jiyu hosts add`"), "{few}");

        let many: Vec<String> = (1..=5).map(|n| format!("n{n}.localhost")).collect();
        let cause = lacking_cause(crate::tld::Tld::LOCALHOST, &many);
        assert!(
            cause.contains("n1.localhost, n2.localhost, n3.localhost and 2 more"),
            "{cause}"
        );
        assert!(!cause.contains("n4.localhost"), "{cause}");
    }

    #[test]
    fn add_writes_only_what_is_missing_and_uninstall_takes_it_back() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("hosts");
        let theirs = "127.0.0.1 localhost\n";
        std::fs::write(&path, theirs).expect("writing the hosts file");
        let hosts = HostsFile::at(&path);

        add_step(
            &unattended(),
            &hosts,
            crate::tld::Tld::LOCALHOST,
            &names(&["main.shop.localhost"]),
        )
        .expect("adding");
        add_step(
            &unattended(),
            &hosts,
            crate::tld::Tld::LOCALHOST,
            &names(&["main.shop.localhost", "fix.shop.localhost"]),
        )
        .expect("adding again");
        let text = std::fs::read_to_string(&path).expect("reading");
        assert_eq!(text.matches("\tmain.shop.localhost\t").count(), 2, "{text}");
        assert_eq!(text.matches("\tfix.shop.localhost\t").count(), 2, "{text}");

        remove_step(&unattended(), &hosts).expect("removing");
        assert_eq!(std::fs::read_to_string(&path).expect("reading"), theirs);
    }

    #[test]
    fn with_nothing_to_add_or_take_out_the_file_is_not_touched() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("hosts");
        std::fs::write(&path, "127.0.0.1 localhost\n").expect("writing the hosts file");
        let hosts = HostsFile::at(&path);

        add_step(
            &unattended(),
            &hosts,
            crate::tld::Tld::LOCALHOST,
            &BTreeSet::new(),
        )
        .expect("no names given out");
        remove_step(&unattended(), &hosts).expect("no lines of jiyu's");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "127.0.0.1 localhost\n");

        add_step(
            &unattended(),
            &hosts,
            crate::tld::Tld::LOCALHOST,
            &names(&["main.shop.localhost"]),
        )
        .expect("adding");
        let written = std::fs::read_to_string(&path).unwrap();
        add_step(
            &unattended(),
            &hosts,
            crate::tld::Tld::LOCALHOST,
            &names(&["main.shop.localhost"]),
        )
        .expect("every name is there");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
        assert_ne!(written, "127.0.0.1 localhost\n");
    }

    #[test]
    fn a_hosts_file_that_cannot_be_read_stops_the_step() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let hosts = HostsFile::at(dir.path());
        assert!(
            add_step(
                &unattended(),
                &hosts,
                crate::tld::Tld::LOCALHOST,
                &names(&["main.shop.localhost"])
            )
            .is_err()
        );
        assert!(remove_step(&unattended(), &hosts).is_err());
    }

    #[test]
    fn a_refusal_names_who_still_cannot_reach_the_names_for_the_tld() {
        let localhost = nothing_written(crate::tld::Tld::LOCALHOST);
        assert!(localhost.contains("Safari, curl, and SSR"), "{localhost}");
        for tld in ["test", "internal"] {
            let said = nothing_written(tld.parse().unwrap());
            assert!(said.contains("browsers, curl, and SSR"), "{said}");
            assert!(!said.contains("Safari"), "{said}");
        }
    }

    #[test]
    fn one_name_is_counted_as_one() {
        assert_eq!(count(1), "1 name");
        assert_eq!(count(3), "3 names");
    }
}
