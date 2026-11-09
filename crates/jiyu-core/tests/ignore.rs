//! What an ignore pattern matches (ADR 0028), against a matcher that is
//! plainly right: try every way each `*` could stretch.

use jiyu_core::ignore::matches;
use proptest::prelude::*;

/// Whether all of `line` matches all of `pattern`, `*` standing for any run.
fn whole(pattern: &[u8], line: &[u8]) -> bool {
    match pattern.split_first() {
        None => line.is_empty(),
        Some((b'*', rest)) => (0..=line.len()).any(|skip| whole(rest, &line[skip..])),
        Some((c, rest)) => line.first() == Some(c) && whole(rest, &line[1..]),
    }
}

fn reference(pattern: &str, line: &str) -> bool {
    !pattern.trim().is_empty() && whole(format!("*{pattern}*").as_bytes(), line.as_bytes())
}

proptest! {
    #[test]
    fn a_pattern_matches_where_the_reference_does(
        pattern in "[ab* ]{0,6}",
        line in "[ab ]{0,10}",
    ) {
        prop_assert_eq!(matches(&pattern, &line), reference(&pattern, &line));
    }

    #[test]
    fn any_piece_of_the_line_matches_it(line in "[a-z ]{1,20}", start in 0usize..20, len in 1usize..20) {
        let start = start % line.len();
        let piece = &line[start..(start + len).min(line.len())];
        prop_assume!(!piece.trim().is_empty());
        prop_assert!(matches(piece, &line), "{piece:?} in {line:?}");
    }
}
