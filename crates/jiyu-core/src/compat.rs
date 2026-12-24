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

const RAILS: Rejection = Rejection {
    framework: "Rails",
    file: "config/environments/development.rb",
    setting: "config.hosts",
    entry: "/.*\\.localhost/",
    diff: " Rails.application.configure do
+  config.hosts << /.*\\.localhost/
 end",
};

const DJANGO: Rejection = Rejection {
    framework: "Django",
    file: "settings.py",
    setting: "ALLOWED_HOSTS",
    entry: ".localhost",
    diff: "-ALLOWED_HOSTS = [...]
+ALLOWED_HOSTS = [..., \".localhost\"]",
};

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
        (403, "server.allowedHosts", VITE),
        (403, "Invalid Host header", WEBPACK),
        (403, "Blocked hosts:", RAILS),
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
