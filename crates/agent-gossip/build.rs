//! Stage the harness plugins that `agent-gossip plug` installs into
//! `$OUT_DIR` (`src/cli/agent.rs` embeds them with `include_dir!`), leaving
//! out tests, docs and build cruft, and emit a fingerprint of the staged
//! output so editing a plugin forces a rebuild (`include_dir!` is otherwise
//! untracked on stable). A link in a plugin folder (the pi extension's and the
//! agy plugin's `gossip-core.ts`) is staged as a copy of the file it names.
//!
//! Also stamps the build's git identity into `VERGEN_GIT_SHA` /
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

/// Folders one plugin borrows from another at staging: the agy plugin serves the
/// Claude Code plugin's `/gossip:*` skills, which drive only the MCP tools, and
/// the pi extension reads them as its `/gossip-*` commands, so every harness gets
/// the same commands from one source.
const SHARED: &[(&str, &str)] = &[
    ("claude-code/skills", "agy-plugin/skills"),
    ("claude-code/skills", "pi-extension/skills"),
];

/// The server playbook the pi extension runs as `/gossip-receive`, which no
/// skill carries. The Claude Code plugin leaves it out: its push makes it moot.
const PI_PLAYBOOK: &str = "receive.md";

/// The skills that run a server playbook carry its text word for word, so the
/// `/gossip:*` command and the MCP prompt of the same name never drift apart.
const PLAYBOOK_SKILLS: &[&str] = &["orchestrate", "review", "task"];

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut hasher = DefaultHasher::new();
    for (source, staged) in PLUGINS {
        let dest = out_dir.join(staged);
        stage_plugin(&plugins_dir().join(source), &dest);
    }
    for (source, staged) in SHARED {
        copy_plugin_tree(&plugins_dir().join(source), &out_dir.join(staged));
    }
    let pi_prompts = out_dir.join("pi-extension/prompts");
    std::fs::create_dir_all(&pi_prompts)
        .unwrap_or_else(|error| panic!("mkdir {}: {error}", pi_prompts.display()));
    let playbook = prompts_dir().join(PI_PLAYBOOK);
    std::fs::copy(&playbook, pi_prompts.join(PI_PLAYBOOK))
        .unwrap_or_else(|error| panic!("copy {}: {error}", playbook.display()));
    check_playbook_skills();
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
    emit_git_stamp();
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

/// Fail the build when a playbook skill no longer carries its prompt's text.
fn check_playbook_skills() {
    for name in PLAYBOOK_SKILLS {
        let prompt_path = prompts_dir().join(format!("{name}.md"));
        let skill_path = plugins_dir().join(format!("claude-code/skills/{name}/SKILL.md"));
        let prompt = std::fs::read_to_string(&prompt_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", prompt_path.display()));
        let skill = std::fs::read_to_string(&skill_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", skill_path.display()));
        assert!(
            skill.contains(prompt.trim()),
            "{} must carry {} word for word: copy the prompt into the skill",
            skill_path.display(),
            prompt_path.display(),
        );
    }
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
