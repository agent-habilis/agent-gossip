// Cargo-style status output for the operator-facing commands (`plug`, `unplug`,
// `doctor`) and for the `cargo task` dev runner — a right-aligned (12-col) bold
// verb + message.
//
// Lives here, not in the engine: it is pure presentation for *this* product's
// commands, and the engine renders nothing. `cargo task` shares it rather than
// forking a copy — both audiences want the same lines.
//
// Written through `anstream`, which resolves color support per stream at write
// time: a terminal gets ANSI, a pipe/file/`NO_COLOR` gets plain bytes. So the
// color never reaches an agent capturing stdout, and no caller needs a `--color`
// flag or a TTY check of its own.
//
// Stream split: stdout is the product, stderr is only for errors. A status line
// IS the product of `plug`/`unplug` (they print nothing else), so it goes to
// stdout and survives `agent-gossip plug > roster.txt`. Only `warn`/`error` —
// diagnostics, not output — go to stderr.

use std::path::Path;

use anstyle::{AnsiColor, Style};

/// A status line: a right-aligned-12 bold-green `verb` then `msg`, on stdout.
/// An empty `msg` prints the verb alone, no trailing space.
pub fn status(verb: &str, message: &str) {
    line(AnsiColor::Green, verb, message);
}

/// Like [`status`] but bold-**yellow** — for "not set up" / "out of date" rows.
pub fn status_warn(verb: &str, message: &str) {
    line(AnsiColor::Yellow, verb, message);
}

fn line(color: AnsiColor, verb: &str, message: &str) {
    let style = Style::new().fg_color(Some(color.into())).bold();
    if message.is_empty() {
        anstream::println!("{style}{verb:>12}{style:#}");
    } else {
        anstream::println!("{style}{verb:>12}{style:#} {message}");
    }
}

/// A cargo-style `warning: {message}` line (bold-yellow `warning`), on stderr.
pub fn warn(message: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Yellow.into())).bold();
    anstream::eprintln!("{style}warning{style:#}: {message}");
}

/// A cargo-style `error: {message}` line (bold-red `error`), on stderr.
pub fn error(message: &str) {
    let style = Style::new().fg_color(Some(AnsiColor::Red.into())).bold();
    anstream::eprintln!("{style}error{style:#}: {message}");
}

/// A path for display: `$HOME` collapsed to `~`, else the full path.
#[must_use]
pub fn home_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    home_path_in(path, home.as_deref().map(Path::new))
}

/// A path for display with `home` collapsed to `~`, and `home` itself shown as
/// `~` alone: the form the status line and the graph tools show.
#[must_use]
pub(crate) fn home_path_in(path: &Path, home: Option<&Path>) -> String {
    let Some(rest) = home.and_then(|home| path.strip_prefix(home).ok()) else {
        return path.display().to_string();
    };
    if rest.as_os_str().is_empty() {
        return "~".to_owned();
    }
    format!("~/{}", rest.display())
}
