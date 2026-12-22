use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

const DOCS: &str = "docs";
const README: &str = "README.md";
const SKIPPED_DIRS: [&str; 2] = ["node_modules", "dist"];
const REPOSITORY_ROOTS: [&str; 8] = [
    ".cargo",
    ".github",
    "Formula",
    "crates",
    "docs",
    "playground",
    "tools",
    "xtask",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn markdown_files(dir: &Path, relative: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("listing {}: {err}", dir.display()))
        .map(|entry| entry.expect("an entry"))
        .collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_str()) {
                markdown_files(&path, &relative.join(&name), out);
            }
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(relative.join(&name));
        }
    }
}

fn pages() -> BTreeMap<PathBuf, String> {
    let root = root();
    let mut files = vec![PathBuf::from(README)];
    markdown_files(&root.join(DOCS), Path::new(DOCS), &mut files);
    files
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(root.join(&file))
                .unwrap_or_else(|err| panic!("reading {}: {err}", file.display()));
            (file, text)
        })
        .collect()
}

fn prose_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut fence: Option<String> = None;
    text.lines().enumerate().filter_map(move |(i, line)| {
        let trimmed = line.trim_start();
        let marker: String = trimmed.chars().take_while(|c| *c == '`' || *c == '~').collect();
        let is_marker =
            marker.len() >= 3 && marker.chars().all(|c| c == marker.chars().next().unwrap_or('`'));
        match &fence {
            Some(open) => {
                if is_marker && marker.starts_with(open.as_str()) && trimmed[marker.len()..].trim().is_empty()
                {
                    fence = None;
                }
                None
            }
            None if is_marker => {
                fence = Some(marker);
                None
            }
            None => Some((i + 1, line)),
        }
    })
}

enum Piece<'a> {
    Text(&'a str),
    Code(&'a str),
}

fn pieces(line: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        let ticks = rest[open..].bytes().take_while(|b| *b == b'`').count();
        let after = &rest[open + ticks..];
        let fence = "`".repeat(ticks);
        let close = after.match_indices(&fence).find(|(at, _)| {
            after.as_bytes().get(at + ticks) != Some(&b'`') && (*at == 0 || after.as_bytes()[at - 1] != b'`')
        });
        let Some((close, _)) = close else {
            break;
        };
        out.push(Piece::Text(&rest[..open]));
        out.push(Piece::Code(&after[..close]));
        rest = &after[close + ticks..];
    }
    out.push(Piece::Text(rest));
    out
}

fn link_targets(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices("](") {
        let rest = &text[at + 2..];
        let Some(end) = rest.find(')') else {
            continue;
        };
        let target = rest[..end].split_whitespace().next().unwrap_or("");
        out.push(target.trim_start_matches('<').trim_end_matches('>'));
    }
    out
}

fn decode_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn without_tags(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>') else {
            break;
        };
        out.push_str(&rest[..open]);
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    out
}

fn slug(heading: &str) -> String {
    let shown: String = pieces(heading)
        .into_iter()
        .map(|piece| match piece {
            Piece::Text(text) => decode_entities(&without_tags(text)),
            Piece::Code(code) => code.to_owned(),
        })
        .collect();
    let mut out = String::new();
    for c in shown.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn anchors(text: &str) -> BTreeSet<String> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for (_, line) in prose_lines(text) {
        let hashes = line.bytes().take_while(|b| *b == b'#').count();
        let Some(heading) = line.get(hashes..).and_then(|rest| rest.strip_prefix(' ')) else {
            continue;
        };
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let base = slug(heading);
        let count = seen.entry(base.clone()).or_insert(0);
        out.insert(if *count == 0 {
            base
        } else {
            format!("{base}-{count}")
        });
        *count += 1;
    }
    out
}

