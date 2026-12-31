//! Stage the harness plugins that `agent-gossip plug` installs into
//! `$OUT_DIR` (`src/cli/agent.rs` embeds them with `include_dir!`), leaving
//! out tests, docs and build cruft, and emit a fingerprint of the staged
//! output so editing a plugin forces a rebuild (`include_dir!` is otherwise
//! untracked on stable). A link in a plugin folder (the pi extension's and the
//! agy plugin's `gossip-core.ts`) is staged as a copy of the file it names.
//!
//! Also stamps the git identity of a build that can ship into `VERGEN_GIT_SHA` /
//! `VERGEN_GIT_DIRTY`, which [`agent_gossip::version`] splices into every
//! version surface. This has to happen *here*: the engine moved to its own
//! repo, so its stamp names a `habilis-network` commit, and reading it would have
//! `agent-gossip --version` report a SHA that does not exist in this history.
//!
//! Deliberately **not** `Emitter::idempotent()`: vergen emits the
//! `rerun-if-changed` directives for `.git/HEAD` + the active ref only when
//! idempotent is off (vergen-gitcl `inner_add_git_map_entries`). With the flag
//! on, nothing invalidates the cached build-script output, and any reused
//! target dir — `cargo install --path` reuses the workspace `target/release` —
//! serves a fossilized stamp forever: installs kept reporting `765793f` for
//! days of newer commits. A non-git build (released tarball) still compiles
//! without the flag: the emitter's default error path (`fail_on_error` off)
//! emits placeholder values for the requested keys instead of failing.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use vergen_gitcl::{Emitter, GitclBuilder};

/// Names never staged or embedded: tests, docs, build cruft, local deps, and the
/// type stubs that `claude plugin test` generates (`types`, and the
/// `tsconfig.json` that extends them).
const SKIP: &[&str] = &[
    "tests",
    "node_modules",
    ".git",
    ".DS_Store",
    "bun.lock",
    ".claude",
    "biome.json",
    "AGENTS.md",
    "README.md",
    "types",
    "tsconfig.json",
];

/// Each staged plugin: its source folder under `plugins/`, and its folder
/// under `$OUT_DIR`.
const PLUGINS: &[(&str, &str)] = &[
    ("claude-code", "claude-code-plugin"),
    ("claude-code-ui", "claude-code-ui-plugin"),
    ("agy", "agy-plugin"),
    ("pi/agent-gossip", "pi-extension"),
];

/// The server's playbooks, which the pi extension serves as its `/gossip-*` commands: pi lists no
/// MCP prompts of a server whose tools it declares directly.
const PI_PROMPTS: &[&str] = &["orchestrate.md", "receive.md", "review.md", "task.md"];

fn main() {
    // Only the CLI installs the plugins, so a build without `host` embeds none.
    if std::env::var_os("CARGO_FEATURE_HOST").is_some() {
        stage_plugins();
    } else {
        println!("cargo:rerun-if-changed=build.rs");
    }
    // Cargo compiles the crate again for each new stamp, so a dev and a ci build name no commit:
    // else each commit costs the next dev and test build that compile. Each other opt-level is
    // a build that somebody can ship.
    println!("cargo:rustc-check-cfg=cfg(commit_stamp)");
    let opt_level = std::env::var("OPT_LEVEL").expect("cargo sets OPT_LEVEL");
    if !matches!(opt_level.as_str(), "0" | "1") {
        println!("cargo:rustc-cfg=commit_stamp");
        emit_git_stamp();
    }
}

/// Stages each plugin and the pi playbooks into `$OUT_DIR`, and emits their fingerprint.
fn stage_plugins() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut hasher = DefaultHasher::new();
    for (source, staged) in PLUGINS {
        let dest = out_dir.join(staged);
        stage_plugin(&plugins_dir().join(source), &dest);
    }
    let pi_prompts = out_dir.join("pi-extension/prompts");
    std::fs::create_dir_all(&pi_prompts)
        .unwrap_or_else(|error| panic!("mkdir {}: {error}", pi_prompts.display()));
    for prompt in PI_PROMPTS {
        let playbook = prompts_dir().join(prompt);
        std::fs::copy(&playbook, pi_prompts.join(prompt))
            .unwrap_or_else(|error| panic!("copy {}: {error}", playbook.display()));
    }
    for (_, staged) in PLUGINS {
        let dest = out_dir.join(staged);
        hash_dir(&dest, &dest, &mut hasher);
    }
    println!("cargo:rerun-if-changed=../../plugins");
    println!("cargo:rerun-if-changed=src/mcp/prompts");
    println!(
        "cargo:rustc-env=AGENT_GOSSIP_EMBED_FINGERPRINT={:016x}",
        hasher.finish()
    );
}

/// Emit `VERGEN_GIT_SHA` / `VERGEN_GIT_DIRTY` for [`agent_gossip::version`].
/// A non-git build (released tarball) silently gets vergen's placeholders
/// rather than failing — see the module docs for why `idempotent` stays off.
fn emit_git_stamp() {
    let Ok(gitcl) = GitclBuilder::default().sha(true).dirty(true).build() else {
        return;
    };
    let _ = Emitter::default()
        .add_instructions(&gitcl)
        .and_then(|emitter| emitter.emit());
    emit_branch_ref_watch();
}

