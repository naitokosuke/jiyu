#![allow(clippy::print_stderr, reason = "errors are told to the user on the terminal")]

use std::fmt::Display;

pub fn error(sentence: impl Display) {
    eprintln!("error: {sentence}");
}

pub fn failure(err: &anyhow::Error) {
    if debugging(std::env::var_os("JIYU_DEBUG").as_deref()) {
        error(format_args!("{err:?}"));
    } else {
        error(said(err));
    }
}

pub fn said(err: &anyhow::Error) -> String {
    let mut said = String::new();
    for link in err.chain() {
        let link = link.to_string();
        if !said.is_empty() {
            said.push_str(": ");
        }
        said.push_str(&link);
        if link.ends_with('.') {
            break;
        }
    }
    said
}

fn debugging(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_sentence_ends_what_is_said() {
        let err = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("connecting to the daemon")
            .context("No daemon answers. `jiyu doctor --fix` starts one.");
        assert_eq!(said(&err), "No daemon answers. `jiyu doctor --fix` starts one.");
    }

    #[test]
    fn what_happened_is_said_on_one_line_up_to_the_os_reason() {
        let err = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            .context("creating /a/b");
        let said = said(&err);
        assert!(said.starts_with("creating /a/b: "), "{said}");
        assert!(!said.contains('\n'), "{said}");
    }

    #[test]
    fn the_chain_is_shown_only_when_asked_for() {
        assert!(!debugging(None));
        assert!(!debugging(Some("".as_ref())));
        assert!(!debugging(Some("0".as_ref())));
        assert!(debugging(Some("1".as_ref())));
    }
}
