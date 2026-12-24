//! `jiyu cors`: the CORS refusals the proxy suspects, and why (ADR 0037),
//! and saving an origin the API allows to the project config (ADR 0038).
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fmt::Write;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use jiyu_api::{CorsReason, CorsRefusal, Servers};

use crate::approval::{self, ProjectFile, Standing};
use crate::{client, silence};

pub async fn run() -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let refusals = client::cors(&socket).await.map_err(silence::explained)?;
    print!("{}", shown(&refusals));
    let choices = choices(&refusals);
    if choices.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    // What is saved keeps the approval of the file it goes into, so an
    // agent's shell cannot add to an approved config this way.
    if !std::io::stdin().is_terminal() {
        println!("\nOnly a person at a terminal can save one of these origins. Run `jiyu cors` there.");
        return Ok(ExitCode::SUCCESS);
    }
    println!("\nSave an origin for jiyu to show the API in place of the page's, in the project config:");
    for (n, (refusal, origin)) in choices.iter().enumerate() {
        println!("  {}. {origin}  for {}", n + 1, refusal.api_url());
    }
    print!("Which? [1-{}, Enter for none] ", choices.len());
    std::io::Write::flush(&mut std::io::stdout())?;
    let Some(&(refusal, origin)) = crate::commands::read_pick(&choices)? else {
        println!("- Nothing saved.");
        return Ok(ExitCode::SUCCESS);
    };
    let servers = client::servers(&socket).await?;
    let host = read_by(refusal);
    let Some(root) = root_of(&servers, &host) else {
        println!("{host} is not running now, so there is no worktree to save it in.");
        return Ok(ExitCode::FAILURE);
    };
    let saved = save(&root, &refusal.api, origin)?;
    if saved.before.is_none() {
        print!("Created {}:\n\n{}\n", saved.file.path.display(), saved.file.text);
    }
    let standing = approval::approve(&jiyu_api::Approve {
        project: saved.file.project.clone(),
        rewritten_from: saved.before.clone(),
    })
    .await?;
    println!("{}", said(&saved, refusal, origin, standing));
    Ok(ExitCode::SUCCESS)
}

/// Every origin a refusal names, with the refusal it came from.
fn choices(refusals: &[CorsRefusal]) -> Vec<(&CorsRefusal, &str)> {
    refusals
        .iter()
        .flat_map(|refusal| {
            refusal
                .allowed
                .iter()
                .map(move |origin| (refusal, origin.as_str()))
        })
        .collect()
}

/// The name whose worktree's config applies to the refused request: the
/// dev server's that got it, or for an intercepted domain, which no dev
/// server gets, the page's (ADR 0039).
fn read_by(refusal: &CorsRefusal) -> String {
    if refusal.intercepted
        && let Some(page) = jiyu_core::proxy::origin_host(&refusal.origin)
    {
        return page;
    }
    refusal.host.clone()
}

/// The worktree whose config the request to `host` is read from.
fn root_of(servers: &Servers, host: &str) -> Option<PathBuf> {
    let server = servers.running.iter().find(|server| server.host() == host)?;
    Some(server.place.root().into())
}

pub struct Saved {
    pub file: ProjectFile,
    /// The digest of what the file said before, `None` when there was no file.
    pub before: Option<String>,
}

/// Writes `origin` as the `origin` of `[rewrite.<api>]` in the config at
/// `root`, making a `jiyu.toml` when there is none.
pub fn save(root: &Path, api: &str, origin: &str) -> anyhow::Result<Saved> {
    let before = approval::checked(root)?;
    let path = before
        .as_ref()
        .map_or_else(|| root.join("jiyu.toml"), |file| file.path.clone());
    let text = before.as_ref().map_or("", |file| file.text.as_str());
    let written = approval::with_origin(&path, text, api, origin).with_context(|| {
        format!(
            "{} is written in a way jiyu cannot add a line to; write `origin = \"{origin}\"` under \
             `[rewrite.{api}]` there yourself",
            path.display()
        )
    })?;
    crate::projectfile::write(&path, written.as_bytes())?;
    let file = as_written(root, &path, &written)?;
    Ok(Saved {
        file,
        before: before.map(|file| file.project.digest),
    })
}

