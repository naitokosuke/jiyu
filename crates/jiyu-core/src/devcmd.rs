//! Registered dev server commands (ADR 0023).
//!
//! A listening process is a dev server when it, or one of its ancestors,
//! was started by a registered command. The registered commands are the
//! presets jiyu ships, less the ones turned off, plus the user's own.

/// Commands jiyu registers from the start. Each is verified by starting a
/// real dev server with it through jiyu (ADR 0014).
/// A preset is jiyu deciding for everyone that a command means "this is a
/// dev server", so it holds only commands that are the standard way to run
/// a dev server in their ecosystem and are not plausibly anything else.
pub const PRESETS: &[&str] = &[
    "vp run dev",
    "pnpm dev",
    "pnpm run dev",
    "npm run dev",
    "yarn dev",
    "yarn run dev",
    "bun dev",
    "bun run dev",
    "vite",
    "vite dev",
    "vp dev",
    "next dev",
    "nuxt dev",
    "astro dev",
    "wrangler dev",
    "cargo run",
    "go run",
    "python -m http.server",
    "uvicorn",
    "python -m uvicorn",
    "manage.py runserver",
    "php artisan serve",
];

/// Commands that are a dev server only when nothing but options follow:
/// `vite` and `vite --port 5174` are, `vite build` and `vite preview` are not.
const ONLY_OPTIONS_FOLLOW: &[&str] = &["vite"];

const SCRIPT_RUNTIMES: &[&str] = &["node", "bun", "deno", "python"];

const NOT_FOLLOWED_BY_A_SCRIPT: &[&str] = &["-m", "-c"];

const NODE_OPTIONS_WITH_A_VALUE: &[&str] = &[
    "-r",
    "--require",
    "--import",
    "--loader",
    "--experimental-loader",
    "-C",
    "--conditions",
];

const PYTHON_OPTIONS_WITH_A_VALUE: &[&str] = &["-W", "-X"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Command {
    text: String,
    words: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevCommands {
    commands: Vec<Command>,
}

impl DevCommands {
    pub fn new(disabled: &[String], registered: &[String]) -> Self {
        let presets = PRESETS
            .iter()
            .filter(|preset| !disabled.iter().any(|d| d.trim() == **preset))
            .map(|preset| (*preset).to_owned());
        Self {
            commands: presets
                .chain(registered.iter().cloned())
                .filter_map(Command::parse)
                .collect(),
        }
    }

    #[must_use]
    pub fn with(&self, more: &[String]) -> Self {
        let mut all = self.clone();
        all.commands
            .extend(more.iter().cloned().filter_map(Command::parse));
        all
    }

    pub fn find<'a>(&'a self, lineage: &[Vec<String>]) -> Option<&'a str> {
        self.find_at(lineage).map(|(_, text)| text)
    }

    /// Which process it was is what says where the user started this server:
    /// `php artisan serve` runs in the project and puts the process that
    /// listens in `public/`, and only the ancestor that matched knows the
    /// directory the user chose (#147).
    pub fn find_at<'a>(&'a self, lineage: &[Vec<String>]) -> Option<(usize, &'a str)> {
        lineage.iter().enumerate().find_map(|(step, argv)| {
            let argv = normalize(argv);
            self.commands
                .iter()
                .find(|c| c.matches(&argv))
                .map(|c| (step, c.text.as_str()))
        })
    }
}

impl Command {
    fn parse(text: String) -> Option<Self> {
        let words = normalize(&split(&text));
        (!words.is_empty()).then_some(Self { text, words })
    }

    fn matches(&self, argv: &[String]) -> bool {
        argv.starts_with(&self.words)
            && (!ONLY_OPTIONS_FOLLOW.iter().any(|only| self.words == [*only])
                || argv
                    .get(self.words.len())
                    .is_none_or(|next| next.starts_with('-')))
    }
}

