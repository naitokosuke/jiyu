use std::fmt::Write;

pub(crate) fn escaped(text: &str) -> String {
    escaped_where(text, |c| !matches!(c, ' '..='~'))
}

pub(crate) fn printable(text: &str) -> String {
    escaped_where(text, |c| c.is_control() || disguises(c) || hidden(c))
}

fn escaped_where(text: &str, escapes: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else if escapes(c) {
            let _ = write!(out, "{}", c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

fn hidden(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}' | '\u{2028}' | '\u{2029}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'
    )
}

pub(crate) fn disguises(c: char) -> bool {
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

    #[test]
    fn only_printable_ascii_is_shown_as_is() {
        assert_eq!(escaped("a = \"b\" # é\t\\"), "a = \"b\" # \\u{e9}\\u{9}\\\\");
        assert_eq!(escaped("x\u{200b}y\rz"), "x\\u{200b}y\\u{d}z");
        assert!(disguises('\u{200b}') && disguises('\u{feff}') && disguises('\u{202a}'));
        assert!(!disguises('é') && !disguises('あ'));
    }

    #[test]
    fn printable_keeps_every_script_and_escapes_what_changes_the_display() {
        assert_eq!(printable("ショップ/café \\"), "ショップ/café \\\\");
        assert_eq!(
            printable("a\u{1b}b\u{7f}c\u{85}d\u{202e}e\u{200b}f\u{ad}g\u{2028}h\u{e0041}"),
            "a\\u{1b}b\\u{7f}c\\u{85}d\\u{202e}e\\u{200b}f\\u{ad}g\\u{2028}h\\u{e0041}"
        );
    }
}