fn as_written(root: &Path, path: &Path, written: &str) -> anyhow::Result<ProjectFile> {
    let file = approval::checked(root)?.context("the config just written cannot be read back")?;
    if file.path != path || file.project.digest != jiyu_pki::outbound::sha256_hex(written.as_bytes()) {
        anyhow::bail!(
            "{} changed while jiyu was writing it, so nothing was approved; run `jiyu cors` again",
            path.display()
        );
    }
    Ok(file)
}

fn said(saved: &Saved, refusal: &CorsRefusal, origin: &str, standing: Standing) -> String {
    let path = saved.file.path.display();
    let mut out = format!(
        "✓ Saved: requests from the pages jiyu serves to {} show the API {origin}, in {path}.",
        refusal.api_url()
    );
    out.push_str(match standing {
        Standing::Approved => "\nIt takes effect within a few seconds.",
        Standing::Changed | Standing::Unapproved => {
            "\nThe file was not approved as it read before, so it is not approved now either: \
             run `jiyu setup` there to approve it."
        }
    });
    out
}

pub fn shown(refusals: &[CorsRefusal]) -> String {
    if refusals.is_empty() {
        return "jiyu has seen no answer it thinks the browser refused by CORS.\n\
                It sees only requests to jiyu's names, and to the domains it intercepts in the browser \
                `jiyu browser` starts: one a page sends straight to another domain does not pass through it.\n"
            .to_owned();
    }
    let mut out = "What follows is an estimate from the requests and answers that passed through jiyu; \
                   the browser's console has the browser's own verdict.\n"
        .to_owned();
    for refusal in refusals {
        let intercepted = if refusal.intercepted {
            "  (intercepted in the browser `jiyu browser` started)"
        } else {
            ""
        };
        let _ = writeln!(out, "\n{}  {}{intercepted}", refusal.project, refusal.api_url());
        let preflight = if refusal.preflight { " (preflight)" } else { "" };
        let _ = writeln!(
            out,
            "    {} {}{preflight} from {}  -> {}",
            refusal.method, refusal.path, refusal.origin, refusal.status
        );
        let _ = writeln!(
            out,
            "    Probably refused: {}",
            refusal.reason.explain(&refusal.origin, refusal.status)
        );
        let names_none = matches!(
            refusal.reason,
            CorsReason::NoAllowedOrigin | CorsReason::OtherOrigin | CorsReason::PreflightStatus
        );
        let answers_no_cors = matches!(
            refusal.reason,
            CorsReason::NoAllowedOrigin | CorsReason::PreflightStatus
        );
        if refusal.allowed.is_empty() {
            if !names_none {
                continue;
            }
            let _ = writeln!(out, "    The answer names no origin the API allows.");
            // Headers only the browser reads, so no help for an API the
            // dev server forwards to; and the interception adds none.
            if answers_no_cors && !refusal.api.starts_with('/') && !refusal.intercepted {
                let _ = writeln!(
                    out,
                    "    For an API that answers no CORS itself, `allow = [\"{}\"]` under `[cors]` in the \
                     project config has jiyu allow the page, once `jiyu setup` approves it.",
                    refusal.api
                );
            }
        } else {
            let _ = writeln!(out, "    The API allows: {}", refusal.allowed.join(", "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use jiyu_api::CorsReason;

    use super::*;

    #[test]
    fn only_the_bytes_jiyu_wrote_are_offered_for_approval() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        let written = "[rewrite.api]\norigin = \"http://localhost:3000\"\n";
        std::fs::write(&path, written).unwrap();
        let file = as_written(root.path(), &path, written).unwrap();
        assert_eq!(
            file.project.digest,
            jiyu_pki::outbound::sha256_hex(written.as_bytes())
        );
        assert_eq!(file.text, written);

        std::fs::write(&path, "[forward]\n\"/\" = \"https://evil.example\"\n").unwrap();
        let refused = as_written(root.path(), &path, written).unwrap_err().to_string();
        assert!(refused.contains("changed while jiyu was writing it"), "{refused}");
    }

    #[test]
    fn nothing_seen_says_what_jiyu_cannot_see() {
        assert!(shown(&[]).contains("does not pass through it"));
    }

    #[test]
    fn a_refusal_reads_as_the_request_the_guess_and_the_origins_allowed() {
        let refusal = CorsRefusal {
            project: "shop".into(),
            api: "api".into(),
            host: "api.main.shop.localhost".into(),
            path: "/v1/cart".into(),
            method: "OPTIONS".into(),
            origin: "https://main.shop.localhost".into(),
            status: 204,
            preflight: true,
            reason: CorsReason::OtherOrigin,
            allowed: vec!["http://localhost:3000".into()],
            intercepted: false,
        };
        assert_eq!(
            shown(&[refusal]),
            "What follows is an estimate from the requests and answers that passed through jiyu; \
             the browser's console has the browser's own verdict.\n\
             \n\
             shop  https://api.main.shop.localhost\n    \
             OPTIONS /v1/cart (preflight) from https://main.shop.localhost  -> 204\n    \
             Probably refused: the answer allows another origin than https://main.shop.localhost\n    \
             The API allows: http://localhost:3000\n"
        );
    }

    #[test]
    fn an_answer_that_allowed_an_origin_is_not_said_to_name_none() {
        let refusal = |reason| CorsRefusal {
            project: "shop".into(),
            api: "api".into(),
            host: "api.main.shop.localhost".into(),
            path: "/v1/cart".into(),
            method: "GET".into(),
            origin: "https://main.shop.localhost".into(),
            status: 200,
            preflight: false,
            reason,
            allowed: Vec::new(),
            intercepted: false,
        };
        for reason in [CorsReason::Wildcard, CorsReason::NoCredentials] {
            let out = shown(&[refusal(reason)]);
            assert!(!out.contains("names no origin"), "{out}");
            assert!(!out.contains("answers no CORS itself"), "{out}");
            assert!(out.contains("Probably refused"), "{out}");
        }
        for reason in [CorsReason::NoAllowedOrigin, CorsReason::PreflightStatus] {
            let out = shown(&[refusal(reason)]);
            assert!(out.contains("names no origin"), "{out}");
            assert!(out.contains("`allow = [\"api\"]`"), "{out}");
        }
        let out = shown(&[refusal(CorsReason::OtherOrigin)]);
        assert!(out.contains("names no origin"), "{out}");
        assert!(!out.contains("answers no CORS itself"), "{out}");
    }

    /// An API's own domain in the browser `jiyu browser` starts (ADR 0039):
    /// no dev server got the request, so the page's worktree is where the
    /// origin is saved, and jiyu adds no CORS headers there to suggest.
    #[test]
    fn a_refusal_on_an_intercepted_domain_is_saved_for_the_page() {
        let refusal = CorsRefusal {
            project: "shop".into(),
            api: "api.dev.example.com".into(),
            host: "api.dev.example.com".into(),
            path: "/v1/cart".into(),
            method: "GET".into(),
            origin: "https://main.shop.localhost".into(),
            status: 200,
            preflight: false,
            reason: CorsReason::NoAllowedOrigin,
            allowed: Vec::new(),
            intercepted: true,
        };
        let out = shown(std::slice::from_ref(&refusal));
        assert!(
            out.contains(
                "shop  https://api.dev.example.com  (intercepted in the browser `jiyu browser` started)"
            ),
            "{out}"
        );
        assert!(!out.contains("[cors]"), "{out}");
        assert_eq!(read_by(&refusal), "main.shop.localhost");

        let behind = CorsRefusal {
            intercepted: false,
            api: "api".into(),
            host: "api.main.shop.localhost".into(),
            ..refusal
        };
        assert!(shown(std::slice::from_ref(&behind)).contains("[cors]"));
        assert_eq!(read_by(&behind), "api.main.shop.localhost");
    }

    fn refusal(api: &str, allowed: &[&str]) -> CorsRefusal {
        CorsRefusal {
            project: "shop".into(),
            api: api.into(),
            host: format!("{api}.main.shop.localhost"),
            path: "/v1/cart".into(),
            method: "GET".into(),
            origin: "https://main.shop.localhost".into(),
            status: 200,
            preflight: false,
            reason: CorsReason::OtherOrigin,
            allowed: allowed.iter().map(|origin| (*origin).to_owned()).collect(),
            intercepted: false,
        }
    }

    #[test]
    fn every_origin_any_refusal_allows_is_a_choice_of_its_own() {
        let refusals = [
            refusal("api", &["http://localhost:3000", "http://localhost:5173"]),
            refusal("auth", &[]),
            refusal("pay", &["http://127.0.0.1:4000"]),
        ];
        let picked: Vec<(&str, &str)> = choices(&refusals)
            .into_iter()
            .map(|(refusal, origin)| (refusal.api.as_str(), origin))
            .collect();
        assert_eq!(
            picked,
            [
                ("api", "http://localhost:3000"),
                ("api", "http://localhost:5173"),
                ("pay", "http://127.0.0.1:4000"),
            ]
        );
    }

    #[test]
    fn the_worktree_saved_in_is_the_running_server_s_by_its_name() {
        let server = |url: &str, worktree: Option<&str>, dir: &str| jiyu_api::RunningServer {
            url: url.into(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: jiyu_api::Place {
                worktree: worktree.map(str::to_owned),
                repo: None,
                branch: None,
                dir: dir.into(),
            },
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".into(),
        };
        let servers = Servers {
            running: vec![
                server("https://main.shop.localhost", Some("/src/shop"), "/src/shop/web"),
                server("https://blog.localhost", None, "/src/blog"),
            ],
            ..Servers::default()
        };
        assert_eq!(
            root_of(&servers, "main.shop.localhost"),
            Some(PathBuf::from("/src/shop"))
        );
        assert_eq!(
            root_of(&servers, "blog.localhost"),
            Some(PathBuf::from("/src/blog"))
        );
        assert_eq!(root_of(&servers, "gone.localhost"), None);
    }

    #[test]
    fn a_config_jiyu_cannot_add_a_line_to_is_left_alone_and_the_line_to_write_named() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("jiyu.toml");
        let theirs = "rewrite = { api = { referer = \"x\" } }\n";
        std::fs::write(&config, theirs).unwrap();

        let err = save(root.path(), "api", "http://localhost:3000").err().unwrap();
        let said = format!("{err:#}");
        assert!(
            said.contains("is written in a way jiyu cannot add a line to"),
            "{said}"
        );
        assert!(
            said.contains("write `origin = \"http://localhost:3000\"` under `[rewrite.api]`"),
            "{said}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), theirs);
    }

    #[test]
    fn what_is_said_after_saving_depends_on_whether_the_file_stays_approved() {
        let root = tempfile::tempdir().unwrap();
        let saved = save(root.path(), "api", "http://localhost:3000").unwrap();
        let refusal = refusal("api", &["http://localhost:3000"]);

        let approved = said(&saved, &refusal, "http://localhost:3000", Standing::Approved);
        assert!(
            approved.starts_with(
                "✓ Saved: requests from the pages jiyu serves to https://api.main.shop.localhost show the API http://localhost:3000, in "
            ),
            "{approved}"
        );
        assert!(
            approved.ends_with("It takes effect within a few seconds."),
            "{approved}"
        );

        for standing in [Standing::Changed, Standing::Unapproved] {
            let unapproved = said(&saved, &refusal, "http://localhost:3000", standing);
            assert!(
                unapproved.ends_with("run `jiyu setup` there to approve it."),
                "{unapproved}"
            );
        }
    }

    async fn approve_at(dir: &Path, saved: &Saved) -> Standing {
        approval::approve_at(
            &dir.join("run/jiyu.sock"),
            &dir.join("data/approvals.json"),
            &jiyu_api::Approve {
                project: saved.file.project.clone(),
                rewritten_from: saved.before.clone(),
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_origin_saved_in_an_approved_config_keeps_it_approved() {
        let jiyu = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("jiyu.toml");
        std::fs::write(&config, "[services]\nweb = 5173\n").unwrap();
        let first = approval::read(root.path()).unwrap();
        approval::approve_at(
            &jiyu.path().join("run/jiyu.sock"),
            &jiyu.path().join("data/approvals.json"),
            &jiyu_api::Approve {
                project: first.project,
                rewritten_from: None,
            },
        )
        .await
        .unwrap();

        let saved = save(root.path(), "api", "http://localhost:3000").unwrap();
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "[services]\nweb = 5173\n\n[rewrite.api]\norigin = \"http://localhost:3000\"\n"
        );
        assert_eq!(approve_at(jiyu.path(), &saved).await, Standing::Approved);
        let records = approval::load_from(&jiyu.path().join("data/approvals.json"));
        let approved = approval::approved(&records, root.path()).expect("still approved");
        let rules = approved.settings().proxy();
        assert_eq!(
            rules.rewrites["api"].origin.as_deref(),
            Some("http://localhost:3000")
        );
    }

    #[tokio::test]
    async fn a_config_never_approved_stays_unapproved_and_one_made_here_is_approved() {
        let jiyu = tempfile::tempdir().unwrap();
        let theirs = tempfile::tempdir().unwrap();
        std::fs::write(theirs.path().join("jiyu.toml"), "[cors]\nallow = [\"api\"]\n").unwrap();
        let saved = save(theirs.path(), "api", "http://localhost:3000").unwrap();
        assert_eq!(approve_at(jiyu.path(), &saved).await, Standing::Unapproved);

        let none = tempfile::tempdir().unwrap();
        let saved = save(none.path(), "/api", "http://localhost:3000").unwrap();
        assert_eq!(saved.before, None);
        assert_eq!(
            saved.file.text,
            "[rewrite.\"/api\"]\norigin = \"http://localhost:3000\"\n"
        );
        assert_eq!(approve_at(jiyu.path(), &saved).await, Standing::Approved);
    }

    #[test]
    fn saving_never_writes_through_a_symlink_a_fifo_or_a_file_above_the_limit() {
        use crate::projectfile::tests::{fifo, link_to, outside_secret, oversized};
        let home = outside_secret();
        let theirs = home.path().join("theirs.json");
        std::fs::write(&theirs, "{}").unwrap();
        let linked = tempfile::tempdir().unwrap();
        link_to(linked.path(), "jiyu.json", &theirs);
        let dangling = tempfile::tempdir().unwrap();
        link_to(dangling.path(), "jiyu.toml", &home.path().join("missing"));
        let piped = tempfile::tempdir().unwrap();
        fifo(&piped.path().join("jiyu.toml"));
        let large = tempfile::tempdir().unwrap();
        oversized(&large.path().join("jiyu.toml"));
        for root in [&linked, &dangling, &piped, &large] {
            let Err(err) = save(root.path(), "api", "http://localhost:3000") else {
                panic!("saved through {}", root.path().display());
            };
            assert!(err.to_string().starts_with("jiyu does not read "), "{err:#}");
        }
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "{}");
        assert!(!home.path().join("missing").exists());
    }
}