fn split(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

pub fn identity(command: &str) -> Vec<String> {
    let words = normalize(&split(command));
    let Some((program, rest)) = words.split_first() else {
        return Vec::new();
    };
    let mut id = vec![program.clone()];
    let mut rest = rest.iter();
    while let Some(word) = rest.next() {
        if NOT_FOLLOWED_BY_A_SCRIPT.contains(&word.as_str()) {
            id.push(word.clone());
            id.extend(rest.next().cloned());
        } else if word.starts_with('-') {
            break;
        } else if !is_a_number(word) {
            id.push(word.clone());
        }
    }
    id
}

fn is_a_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

fn normalize(argv: &[String]) -> Vec<String> {
    if let Some(folded) = folded_script(argv) {
        return folded;
    }
    let Some((first, rest)) = argv.split_first() else {
        return Vec::new();
    };
    let program = program_name(first);
    let after = after_runtime_options(&program, rest);
    let rest = if SCRIPT_RUNTIMES.contains(&program.as_str())
        && after
            .first()
            .is_some_and(|word| NOT_FOLLOWED_BY_A_SCRIPT.contains(&word.as_str()))
    {
        after
    } else {
        rest
    };
    std::iter::once(program).chain(rest.iter().cloned()).collect()
}

/// `node /path/to/pnpm.cjs dev` is `pnpm dev` and
/// `python /path/to/bin/uvicorn main:app` is `uvicorn main:app`. `None`
/// when the command line is not that, so the caller keeps what it had.
pub fn folded_script(argv: &[String]) -> Option<Vec<String>> {
    let (first, rest) = argv.split_first()?;
    let runtime = program_name(first);
    if !SCRIPT_RUNTIMES.contains(&runtime.as_str()) {
        return None;
    }
    let (script, rest) = after_runtime_options(&runtime, rest).split_first()?;
    if !is_script(script) {
        return None;
    }
    Some(
        std::iter::once(script_name(script))
            .chain(rest.iter().cloned())
            .collect(),
    )
}

fn after_runtime_options<'a>(runtime: &str, words: &'a [String]) -> &'a [String] {
    let mut at = 0;
    while let Some(word) = words.get(at)
        && is_runtime_option(word)
    {
        at += if takes_a_value(runtime, word) { 2 } else { 1 };
    }
    words.get(at..).unwrap_or_default()
}

fn takes_a_value(runtime: &str, option: &str) -> bool {
    let with_a_value = match runtime {
        "node" => NODE_OPTIONS_WITH_A_VALUE,
        "python" => PYTHON_OPTIONS_WITH_A_VALUE,
        _ => &[],
    };
    with_a_value.contains(&option)
}

/// A command line as `jiyu ls --all` shows it, which is also what an ignore
/// pattern is looked for in (ADR 0028): the program by its file name, and a
/// script a runtime runs by the script's name.
pub fn shown(argv: &[String]) -> Vec<String> {
    let mut words = folded_script(argv).unwrap_or_else(|| argv.to_vec());
    if let Some(program) = words.first_mut() {
        *program = program.rsplit('/').next().unwrap_or(program).to_owned();
    }
    words
}

fn program_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if trimmed.is_empty() {
        name
    } else {
        trimmed.to_owned()
    }
}

fn is_runtime_option(word: &str) -> bool {
    word.starts_with('-') && !NOT_FOLLOWED_BY_A_SCRIPT.contains(&word)
}

fn is_script(word: &str) -> bool {
    word.contains('/')
        || is_python_script(word)
        || [".js", ".cjs", ".mjs", ".ts"]
            .iter()
            .any(|ext| word.ends_with(ext))
}

fn is_python_script(file: &str) -> bool {
    std::path::Path::new(file)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
}

