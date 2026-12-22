use std::path::Path;

fn section(manifest: &str, from: &str, to: &str) -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(manifest)).unwrap();
    let start = text.find(from).unwrap();
    let end = start + text[start..].find(to).unwrap();
    text[start..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| line.replace("[workspace.lints.", "[lints."))
        .collect()
}

#[test]
fn lints_match_the_workspace_but_for_unsafe_code() {
    let mut workspace = section("../../Cargo.toml", "[workspace.lints", "[workspace.dependencies]");
    workspace.retain(|line| line != "unsafe_code = \"forbid\"");
    let platform = section("Cargo.toml", "[lints.rust]", "[dependencies]");
    assert_eq!(platform, workspace);
    assert!(!platform.iter().any(|line| line.starts_with("unsafe_code")));
}
