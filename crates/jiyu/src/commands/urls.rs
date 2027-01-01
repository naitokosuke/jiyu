#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use super::{read_pick, servers_of};
use crate::url::{self, UrlChoice};
use crate::{cli, client};

const URL_UNAVAILABLE: u8 = 3;
const URL_NOT_HERE: u8 = 4;
const URL_AMBIGUOUS: u8 = 5;

pub async fn url(all: bool, wait: Option<u64>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let here = jiyu_detect::git::place(&std::env::current_dir()?);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(wait.unwrap_or(0).min(86_400));
    loop {
        let servers = match client::servers(&socket).await {
            Ok(servers) => servers,
            Err(err) if err.is::<client::NoAnswer>() => {
                crate::report::failure(&crate::silence::explained(err));
                return Ok(ExitCode::from(URL_UNAVAILABLE));
            }
            Err(err) => return Err(crate::silence::explained(err)),
        };
        if let Some(blocked) = cli::unreachable(&servers) {
            eprintln!("{}", blocked.with_cause);
            return Ok(ExitCode::from(URL_UNAVAILABLE));
        }
        let choice = url::url(&servers, &here, all);
        let waits = matches!(choice, UrlChoice::Nothing | UrlChoice::StoppedOnly(_));
        if !waits || std::time::Instant::now() >= deadline {
            return Ok(said_url(choice));
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
}

fn said_url(choice: UrlChoice) -> ExitCode {
    match choice {
        UrlChoice::Urls(urls) => {
            for url in urls {
                println!("{url}");
            }
            ExitCode::SUCCESS
        }
        UrlChoice::StoppedOnly(urls) => {
            let kept = if urls.len() == 1 {
                "Its URL is kept while it is stopped:"
            } else {
                "These URLs are kept while they are stopped:"
            };
            eprintln!("No dev server is running here. {kept}");
            print_urls(&urls);
            ExitCode::from(URL_NOT_HERE)
        }
        UrlChoice::Ambiguous(urls) => {
            eprintln!("Several dev servers run here; run this in one's directory, or pass --all:");
            print_urls(&urls);
            ExitCode::from(URL_AMBIGUOUS)
        }
        UrlChoice::Nothing => {
            eprintln!(
                "No dev server is running here. Start one here, or run `jiyu ls` to see what runs elsewhere."
            );
            ExitCode::from(URL_NOT_HERE)
        }
    }
}

fn print_urls(urls: &[String]) {
    for url in urls {
        eprintln!("  {url}");
    }
}

pub async fn open() -> anyhow::Result<ExitCode> {
    let Some(url) = url_here().await? else {
        return Ok(ExitCode::FAILURE);
    };
    let (printed, failed) = after_opening(&url, jiyu_platform::desktop::open(&url));
    println!("{printed}");
    match failed {
        None => Ok(ExitCode::SUCCESS),
        Some(said) => {
            crate::report::error(said);
            Ok(ExitCode::FAILURE)
        }
    }
}

fn after_opening(url: &str, opened: std::io::Result<()>) -> (&str, Option<String>) {
    let failed = opened
        .err()
        .map(|err| format!("No browser was opened ({err}); open the URL above yourself."));
    (url, failed)
}

pub(crate) async fn url_here() -> anyhow::Result<Option<String>> {
    let servers = servers_of(&jiyu_platform::paths::control_socket()?).await?;
    if let Some(blocked) = cli::unreachable(&servers) {
        eprintln!("{}", blocked.with_cause);
        if blocked.reach == jiyu_core::health::Reach::Nobody {
            return Ok(None);
        }
    }
    let here = jiyu_detect::git::place(&std::env::current_dir()?);
    let Opening { said, what } = opening(url::url(&servers, &here, false));
    if let Some(said) = said {
        eprintln!("{said}");
    }
    match what {
        Open::Url(url) => Ok(Some(url)),
        Open::OneOf(urls) => choose(&urls),
        Open::Nothing => Ok(None),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Opening {
    said: Option<String>,
    what: Open,
}

#[derive(Debug, PartialEq, Eq)]
enum Open {
    Url(String),
    OneOf(Vec<String>),
    Nothing,
}

fn opening(choice: UrlChoice) -> Opening {
    let said = |text: &str| Some(text.to_owned());
    match choice {
        UrlChoice::Urls(urls) => Opening {
            said: None,
            what: urls.into_iter().next().map_or(Open::Nothing, Open::Url),
        },
        UrlChoice::Ambiguous(urls) => Opening {
            said: None,
            what: Open::OneOf(urls),
        },
        UrlChoice::StoppedOnly(urls) => Opening {
            said: said(
                "No dev server is running here. Its URL is kept, and opening it gives jiyu's \
                 page, which turns into the app by itself when the dev server answers.",
            ),
            what: match urls.as_slice() {
                [only] => Open::Url(only.clone()),
                _ => Open::OneOf(urls),
            },
        },
        UrlChoice::Nothing => Opening {
            said: said(
                "No dev server is running here, and no URL is kept for this directory.\n\
                 Start a dev server here, or run `jiyu ls` to see what runs elsewhere.",
            ),
            what: Open::Nothing,
        },
    }
}

fn choose(urls: &[String]) -> anyhow::Result<Option<String>> {
    use std::io::{IsTerminal, Write};
    for (i, url) in urls.iter().enumerate() {
        eprintln!("  {}. {url}", i + 1);
    }
    if !std::io::stdin().is_terminal() {
        eprintln!("Run this in a terminal to choose one.");
        return Ok(None);
    }
    eprint!("Open which? [1-{}] ", urls.len());
    std::io::stderr().flush()?;
    Ok(read_pick(urls)?.cloned())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use jiyu_api::{Place, RunningServer, Servers};

    use super::*;

    #[test]
    fn only_a_url_that_answers_here_is_a_success() {
        let url = || vec!["https://main.shop.localhost".to_owned()];
        let code = |choice| format!("{:?}", said_url(choice));
        let is = |code: u8| format!("{:?}", ExitCode::from(code));
        assert_eq!(code(UrlChoice::Urls(url())), is(0));
        assert_eq!(code(UrlChoice::StoppedOnly(url())), is(URL_NOT_HERE));
        assert_eq!(code(UrlChoice::Nothing), is(URL_NOT_HERE));
        assert_eq!(code(UrlChoice::Ambiguous(url())), is(URL_AMBIGUOUS));
    }

    #[test]
    fn the_url_is_printed_whether_or_not_a_browser_opened() {
        let url = "https://main.shop.localhost";
        assert_eq!(after_opening(url, Ok(())), (url, None));

        let missing = std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "running xdg-open: No such file or directory (os error 2)",
        );
        let (printed, failed) = after_opening(url, Err(missing));
        assert_eq!(printed, url);
        let failed = failed.expect("a browser that did not open is said");
        assert!(failed.contains("No browser was opened"), "{failed}");
        assert!(failed.contains("xdg-open"), "{failed}");
    }

    fn running(worktree: Option<&Path>, branch: Option<&str>) -> Servers {
        let dir = worktree.map_or_else(|| PathBuf::from("/src/scratch"), Path::to_path_buf);
        Servers {
            running: vec![RunningServer {
                url: "https://fix-cart.shop.localhost".into(),
                collides_with: None,
                branch_now: None,
                rejected: None,
                refused_upgrade: None,
                network_url: None,
                place: Place {
                    worktree: worktree.map(|w| w.display().to_string()),
                    repo: Some("shop".into()),
                    branch: branch.map(str::to_owned),
                    dir: dir.display().to_string(),
                },
                pid: 1,
                pids: vec![1],
                port: 5173,
                process_name: "node".into(),
            }],
            ..Servers::default()
        }
    }

    #[test]
    fn open_reaches_the_url_this_worktree_keeps_while_it_is_stopped() {
        let url = "https://ruby.worktree-shop.localhost";
        let kept = opening(UrlChoice::StoppedOnly(vec![url.into()]));
        assert_eq!(kept.what, Open::Url(url.into()));
        let said = kept.said.expect("the user is told what they will see");
        assert!(said.contains("No dev server is running here."), "{said}");
        assert!(said.contains("jiyu's page"), "{said}");

        let several = vec!["https://web.shop.localhost".to_owned(), url.to_owned()];
        assert_eq!(
            opening(UrlChoice::StoppedOnly(several.clone())).what,
            Open::OneOf(several)
        );
    }

    #[test]
    fn open_offers_no_other_worktrees_url() {
        let shop = jiyu_core::server::Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from("/src/shop"),
            origin: jiyu_core::name::Origin::Plain { dir: String::new() },
            device: None,
        };
        let elsewhere = running(Some(Path::new("/src/other")), Some("main"));
        let here = crate::url::url(&elsewhere, &shop, false);
        assert_eq!(here, UrlChoice::Nothing, "nothing of this worktree's is running");

        let nothing = opening(here);
        assert_eq!(nothing.what, Open::Nothing);
        let said = nothing.said.expect("why there is nothing to open");
        assert!(!said.contains("https://"), "no other worktree's URL: {said}");
        assert!(said.contains("`jiyu ls`"), "where the others are: {said}");
    }
}
