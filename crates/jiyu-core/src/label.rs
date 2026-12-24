//! Normalization of a single DNS label.
//!
//! The work is done on bytes in a buffer of the label's maximum size, with
//! no heap, so that the bounded proofs below can explore every input
//! (docs/design/README.md, 検証の方針). A label is ASCII, so bytes are
//! characters; a non-ASCII character's bytes all become hyphens, and the
//! run collapses into one, which is what the character would have become.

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
    let mut out = [0u8; MAX_LABEL_LEN];
    let len = normalize_into(raw.as_bytes(), &mut out);
    if len == 0 {
        FALLBACK_LABEL.to_owned()
    } else {
        ascii_string(&out[..len])
    }
}

pub fn is_label(label: &str) -> bool {
    is_label_bytes(label.as_bytes())
}

pub fn count_labels(text: &str) -> Option<usize> {
    count_label_bytes(text.as_bytes())
}

fn is_label_bytes(bytes: &[u8]) -> bool {
    count_label_bytes(bytes) == Some(1)
}

fn count_label_bytes(bytes: &[u8]) -> Option<usize> {
    let mut count = 1;
    let mut len = 0;
    let mut previous = b'.';
    for &b in bytes {
        if b == b'.' {
            if len == 0 || previous == b'-' {
                return None;
            }
            count += 1;
            len = 0;
        } else {
            let allowed = b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
            if !allowed || (b == b'-' && (len == 0 || previous == b'-')) || len == MAX_LABEL_LEN {
                return None;
            }
            len += 1;
        }
        previous = b;
    }
    (len > 0 && previous != b'-').then_some(count)
}

pub fn with_suffix(label: &str, n: u32) -> String {
    let mut out = [0u8; MAX_LABEL_LEN];
    let mut len = with_suffix_into(label.as_bytes(), n, &mut out);
    if out[..len] == *label.as_bytes() {
        let mut digits = [0u8; 10];
        let shorter = len.saturating_sub(2 + decimal(n, &mut digits).len());
        len = with_suffix_into(&label.as_bytes()[..shorter], n, &mut out);
    }
    ascii_string(&out[..len])
}

/// Writes the normalized form of `raw` into `out` and returns its length.
/// The result never ends with a hyphen; it may be empty.
fn normalize_into(raw: &[u8], out: &mut [u8; MAX_LABEL_LEN]) -> usize {
    let mut len = 0;
    for &b in raw {
        if len == MAX_LABEL_LEN {
            break;
        }
        let b = b.to_ascii_lowercase();
        let b = if b.is_ascii_lowercase() || b.is_ascii_digit() {
            b
        } else {
            b'-'
        };
        if b == b'-' && (len == 0 || out[len - 1] == b'-') {
            continue;
        }
        out[len] = b;
        len += 1;
    }
    trim_hyphens(out, len)
}

fn with_suffix_into(label: &[u8], n: u32, out: &mut [u8; MAX_LABEL_LEN]) -> usize {
    let mut digits = [0u8; 10];
    let digits = decimal(n, &mut digits);
    let room = MAX_LABEL_LEN - 1 - digits.len();

    let head = label.len().min(room);
    out[..head].copy_from_slice(&label[..head]);
    let mut len = trim_hyphens(out, head);

    out[len] = b'-';
    len += 1;
    out[len..len + digits.len()].copy_from_slice(digits);
    len + digits.len()
}

fn trim_hyphens(out: &[u8; MAX_LABEL_LEN], mut len: usize) -> usize {
    while len > 0 && out[len - 1] == b'-' {
        len -= 1;
    }
    len
}

fn decimal(mut n: u32, buf: &mut [u8; 10]) -> &[u8] {
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + u8::try_from(n % 10).expect("a digit fits a byte");
        n /= 10;
        if n == 0 {
            break;
        }
    }
    &buf[start..]
}

fn ascii_string(bytes: &[u8]) -> String {
    debug_assert!(bytes.is_ascii());
    String::from_utf8_lossy(bytes).into_owned()
}

/// Bounded proofs, run by `cargo kani -p jiyu-core` (docs/design/README.md,
/// 検証の方針). Each harness names the bounds it holds under; nothing here
/// claims anything past them.
#[cfg(kani)]
mod verification {
    use super::*;

    /// Longest input `normalize_yields_a_label` covers, in bytes. Every
    /// byte sequence up to this length is explored, valid UTF-8 or not.
    /// The 63-byte cut is out of reach at this size;
    /// `normalize_cuts_at_the_limit` covers the cut.
    const RAW: usize = 8;

    #[kani::proof]
    #[kani::unwind(10)]
    fn normalize_yields_a_label() {
        let bytes: [u8; RAW] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= RAW);

        let mut out = [0u8; MAX_LABEL_LEN];
        let n = normalize_into(&bytes[..len], &mut out);

