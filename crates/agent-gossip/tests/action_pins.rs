//! Each action that a workflow runs is pinned to a commit.

use std::path::Path;

/// A tag of an action can move to other code, which then runs with the tokens of the job. A commit
/// cannot move. An action of this repository starts with `./` and needs no pin.
#[test]
fn each_action_is_pinned_to_a_commit() {
    let workflows = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut loose = Vec::new();
    for entry in std::fs::read_dir(workflows).expect("the repository holds its workflows") {
        let path = entry.expect("a listed workflow can be read").path();
        let text = std::fs::read_to_string(&path).expect("a workflow is UTF-8 text");
        let actions = text.lines().filter_map(|line| line.split_once("uses: "));
        let unpinned = |action: &str| !action.starts_with("./") && !is_pinned(action);
        loose.extend(
            actions
                .map(|(_, action)| action.to_owned())
                .filter(|action| unpinned(action)),
        );
    }
    assert!(loose.is_empty(), "these actions can change: {loose:?}");
}

fn is_pinned(action: &str) -> bool {
    let reference = action.split_whitespace().next().unwrap_or_default();
    let commit = reference.split_once('@').map(|(_, commit)| commit);
    commit.is_some_and(|commit| {
        commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}
