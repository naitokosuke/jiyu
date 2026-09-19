//! Normalization of a single DNS label.

/// Longest DNS label, in bytes.
pub const MAX_LABEL_LEN: usize = 63;

/// Label used when normalization leaves nothing (a branch named only with
/// non-ASCII characters, for example).
pub const FALLBACK_LABEL: &str = "unnamed";

/// Normalizes `raw` into a DNS label.
///
/// ASCII letters are lowercased, and ASCII digits and hyphens are kept.
/// Every other character becomes a hyphen. Runs of hyphens collapse into
/// one, leading and trailing hyphens are dropped, and the result is cut to
/// 63 bytes.
pub fn normalize(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_LABEL_LEN));
    for ch in raw.chars() {
        let ch = ch.to_ascii_lowercase();
        let ch = if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            ch
        } else {
            '-'
        };
        if ch == '-' && (out.is_empty() || out.ends_with('-')) {
            continue;
        }
        out.push(ch);
    }
    let out = truncate(&out, MAX_LABEL_LEN);
    if out.is_empty() {
        FALLBACK_LABEL.to_owned()
    } else {
        out
    }
}

/// Appends `-{n}` to `label`, cutting the label first so that the result
/// stays within 63 bytes.
pub fn with_suffix(label: &str, n: u32) -> String {
    let suffix = format!("-{n}");
    let head = truncate(label, MAX_LABEL_LEN - suffix.len());
    format!("{head}{suffix}")
}

/// Cuts `label` to at most `max` bytes and drops hyphens left at the end.
/// Labels contain only ASCII, so any byte offset is a character boundary.
fn truncate(label: &str, max: usize) -> String {
    let cut = &label[..label.len().min(max)];
    cut.trim_end_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_lowercase_letters_digits_and_hyphens() {
        assert_eq!(normalize("fix-cart2"), "fix-cart2");
    }

    #[test]
    fn lowercases_ascii_letters() {
        assert_eq!(normalize("Fix-Cart"), "fix-cart");
    }

    #[test]
    fn turns_other_characters_into_hyphens() {
        assert_eq!(normalize("fix/cart_page.v2"), "fix-cart-page-v2");
    }

    #[test]
    fn collapses_runs_of_hyphens() {
        assert_eq!(normalize("feat//new__cart"), "feat-new-cart");
        assert_eq!(normalize("a---b"), "a-b");
    }

    #[test]
    fn drops_leading_and_trailing_hyphens() {
        assert_eq!(normalize("/feat/"), "feat");
        assert_eq!(normalize("--a--"), "a");
    }

    #[test]
    fn replaces_non_ascii_with_hyphens() {
        assert_eq!(normalize("修正/cart"), "cart");
        assert_eq!(normalize("café"), "caf");
    }

    #[test]
    fn falls_back_when_nothing_is_left() {
        assert_eq!(normalize("修正"), FALLBACK_LABEL);
        assert_eq!(normalize(""), FALLBACK_LABEL);
        assert_eq!(normalize("///"), FALLBACK_LABEL);
    }

    #[test]
    fn cuts_to_63_bytes_without_a_trailing_hyphen() {
        let long = "a".repeat(70);
        assert_eq!(normalize(&long).len(), 63);

        let hyphen_at_cut = format!("{}-b", "a".repeat(62));
        assert_eq!(normalize(&hyphen_at_cut), "a".repeat(62));
    }

    #[test]
    fn suffix_fits_within_63_bytes() {
        assert_eq!(with_suffix("main", 2), "main-2");
        let long = "a".repeat(63);
        let suffixed = with_suffix(&long, 12);
        assert_eq!(suffixed.len(), 63);
        assert!(suffixed.ends_with("a-12"));
    }

    #[test]
    fn suffix_does_not_double_a_hyphen_left_by_the_cut() {
        let label = format!("{}-bb", "a".repeat(60));
        assert_eq!(with_suffix(&label, 2), format!("{}-2", "a".repeat(60)));
    }
}
