//! Render the multi-file `skills/` sources into the SKILL.md tree (and the
//! `references/` files beside it) that the binary embeds (`src/cli/agent.rs` `include_dir!($OUT_DIR/skills)`), and
//! emit a fingerprint of the *generated* output so editing a source or the
//! renderer itself forces a rebuild (`include_dir!` is otherwise untracked on
//! stable, and fingerprinting the sources would miss renderer-only changes).
//!
//! One `SKILL.md` per skill is what an agent is handed, and agy loads only the
//! first 24000 bytes of its body. So a `SKILL.md` holds what the agent needs
//! before its first tool call, and the long rules sit in `references/<name>.md`
//! files that the body says when to read. The sources stay multi-file for
//! reuse; each SKILL.md template declares its own sources with
//! `<!-- include path="..." -->` directives that `slot-template` expands at
//! build time, and its reference files with
//! `<!-- reference name="..." path="..." -->` lines that this script handles,
//! so adding a skill needs no change here.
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

/// Names never staged/embedded — shared verbatim with `src/cli/agent.rs`'s
/// write-out filter via one `include!`d fragment, so staging and write-out can
/// never disagree (the binary never carries a file it would discard on install).
///
/// `include!` forces a compile-time `env!`, which bakes the path into the
/// cached build-script binary: after the checkout moves, this reads the *old*
/// location until something recompiles the script (`cargo clean -p
/// agent-gossip`). Tolerable here because the fragment rarely changes and a
/// deleted old path fails the compile loudly — but never copy this pattern
/// for paths read at script runtime; see [`skills_dir`].
const SKIP: &[&str] = include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/cli/embed_skip.rs"
));

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let generated = out_dir.join("skills");
    render_skills(&skills_dir(), &generated);
    let claude_plugin = out_dir.join("claude-code-plugin");
    stage_claude_code_plugin(&claude_plugin_dir(), &claude_plugin);
    let antigravity_plugin = out_dir.join("antigravity-plugin");
    stage_antigravity_plugin(&antigravity_plugin_dir(), &antigravity_plugin);
    emit_embed_fingerprint(&generated, &claude_plugin, &antigravity_plugin);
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

/// `skills/` sits at the workspace root, two levels above this package. Anchored
/// to `CARGO_MANIFEST_DIR` rather than the CWD, which cargo only *happens* to set
/// to the package dir — an absolute source path also keeps the `<!-- include -->`
/// directives inside each template resolving against a real base.
///
/// Read at script *runtime*, never via `env!`: the compile-time macro bakes
/// the path into the cached build-script binary, and after the checkout moves
/// the script keeps rendering the old location's skills — fresh mtimes, stale
/// content, no error as long as the old path exists.
fn skills_dir() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Path::new(&manifest_dir).join("../../skills")
}

fn claude_plugin_dir() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Path::new(&manifest_dir).join("../../plugins/claude-code")
}

/// Copy `plugins/claude-code` into `$OUT_DIR/claude-code-plugin`, skipping
/// `tests/` and `SKIP` entries, and stamping `plugin.json`'s version from
/// `CARGO_PKG_VERSION`.
fn stage_claude_code_plugin(src: &Path, dest: &Path) {
    if dest.exists() {
        std::fs::remove_dir_all(dest)
            .unwrap_or_else(|error| panic!("clear {}: {error}", dest.display()));
    }
    copy_plugin_tree(src, dest);
    let manifest_path = dest.join(".claude-plugin/plugin.json");
    if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
        let pkg_version = env!("CARGO_PKG_VERSION");
        let stamped = stamp_plugin_version(&raw, pkg_version);
        std::fs::write(&manifest_path, stamped)
            .unwrap_or_else(|error| panic!("write {}: {error}", manifest_path.display()));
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
        if name == "tests" || SKIP.iter().any(|skip| name == **skip) {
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

fn antigravity_plugin_dir() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Path::new(&manifest_dir).join("../../plugins/antigravity")
}

/// Copy `plugins/antigravity` into `$OUT_DIR/antigravity-plugin`, skipping
/// `tests/` and `SKIP` entries, and stamping `plugin.json`'s version from
/// `CARGO_PKG_VERSION`.
fn stage_antigravity_plugin(src: &Path, dest: &Path) {
    if dest.exists() {
        std::fs::remove_dir_all(dest)
            .unwrap_or_else(|error| panic!("clear {}: {error}", dest.display()));
    }
    copy_plugin_tree(src, dest);
    let manifest_path = dest.join("plugin.json");
    if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
        let pkg_version = env!("CARGO_PKG_VERSION");
        let stamped = stamp_plugin_version(&raw, pkg_version);
        std::fs::write(&manifest_path, stamped)
            .unwrap_or_else(|error| panic!("write {}: {error}", manifest_path.display()));
    }
}

