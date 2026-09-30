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
    "cargo run",
    "go run",
    "python -m http.server",
    "uvicorn",
    "python -m uvicorn",
    "manage.py runserver",
    "php artisan serve",
];

const SCRIPT_RUNTIMES: &[&str] = &["node", "bun", "deno", "python"];

/// Interpreter options after which the next word is not a script: `-m`
/// names a module and `-c` a string of code. Skipping them the way the
const NOT_FOLLOWED_BY_A_SCRIPT: &[&str] = &["-m", "-c"];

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
                .filter_map(|text| {
                    let words = normalize(&split(&text));
                    (!words.is_empty()).then_some(Command { text, words })
                })
                .collect(),
        }
    }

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

    pub fn find<'a>(&'a self, lineage: &[Vec<String>]) -> Option<&'a str> {
        self.find_at(lineage).map(|(_, text)| text)
    }

    ///
    /// Which process it was is what says where the user started this server:
    /// `php artisan serve` runs in the project and puts the process that
    /// listens in `public/`, and only the ancestor that matched knows the
    /// directory the user chose (#147).
    pub fn find_at<'a>(&'a self, lineage: &[Vec<String>]) -> Option<(usize, &'a str)> {
        lineage.iter().enumerate().find_map(|(step, argv)| {
            let argv = normalize(argv);
            self.commands
                .iter()
                .find(|c| argv.starts_with(&c.words))
                .map(|c| (step, c.text.as_str()))
        })
    }
}

fn split(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

///
/// [`crate::table::Entry::run`] records the command a name was given to,
/// and one run of a dev server is matched against the next by this rather
/// than by the line itself. A line compared whole makes the same server a
/// different server the first time anything in it changes: one changed
/// character in the argv took a new name, opened a tab and posted a
/// notification, while the URL the user had sat in the stopped list
/// (#191).
/// A word that is only digits is dropped, wherever it sits. A port does not
/// have to arrive as an option: two of the presets above take it as a plain
/// argument, in the spelling their own documentation uses —
/// `python -m http.server 8000` and `manage.py runserver 8200` — so keeping
/// every word before the first option left #191 exactly as it was for them,
/// with `8000` to `8001` earning a new URL. Nothing else in a dev server's
/// command line is a bare number.
/// **What it wrongly calls the same.** Two dev servers in one directory
/// whose commands differ only inside an option, or only in a number:
/// `pnpm --filter web dev` and `pnpm --filter api dev` are the web app and
/// the API of one monorepo and both read as `pnpm`; so do `cargo run -p web`
/// and `cargo run -p api`; and so do two `python -m http.server`s on two
/// ports, or two shards started as `node app.js 1` and `node app.js 2`. The
/// second of them is told the first's name before it listens. The port tells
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
    std::iter::once(program_name(first))
        .chain(rest.iter().cloned())
        .collect()
}

/// `node /path/to/pnpm.cjs dev` is `pnpm dev` and
/// `python /path/to/bin/uvicorn main:app` is `uvicorn main:app`. `None`
/// when the command line is not that, so the caller keeps what it had.
pub fn folded_script(argv: &[String]) -> Option<Vec<String>> {
    let (first, rest) = argv.split_first()?;
    if !SCRIPT_RUNTIMES.contains(&program_name(first).as_str()) {
        return None;
    }
    let mut rest = rest.iter().skip_while(|word| is_runtime_option(word));
    let script = rest.next().filter(|word| is_script(word))?;
    Some(
        std::iter::once(script_name(script))
            .chain(rest.cloned())
            .collect(),
    )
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

/// script it runs: `--max-old-space-size` and the like.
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
        // `vp run dev` starts Vite through a shell; Vite itself is not registered.
        let lineage = [
            argv("/nix/store/x-nodejs/bin/node /src/shop/node_modules/vite/bin/vite.js"),
            argv("sh -c vite"),
            argv("/nix/store/x-vite-plus/bin/vp run dev"),
            argv("-zsh"),
        ];
        assert_eq!(presets().find(&lineage), Some("vp run dev"));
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
    fn uvicorn_started_as_fastapis_documentation_says_matches() {
        let lineage = [argv(
            "/nix/store/x-python3-3.14.7/bin/python3.14 /nix/store/x-python3.14-uvicorn-0.51.0/bin/.uvicorn-wrapped main:app --reload --host 127.0.0.1 --port 8100",
        )];
        assert_eq!(presets().find(&lineage), Some("uvicorn"));
        // A virtualenv, where the same script has no wrapper around it.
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
        // Anything else `manage.py` is asked to do is not a dev server.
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
        // Anything else `artisan` is asked to do is not a dev server.
        assert_eq!(presets().find(&[argv("php artisan migrate")]), None);
    }

    #[test]
    fn folding_a_python_script_does_not_widen_what_matches() {
        let commands = DevCommands::new(&[], &["manage.py runserver".to_owned()]);
        // Another script in the same project, and the same script doing
        // something that is not serving.
        assert_eq!(commands.find(&[argv("/usr/bin/python3 /src/shop/seed.py")]), None);
        assert_eq!(
            commands.find(&[argv("/usr/bin/python3 /src/shop/manage.py test")]),
            None
        );
        // Nothing Python-shaped matches on its own: the presets name the
        // servers, not the interpreter.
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
            // The program is read the way a registered command is read, so
            // where it was found on `PATH` is not part of which server it is.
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
            // As the processes themselves read, which is the form the mark of
            // a `jiyu run` and a stored row both carry.
            (
                "/usr/bin/python3 -m http.server 8000 --bind 127.0.0.1",
                "/opt/homebrew/bin/python3.12 -m http.server 8001 --bind 127.0.0.1",
            ),
            (
                "/usr/bin/python3 /src/shop/manage.py runserver 8200",
                "python /src/shop/manage.py runserver 8300 --noreload",
            ),
            // And the shape the coordinator reproduced by hand: a port as a
            // plain argument, with flags added around it.
            ("ruby serve.rb 4599", "ruby serve.rb 4601 --quiet --other"),
            ("go run ./cmd/api 9000", "go run ./cmd/api 9001"),
        ] {
            assert_eq!(identity(before), identity(after), "{before} / {after}");
        }
        // Dropping the number does not drop what it was an argument to.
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
            // The module moved inside the project.
            ("uvicorn main:app", "uvicorn app.main:app"),
            // The entry script was renamed.
            ("ruby serve.rb", "ruby server.rb"),
            // The project renamed the script that starts it.
            ("pnpm dev", "pnpm start"),
            // The package manager changed.
            ("npm run dev", "pnpm dev"),
            // The command was put behind bundler.
            ("rails s", "bundle exec rails s"),
        ] {
            assert_ne!(identity(before), identity(after), "{before} / {after}");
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
