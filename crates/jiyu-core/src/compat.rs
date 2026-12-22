//! Recognizing a dev server that turned a request away because of its host
//! check (ADR 0014).
//!
//! Frameworks check the Host header against a list of allowed names to
//! guard against DNS rebinding. `.localhost` names pass the defaults of
//! Vite, Rails, and Django, but a project that set its own list rejects
//! them. jiyu never edits the project; it shows the change to make.
//!
//! The rule lives here, below the proxy, because two parts ask it. The
//! proxy asks in order to answer with a page of its own instead of the
//! refusal (`jiyu_proxy::guide::rejected`), and the page check asks
//! because that page is a page: a name its dev server turns away still
//! opens onto something for a person to read (#189).

/// How much of a response has to be read to recognize a rejection.
///
/// A longer body is still handed on as it comes; what the cap bounds is
/// how much is held in memory to look at. A framework names itself at the
/// top of its answer, and the answer's length says nothing about the
/// message: Django's rejection is one line inside its technical error
/// page, which came to 74,501 bytes for the smallest project there is.
pub const MAX_BODY: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub framework: &'static str,
    pub file: &'static str,
    pub setting: &'static str,
    pub entry: &'static str,
    pub diff: &'static str,
}

impl Rejection {
    /// The change, for the TLD `host` is under: the diffs are written for
    /// `.localhost`.
    #[must_use]
    pub fn diff_for(&self, host: &str) -> String {
        in_tld(self.diff, host)
    }

    #[must_use]
    pub fn entry_for(&self, host: &str) -> String {
        in_tld(self.entry, host)
    }

    #[must_use]
    pub fn change_for(&self, host: &str) -> String {
        format!(
            "add `{}` to `{}` in {}",
            self.entry_for(host),
            self.setting,
            self.file
        )
    }
}

fn in_tld(text: &str, host: &str) -> String {
    let tld = host.trim_end_matches('.').rsplit('.').next().unwrap_or_default();
    text.replace(".localhost", &format!(".{tld}"))
}

pub const KNOWN: [Rejection; 4] = [VITE, WEBPACK, RAILS, DJANGO];

#[must_use]
pub fn by_framework(framework: &str) -> Option<Rejection> {
    KNOWN.into_iter().find(|known| known.framework == framework)
}

const VITE: Rejection = Rejection {
    framework: "Vite",
    file: "vite.config.ts (or .js, .mjs)",
    setting: "server.allowedHosts",
    entry: ".localhost",
    diff: " export default defineConfig({
   server: {
-    allowedHosts: [...],
+    allowedHosts: [..., '.localhost'],
   },
 })",
};

const WEBPACK: Rejection = Rejection {
    framework: "webpack-dev-server",
    file: "webpack.config.js",
    setting: "devServer.allowedHosts",
    entry: ".localhost",
    diff: " devServer: {
-  allowedHosts: [...],
+  allowedHosts: [..., '.localhost'],
 },",
};

/// Rails already holds `".localhost"` in its development default, so
/// adding it again — which is what jiyu suggested until this was tried
/// against a real Rails — changes nothing. A leading dot becomes
/// `/\A(?:[a-z0-9-]+\.)?localhost\z/` (`HostAuthorization::Permissions`),
/// which is one label and no more, while every jiyu name has at least two.
/// A regexp is wrapped in `\A...\z` by the same code, so it must carry no
/// anchors of its own. Checked against Rails 7.2.3.
const RAILS: Rejection = Rejection {
    framework: "Rails",
    file: "config/environments/development.rb",
    setting: "config.hosts",
    entry: "/.*\\.localhost/",
    diff: " Rails.application.configure do
+  config.hosts << /.*\\.localhost/
 end",
};