        assert!(n == 0 || is_label_bytes(&out[..n]));
    }

    /// How many bytes at the end of an input are left free around the
    /// cut. What comes before them is a fixed run of `a`, so that the
    /// symbolic part stays small while the cut itself is reached.
    const TAIL: usize = 4;

    /// Inputs of `MAX_LABEL_LEN - 1` bytes of `a` followed by any `TAIL`
    /// bytes, so that every way of crossing the cut with the last bytes is
    /// explored.
    #[kani::proof]
    #[kani::unwind(68)]
    fn normalize_cuts_at_the_limit() {
        let mut bytes = [b'a'; MAX_LABEL_LEN - 1 + TAIL];
        let tail: [u8; TAIL] = kani::any();
        bytes[MAX_LABEL_LEN - 1..].copy_from_slice(&tail);
        let len: usize = kani::any();
        kani::assume(len >= MAX_LABEL_LEN - 1 && len <= bytes.len());

        let mut out = [0u8; MAX_LABEL_LEN];
        let n = normalize_into(&bytes[..len], &mut out);

        assert!(n <= MAX_LABEL_LEN);
        assert!(is_label_bytes(&out[..n]));
    }

    /// Largest suffix `with_suffix_fits_and_keeps_the_suffix` covers,
    /// exclusive: every suffix of up to three digits. Ten digits held too
    /// (any `u32`), at eleven minutes on the development machine against
    /// well under one for this, and the cut only needs the suffix's
    /// length to vary.
    const SUFFIX: u32 = 1000;

    /// Labels of `MAX_LABEL_LEN - TAIL` bytes of `a` followed by up to
    /// `TAIL` bytes of `a` or `-`, with any suffix under `SUFFIX`, so that
    /// the cut falls inside the free bytes for every suffix length.
    #[kani::proof]
    #[kani::unwind(66)]
    fn with_suffix_fits_and_keeps_the_suffix() {
        let mut bytes = [b'a'; MAX_LABEL_LEN];
        let tail: [u8; TAIL] = kani::any();
        for b in &tail {
            kani::assume(*b == b'a' || *b == b'-');
        }
        bytes[MAX_LABEL_LEN - TAIL..].copy_from_slice(&tail);
        let len: usize = kani::any();
        kani::assume(len >= MAX_LABEL_LEN - TAIL && len <= MAX_LABEL_LEN);
        let n: u32 = kani::any();
        kani::assume(n < SUFFIX);

        let mut out = [0u8; MAX_LABEL_LEN];
        let total = with_suffix_into(&bytes[..len], n, &mut out);

        let mut digits = [0u8; 10];
        let digits = decimal(n, &mut digits);
        assert!(total <= MAX_LABEL_LEN);
        assert!(total > digits.len());
        let head = total - digits.len() - 1;
        assert!(out[head] == b'-');
        assert!(&out[head + 1..total] == digits);
        assert!(head == 0 || out[head - 1] != b'-');
    }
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
        assert_eq!(normalize("a修正b"), "a-b");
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
    fn a_label_is_what_normalizing_can_give() {
        for label in ["a", "0", "a-b", "fix-cart2", &"a".repeat(MAX_LABEL_LEN)] {
            assert!(is_label(label), "{label}");
        }
        for label in [
            "",
            &"a".repeat(MAX_LABEL_LEN + 1),
            "-a",
            "a-",
            "-",
            "a--b",
            "A",
            "Main",
            "a.b",
            "a_b",
            "a b",
            "caf\u{e9}",
        ] {
            assert!(!is_label(label), "{label}");
        }
    }

    fn counted_by_splitting(text: &str) -> Option<usize> {
        let labels: Vec<&str> = text.split('.').collect();
        labels
            .iter()
            .all(|label| {
                !label.is_empty()
                    && label.len() <= MAX_LABEL_LEN
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && !label.contains("--")
            })
            .then_some(labels.len())
    }

    proptest::proptest! {
        #[test]
        fn counting_labels_agrees_with_splitting_at_the_dots(text in "[a-zA-Z0-9.\\-/ ]{0,24}") {
            proptest::prop_assert_eq!(count_labels(&text), counted_by_splitting(&text));
        }
    }

    #[test]
    fn labels_are_counted_only_when_every_one_is_a_label() {
        assert_eq!(count_labels("a"), Some(1));
        assert_eq!(count_labels("api.main.shop"), Some(3));
        assert_eq!(count_labels("a.b.c.d.e"), Some(5));
        for text in ["", ".", "a.", ".a", "a..b", "a.B", "a.-b", "a/b", "a.b c"] {
            assert_eq!(count_labels(text), None, "{text}");
        }
    }

    #[test]
    fn suffix_fits_within_63_bytes() {
        assert_eq!(with_suffix("main", 2), "main-2");
        assert_eq!(with_suffix("main", 0), "main-0");
        assert_eq!(with_suffix("main", 4_294_967_295), "main-4294967295");
        let long = "a".repeat(63);
        let suffixed = with_suffix(&long, 12);
        assert_eq!(suffixed.len(), 63);
        assert!(suffixed.ends_with("a-12"));
    }

    #[test]
    fn a_suffix_never_gives_back_the_label_it_was_given() {
        let at_63 = format!("{}-2", "a".repeat(61));
        assert_eq!(with_suffix(&at_63, 2), format!("{}-2", "a".repeat(60)));
        let at_62 = format!("{}-2", "a".repeat(60));
        assert_eq!(with_suffix(&at_62, 2), format!("{}-2", "a".repeat(59)));
        let ten = format!("{}-10", "a".repeat(60));
        assert_eq!(with_suffix(&ten, 10), format!("{}-10", "a".repeat(59)));
        let cut_at_hyphen = format!("{}-b-2", "a".repeat(59));
        assert_eq!(with_suffix(&cut_at_hyphen, 2), format!("{}-2", "a".repeat(59)));
        assert_eq!(with_suffix(&at_63, 3), format!("{}-3", "a".repeat(61)));

        for base in [&at_63, &at_62, &ten, &cut_at_hyphen] {
            let names: std::collections::BTreeSet<String> = std::iter::once(base.clone())
                .chain((2..=20).map(|n| with_suffix(base, n)))
                .collect();
            assert_eq!(names.len(), 20, "{base}");
        }
    }

    #[test]
    fn suffix_does_not_double_a_hyphen_left_by_the_cut() {
        let label = format!("{}-bb", "a".repeat(60));
        assert_eq!(with_suffix(&label, 2), format!("{}-2", "a".repeat(60)));
    }
}
