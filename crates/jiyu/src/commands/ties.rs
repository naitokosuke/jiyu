#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use super::here;
use crate::client;

pub async fn register(port: Option<u16>, json: bool) -> anyhow::Result<ExitCode> {
    let Some(port) = port else {
        let ports = ties().await?;
        if json {
            println!("{}", serde_json::to_string_pretty(&ports)?);
            return Ok(ExitCode::SUCCESS);
        }
        return Ok(list_registered(&ports));
    };
    let dir = here()?;
    change_ties(jiyu_api::PortChange::Tie {
        port,
        dir: dir.clone(),
    })
    .await?;
    println!("Port {port} is tied to {}.", dir.display());
    println!("{}", waited_said(port, &wait_for_url(port).await));
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, PartialEq, Eq)]
enum Waited {
    Url(String),
    NotAssigned(String),
    NothingListens,
    NoDaemon(String),
}

fn waited_said(port: u16, waited: &Waited) -> String {
    match waited {
        Waited::Url(url) => url.clone(),
        Waited::NotAssigned(reason) => format!(
            "The tie is saved, but port {port} gets no URL: {}.",
            reason.trim_end_matches('.')
        ),
        Waited::NothingListens => format!(
            "Nothing listens on {port} yet. Its URL appears when something does; \
             `jiyu url` prints it."
        ),
        Waited::NoDaemon(cause) => format!(
            "The tie is saved, but the jiyu daemon is not running, so port {port} gets no URL \
             until it starts.\n{cause}"
        ),
    }
}

pub async fn unregister(port: Option<u16>, all: bool) -> anyhow::Result<ExitCode> {
    let before = ties().await?;
    let dir = here()?;
    let here_now: Vec<u16> = before
        .ports
        .iter()
        .filter(|entry| entry.dir == dir)
        .map(|entry| entry.port)
        .collect();
    let change = match (port, all) {
        (Some(port), _) => {
            if before.get(port).is_none() {
                crate::report::error(format!(
                    "Port {port} is not tied to any directory; `jiyu register` lists the ports that are."
                ));
                return Ok(ExitCode::FAILURE);
            }
            jiyu_api::PortChange::Untie { port }
        }
        (None, _) if here_now.is_empty() => {
            crate::report::error(format!(
                "No port is tied to {}; `jiyu register` lists the ports that are, and where.",
                dir.display()
            ));
            return Ok(ExitCode::FAILURE);
        }
        (None, true) => jiyu_api::PortChange::UntieAll { dir: dir.clone() },
        (None, false) => match here_now.as_slice() {
            [only] => jiyu_api::PortChange::Untie { port: *only },
            several => {
                crate::report::error(format!(
                    "Ports {} are tied to {}; name one, or pass --all.",
                    several.iter().map(u16::to_string).collect::<Vec<_>>().join(", "),
                    dir.display()
                ));
                return Ok(ExitCode::FAILURE);
            }
        },
    };
    let after = change_ties(change).await?;
    for entry in &before.ports {
        if !after.iter().any(|left| left.port == entry.port) {
            println!(
                "Port {} is no longer tied to {}.",
                entry.port,
                entry.dir.display()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn ties() -> anyhow::Result<crate::registered::Ports> {
    let socket = jiyu_platform::paths::control_socket()?;
    let asked = async {
        let ports = client::ports(&socket).await?;
        Ok(crate::registered::Ports {
            ports: ports.into_iter().map(Into::into).collect(),
        })
    };
    client::or_offline(asked, || Ok(crate::registered::load())).await
}

async fn change_ties(change: jiyu_api::PortChange) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    let socket = jiyu_platform::paths::control_socket()?;
    client::or_offline(client::tie_ports(&socket, &change), || {
        let mut ports = crate::registered::load();
        ports.apply(change.clone());
        crate::registered::save(&ports)?;
        Ok(jiyu_core::state::tied(&ports))
    })
    .await
}

fn list_registered(ports: &crate::registered::Ports) -> ExitCode {
    if ports.ports.is_empty() {
        println!(
            "No port is tied to a directory. `jiyu register <port>` ties one, for a dev \
             server jiyu cannot see by itself."
        );
        return ExitCode::SUCCESS;
    }
    println!("Ports tied by hand, which get a URL whatever started them:");
    for entry in &ports.ports {
        println!("  {}\t{}", entry.port, entry.dir.display());
    }
    println!("`jiyu unregister <port>` unties one.");
    ExitCode::SUCCESS
}

async fn wait_for_url(port: u16) -> Waited {
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return Waited::NothingListens;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        let mut excluded = None;
        match client::servers(&socket).await {
            Ok(servers) => {
                if let Some(server) = servers.running.iter().find(|s| s.port == port) {
                    return Waited::Url(server.url.clone());
                }
                excluded = servers
                    .excluded
                    .into_iter()
                    .find(|s| s.port == port)
                    .map(|s| s.reason);
            }
            Err(err) if err.is::<client::NoAnswer>() => {
                return Waited::NoDaemon(crate::silence::Cause::read().say());
            }
            Err(_) => {}
        }
        if std::time::Instant::now() >= deadline {
            return excluded.map_or(Waited::NothingListens, Waited::NotAssigned);
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn the_json_list_of_ties_has_each_port_and_its_directory() {
        let mut ports = crate::registered::Ports::default();
        ports.add(3000, PathBuf::from("/src/shop"));
        ports.add(8080, PathBuf::from("/src/api"));
        assert_eq!(
            serde_json::to_value(&ports).unwrap(),
            serde_json::json!({
                "ports": [
                    { "port": 3000, "dir": "/src/shop" },
                    { "port": 8080, "dir": "/src/api" },
                ]
            })
        );
        assert_eq!(
            serde_json::to_value(crate::registered::Ports::default()).unwrap(),
            serde_json::json!({ "ports": [] })
        );
    }

    #[test]
    fn a_tie_made_without_a_daemon_says_so_rather_than_that_nothing_listens() {
        let cause = crate::silence::Cause::NeverInstalled.say();
        let said = waited_said(4000, &Waited::NoDaemon(cause.clone()));
        assert!(said.contains("The tie is saved"), "{said}");
        assert!(said.contains("daemon is not running"), "{said}");
        assert!(said.contains("port 4000"), "{said}");
        assert!(said.ends_with(&cause), "{said}");
        assert!(!said.contains("Nothing listens"), "{said}");
        let said = waited_said(4000, &Waited::NothingListens);
        assert!(said.starts_with("Nothing listens on 4000 yet"), "{said}");
    }

    #[test]
    fn a_tie_on_a_port_listed_as_not_assigned_says_why_rather_than_that_nothing_listens() {
        let said = waited_said(443, &Waited::NotAssigned("the jiyu daemon itself".into()));
        assert_eq!(
            said,
            "The tie is saved, but port 443 gets no URL: the jiyu daemon itself."
        );
        let said = waited_said(3000, &Waited::NotAssigned("still checking.".into()));
        assert_eq!(
            said,
            "The tie is saved, but port 3000 gets no URL: still checking."
        );
    }
}