/// Rerun the stamp when the checked-out branch moves, in a worktree too. vergen watches
/// `<git-dir>/HEAD` and `<git-dir>/<branch ref>`, but in a worktree `<git-dir>` is
/// `.git/worktrees/<name>`, and the branch ref lives in the common dir: vergen skips the path
/// that does not exist, `HEAD` keeps its text on a commit, and the stamp stays at the commit
/// of the first build. `git rev-parse --git-path` gives the path where git keeps the ref,
/// relative to the folder that git runs in, the package folder here. It needs no
/// `--path-format`, which Git before 2.31 does not know.
///
/// A ref that is only in `packed-refs` has no file yet, and a commit writes it: the folder
/// that will hold it is watched instead. A missing path is never emitted, as cargo would rerun
/// the script on every build. A detached `HEAD` names its commit in `HEAD`, which vergen watches.
fn emit_branch_ref_watch() {
    let package =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let Some(branch) = git(&package, &["symbolic-ref", "-q", "HEAD"]) else {
        return;
    };
    let Some(loose) = git(&package, &["rev-parse", "--git-path", &branch]) else {
        return;
    };
    let loose = package.join(loose);
    if let Some(watched) = loose.ancestors().find(|path| path.exists()) {
        println!("cargo:rerun-if-changed={}", watched.display());
    }
}

/// The trimmed output of a git command run in `folder`, or `None` when it fails.
fn git(folder: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(folder)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_owned())
}

/// `plugins/` sits at the workspace root, two levels above this package.
///
/// Read at script *runtime*, never via `env!`: the compile-time macro bakes
/// the path into the cached build-script binary, and after the checkout moves
/// the script keeps staging the old location's plugins — fresh mtimes, stale
/// content, no error as long as the old path exists.
fn plugins_dir() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Path::new(&manifest_dir).join("../../plugins")
}

/// The MCP prompts of the server, which `src/mcp/prompt_catalog.rs` embeds.
fn prompts_dir() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Path::new(&manifest_dir).join("src/mcp/prompts")
}

/// Copy one plugin folder into `dest`, skipping `SKIP` entries, and stamp the
/// version of its manifest from `CARGO_PKG_VERSION`, so the plugin version
/// moves with the binary that installs it. Claude Code keeps the manifest in
/// `.claude-plugin/`, agy at the plugin's root.
fn stage_plugin(src: &Path, dest: &Path) {
    if dest.exists() {
        std::fs::remove_dir_all(dest)
            .unwrap_or_else(|error| panic!("clear {}: {error}", dest.display()));
    }
    copy_plugin_tree(src, dest);
    for manifest in [".claude-plugin/plugin.json", "plugin.json"] {
        let manifest_path = dest.join(manifest);
        if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
            let pkg_version = env!("CARGO_PKG_VERSION");
            let stamped = stamp_plugin_version(&raw, pkg_version);
            std::fs::write(&manifest_path, stamped)
                .unwrap_or_else(|error| panic!("write {}: {error}", manifest_path.display()));
        }
    }
}

fn stamp_plugin_version(raw: &str, version: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        if line.trim_start().starts_with("\"version\":") {
            let indent_len = line.len() - line.trim_start().len();
            let indent = &line[..indent_len];
            let suffix = if line.trim_end().ends_with(',') {
                ","
            } else {
                ""
            };
            let _ = writeln!(out, "{indent}\"version\": \"{version}\"{suffix}");
        } else {
            out.push_str(line);
        }
    }
    out
}

fn copy_plugin_tree(src: &Path, dest: &Path) {
    std::fs::create_dir_all(dest)
        .unwrap_or_else(|error| panic!("mkdir {}: {error}", dest.display()));
    let entries =
        std::fs::read_dir(src).unwrap_or_else(|error| panic!("read {}: {error}", src.display()));
    for entry in entries.flatten() {
        let name = entry.file_name();
        if SKIP.iter().any(|skip| name == **skip) {
            continue;
        }
        let src_path = entry.path();
        let dest_path = dest.join(&name);
        if src_path.is_dir() {
            copy_plugin_tree(&src_path, &dest_path);
        } else {
            std::fs::copy(&src_path, &dest_path)
                .unwrap_or_else(|error| panic!("copy {}: {error}", src_path.display()));
        }
    }
}

/// Feed `dir`'s staged tree (root-relative paths + file bytes) into `hasher`,
/// in a deterministic order so the fingerprint is stable across builds and
/// machines (`OUT_DIR` itself never taints the hash).
fn hash_dir(root: &Path, dir: &Path, hasher: &mut DefaultHasher) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        path.strip_prefix(root)
            .expect("entry lives under the hashed root")
            .to_string_lossy()
            .hash(hasher);
        if path.is_dir() {
            hash_dir(root, &path, hasher);
        } else if let Ok(bytes) = std::fs::read(&path) {
            bytes.hash(hasher);
        }
    }
}
