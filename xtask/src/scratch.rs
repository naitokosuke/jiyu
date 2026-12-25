use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) struct Scratch {
    pub(crate) root: PathBuf,
}

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("jiyu-xtask-{name}-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::create_dir_all(root.join("home")).unwrap();
        let root = root.canonicalize().unwrap();
        Self { root }
    }

    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    pub(crate) fn git_command(&self, dir: &Path) -> impl Fn() -> Command + use<> {
        let home = self.root.join("home");
        let dir = dir.to_owned();
        move || {
            let mut git = Command::new("git");
            git.current_dir(&dir)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_COMMON_DIR")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .args([
                    "-c",
                    "user.name=xtask test",
                    "-c",
                    "user.email=xtask@example.invalid",
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ]);
            git
        }
    }

    pub(crate) fn git(&self, dir: &str, args: &[&str]) -> String {
        let out = self.git_command(&self.path(dir))().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {} in {dir}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub(crate) fn write(&self, relative: &str, contents: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    pub(crate) fn commit(&self, dir: &str, file: &str, contents: &str) -> String {
        self.write(&format!("{dir}/{file}"), contents);
        self.git(dir, &["add", file]);
        self.git(dir, &["commit", "-q", "-m", &format!("change {file}")]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    pub(crate) fn fake_cargo(&self, body: &str) -> String {
        self.fake_program("cargo", "", body)
    }

    pub(crate) fn fake_program(&self, name: &str, logged_as: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let log = self.path("bin/log");
        self.write(
            &format!("bin/{name}.sh"),
            &format!(
                "#!/bin/sh\necho \"{logged_as}$*\" >> '{}'\n{body}\n",
                log.display()
            ),
        );
        let source = self.path(&format!("bin/{name}.sh"));
        let program = self.path(&format!("bin/{name}"));
        let _ = std::fs::remove_file(&program);
        let copied = Command::new("cp").arg(&source).arg(&program).status().unwrap();
        assert!(copied.success(), "cp {} {}", source.display(), program.display());
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program.to_string_lossy().into_owned()
    }

    pub(crate) fn cargo_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("bin/log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub(crate) fn forget_cargo_calls(&self) {
        let _ = std::fs::remove_file(self.path("bin/log"));
    }

    pub(crate) fn repository(&self) {
        self.git(".", &["init", "-q", "--bare", "origin.git"]);
        self.git(".", &["clone", "-q", "origin.git", "main"]);
        self.write("main/.gitignore", "target/\n");
        self.git("main", &["add", ".gitignore"]);
        self.git("main", &["commit", "-q", "-m", "start"]);
        self.git("main", &["push", "-q", "-u", "origin", "main"]);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
