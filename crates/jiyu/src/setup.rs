//! `jiyu setup`: shows a project's config and records the user's approval
//! of it (ADR 0016, ADR 0031).
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fmt::Write;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jiyu_core::unified::Route;

use crate::approval::{self, ProjectFile, Standing};
use crate::config::{ProjectConfig, Unreadable};
use crate::init::Asker;
use crate::projectfile::Refused;

pub async fn setup() -> anyhow::Result<ExitCode> {
    let root = approval::root(&std::env::current_dir()?);
    let (file, settings) = match examined(&root) {
        Ok(Some(examined)) => examined,
        Ok(None) => {
            println!(
                "{} has no jiyu.toml or jiyu.json, so there is nothing to approve.",
                root.display()
            );
            return Ok(ExitCode::SUCCESS);
        }
        Err(refused) => {
            println!("{refused}");
            return Ok(ExitCode::FAILURE);
        }
    };
    let standing = approval::current().await?.standing(&file.project);
    print!("{}", shown(&file, &settings, standing));
    if standing == Standing::Approved {
        return Ok(ExitCode::SUCCESS);
    }
    // Someone else's settings are what is being let in, so an agent's
    // shell, or a script, cannot say yes for the user.
    if !std::io::stdin().is_terminal() {
        println!("Not approved: only a person at a terminal can approve it. Run `jiyu setup` there.");
        return Ok(ExitCode::FAILURE);
    }
    if !Asker::new(false).explicit_yes("Approve it as shown?")? {
        println!("- Not approved. What it sets that needs approval stays off.");
        return Ok(ExitCode::FAILURE);
    }
    approval::approve(&jiyu_api::Approve {
        project: file.project,
        rewritten_from: None,
    })
    .await?;
    println!("✓ Approved. If the file changes, `jiyu ls` says so, and `jiyu setup` approves it again.");
    Ok(ExitCode::SUCCESS)
}

enum Unapprovable {
    Refused(Refused),
    NotUtf8(PathBuf),
    Unreadable(PathBuf, Unreadable),
}

impl std::fmt::Display for Unapprovable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refused) => write!(
                f,
                "Not approved: {refused}. Make it a regular file of at most {} KiB in the worktree, then run `jiyu setup` again.",
                crate::projectfile::LIMIT / 1024
            ),
            Self::NotUtf8(path) => write!(
                f,
                "Not approved: {} is not valid UTF-8, so what it says cannot be shown exactly. Save it as UTF-8, then run `jiyu setup` again.",
                path.display()
            ),
            Self::Unreadable(path, why) => write!(
                f,
                "Not approved: {} does not read as a project config: {}. Fix it, then run `jiyu setup` again.",
                path.display(),
                escaped(&why.to_string())
            ),
        }
    }
}

fn examined(root: &Path) -> Result<Option<(ProjectFile, ProjectConfig)>, Unapprovable> {
    let Some((path, bytes)) = crate::projectfile::read(root).map_err(Unapprovable::Refused)? else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Err(Unapprovable::NotUtf8(path));
    };
    let settings = match crate::config::read_project_settings(&path, text) {
        Ok(settings) => settings,
        Err(why) => return Err(Unapprovable::Unreadable(path, why)),
    };
    Ok(Some((approval::file_of(root, path, &bytes), settings)))
}

fn shown(file: &ProjectFile, settings: &ProjectConfig, standing: Standing) -> String {
    let path = file.path.display();
    let mut out = match standing {
        Standing::Approved => return format!("{path} is approved as it reads now.\n"),
        Standing::Changed => format!("{path} changed since it was approved. It reads:\n\n"),
        Standing::Unapproved => format!("{path} reads:\n\n"),
    };
    for line in file.text.lines() {
        let _ = writeln!(out, "    {}", escaped(line));
    }
    out.push('\n');
    out.push_str(&turned_on(settings));
    if file.text.chars().any(disguises) {
        let _ = writeln!(
            out,
            "\n! {path} contains characters that can make text display differently from what jiyu reads \
             (bidirectional controls or zero-width characters). They are shown escaped above; \
             go by the summary, not by how the file looks in an editor."
        );
    }
    out.push('\n');
    out
}