/// `/lib/node_modules/npm/bin/npm-cli.js` → `npm`, `pnpm.cjs` → `pnpm`,
/// `/src/shop/manage.py` → `manage.py`.
fn script_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    // Nix puts the real program behind a wrapper and names it
    // `.uvicorn-wrapped`; the leading dot and the suffix only keep it out
    // of the way, and the command the user knows is `uvicorn`.
    let file = file.strip_prefix('.').unwrap_or(file);
    // A Python script is known by its file name — Django's is `manage.py`
    // and never `manage` — while a script a runtime runs stands for a
    // command whose name carries no extension (`pnpm.cjs` is `pnpm`).
    if is_python_script(file) {
        return file.to_owned();
    }
    let stem = file.split('.').next().unwrap_or(file);
    let stem = stem.strip_suffix("-cli").unwrap_or(stem);
    stem.strip_suffix("-wrapped").unwrap_or(stem).to_owned()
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
        let lineage = [
            argv("/nix/store/x-bun/bin/bun --watch server.ts"),
            argv("sh -c bun --watch server.ts"),
            argv("/nix/store/x-vite-plus/bin/vp run dev"),
            argv("-zsh"),
        ];
        assert_eq!(presets().find(&lineage), Some("vp run dev"));
        // The closest process that matches is the one found, so a Vite
        // under the same command is found as itself.
        let vite = [
            argv("/nix/store/x-nodejs/bin/node /src/shop/node_modules/vite/bin/vite.js"),
            argv("sh -c vite"),
            argv("/nix/store/x-vite-plus/bin/vp run dev"),
        ];
        assert_eq!(presets().find_at(&vite), Some((0, "vite")));
    }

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
        let bun = DevCommands::new(&[], &["bun run dev".to_owned()]);
        assert_eq!(bun.find(&[argv("/opt/bun run dev")]), Some("bun run dev"));
    }

    #[test]
    fn an_option_that_takes_a_value_does_not_hide_the_script_after_it() {
        assert_eq!(
            presets().find(&[argv(
                "/usr/bin/node -r dotenv/config /src/app/node_modules/.bin/next dev"
            )]),
            Some("next dev")
        );
        assert_eq!(
            presets().find(&[argv(
                "node --import tsx -C development --require ./env.cjs /src/app/node_modules/.bin/next dev"
            )]),
            Some("next dev")
        );
        assert_eq!(
            presets().find(&[argv("python3 -W ignore manage.py runserver")]),
            Some("manage.py runserver")
        );
        assert_eq!(
            presets().find(&[argv("python3 -X dev -m uvicorn main:app")]),
            Some("python -m uvicorn")
        );
        assert_eq!(
            presets().find(&[argv("python3 -X dev -W ignore -m http.server 8000")]),
            Some("python -m http.server")
        );
    }

    #[test]
    fn an_option_without_a_value_leaves_the_next_word_to_be_the_script() {
        assert_eq!(
            presets().find(&[argv(
                "node --inspect --import=tsx /src/app/node_modules/.bin/next dev"
            )]),
            Some("next dev")
        );
        assert_eq!(
            presets().find(&[argv("python3 -u -B manage.py runserver")]),
            Some("manage.py runserver")
        );
        assert_eq!(
            presets().find(&[argv("bun -r /src/app/node_modules/.bin/next dev")]),
            Some("next dev"),
            "-r takes a value for node, not for bun"
        );
        assert_eq!(
            presets().find(&[argv("python3 -r manage.py runserver")]),
            Some("manage.py runserver"),
            "-r takes a value for node, not for python"
        );
        assert_eq!(presets().find(&[argv("node -r")]), None);
        let hot = DevCommands::new(&[], &["bun --hot".to_owned()]);
        assert_eq!(hot.find(&[argv("/opt/bun --hot")]), Some("bun --hot"));
        assert_eq!(hot.find(&[argv("/opt/bun run build")]), None);
        assert_eq!(
            presets().find(&[argv("deno -X dev -m uvicorn main:app")]),
            None,
            "-X takes a value for python only"
        );
        assert_eq!(presets().find(&[argv("python3 -X")]), None);
    }

    #[test]
    fn a_command_line_is_shown_by_its_program_and_script_names() {
        assert_eq!(
            shown(&argv(
                "/usr/local/bin/node --no-warnings /opt/pnpm/bin/pnpm.cjs dev"
            )),
            ["pnpm", "dev"]
        );
        assert_eq!(
            shown(&argv("/opt/homebrew/bin/cargo run --release")),
            ["cargo", "run", "--release"]
        );
        assert_eq!(
            shown(&argv("/usr/bin/python3 /src/shop/manage.py runserver")),
            ["manage.py", "runserver"]
        );
        assert!(shown(&[]).is_empty());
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
    fn uvicorn_started_as_fastapis_documentation_says_matches() {
        let lineage = [argv(
            "/nix/store/x-python3-3.14.7/bin/python3.14 /nix/store/x-python3.14-uvicorn-0.51.0/bin/.uvicorn-wrapped main:app --reload --host 127.0.0.1 --port 8100",
        )];
        assert_eq!(presets().find(&lineage), Some("uvicorn"));
        let venv = [argv(
            "/src/shop/.venv/bin/python /src/shop/.venv/bin/uvicorn main:app --reload",
        )];
        assert_eq!(presets().find(&venv), Some("uvicorn"));
        // The module spelling is its own command line, since `-m` names a
        // module rather than a script, so it is its own preset.
        let module = [argv(
            "/nix/store/x-python3-3.14.7-env/bin/python -m uvicorn main:app --reload --port 8102",
        )];
        assert_eq!(presets().find(&module), Some("python -m uvicorn"));
    }

    #[test]
    fn the_reload_worker_matches_through_its_parent() {
        let worker = vec![
            "/nix/store/x-python3-3.14.7-env/bin/python3.14".to_owned(),
            "-s".to_owned(),
            "-c".to_owned(),
            "from multiprocessing.spawn import spawn_main; spawn_main(tracker_fd=5, pipe_handle=7)"
                .to_owned(),
            "--multiprocessing-fork".to_owned(),
        ];
        assert_eq!(presets().find(std::slice::from_ref(&worker)), None);
        let lineage = [
            worker,
            argv(
                "/nix/store/x-python3-3.14.7/bin/python3.14 /nix/store/x-uvicorn/bin/.uvicorn-wrapped main:app --reload",
            ),
        ];
        assert_eq!(presets().find(&lineage), Some("uvicorn"));
    }

    #[test]
    fn a_module_or_a_string_of_code_is_not_a_script() {
        assert_eq!(
            presets().find(&[argv("/usr/bin/python3 -m http.server 8932 --bind 127.0.0.1")]),
            Some("python -m http.server")
        );
        let code = vec![
            "/usr/bin/python3".to_owned(),
            "-c".to_owned(),
            "import runpy; runpy.run_path('/src/shop/manage.py')".to_owned(),
        ];
        assert_eq!(normalize(&code), ["python", "-c", &code[2]]);
    }

    #[test]
    fn a_python_entry_point_is_named_by_the_script() {
        let commands = DevCommands::new(
            &[],
            &[
                "gunicorn".to_owned(),
                "flask run".to_owned(),
                "manage.py runserver".to_owned(),
            ],
        );
        assert_eq!(
            commands.find(&[argv(
                "/src/shop/.venv/bin/python /src/shop/.venv/bin/gunicorn app:app"
            )]),
            Some("gunicorn")
        );
        assert_eq!(
            commands.find(&[argv("/usr/bin/python3.12 /src/shop/.venv/bin/flask run --debug")]),
            Some("flask run")
        );
        assert_eq!(
            commands.find(&[argv("/usr/bin/python3.12 /src/shop/manage.py runserver 8000")]),
            Some("manage.py runserver")
        );
        // Written with the interpreter, the way Django's own documentation
        // does, the registered command folds the same way and still matches.
        // The preset is turned off here so that it is this line being
        // compared rather than the one jiyu ships.
        let spelled_out = DevCommands::new(
            &["manage.py runserver".to_owned()],
            &["python manage.py runserver".to_owned()],
        );
        assert_eq!(
            spelled_out.find(&[argv("/usr/bin/python3.12 manage.py runserver")]),
            Some("python manage.py runserver")
        );
    }

    #[test]
    fn django_started_as_its_own_documentation_says_matches() {
        let lineage = [argv(
            "/nix/store/x-python3-3.14.7-env/bin/python3.14 manage.py runserver 8200",
        )];
        assert_eq!(presets().find(&lineage), Some("manage.py runserver"));
        let absolute = [argv("/src/shop/.venv/bin/python /src/shop/manage.py runserver")];
        assert_eq!(presets().find(&absolute), Some("manage.py runserver"));
        assert_eq!(
            presets().find(&[argv("/usr/bin/python3 manage.py migrate")]),
            None
        );
    }

    #[test]
    fn laravel_started_as_its_own_documentation_says_matches() {
        let lineage = [
            argv(
                "/nix/store/x-php-with-extensions-8.4.25/bin/php -S 127.0.0.1:8001 /src/shop/vendor/laravel/framework/src/Illuminate/Foundation/Console/../resources/server.php",
            ),
            argv("php artisan serve --port=8001"),
            argv("-zsh"),
        ];
        assert_eq!(presets().find_at(&lineage), Some((1, "php artisan serve")));
        // The built-in server on its own is not a dev server: `php -S` is
        // how anything serves anything, and what makes this one Laravel's
        // is the `artisan serve` above it.
        assert_eq!(presets().find(&lineage[..1]), None);
        assert_eq!(presets().find(&[argv("php artisan migrate")]), None);
    }

    #[test]
    fn folding_a_python_script_does_not_widen_what_matches() {
        let commands = DevCommands::new(&[], &["manage.py runserver".to_owned()]);
        assert_eq!(commands.find(&[argv("/usr/bin/python3 /src/shop/seed.py")]), None);
        assert_eq!(
            commands.find(&[argv("/usr/bin/python3 /src/shop/manage.py test")]),
            None
        );
        assert_eq!(
            presets().find(&[argv("/usr/bin/python3 /src/shop/.venv/bin/pytest -x")]),
            None
        );
        assert_eq!(presets().find(&[argv("/usr/bin/python3 /src/shop/app.py")]), None);
    }

    #[test]
    fn a_command_with_a_flag_added_is_the_same_command() {
        for (before, after) in [
            ("php artisan serve", "php artisan serve --port=8001"),
            ("php artisan serve --port=8001", "php artisan serve --port 8002"),
            ("pnpm dev", "pnpm dev --host"),
            ("ruby server.rb", "ruby server.rb --port 3001"),
            (
                "python -m uvicorn main:app",
                "python -m uvicorn main:app --reload",
            ),
            ("/opt/homebrew/bin/php artisan serve", "php artisan serve"),
            ("node /src/shop/node_modules/.bin/vite --port 5174", "vite"),
        ] {
            assert_eq!(identity(before), identity(after), "{before} / {after}");
        }
    }

    #[test]
    fn a_port_given_as_a_plain_argument_is_not_part_of_which_server_it_is() {
        for (before, after) in [
            ("python -m http.server 8000", "python -m http.server 8001"),
            ("manage.py runserver 8200", "manage.py runserver 8300"),
            (
                "/usr/bin/python3 -m http.server 8000 --bind 127.0.0.1",
                "/opt/homebrew/bin/python3.12 -m http.server 8001 --bind 127.0.0.1",
            ),
            (
                "/usr/bin/python3 /src/shop/manage.py runserver 8200",
                "python /src/shop/manage.py runserver 8300 --noreload",
            ),
            ("ruby serve.rb 4599", "ruby serve.rb 4601 --quiet --other"),
            ("go run ./cmd/api 9000", "go run ./cmd/api 9001"),
        ] {
            assert_eq!(identity(before), identity(after), "{before} / {after}");
        }
        assert_eq!(
            identity("python -m http.server 8000"),
            ["python", "-m", "http.server"]
        );
    }

    #[test]
    fn the_commands_of_two_dev_servers_stay_two_commands() {
        for (one, other) in [
            ("pnpm dev", "php artisan serve"),
            ("pnpm dev", "pnpm start"),
            ("npm run dev", "npm run api"),
            ("ruby server.rb", "ruby worker.rb"),
            // `-m` names what is being run, which is why two of the presets
            // differ in nothing else.
            ("python -m http.server", "python -m uvicorn"),
        ] {
            assert_ne!(identity(one), identity(other), "{one} / {other}");
        }
    }

    #[test]
    fn two_servers_that_differ_only_in_an_option_or_a_number_are_one_command() {
        assert_eq!(
            identity("pnpm --filter web dev"),
            identity("pnpm --filter api dev")
        );
        assert_eq!(identity("cargo run -p web"), identity("cargo run -p api"));
        // Two shards, told apart by a number that is not a port. This is what
        // dropping every bare number costs, and it is the cheaper of the two
        // mistakes: the port separates them once they listen, while counting
        // the number would have cost the presets above their URL at every
        // port change.
        assert_eq!(identity("node app.js 1"), identity("node app.js 2"));
    }

    #[test]
    fn a_command_respelled_for_the_same_server_is_a_different_command() {
        for (before, after) in [
            ("uvicorn main:app", "uvicorn app.main:app"),
            ("ruby serve.rb", "ruby server.rb"),
            ("pnpm dev", "pnpm start"),
            ("npm run dev", "pnpm dev"),
            ("rails s", "bundle exec rails s"),
        ] {
            assert_ne!(identity(before), identity(after), "{before} / {after}");
        }
    }

    /// Each read from a real process on this Mac (#270): pnpm 12 and Bun
    /// are binaries of their own, and Yarn, classic and Berry alike, is a
    /// script Nix gives a shebang to. npm writes `npm run dev` over its
    /// command line as its title, which is what an ancestor that did so is
    /// read as.
    #[test]
    fn the_package_manager_scripts_people_type_match() {
        for (line, preset) in [
            ("pnpm dev", "pnpm dev"),
            ("pnpm run dev", "pnpm run dev"),
            ("npm run dev", "npm run dev"),
            (
                "/nix/store/x-nodejs-24.21.0/bin/node /nix/store/x-yarn-1.22.22/bin/yarn dev",
                "yarn dev",
            ),
            (
                "/nix/store/x-nodejs-24.21.0/bin/node /nix/store/x-yarn-berry-4.18.1/bin/yarn run dev",
                "yarn run dev",
            ),
            ("bun dev", "bun dev"),
            ("bun run dev", "bun run dev"),
        ] {
            assert_eq!(presets().find(&[argv(line)]), Some(preset), "{line}");
        }
    }

    const PNPM_STORE: &str = "/src/shop/node_modules/.bin/../../node_modules/.pnpm";

    fn node(script: &str, args: &str) -> Vec<String> {
        argv(&format!("node {PNPM_STORE}/{script} {args}"))
    }

    #[test]
    fn the_framework_clis_people_type_match_whatever_starts_them() {
        for (command, preset) in [
            (node("vite@7.3.6/node_modules/vite/bin/vite.js", ""), "vite"),
            (
                node("vite@7.3.6/node_modules/vite/bin/vite.js", "--port 5174"),
                "vite",
            ),
            (
                node("vite@7.3.6/node_modules/vite/bin/vite.js", "dev"),
                "vite dev",
            ),
            (
                node("vite-plus@0.3.3/node_modules/vite-plus/bin/vp", "dev"),
                "vp dev",
            ),
            (
                node("next@16.3.5/node_modules/next/dist/bin/next", "dev -p 3005"),
                "next dev",
            ),
            (
                node("nuxt@4.5.2/node_modules/nuxt/bin/nuxt.mjs", "dev"),
                "nuxt dev",
            ),
            (
                node("astro@5.18.2/node_modules/astro/astro.js", "dev"),
                "astro dev",
            ),
        ] {
            let lineage = [command, argv("/nix/store/x-pnpm-12.9.0/bin/pnpm exec x")];
            assert_eq!(presets().find(&lineage), Some(preset), "{:?}", lineage[0]);
        }
        // Wrangler starts a second Node with its real entry point, which
        // names itself `cli`, and leaves `workerd` to listen; it is the
        // grandparent that says `wrangler dev`.
        let wrangler = [
            argv(
                "/src/shop/node_modules/.pnpm/@cloudflare+workerd-darwin-arm64@1.20261023.1/node_modules/@cloudflare/workerd-darwin-arm64/bin/workerd serve --binary --experimental --socket-addr=entry=localhost:8799 --control-fd=3 -",
            ),
            argv(
                "/nix/store/x-nodejs-slim-26.12.1/bin/node --no-warnings /src/shop/node_modules/.pnpm/wrangler@4.156.0/node_modules/wrangler/wrangler-dist/cli.js dev --local --port 8799",
            ),
            argv(
                "node /src/shop/worker/node_modules/.bin/../../../node_modules/.pnpm/wrangler@4.156.0/node_modules/wrangler/bin/wrangler.js dev --local --port 8799",
            ),
        ];
        assert_eq!(presets().find_at(&wrangler), Some((2, "wrangler dev")));
    }

    #[test]
    fn tests_builds_and_previews_do_not_match() {
        let vite = "vite@7.3.6/node_modules/vite/bin/vite.js";
        for command in [
            argv("pnpm test"),
            argv("pnpm build"),
            argv("pnpm run build"),
            argv("npm test"),
            argv("npm run build"),
            argv("/nix/store/x-nodejs-24.21.0/bin/node /nix/store/x-yarn-1.22.22/bin/yarn build"),
            argv("bun test"),
            argv("bun run build"),
            node(vite, "build"),
            node(vite, "preview"),
            node("vitest@4.0.0/node_modules/vitest/vitest.mjs", ""),
            node("vitest@4.0.0/node_modules/vitest/vitest.mjs", "--ui"),
            node("next@16.3.5/node_modules/next/dist/bin/next", "build"),
            node("next@16.3.5/node_modules/next/dist/bin/next", "start"),
            node("nuxt@4.5.2/node_modules/nuxt/bin/nuxt.mjs", "build"),
            node("astro@5.18.2/node_modules/astro/astro.js", "build"),
            node("wrangler@4.156.0/node_modules/wrangler/bin/wrangler.js", "deploy"),
        ] {
            assert_eq!(
                presets().find(std::slice::from_ref(&command)),
                None,
                "{command:?}"
            );
        }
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
