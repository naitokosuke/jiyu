#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use super::servers_of;
use crate::{client, watch};

pub async fn watch() -> anyhow::Result<ExitCode> {
    use std::io::{BufRead, IsTerminal};

    let socket = jiyu_platform::paths::control_socket()?;
    let mut picks = watch::Picks::default();
    let servers = servers_of(&socket).await?;
    print!("{}", watch::watch_list(&servers, &mut picks));

    let (line_tx, mut lines) = tokio::sync::mpsc::unbounded_channel();
    if std::io::stdin().is_terminal() {
        println!("\n{}", watch::WATCH_HELP);
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if line_tx.send(line).is_err() {
                    return;
                }
            }
        });
    } else {
        drop(line_tx);
    }
    println!("Watching for changes (Ctrl+C to stop)…");

    let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let stream_socket = socket.clone();
    let stream =
        tokio::spawn(
            async move { client::events(&stream_socket, |event| event_tx.send(event).is_ok()).await },
        );
    let mut reading = true;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(streamed) => print!("{}", watch_output(&streamed, &socket, &mut picks).await?),
                None => break,
            },
            line = lines.recv(), if reading => match line {
                Some(line) => {
                    if let Some(command) = watch::watch_command(&line) {
                        pick(command, &mut picks, &socket).await?;
                    }
                }
                None => reading = false,
            },
        }
    }
    stream_ended(stream.await?)?;
    crate::report::error(
        "The jiyu daemon closed the connection; `jiyu doctor` says whether it is still running.",
    );
    Ok(ExitCode::FAILURE)
}

fn stream_ended(ended: anyhow::Result<()>) -> anyhow::Result<()> {
    match ended {
        Err(err) if err.is::<hyper::Error>() => Ok(()),
        ended => ended,
    }
}

pub async fn watch_output(
    streamed: &jiyu_api::Streamed,
    socket: &std::path::Path,
    picks: &mut watch::Picks,
) -> anyhow::Result<String> {
    match streamed {
        jiyu_api::Streamed::Event(event) => Ok(format!("{}\n", watch::watch_event_line(event, picks))),
        jiyu_api::Streamed::Lagged(lagged) => {
            let servers = servers_of(socket).await?;
            Ok(format!(
                "{}\n{}",
                watch::lagged_line(*lagged),
                watch::watch_list(&servers, picks)
            ))
        }
    }
}

async fn pick(
    command: watch::WatchCommand,
    picks: &mut watch::Picks,
    socket: &std::path::Path,
) -> anyhow::Result<()> {
    use watch::WatchCommand;
    let chosen = |number: usize| {
        let url = picks.get(number).map(str::to_owned);
        if url.is_none() {
            println!("No URL has the number {number}.");
        }
        url
    };
    match command {
        WatchCommand::Copy(number) => {
            if let Some(url) = chosen(number) {
                let url = url.as_str();
                match jiyu_platform::desktop::copy(url) {
                    Ok(()) => println!("Copied {url}"),
                    Err(err) => println!("Copying failed: {err}"),
                }
            }
        }
        WatchCommand::Open(number) => {
            if let Some(url) = chosen(number) {
                let url = url.as_str();
                match jiyu_platform::desktop::open(url) {
                    Ok(()) => println!("Opened {url}"),
                    Err(err) => println!("Opening failed: {err}"),
                }
            }
        }
        WatchCommand::List => {
            let servers = servers_of(socket).await?;
            print!("{}", watch::watch_list(&servers, picks));
        }
        WatchCommand::Help => println!("{}", watch::WATCH_HELP),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[tokio::test]
    async fn an_event_is_one_line_with_the_number_that_picks_its_url() {
        let event = jiyu_api::Event::Assigned {
            url: "https://main.shop.localhost".to_owned(),
            first: false,
        };
        let line = watch_output(
            &jiyu_api::Streamed::Event(event),
            Path::new("/nonexistent/jiyu.sock"),
            &mut watch::Picks::default(),
        )
        .await
        .unwrap();
        assert_eq!(line, "[1] + https://main.shop.localhost\n");
    }

    #[tokio::test]
    async fn an_event_stream_the_daemon_cuts_off_reads_as_the_daemon_closing_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("jiyu.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                      transfer-encoding: chunked\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let ended = client::events(&socket, |_| true).await;
        assert!(ended.is_err(), "a cut-off stream is an error to hyper");
        stream_ended(ended).expect("and the daemon closing the connection to watch");

        let refused = client::events(&tmp.path().join("none.sock"), |_| true).await;
        assert!(
            stream_ended(refused).is_err(),
            "no daemon at all is still an error"
        );
    }
}
