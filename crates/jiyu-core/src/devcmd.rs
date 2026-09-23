//! Registered dev server commands (ADR 0023).
//!
//! A listening process is a dev server when it, or one of its ancestors,
//! was started by a registered command. The registered commands are the
//! presets jiyu ships, less the ones turned off, plus the user's own.

/// Commands jiyu registers from the start. Each is verified by starting a
/// real dev server with it through jiyu (ADR 0014).
///
/// A preset is jiyu deciding for everyone that a command means "this is a
/// dev server", so it holds only commands that are the standard way to run
/// a dev server in their ecosystem and are not plausibly anything else.
/// `uvicorn` is how the documentation of `FastAPI` and of Starlette starts
/// an application, in both of the spellings a Python tool has: the console
/// script in `bin`, and the module run by the interpreter.
pub const PRESETS: &[&str] = &[
    "vp run dev",
    "cargo run",
    "go run",
    "python -m http.server",
    "uvicorn",
    "python -m uvicorn",
];

/// Runtimes that run a command written as a script: `pnpm` runs as
/// `node /path/to/pnpm.cjs dev`, and `uvicorn` — like every Python console
/// script — runs as `python /path/to/bin/uvicorn main:app`, because that is
/// what its shebang makes the process. The script's name stands for the
/// command, so the user registers `uvicorn` and not an interpreter's path.
const SCRIPT_RUNTIMES: &[&str] = &["node", "bun", "deno", "python"];

/// Interpreter options after which the next word is not a script: `-m`
/// names a module and `-c` a string of code. Skipping them the way the
/// runtime's own options are skipped would let the word after them stand
/// for the whole command — a module name such as `http.server` in the place
/// of the `python -m http.server` preset, or whatever a line of code ends
/// with after the last slash. Today no module name looks like a path, so
/// this is what keeps the rule from depending on that.
const NOT_FOLLOWED_BY_A_SCRIPT: &[&str] = &["-m", "-c"];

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

/// A runtime running a script, read as the command the script stands for:
/// `node /path/to/pnpm.cjs dev` is `pnpm dev` and
/// `python /path/to/bin/uvicorn main:app` is `uvicorn main:app`. `None`
/// when the command line is not that, so the caller keeps what it had.
///
/// `jiyu ls --all` shows this too, not only `find` compares by it: the line
/// that tells the user what to register is worth nothing if its width goes
/// to an interpreter's path before the command's own name appears.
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

/// An option of the runtime itself, to be passed over while looking for the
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

    /// Taken from a real Mac: `uvicorn main:app --reload --host 127.0.0.1
    /// --port 8100` in `playground/fastapi`, read back with `ps -o command=`.
    /// The console script is what a shebang makes the process, so the
    /// interpreter and the script's path stand in front of the name.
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

    /// Taken from the same run: `--reload` puts the server in a worker that
    /// multiprocessing starts, and its own command line says nothing about
    /// uvicorn. It is the reloader above it that matches.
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

    /// `-m` and `-c` say the word after them is not a script, so the
    /// interpreter stays in front of it: a module keeps the `python -m`
    /// that names it, and a line of code is not read for the path it
    /// happens to contain.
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

    /// The same folding reaches every Python entry point, so one line in
    /// `dev_commands` is the command the user types rather than a path.
    /// Django's `manage.py` is a script in the project rather than in `bin`,
    /// and keeps its extension because that is the name it is known by.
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
        let spelled_out = DevCommands::new(&[], &["python manage.py runserver".to_owned()]);
        assert_eq!(
            spelled_out.find(&[argv("/usr/bin/python3.12 manage.py runserver")]),
            Some("python manage.py runserver")
        );
    }

    /// Folding decides what a registered command is compared against, so it
    /// must not make one script stand for another.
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
    fn presets_can_be_turned_off_and_projects_add_commands() {
        let commands = DevCommands::new(&["cargo run".to_owned()], &[]);
        assert_eq!(commands.find(&[argv("cargo run")]), None);
        let project = commands.with(&["make serve".to_owned()]);
        assert_eq!(project.find(&[argv("make serve")]), Some("make serve"));
        assert_eq!(commands.find(&[argv("make serve")]), None);
    }
}
