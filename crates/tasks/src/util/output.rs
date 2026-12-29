use anstyle::{AnsiColor, Style};

/// A right-aligned bold-green `verb`, then `message`, on stdout. The look of `agent_gossip::status`,
/// not a call to it, so that a plain `cargo task` does not build the app.
pub(crate) fn status(verb: &str, message: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Green.into())).bold();
    anstream::println!("{style}{verb:>12}{style:#} {message}");
}

/// As [`status`], on stderr. A closed stderr is no failure.
pub(crate) fn status_on_stderr(verb: &str, message: &str) {
    use std::io::Write as _;

    let style = Style::new().fg_color(Some(AnsiColor::Green.into())).bold();
    drop(writeln!(
        anstream::stderr(),
        "{style}{verb:>12}{style:#} {message}"
    ));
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
    status_on_stderr("Rerunning", &format!("with `--features {feature}`"));
}