/// Expand every `skills/gossip-*/SKILL.md` template into `dest`: one `SKILL.md`
/// per skill, and the `references/*.md` files that the template names.
/// `shared/` is never emitted.
fn render_skills(src: &Path, dest: &Path) {
    if dest.exists() {
        std::fs::remove_dir_all(dest)
            .unwrap_or_else(|error| panic!("clear {}: {error}", dest.display()));
    }

    let entries: std::fs::ReadDir =
        std::fs::read_dir(src).unwrap_or_else(|error| panic!("read {}: {error}", src.display()));
    let paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    let is_gossip_name = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with("gossip-");
    let mut skills: Vec<PathBuf> = paths.into_iter().filter(|path| path.is_dir()).collect();
    skills.retain(|path| path.file_name().is_some_and(is_gossip_name));
    skills.sort();

    let mut loader = |path: &Path| std::fs::read_to_string(path).map_err(|error| error.to_string());
    for skill_dir in skills {
        let skill = skill_dir
            .file_name()
            .expect("skill dir has a name")
            .to_string_lossy()
            .into_owned();
        let template_path = skill_dir.join("SKILL.md");
        let template = std::fs::read_to_string(&template_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", template_path.display()));
        let (template, references) = take_references(&template, &skill);
        let mut load_template = |path: &Path| {
            if path.file_name().is_some_and(|name| name == "SKILL.md") {
                Ok(template.clone())
            } else {
                loader(path)
            }
        };
        let rendered = slot_template::expand(&template_path, &[], &mut load_template)
            .unwrap_or_else(|error| panic!("skills/{skill}/SKILL.md: {error}"));
        let out = dest.join(&skill);
        std::fs::create_dir_all(&out)
            .unwrap_or_else(|error| panic!("mkdir {}: {error}", out.display()));
        std::fs::write(out.join("SKILL.md"), rendered)
            .unwrap_or_else(|error| panic!("write {}/SKILL.md: {error}", out.display()));
        for reference in references {
            let body = slot_template::expand(&skill_dir.join(&reference.path), &[], &mut loader)
                .unwrap_or_else(|error| {
                    panic!("skills/{skill} reference {}: {error}", reference.name)
                });
            let folder = out.join("references");
            std::fs::create_dir_all(&folder)
                .unwrap_or_else(|error| panic!("mkdir {}: {error}", folder.display()));
            let target = folder.join(format!("{}.md", reference.name));
            std::fs::write(&target, body)
                .unwrap_or_else(|error| panic!("write {}: {error}", target.display()));
        }
    }
}

/// A file that a skill reads on demand, as the template names it with one own-line
/// `<!-- reference name="..." path="..." -->`. The renderer writes it to
/// `references/<name>.md` beside the `SKILL.md`.
struct Reference {
    name: String,
    path: String,
}

/// Cut the `reference` directive lines out of a skill template, so they never
/// reach the rendered `SKILL.md`, and return them in order.
fn take_references(template: &str, skill: &str) -> (String, Vec<Reference>) {
    let mut kept = String::with_capacity(template.len());
    let mut references: Vec<Reference> = Vec::new();
    for line in template.split_inclusive('\n') {
        let opened = line.trim().strip_prefix("<!-- reference ");
        let Some(interior) = opened.and_then(|rest| rest.strip_suffix("-->")) else {
            kept.push_str(line);
            continue;
        };
        let reference = Reference {
            name: attribute(interior, "name", skill),
            path: attribute(interior, "path", skill),
        };
        // The name becomes a file name: a slash would write outside `references/`,
        // and a repeat would silently overwrite the file of the first.
        let plain = |ch: char| ch.is_ascii_lowercase() || ch == '-';
        assert!(
            !reference.name.is_empty() && reference.name.chars().all(plain),
            "skills/{skill}/SKILL.md: reference name {:?} must be lowercase letters and hyphens",
            reference.name
        );
        assert!(
            references.iter().all(|seen| seen.name != reference.name),
            "skills/{skill}/SKILL.md: two references are named {:?}",
            reference.name
        );
        references.push(reference);
    }
    (kept, references)
}

fn attribute(interior: &str, key: &str, skill: &str) -> String {
    let opening = format!("{key}=\"");
    let split = interior.split_once(opening.as_str());
    let (_, after_opening) =
        split.unwrap_or_else(|| panic!("skills/{skill}/SKILL.md: a reference lacks {key}"));
    let (value, _) = after_opening
        .split_once('"')
        .unwrap_or_else(|| panic!("skills/{skill}/SKILL.md: {key} of a reference is not closed"));
    value.to_owned()
}

/// Hash the generated tree and publish it as `AGENT_GOSSIP_EMBED_FINGERPRINT`.
/// `agent.rs` reads it via `env!`, so a changed fingerprint recompiles that
/// module and re-expands the `include_dir!` embed. Hashing the *output* (not
/// the `skills/` sources) also catches renderer changes in this script and
/// the `slot-template` crate; `rerun-if-changed` makes the script re-run when
/// a source changes.
fn emit_embed_fingerprint(generated: &Path, claude_plugin: &Path, antigravity_plugin: &Path) {
    println!("cargo:rerun-if-changed=../../skills");
    println!("cargo:rerun-if-changed=../../plugins/claude-code");
    println!("cargo:rerun-if-changed=../../plugins/antigravity");
    let mut hasher = DefaultHasher::new();
    hash_dir(generated, generated, &mut hasher);
    hash_dir(claude_plugin, claude_plugin, &mut hasher);
    hash_dir(antigravity_plugin, antigravity_plugin, &mut hasher);
    println!(
        "cargo:rustc-env=AGENT_GOSSIP_EMBED_FINGERPRINT={:016x}",
        hasher.finish()
    );
}

/// Feed `dir`'s skip-filtered tree (root-relative paths + file bytes) into
/// `hasher`, in a deterministic order so the fingerprint is stable across
/// builds and machines (`OUT_DIR` itself never taints the hash).
fn hash_dir(root: &Path, dir: &Path, hasher: &mut DefaultHasher) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if SKIP.iter().any(|skip| entry.file_name() == **skip) {
            continue;
        }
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
