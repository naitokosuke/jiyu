//! Registered dev server commands (ADR 0023).
//!
//! A listening process is a dev server when it, or one of its ancestors,
//! was started by a registered command. The registered commands are the
//! presets jiyu ships, less the ones turned off, plus the user's own.

/// Commands jiyu registers from the start. Each is verified by starting a
/// real dev server with it through jiyu (ADR 0014).
pub const PRESETS: &[&str] = &["vp run dev", "cargo run", "go run", "python -m http.server"];

/// Runtimes that run a command written as a script: `pnpm` runs as
/// `node /path/to/pnpm.cjs dev`. The script's name stands for the command.
const SCRIPT_RUNTIMES: &[&str] = &["node", "bun", "deno"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Command {
    text: String,
    words: Vec<String>,
}

/// The registered commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevCommands {
    commands: Vec<Command>,
}

impl DevCommands {
    /// The presets not in `disabled`, then the user's `registered` commands.
    pub fn new(disabled: &[String], registered: &[String]) -> Self {
        let presets = PRESETS
            .iter()
            .filter(|preset| !disabled.iter().any(|d| d.trim() == **preset))
            .map(|preset| (*preset).to_owned());
        Self {
            commands: presets
                .chain(registered.iter().cloned())
                .filter_map(|text| {
                    let words = normalize(&split(&text));
                    (!words.is_empty()).then_some(Command { text, words })
                })
                .collect(),
        }
    }

    /// The same commands plus `more`, such as a project's own.
    #[must_use]
    pub fn with(&self, more: &[String]) -> Self {
        let mut all = self.clone();
        all.commands.extend(more.iter().filter_map(|text| {
            let words = normalize(&split(text));
            (!words.is_empty()).then(|| Command {
                text: text.clone(),
                words,
            })
        }));
        all
    }

    /// The registered command that started the process, looking at its own
    /// command line first and then its ancestors'.
    pub fn find<'a>(&'a self, lineage: &[Vec<String>]) -> Option<&'a str> {
        lineage.iter().find_map(|argv| {
            let argv = normalize(argv);
            self.commands
                .iter()
                .find(|c| argv.starts_with(&c.words))
                .map(|c| c.text.as_str())
        })
    }
}

fn split(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// The command line as compared: the program by name only, and a script
/// run by a runtime by the script's name.
fn normalize(argv: &[String]) -> Vec<String> {
    let Some((first, rest)) = argv.split_first() else {
        return Vec::new();
    };
    let program = program_name(first);
    if SCRIPT_RUNTIMES.contains(&program.as_str()) {
        // Skip the runtime's own options, such as `--max-old-space-size`.
        let mut rest = rest.iter().skip_while(|word| word.starts_with('-'));
        if let Some(script) = rest.next().filter(|word| is_script(word)) {
            return std::iter::once(script_name(script))
                .chain(rest.cloned())
                .collect();
        }
    }
    std::iter::once(program).chain(rest.iter().cloned()).collect()
}

/// `/usr/bin/Python3.12` → `python`: the file name, lowercased, without a
/// version at the end, so any Python matches `python`.
fn program_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if trimmed.is_empty() {
        name
    } else {
        trimmed.to_owned()
    }
}

fn is_script(word: &str) -> bool {
    word.contains('/')
        || [".js", ".cjs", ".mjs", ".ts"]
            .iter()
            .any(|ext| word.ends_with(ext))
}

