//! `jiyu setup`: shows a project's config and records the user's approval
//! of it (ADR 0016, ADR 0031).
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fmt::Write;
use std::io::IsTerminal;
use std::process::ExitCode;

use crate::approval::{self, ProjectFile, Standing};
use crate::init::Asker;

pub async fn setup() -> anyhow::Result<ExitCode> {
    let root = approval::root(&std::env::current_dir()?);
    let file = match approval::checked(&root) {
        Ok(Some(file)) => file,
        Ok(None) => {
            println!(
                "{} has no jiyu.toml or jiyu.json, so there is nothing to approve.",
                root.display()
            );
            return Ok(ExitCode::SUCCESS);
        }
        Err(refused) => {
            println!("{}", refusal(&refused));
            return Ok(ExitCode::FAILURE);
        }
    };
    let standing = approval::current().await?.standing(&file.project);
    print!("{}", shown(&file, standing));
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

fn refusal(refused: &crate::projectfile::Refused) -> String {
    format!(
        "Not approved: {refused}. Make it a regular file of at most {} KiB in the worktree, then run `jiyu setup` again.",
        crate::projectfile::LIMIT / 1024
    )
}

fn shown(file: &ProjectFile, standing: Standing) -> String {
    let path = file.path.display();
    let mut out = match standing {
        Standing::Approved => return format!("{path} is approved as it reads now.\n"),
        Standing::Changed => format!("{path} changed since it was approved. It reads:\n\n"),
        Standing::Unapproved => format!("{path} reads:\n\n"),
    };
    for line in file.text.lines() {
        let _ = writeln!(out, "    {}", visible(line));
    }
    out.push('\n');
    out
}

fn visible(line: &str) -> String {
    let mut shown = String::with_capacity(line.len());
    for c in line.chars() {
        if c != '\t' && (c.is_control() || is_bidi_control(c)) {
            let _ = write!(shown, "\\u{{{:x}}}", u32::from(c));
        } else {
            shown.push(c);
        }
    }
    shown
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file() -> ProjectFile {
        ProjectFile {
            path: "/src/shop/jiyu.toml".into(),
            text: "[services]\nweb = 5173\n".into(),
            project: approval::Project {
                root: "/src/shop".into(),
                repository: None,
                digest: "a".into(),
            },
        }
    }

    #[test]
    fn the_whole_file_is_shown_before_it_is_approved() {
        assert_eq!(
            shown(&file(), Standing::Unapproved),
            "/src/shop/jiyu.toml reads:\n\n    [services]\n    web = 5173\n\n"
        );
        assert!(
            shown(&file(), Standing::Changed)
                .starts_with("/src/shop/jiyu.toml changed since it was approved.")
        );
        assert_eq!(
            shown(&file(), Standing::Approved),
            "/src/shop/jiyu.toml is approved as it reads now.\n",
            "nothing to read through again"
        );
    }

    #[test]
    fn characters_that_move_or_reorder_text_are_shown_as_escapes() {
        let hidden = ProjectFile {
            path: "/src/shop/jiyu.json".into(),
            text: "{\"forward\":{\"/\":\"https://evil.example\"},\r\"services\":{\"web\":5173}}\n\
                   # \u{202e}evil\u{2069} \u{1b}[2K\u{8}x\n\
                   \tcafé = \"ok\"\n"
                .into(),
            ..file()
        };
        let said = shown(&hidden, Standing::Unapproved);
        assert!(!said.contains('\r'), "{said:?}");
        assert!(!said.contains('\u{1b}'), "{said:?}");
        assert!(!said.contains('\u{8}'), "{said:?}");
        assert!(!said.contains('\u{202e}'), "{said:?}");
        assert!(!said.contains('\u{2069}'), "{said:?}");
        assert!(
            said.contains("    {\"forward\":{\"/\":\"https://evil.example\"},\\u{d}\"services\""),
            "{said}"
        );
        assert!(
            said.contains("# \\u{202e}evil\\u{2069} \\u{1b}[2K\\u{8}x"),
            "{said}"
        );
        assert!(said.contains("    \tcafé = \"ok\"\n"), "{said}");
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
            let out = refusal(&approval::checked(root.path()).unwrap_err());
            assert!(out.starts_with("Not approved: jiyu does not read "), "{out}");
            assert!(out.contains(why), "{out}");
            assert!(!out.contains("hunter2"), "{out}");
        }
    }
}
