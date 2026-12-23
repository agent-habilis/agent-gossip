//! The wasm client builds against the same engine pin as the app.

const APP_MANIFEST: &str = include_str!("../../../Cargo.toml");
const WASM_MANIFEST: &str = include_str!("../../agent-gossip-wasm-client/Cargo.toml");

fn value_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let after: &str = line.split(key).nth(1)?;
    after.split('"').next()
}

/// A pin is a release tag, or a commit while the engine has no tag for the fix we need.
fn pin_of_line(line: &str) -> Option<&str> {
    value_after(line, "tag = \"").or_else(|| value_after(line, "rev = \""))
}

fn app_engine_pin() -> &'static str {
    let line: &str = APP_MANIFEST
        .lines()
        .find(|line| line.starts_with("habilis-network = "))
        .expect("the app pins habilis-network by tag or rev");
    pin_of_line(line).expect("the app's habilis-network line carries a tag or rev")
}

/// Every habilis-network line in `manifest` must carry a pin equal to `app_pin`.
fn wasm_pin_problems(manifest: &str, app_pin: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for line in manifest
        .lines()
        .filter(|line| line.contains("habilis-network"))
    {
        match pin_of_line(line) {
            Some(pin) if pin == app_pin => {}
            Some(pin) => problems.push(format!("pin {pin} differs from the app's {app_pin}")),
            None => problems.push(format!("no pin on the line: {line}")),
        }
    }
    problems
}

#[test]
fn every_habilis_network_pin_in_the_wasm_client_matches_the_app() {
    let app_pin = app_engine_pin();
    let problems = wasm_pin_problems(WASM_MANIFEST, app_pin);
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

const REPO: &str = "https://github.com/agent-habilis/habilis-network";

fn line_with(key: &str, value: &str) -> String {
    format!("habilis-network = {{ git = \"{REPO}\", {key} = \"{value}\" }}\n")
}

#[test]
fn two_different_revs_are_a_problem() {
    let problems = wasm_pin_problems(&line_with("rev", "aaaa111"), "bbbb222");
    assert_eq!(problems.len(), 1, "a rev that differs must be reported");
}

#[test]
fn two_different_tags_are_a_problem() {
    let problems = wasm_pin_problems(&line_with("tag", "v0.8.5"), "v0.8.6");
    assert_eq!(problems.len(), 1, "a tag that differs must be reported");
}

#[test]
fn the_same_rev_is_no_problem() {
    let problems = wasm_pin_problems(&line_with("rev", "aaaa111"), "aaaa111");
    assert!(problems.is_empty(), "equal revs must pass: {problems:?}");
}

#[test]
fn the_same_tag_is_no_problem() {
    let problems = wasm_pin_problems(&line_with("tag", "v0.8.6"), "v0.8.6");
    assert!(problems.is_empty(), "equal tags must pass: {problems:?}");
}
