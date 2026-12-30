//! Dev tasks for the workspace, run as `cargo task`.

use std::env;
use std::process::ExitCode;

#[cfg(feature = "cross")]
use cargo_zigbuild::macos::install_name_tool;
use clap::{Args, Parser, Subcommand};

use self::selection::Selection;

mod bench;
mod build;
mod ci;
mod clean;
mod coverage;
#[cfg(feature = "cross")]
mod cross;
mod e2e;
mod fmt;
mod install;
mod kani;
mod lint;
#[cfg(feature = "app")]
mod logs;
#[cfg(feature = "app")]
mod man;
#[cfg(feature = "app")]
mod mcpb;
mod plain_env;
mod plugin_test;
mod proptest;
mod quick;
mod release;
mod run;
mod selection;
mod test;
mod test_runs;
mod uninstall;
mod util;
mod warm;

/// Task result; any `Err` is printed and turns into a non-zero exit.
pub(crate) type TaskOutcome = Result<(), Box<dyn std::error::Error>>;

/// Project task runner. Run `cargo task <task>`.
#[derive(Parser)]
#[command(bin_name = "cargo task")]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Args)]
struct Diff {
    /// Only what the diff reaches: changed integration test files select their own targets, and
    /// any other file that a step reads selects all.
    #[arg(long)]
    changed: bool,
    /// The commit that `--changed` compares with, through the merge base with `HEAD`.
    #[arg(
        long,
        value_name = "REF",
        requires = "changed",
        default_value = "origin/main"
    )]
    base: String,
}