/// `/lib/node_modules/npm/bin/npm-cli.js` → `npm`, `pnpm.cjs` → `pnpm`.
fn script_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    stem.strip_suffix("-cli").unwrap_or(stem).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(line: &str) -> Vec<String> {
        split(line)
    }

    fn presets() -> DevCommands {
        DevCommands::new(&[], &[])
    }

    #[test]
    fn a_dev_server_under_a_registered_command_matches() {
        // `vp run dev` starts Vite through a shell; Vite itself is not registered.
        let lineage = [
            argv("/nix/store/x-nodejs/bin/node /src/shop/node_modules/vite/bin/vite.js"),
            argv("sh -c vite"),
            argv("/nix/store/x-vite-plus/bin/vp run dev"),
            argv("-zsh"),
        ];
        assert_eq!(presets().find(&lineage), Some("vp run dev"));
    }

    /// Found on a real Mac: the python3 of macOS runs as `.../MacOS/Python`.
    #[test]
    fn python_is_matched_by_name_whatever_its_path_and_version() {
        let lineage = [argv(
            "/Library/Developer/CommandLineTools/Library/Frameworks/Python3.framework/Versions/3.9/Resources/Python.app/Contents/MacOS/Python -m http.server 8932 --bind 127.0.0.1",
        )];
        assert_eq!(presets().find(&lineage), Some("python -m http.server"));
        assert_eq!(
            presets().find(&[argv("python3.12 -m http.server")]),
            Some("python -m http.server")
        );
    }

    /// Found on a real Mac: the test servers `cargo test` starts.
    #[test]
    fn test_servers_do_not_match() {
        let lineage = [
            argv("/src/jiyu/target/debug/deps/detection-0af0bb06e2a413a0 --exact helper_http_server"),
            argv("/src/jiyu/target/debug/deps/detection-0af0bb06e2a413a0"),
            argv("/nix/store/x-cargo/bin/cargo test -p jiyu --test detection"),
        ];
        assert_eq!(presets().find(&lineage), None);
    }

    #[test]
    fn arguments_may_follow_a_registered_command() {
        let lineage = [argv("/src/shop/target/debug/api"), argv("cargo run --bin api")];
        assert_eq!(presets().find(&lineage), Some("cargo run"));
        assert_eq!(presets().find(&[argv("cargo runner")]), None);
    }

    /// Found on a real Mac: resident apps run with no dev command around them.
    #[test]
    fn apps_do_not_match() {
        let lineage = [argv("/Applications/Orca.app/Contents/MacOS/Orca")];
        assert_eq!(presets().find(&lineage), None);
    }

    #[test]
    fn a_script_run_by_a_runtime_is_named_by_the_script() {
        let commands = DevCommands::new(&[], &["pnpm dev".to_owned(), "npm run dev".to_owned()]);
        let pnpm = [argv(
            "/usr/local/bin/node --no-warnings /opt/pnpm/bin/pnpm.cjs dev",
        )];
        assert_eq!(commands.find(&pnpm), Some("pnpm dev"));
        let npm = [argv("node /usr/lib/node_modules/npm/bin/npm-cli.js run dev")];
        assert_eq!(commands.find(&npm), Some("npm run dev"));
        // `bun run dev` is a subcommand, not a script.
        let bun = DevCommands::new(&[], &["bun run dev".to_owned()]);
        assert_eq!(bun.find(&[argv("/opt/bun run dev")]), Some("bun run dev"));
    }

    #[test]
    fn users_register_their_own_commands() {
        let commands = DevCommands::new(&[], &["ruby server.rb".to_owned(), "./bin/server".to_owned()]);
        assert_eq!(commands.find(&[argv("ruby server.rb")]), Some("ruby server.rb"));
        assert_eq!(
            commands.find(&[argv("/src/shop/bin/server --port 4000")]),
            Some("./bin/server")
        );
        let node = DevCommands::new(&[], &["node server.js".to_owned()]);
        assert_eq!(
            node.find(&[argv("node server.js --watch")]),
            Some("node server.js")
        );
    }

    #[test]
    fn presets_can_be_turned_off_and_projects_add_commands() {
        let commands = DevCommands::new(&["cargo run".to_owned()], &[]);
        assert_eq!(commands.find(&[argv("cargo run")]), None);
        let project = commands.with(&["make serve".to_owned()]);
        assert_eq!(project.find(&[argv("make serve")]), Some("make serve"));
        assert_eq!(commands.find(&[argv("make serve")]), None);
    }
}
