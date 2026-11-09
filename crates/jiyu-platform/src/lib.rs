//! OS-specific boundaries and their macOS and Linux implementations.

pub mod browser;
pub mod bundle;
pub mod desktop;
pub mod hosts;
pub mod launchd;
pub mod listen;
pub mod mdns;
pub mod notify;
pub mod paths;
pub mod resolver;
pub mod service;
pub mod trust;
pub mod usage;

/// Real user ID of the current process.
pub fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// Escapes text going into one of the property lists jiyu writes, so that
/// a path holding `&` or `<` stays a path. Quotes need no escaping because
/// nothing here is written as an attribute.
pub(crate) fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Reverses [`escape_xml`]. The ampersand is undone last, so that a path
/// that really holds `&lt;` comes back as it went in.
pub(crate) fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    #[test]
    fn escaping_a_path_for_a_plist_round_trips() {
        for path in ["/opt/homebrew/bin/jiyu", "/Users/a/R&D/<x>/jiyu", "/a/&amp;/jiyu"] {
            assert_eq!(super::unescape_xml(&super::escape_xml(path)), path);
        }
        assert!(!super::escape_xml("/a/R&D/jiyu").contains("R&D"));
    }
}