/// Variant doc comments *are* the `--help` text — no separate usage
/// block to drift. clap kebab-cases names (`Proptest` →
/// `proptest`), so the invocation surface stays stable.
#[derive(Subcommand)]
enum Task {
    /// The fast loop for an edit of the app: clippy, the unit tests and the test binaries that
    /// start no daemon. Not the gate.
    Quick {
        /// Only the tests whose name holds this text.
        filter: Option<String>,
    },
    /// Run unit tests.
    Test {
        #[command(flatten)]
        diff: Diff,
    },
    /// Build the `agent-gossip` binary. Cross-compile with `--target <triple>` or the
    /// `--arch <arch>` shorthand (glibc Linux, for the Pi fleet) through a
    /// project-pinned zig + cargo-zigbuild toolchain — self-contained, never the
    /// global zig or a global `cargo install`.
    Build {
        /// Full target triple, e.g. `aarch64-unknown-linux-gnu`. A `.<version>`
        /// suffix pins the glibc floor, e.g. `…-gnu.2.31`.
        #[arg(long)]
        target: Option<String>,
        /// Architecture shorthand ⇒ `<arch>-unknown-linux-gnu.2.31` (e.g.
        /// `aarch64`, `x86_64`). Mutually exclusive with `--target`.
        #[arg(long)]
        arch: Option<String>,
        /// Optimized release build (default: debug).
        #[arg(long)]
        release: bool,
    },
    /// Run benchmarks. No args = everything; `transfer` = the loopback
    /// transfer soak only; any other arg = a divan filter for the
    /// microbenchmarks (e.g. `bench derive_secret`).
    Bench {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Build the release binary.
    Release,
    /// Run the binary (`cargo run`). Extra args go to `agent-gossip`
    /// (e.g. `cargo task run create`).
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run the e2e suite (`e2e/run.ts`, needs bun) on the build of this tree.
    /// No args = the `smoke` scenarios on this machine; extra args go to the
    /// suite (e.g. `cargo task e2e churn --local`, `cargo task e2e all`).
    E2e {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Install the binary.
    Install,
    /// Uninstall the binary.
    Uninstall,
    /// Run tests with coverage.
    Coverage,
    /// Run the CI gate.
    Ci {
        #[command(flatten)]
        diff: Diff,
    },
    /// Format source files.
    Fmt,
    /// Run clippy lints.
    Lint,
    /// Run the Kani proofs (needs `cargo kani`). Not part of `ci`. Extra args go to `cargo kani`
    /// (e.g. `cargo task kani --harness <path>`).
    Kani {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Remove build artifacts.
    Clean,
    /// Give a new checkout of this repository the target folder of this one, so that it builds no
    /// dependency again.
    Warm {
        /// The top folder of the other checkout. It has no target folder yet.
        checkout: std::path::PathBuf,
    },
    /// Print the logs directory (creating it if missing).
    Logs,
    /// Generate roff man pages into `target/man/` (needs `clap_mangen`).
    Man,
    /// Pack a Claude Desktop extension (`.mcpb`) into `target/mcpb/`: the
    /// `agent-gossip` binary run as an MCP server, one bundle per target.
    Mcpb {
        /// The binary to pack (default: `target/release/agent-gossip`).
        #[arg(long)]
        binary: Option<std::path::PathBuf>,
        /// The target triple the binary was built for (default: this host).
        #[arg(long)]
        target: Option<String>,
    },
    /// Validate and test the Claude Code plugin (`claude plugin validate` + `test`).
    PluginTest,
    /// Run property-based tests.
    Proptest,
    /// Internal: cargo-zigbuild's `zig cc`/`c++`/`ar` shim. cargo-zigbuild's
    /// cross-link wrapper re-execs THIS binary as `<exe> zig …` (it resolves
    /// itself via `current_exe()`), so the cross build in `build` can only link
    /// if this arm exists. Not for human use.
    #[cfg(feature = "cross")]
    #[command(hide = true, subcommand)]
    Zig(cargo_zigbuild::Zig),
}

fn main() -> ExitCode {
    // cargo-zigbuild is a multi-call binary: for the archiver step it copies
    // THIS executable to `ar`/`lib`/`dlltool` and dispatches on argv[0]. When
    // the cross build invokes one of those copies, stand in for cargo-zigbuild
    // exactly as its own `main` does. (The `cc`/`c++`/`ranlib` wrappers are
    // instead scripts that call `<exe> zig …`, handled by `Task::Zig`.)
    #[cfg(feature = "cross")]
    if let Some(code) = run_as_zig_multicall() {
        return code;
    }
    // Not for the zig shim: it runs below a cargo build, where these variables describe the
    // package that builds.
    if env::args_os().nth(1).is_none_or(|task| task != "zig") {
        match plain_env::restarted() {
            Ok(None) => {}
            Ok(Some(exit)) => return exit,
            Err(error) => {
                util::output::error(&format!(
                    "cannot restart without cargo's variables: {error}"
                ));
                return ExitCode::FAILURE;
            }
        }
    }

    let cli = Cli::parse();
    // Held to the end of a task that starts programs from the target folder. Also of `run`: its
    // program can start itself again by path, as the MCP server does for a daemon.
    let claim = if matches!(
        cli.task,
        Task::Quick { .. } | Task::Test { .. } | Task::Ci { .. }
    ) {
        Some(util::Claim::CleanFirst)
    } else if matches!(
        cli.task,
        Task::Proptest | Task::Bench { .. } | Task::Coverage | Task::E2e { .. } | Task::Run { .. }
    ) {
        Some(util::Claim::Keep)
    } else {
        None
    };
    let _target = claim.and_then(util::claim_target);
    let outcome: TaskOutcome = match cli.task {
        Task::Quick { filter } => quick::run(filter.as_deref()),
        Task::Test { diff } => select(&diff).and_then(|selection| test::run(&selection)),
        Task::Build {
            target,
            arch,
            release,
        } => build::run(target.as_deref(), arch.as_deref(), release),
        Task::Bench { args } => bench::run(&args),
        Task::Release => release::run(),
        Task::Run { args } => run::run(&args),
        Task::E2e { args } => e2e::run(&args),
        Task::Install => install::run(),
        Task::Uninstall => uninstall::run(),
        Task::Coverage => coverage::run(),
        Task::Ci { diff } => select(&diff).and_then(|selection| ci::run(&selection)),
        Task::Fmt => fmt::run(),
        Task::Lint => lint::run(),
        Task::Kani { args } => kani::run(&args),
        Task::Clean => clean::run(),
        Task::Warm { checkout } => warm::run(&checkout),
        #[cfg(not(feature = "app"))]
        Task::Logs | Task::Man | Task::Mcpb { .. } => util::reexec::with_feature("app"),
        #[cfg(feature = "app")]
        Task::Logs => logs::run(),
        #[cfg(feature = "app")]
        Task::Man => man::run(),
        #[cfg(feature = "app")]
        Task::Mcpb { binary, target } => mcpb::run(binary.as_deref(), target.as_deref()),
        Task::PluginTest => plugin_test::run(),
        Task::Proptest => proptest::run(),
        #[cfg(feature = "cross")]
        Task::Zig(zig) => zig
            .execute()
            .map_err(|err| -> Box<dyn std::error::Error> { err.into() }),
    };
    exit_code(outcome)
}

fn select(diff: &Diff) -> Result<Selection, Box<dyn std::error::Error>> {
    if !diff.changed {
        return Ok(Selection::Everything);
    }
    let files = util::changed_files(&diff.base)?;
    let root = util::repo_root();
    let sources = util::crate_sources()?;
    let selection = Selection::of(&files, |path| root.join(path).is_file(), &sources);
    util::output::status("Changed", &format!("{} files: {selection:?}", files.len()));
    Ok(selection)
}

fn exit_code<E: std::fmt::Display>(outcome: Result<(), E>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            util::output::error(&error.to_string());
            ExitCode::FAILURE
        }
    }
}

/// Mirror of cargo-zigbuild's `main` program-name dispatch: when this binary is
/// invoked under the name of a tool cargo-zigbuild copies itself to (`ar` /
/// `lib` / `dlltool` / `install_name_tool`), run that tool via the library and
/// return the exit code. Returns `None` for a normal `cargo task …` invocation.
#[cfg(feature = "cross")]
fn run_as_zig_multicall() -> Option<ExitCode> {
    use cargo_zigbuild::Zig;

    let mut args = env::args();
    let program = args.next()?;
    let name = std::path::Path::new(&program)
        .file_stem()?
        .to_string_lossy()
        .into_owned();

    let result: anyhow::Result<()> = if name.eq_ignore_ascii_case("ar") {
        Zig::Ar {
            args: args.collect(),
        }
        .execute()
    } else if name.eq_ignore_ascii_case("lib") {
        Zig::Lib {
            args: args.collect(),
        }
        .execute()
    } else if name.ends_with("dlltool") {
        Zig::Dlltool {
            args: args.collect(),
        }
        .execute()
    } else if name.eq_ignore_ascii_case("install_name_tool") {
        install_name_tool::execute(args)
    } else {
        return None;
    };

    Some(exit_code(result))
}
