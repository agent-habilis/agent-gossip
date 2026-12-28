//! Cargo-style status lines, in the look of `agent_gossip::status`. The runner has its own two so that
//! a plain `cargo task` does not build the app. `anstream` drops the color when the stream is no
//! terminal.

use anstyle::{AnsiColor, Style};

/// A right-aligned bold-green `verb`, then `message`, on stdout.
pub(crate) fn status(verb: &str, message: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Green.into())).bold();
    anstream::println!("{style}{verb:>12}{style:#} {message}");
}

/// A bold-red `error`, then `message`, on stderr.
pub(crate) fn error(message: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Red.into())).bold();
    anstream::eprintln!("{style}error{style:#}: {message}");
}

/// Says on stderr that the runner builds itself again with `feature`. Not on stdout, because
/// `$(cargo task logs)` captures that.
#[cfg(not(all(feature = "app", feature = "cross")))]
pub(crate) fn rerun(feature: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Green.into())).bold();
    anstream::eprintln!(
        "{style}{:>12}{style:#} with `--features {feature}`",
        "Rerunning"
    );
}