fn turned_on(settings: &ProjectConfig) -> String {
    if !settings.needs_approval() {
        return "Approving it turns on nothing: it sets nothing that needs approval.\n".to_owned();
    }
    let mut out = String::from("Approving it turns on:\n");
    if let Some(origin) = &settings.unified_origin.origin {
        let unified = &settings.unified_origin;
        let mut entries = vec![
            format!("origin {}", escaped(origin)),
            format!(
                "route {}",
                match unified.route {
                    Route::Path => "path",
                    Route::Domain => "domain",
                }
            ),
        ];
        entries.extend(unified.paths.iter().map(|path| format!("path {}", escaped(path))));
        entries.extend(
            unified
                .callbacks
                .iter()
                .map(|callback| format!("callback {}", escaped(callback))),
        );
        kind(
            &mut out,
            "Unified origin: jiyu takes the origin's port, and every worktree's requests to the API \
             reach it as coming from that origin, with the responses and cookies rewritten back for each worktree.",
            entries,
        );
    }
    if !settings.intercept.is_empty() {
        kind(
            &mut out,
            "Interception: the browser `jiyu browser` starts trusts a certificate jiyu makes for each of these \
             domains, and every request it sends to them passes through jiyu in clear.",
            settings.intercept.iter().map(|domain| escaped(domain)),
        );
    }
    if !settings.forward.is_empty() {
        kind(
            &mut out,
            "Forwards: requests for each of these paths on the worktree's names, with the user's cookies, \
             go to the URL beside it instead of the dev server.",
            settings
                .forward
                .iter()
                .map(|(path, upstream)| format!("{} -> {}", escaped(path), escaped(upstream))),
        );
    }
    let rewrites: Vec<String> = settings
        .rewrite
        .iter()
        .filter(|(_, rewrite)| !rewrite.is_empty())
        .map(|(api, rewrite)| {
            let mut entry = escaped(api);
            if let Some(origin) = &rewrite.origin {
                let _ = write!(entry, ": Origin {}", escaped(origin));
            }
            if let Some(referer) = &rewrite.referer {
                let _ = write!(
                    entry,
                    "{} Referer {}",
                    if rewrite.origin.is_some() { "," } else { ":" },
                    escaped(referer)
                );
            }
            entry
        })
        .collect();
    if !rewrites.is_empty() {
        kind(
            &mut out,
            "Rewrites: requests to each of these APIs reach it with the Origin and Referer beside it \
             in place of the page's.",
            rewrites,
        );
    }
    if !settings.cors.allow.is_empty() {
        kind(
            &mut out,
            "CORS: jiyu tells the browser that each of these APIs lets the pages jiyu serves read its \
             responses, with credentials.",
            settings.cors.allow.iter().map(|api| escaped(api)),
        );
    }
    out
}

fn kind(out: &mut String, sentence: &str, entries: impl IntoIterator<Item = String>) {
    let _ = writeln!(out, "\n  {sentence}");
    for entry in entries {
        let _ = writeln!(out, "      {entry}");
    }
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ' '..='~' => out.push(c),
            _ => {
                let _ = write!(out, "{}", c.escape_unicode());
            }
        }
    }
    out
}

