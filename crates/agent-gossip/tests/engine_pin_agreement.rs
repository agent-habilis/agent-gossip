//! The wasm client builds against the same engine tag as the app.

const APP_MANIFEST: &str = include_str!("../../../Cargo.toml");
const WASM_MANIFEST: &str = include_str!("../../agent-gossip-wasm-client/Cargo.toml");

fn tag_of_line(line: &str) -> Option<&str> {
    let after: &str = line.split("tag = \"").nth(1)?;
    after.split('"').next()
}

fn app_engine_tag() -> &'static str {
    let line: &str = APP_MANIFEST
        .lines()
        .find(|line| line.starts_with("habilis-network = "))
        .expect("the app pins habilis-network by tag");
    tag_of_line(line).expect("the app's habilis-network line carries a tag")
}

/// Every habilis-network line in `manifest` must carry a tag equal to `app_tag`.
fn wasm_pin_problems(manifest: &str, app_tag: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for line in manifest
        .lines()
        .filter(|line| line.contains("habilis-network"))
    {
        match tag_of_line(line) {
            Some(tag) if tag == app_tag => {}
            Some(tag) => problems.push(format!("tag {tag} differs from the app's {app_tag}")),
            None => problems.push(format!("no tag on the line: {line}")),
        }
    }
    problems
}

#[test]
fn every_habilis_network_pin_in_the_wasm_client_matches_the_app() {
    let app_tag = app_engine_tag();
    let problems = wasm_pin_problems(WASM_MANIFEST, app_tag);
    assert!(
        problems.is_empty(),
        "the wasm client pins disagree with the app: {problems:?}"
    );
}

#[test]
fn a_wasm_engine_line_without_a_tag_is_a_problem() {
    let manifest =
        "habilis-network = { git = \"https://github.com/agent-habilis/habilis-network\" }\n";
    let problems = wasm_pin_problems(manifest, "v0.6.1");
    assert!(
        !problems.is_empty(),
        "a habilis-network line with no tag must be reported, not skipped"
    );
}
