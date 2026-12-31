#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::io::{BufRead, IsTerminal, Write};

pub(crate) struct Asker {
    pub assume_yes: bool,
}

impl Asker {
    pub(crate) fn new(assume_yes: bool) -> Self {
        Self {
            assume_yes: assume_yes || !std::io::stdin().is_terminal(),
        }
    }

    pub(crate) fn yes(&self, question: &str) -> anyhow::Result<bool> {
        self.ask(question, true)
    }

    pub(crate) fn explicit_yes(&self, question: &str) -> anyhow::Result<bool> {
        self.ask(question, false)
    }

    fn ask(&self, question: &str, default: bool) -> anyhow::Result<bool> {
        let hint = if default { "[Y/n]" } else { "[y/N]" };
        if self.assume_yes {
            let answer = if default { "y" } else { "n" };
            println!("{question} {hint} {answer}");
            return Ok(default);
        }
        print!("{question} {hint} ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer)?;
        Ok(says_yes(&answer, default))
    }
}

fn says_yes(answer: &str, default: bool) -> bool {
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => true,
        "n" | "no" => false,
        _ => default,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_or_a_no_is_taken_as_it_is_and_anything_else_as_the_default() {
        for default in [true, false] {
            for yes in ["y\n", "YES\n", " y "] {
                assert!(says_yes(yes, default), "{yes:?}");
            }
            for no in ["n\n", "No\n"] {
                assert!(!says_yes(no, default), "{no:?}");
            }
            for other in ["\n", "", "maybe\n"] {
                assert_eq!(says_yes(other, default), default, "{other:?}");
            }
        }
    }
}