fn normalize(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(part) => out.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

fn is_external(target: &str) -> bool {
    target.contains("://") || target.starts_with("mailto:")
}

fn repository_path(token: &str) -> Option<&str> {
    let first = token.split('/').next()?;
    let names_one = token.contains('/') && REPOSITORY_ROOTS.contains(&first);
    let is_pattern = token.contains(['<', '>', '*', '$', '{', '…']);
    (names_one && !is_pattern).then(|| token.trim_end_matches('/'))
}

fn problems(pages: &BTreeMap<PathBuf, String>, exists: &dyn Fn(&Path) -> bool) -> Vec<String> {
    let anchors: BTreeMap<&Path, BTreeSet<String>> = pages
        .iter()
        .map(|(file, text)| (file.as_path(), anchors(text)))
        .collect();
    let mut out = Vec::new();
    for (file, text) in pages {
        let dir = file.parent().unwrap_or(Path::new(""));
        let on_site = file.starts_with(DOCS);
        for (number, line) in prose_lines(text) {
            let at = format!("{}:{number}", file.display());
            for piece in pieces(line) {
                match piece {
                    Piece::Text(text) => {
                        for target in link_targets(text) {
                            if target.is_empty() || is_external(target) {
                                continue;
                            }
                            let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
                            let resolved = if path.is_empty() {
                                Some(file.clone())
                            } else {
                                normalize(&dir.join(path))
                            };
                            let Some(resolved) = resolved else {
                                out.push(format!("{at}: `{target}` leaves the repository"));
                                continue;
                            };
                            if on_site && !resolved.starts_with(DOCS) {
                                out.push(format!(
                                    "{at}: `{target}` leaves {DOCS}/, which is all the site serves"
                                ));
                                continue;
                            }
                            if !exists(&resolved) {
                                out.push(format!("{at}: `{target}` names no file"));
                                continue;
                            }
                            if anchor.is_empty() {
                                continue;
                            }
                            match anchors.get(resolved.as_path()) {
                                Some(slugs) if slugs.contains(anchor) => {}
                                Some(_) => out.push(format!(
                                    "{at}: `{target}` names no heading of {}",
                                    resolved.display()
                                )),
                                None => out.push(format!(
                                    "{at}: `{target}` gives an anchor to a file that is not a page"
                                )),
                            }
                        }
                    }
                    Piece::Code(code) => {
                        for path in code.split_whitespace().filter_map(repository_path) {
                            if !exists(Path::new(path)) {
                                out.push(format!("{at}: `{path}` does not exist"));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

#[test]
fn every_link_anchor_and_path_in_the_docs_resolves() {
    let pages = pages();
    assert!(
        pages.keys().any(|file| file.starts_with("docs/adr")),
        "no ADR was read; the walk is wrong"
    );
    let root = root();
    let problems = problems(&pages, &|path| root.join(path).exists());
    assert!(
        problems.is_empty(),
        "links, anchors or paths in the docs do not resolve:\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn the_repository_roots_exist() {
    let root = root();
    let missing: Vec<&str> = REPOSITORY_ROOTS
        .into_iter()
        .filter(|name| !root.join(name).is_dir())
        .collect();
    assert!(missing.is_empty(), "no such directory: {}", missing.join(", "));
}

#[test]
fn a_heading_is_slugged_as_the_site_does() {
    assert_eq!(
        slug("スリープ、再起動、ネットワークの切り替え"),
        "スリープ-再起動-ネットワークの切り替え"
    );
    assert_eq!(slug("`jiyu` 要件定義書"), "jiyu-要件定義書");
    assert_eq!(slug("jiyu logs [-f] [-n &lt;行数&gt;]"), "jiyu-logs-f-n-行数");
    assert_eq!(
        slug("`--test-workspace` を CI に足した"),
        "test-workspace-を-ci-に足した"
    );
    assert_eq!(slug("jiyu run [-- <command>]"), "jiyu-run");
    assert_eq!(slug("`<データディレクトリ>` の中"), "データディレクトリ-の中");
    assert_eq!(slug("名前解決（macOS 27）"), "名前解決-macos-27");
    assert_eq!(
        slug("macOS 15 以前での `/etc/resolver/localhost`"),
        "macos-15-以前での-etc-resolver-localhost"
    );
    let text = "# A\n\n## 効果\n\n```sh\n# 効果\n```\n\n## 効果\n";
    let expected: BTreeSet<String> = ["a", "効果", "効果-1"].into_iter().map(str::to_owned).collect();
    assert_eq!(anchors(text), expected);
}

#[test]
fn a_broken_link_anchor_or_path_is_found() {
    let pages: BTreeMap<PathBuf, String> = [
        (
            "docs/guide/a.md",
            "# A\n\n## 統一 Origin\n\n\
             [ok](b.md) [ok](#統一-origin) [ok](../adr/c.md#決定)\n\
             [gone](missing.md) [no heading](b.md#ない) [out](../../crates/x.rs)\n\
             `crates/jiyu/src/main.rs` `crates/jiyu/src/gone.rs` `docs/tech-notes/verification-<年>.md`\n\
             ```\n[fenced](nowhere.md) `crates/fenced.rs`\n```\n\
             `[code](nowhere.md)` [web](https://example.com/a.md)\n",
        ),
        ("docs/guide/b.md", "# B\n"),
        ("docs/adr/c.md", "# C\n\n## 決定\n"),
    ]
    .into_iter()
    .map(|(file, text)| (PathBuf::from(file), text.to_owned()))
    .collect();
    let files: BTreeSet<PathBuf> = pages
        .keys()
        .cloned()
        .chain([
            PathBuf::from("crates/jiyu/src/main.rs"),
            PathBuf::from("crates/x.rs"),
        ])
        .collect();
    let found = problems(&pages, &|path| files.contains(path));
    assert_eq!(
        found,
        [
            "docs/guide/a.md:6: `missing.md` names no file",
            "docs/guide/a.md:6: `b.md#ない` names no heading of docs/guide/b.md",
            "docs/guide/a.md:6: `../../crates/x.rs` leaves docs/, which is all the site serves",
            "docs/guide/a.md:7: `crates/jiyu/src/gone.rs` does not exist",
        ]
    );
}
