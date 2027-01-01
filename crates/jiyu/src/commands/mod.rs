#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use crate::{client, ls};

mod events;
mod ties;
mod trust;
mod urls;

pub use events::{watch, watch_output};
pub use ties::{register, unregister};
pub use trust::{ca_cert, ca_env, takes_up_the_new_ca, trust, untrust};
pub(crate) use urls::url_here;
pub use urls::{open, url};

async fn servers_of(socket: &std::path::Path) -> anyhow::Result<jiyu_api::Servers> {
    client::servers(socket).await.map_err(crate::silence::explained)
}

pub async fn ls(all: bool, json: bool) -> anyhow::Result<ExitCode> {
    let servers = servers_of(&jiyu_platform::paths::control_socket()?).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&servers)?);
    } else {
        print!("{}", ls::ls(&servers, all));
    }
    Ok(ExitCode::SUCCESS)
}

fn here() -> anyhow::Result<std::path::PathBuf> {
    let dir = std::env::current_dir()?;
    Ok(std::fs::canonicalize(&dir).unwrap_or(dir))
}

pub(crate) fn read_pick<T>(items: &[T]) -> anyhow::Result<Option<&T>> {
    use std::io::BufRead;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(picked(&answer, items))
}

fn picked<'a, T>(answer: &str, items: &'a [T]) -> Option<&'a T> {
    let number: usize = answer.trim().parse().ok()?;
    items.get(number.checked_sub(1)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_picks_by_the_number_it_was_shown_with() {
        let items = ["first", "second"];
        assert_eq!(picked("1\n", &items), Some(&"first"));
        assert_eq!(picked(" 2 \n", &items), Some(&"second"));
        for none in ["0\n", "3\n", "\n", "one\n", "-1\n"] {
            assert_eq!(picked(none, &items), None, "{none:?}");
        }
    }

    #[tokio::test]
    async fn a_socket_nobody_answers_ends_the_wait_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("jiyu.sock");
        let started = std::time::Instant::now();
        let err = client::servers(&socket).await.unwrap_err();
        assert!(err.is::<client::NoAnswer>(), "{err:#}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