fn disguises(c: char) -> bool {
    matches!(
        c,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> ProjectFile {
        ProjectFile {
            path: "/src/shop/jiyu.toml".into(),
            text: text.into(),
            project: approval::Project {
                root: "/src/shop".into(),
                repository: None,
                digest: "a".into(),
            },
        }
    }

    fn shown_unapproved(text: &str) -> String {
        let file = file(text);
        let settings = crate::config::read_project_settings(&file.path, &file.text).unwrap();
        shown(&file, &settings, Standing::Unapproved)
    }

    #[test]
    fn the_whole_file_is_shown_before_it_is_approved() {
        let file = file("[services]\nweb = 5173\n");
        let settings = ProjectConfig::default();
        assert_eq!(
            shown(&file, &settings, Standing::Unapproved),
            "/src/shop/jiyu.toml reads:\n\n    [services]\n    web = 5173\n\n\
             Approving it turns on nothing: it sets nothing that needs approval.\n\n"
        );
        assert!(
            shown(&file, &settings, Standing::Changed)
                .starts_with("/src/shop/jiyu.toml changed since it was approved.")
        );
        assert_eq!(
            shown(&file, &settings, Standing::Approved),
            "/src/shop/jiyu.toml is approved as it reads now.\n",
            "nothing to read through again"
        );
    }

    #[test]
    fn an_intercepted_domain_is_summarized_with_what_it_lets_the_project_do() {
        let out = shown_unapproved("intercept = [\"accounts.google.com\"]\n\n[services]\nweb = 5173\n");
        assert!(
            out.ends_with(
                "Approving it turns on:\n\n  Interception: the browser `jiyu browser` starts trusts a certificate \
                 jiyu makes for each of these domains, and every request it sends to them passes through jiyu \
                 in clear.\n      accounts.google.com\n\n"
            ),
            "{out}"
        );
        assert!(!out.contains("! /src/shop/jiyu.toml contains"), "{out}");
    }

    #[test]
    fn every_kind_that_needs_approval_is_listed_with_its_values() {
        let out = shown_unapproved(
            "intercept = [\"api.example.com\"]\n\
             [unified_origin]\norigin = \"http://localhost:3000\"\npaths = [\"/api\"]\ncallbacks = [\"/callback\"]\n\
             [forward]\n\"/api\" = \"https://dev-api.example.com\"\n\
             [rewrite.api]\norigin = \"http://localhost:3000\"\nreferer = \"http://localhost:3000/\"\n\
             [rewrite.other]\nreferer = \"http://localhost:4000/\"\n\
             [cors]\nallow = [\"api\"]\n",
        );
        let summary = &out[out.find("Approving it turns on:").expect(&out)..];
        for line in [
            "  Unified origin: jiyu takes the origin's port",
            "      origin http://localhost:3000\n      route path\n      path /api\n      callback /callback\n",
            "  Interception: ",
            "      api.example.com\n",
            "  Forwards: ",
            "      /api -> https://dev-api.example.com\n",
            "  Rewrites: ",
            "      api: Origin http://localhost:3000, Referer http://localhost:3000/\n",
            "      other: Referer http://localhost:4000/\n",
            "  CORS: ",
            "      api\n",
        ] {
            assert!(summary.contains(line), "{line:?} in {summary}");
        }
    }

    #[test]
    fn a_bidi_override_in_a_comment_is_escaped_and_warned_about() {
        let out = shown_unapproved("# admin \u{202e}\u{2066}only\u{2069} \n[services]\nweb = 5173\n");
        assert!(
            out.contains("    # admin \\u{202e}\\u{2066}only\\u{2069} \n"),
            "{out}"
        );
        assert!(!out.contains('\u{202e}'), "{out}");
        assert!(
            out.ends_with(
                "Approving it turns on nothing: it sets nothing that needs approval.\n\n\
                 ! /src/shop/jiyu.toml contains characters that can make text display differently from what jiyu \
                 reads (bidirectional controls or zero-width characters). They are shown escaped above; go by the \
                 summary, not by how the file looks in an editor.\n\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn only_printable_ascii_is_shown_as_is() {
        assert_eq!(escaped("a = \"b\" # é\t\\"), "a = \"b\" # \\u{e9}\\u{9}\\\\");
        assert_eq!(escaped("x\u{200b}y\rz"), "x\\u{200b}y\\u{d}z");
        assert!(disguises('\u{200b}') && disguises('\u{feff}') && disguises('\u{202a}'));
        assert!(!disguises('é') && !disguises('あ'));
    }

    #[test]
    fn values_in_the_summary_are_escaped_too() {
        let out = shown_unapproved("intercept = [\"evil\u{202e}moc.example\"]\n");
        assert!(out.contains("      evil\\u{202e}moc.example\n"), "{out}");
        assert!(!out.contains('\u{202e}'), "{out}");
    }

    #[test]
    fn a_file_that_is_not_utf8_or_not_a_project_config_is_refused() {
        let binary = tempfile::tempdir().unwrap();
        std::fs::write(binary.path().join("jiyu.toml"), b"intercept = [\"a\xff\"]\n").unwrap();
        let out = examined(binary.path()).expect_err("refused").to_string();
        assert!(out.starts_with("Not approved: "), "{out}");
        assert!(out.contains("jiyu.toml is not valid UTF-8"), "{out}");

        let broken = tempfile::tempdir().unwrap();
        std::fs::write(broken.path().join("jiyu.toml"), "intercept = \"\u{202e}a\"\n").unwrap();
        let out = examined(broken.path()).expect_err("refused").to_string();
        assert!(
            out.contains("jiyu.toml does not read as a project config: "),
            "{out}"
        );
        assert!(out.contains("at line 1 column"), "{out}");
        assert!(!out.contains('\u{202e}'), "{out}");

        let json = tempfile::tempdir().unwrap();
        std::fs::write(json.path().join("jiyu.json"), "{\"forward\": 1}").unwrap();
        let out = examined(json.path()).expect_err("refused").to_string();
        assert!(
            out.contains("jiyu.json does not read as a project config: "),
            "{out}"
        );
        assert!(out.contains("at line 1 column"), "{out}");
    }

    #[test]
    fn what_is_shown_is_parsed_from_the_bytes_that_are_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"intercept = [\"accounts.google.com\"]\n";
        std::fs::write(dir.path().join("jiyu.toml"), bytes).unwrap();
        let (file, settings) = examined(dir.path()).ok().flatten().expect("a config");
        assert_eq!(file.text.as_bytes(), bytes);
        assert_eq!(file.project.digest, approval::digest(bytes));
        assert_eq!(settings.intercept, ["accounts.google.com"]);
    }

    #[test]
    fn a_config_jiyu_does_not_read_is_named_without_its_content() {
        use crate::projectfile::tests::{fifo, link_to, outside_secret, oversized};
        let home = outside_secret();
        let linked = tempfile::tempdir().unwrap();
        link_to(linked.path(), "jiyu.toml", &home.path().join("credentials"));
        let piped = tempfile::tempdir().unwrap();
        fifo(&piped.path().join("jiyu.toml"));
        let large = tempfile::tempdir().unwrap();
        oversized(&large.path().join("jiyu.json"));
        for (root, why) in [
            (&linked, "is a symbolic link"),
            (&piped, "is not a regular file"),
            (&large, "is larger than 64 KiB"),
        ] {
            let out = examined(root.path()).expect_err("refused").to_string();
            assert!(out.starts_with("Not approved: jiyu does not read "), "{out}");
            assert!(out.contains(why), "{out}");
            assert!(!out.contains("hunter2"), "{out}");
        }
    }
}