/// Django's leading dot is a suffix test — `is_same_domain` ends in
/// `host.endswith(pattern)` — so `".localhost"` covers a jiyu name whatever
/// its number of labels, which is the opposite of Rails above. Checked
/// against Django 5.2.17: with `ALLOWED_HOSTS = ["127.0.0.1"]` the name was
/// turned away, and adding this line let it through.
///
/// What Django says it in is its technical error page, which is why
/// [`MAX_BODY`] is a cap on reading rather than a reason to pass an answer
/// over: a real one came to 74,501 bytes.
const DJANGO: Rejection = Rejection {
    framework: "Django",
    file: "settings.py",
    setting: "ALLOWED_HOSTS",
    entry: ".localhost",
    diff: "-ALLOWED_HOSTS = [...]
+ALLOWED_HOSTS = [..., \".localhost\"]",
};

/// Whether a status is one a host check answers with at all: `403` from
/// Vite, webpack-dev-server, and Rails, `400` from Django.
///
/// The status arrives before the body does, so this is what says whether
/// the body is worth reading. The proxy holds the answer back for these
/// and passes every other one straight through, and the page check stops
/// at the head of every other one (#189).
#[must_use]
pub fn could_be_a_rejection(status: u16) -> bool {
    matches!(status, 400 | 403)
}

#[must_use]
pub fn detect(status: u16, body: &[u8]) -> Option<Rejection> {
    if !could_be_a_rejection(status) {
        return None;
    }
    let body = String::from_utf8_lossy(body);
    let signatures: [(u16, &str, Rejection); 4] = [
        // Vite 6.0.9 and later.
        (403, "server.allowedHosts", VITE),
        (403, "Invalid Host header", WEBPACK),
        // ActionDispatch::HostAuthorization.
        (403, "Blocked hosts:", RAILS),
        // DisallowedHost with DEBUG on.
        (400, "ALLOWED_HOSTS", DJANGO),
    ];
    signatures
        .into_iter()
        .find(|(s, needle, _)| *s == status && body.contains(needle))
        .map(|(_, _, rejection)| rejection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_host_checks_of_common_frameworks() {
        let vite = "Blocked request. This host (\"web.main.shop.localhost\") is not allowed.\n\
                    To allow this host, add \"web.main.shop.localhost\" to `server.allowedHosts` in vite.config.js.";
        assert_eq!(detect(403, vite.as_bytes()), Some(VITE));
        assert_eq!(detect(403, b"Invalid Host header"), Some(WEBPACK));
        let rails = "<h1>Blocked hosts: main.shop.localhost</h1><p>To allow requests to these hosts, make sure they are valid hostnames";
        assert_eq!(detect(403, rails.as_bytes()), Some(RAILS));
        let django = "Invalid HTTP_HOST header: 'main.shop.localhost'. You may need to add 'main.shop.localhost' to ALLOWED_HOSTS.";
        assert_eq!(detect(400, django.as_bytes()), Some(DJANGO));
    }

    #[test]
    fn the_change_names_the_tld_of_the_name_turned_away() {
        assert!(
            VITE.diff_for("main.shop.test")
                .contains("allowedHosts: [..., '.test']")
        );
        assert!(RAILS.diff_for("main.shop.test").contains("/.*\\.test/"));
        assert_eq!(DJANGO.diff_for("main.shop.localhost"), DJANGO.diff);
    }

    #[test]
    fn the_change_in_words_is_the_line_its_diff_adds() {
        for known in KNOWN {
            for host in ["main.shop.localhost", "main.shop.test"] {
                let diff = known.diff_for(host);
                let added = diff
                    .lines()
                    .find(|line| line.starts_with('+'))
                    .unwrap_or_else(|| panic!("{} adds a line", known.framework));
                let entry = known.entry_for(host);
                let field = known.setting.rsplit('.').next().unwrap_or_default();
                assert!(added.contains(&entry), "{entry} in {added}");
                assert!(added.contains(field), "{field} in {added}");
                assert_eq!(
                    known.change_for(host),
                    format!("add `{entry}` to `{}` in {}", known.setting, known.file)
                );
            }
            assert_eq!(by_framework(known.framework), Some(known));
        }
        assert_eq!(by_framework("Next.js"), None);
    }

    #[test]
    fn other_errors_pass_through() {
        assert_eq!(detect(403, b"You are not logged in"), None);
        assert_eq!(detect(200, b"server.allowedHosts"), None);
        assert_eq!(detect(404, b"Invalid Host header"), None);
    }

    #[test]
    fn the_statuses_worth_reading_a_body_for_are_the_ones_recognized() {
        for status in 100..600u16 {
            let recognizable = [
                "server.allowedHosts",
                "Invalid Host header",
                "Blocked hosts:",
                "ALLOWED_HOSTS",
            ]
            .iter()
            .any(|body| detect(status, body.as_bytes()).is_some());
            assert_eq!(recognizable, could_be_a_rejection(status), "status {status}");
        }
    }
}
