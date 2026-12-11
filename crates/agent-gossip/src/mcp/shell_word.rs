use crate::cli::plug_bin::PlugBin;

/// `word` as 1 word of a POSIX shell: a path with a space or a quote stays one word. A word of only
/// safe characters stays bare, so the common command reads as typed. Single quotes keep every other
/// byte literal.
pub(crate) fn shell_word(word: &str) -> String {
    let plain = word
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&byte));
    if plain && !word.is_empty() {
        return word.to_owned();
    }
    let pieces: Vec<&str> = word.split('\'').collect();
    format!("'{}'", pieces.join(r"'\''"))
}

/// The words that run this binary as this server runs it, for a command that another process runs:
/// the program, then `--runtime-base` when an override is active (see
/// [`crate::runtime_base::explicit`]). Unquoted: a caller quotes each one with [`shell_word`].
pub(crate) fn this_invocation() -> Vec<String> {
    let mut words = vec![this_program()];
    if let Some(base) = crate::runtime_base::explicit() {
        words.push("--runtime-base".to_owned());
        words.push(base.display().to_string());
    }
    words
}

/// The path that survives an upgrade (see [`PlugBin`]), so a shell whose `PATH` lacks it (a `.mcpb`
/// install) still runs this build. A path that a config string cannot hold is still 1 shell word, so
/// the raw path serves.
fn this_program() -> String {
    PlugBin::resolve().map_or_else(
        |_| {
            std::env::current_exe().map_or_else(
                |_| "agent-gossip".to_owned(),
                |exe| exe.display().to_string(),
            )
        },
        |bin| bin.as_str().to_owned(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_path_with_a_space_or_a_quote_stays_one_shell_word() {
        assert_eq!(
            super::shell_word("/opt/homebrew/bin/agent-gossip"),
            "/opt/homebrew/bin/agent-gossip",
            "a plain path needs no quotes"
        );
        assert_eq!(
            super::shell_word("/Users/a b/bin"),
            "'/Users/a b/bin'",
            "a space would split the path in 2 words"
        );
        assert_eq!(
            super::shell_word("it's"),
            r"'it'\''s'",
            "a quote would end the quoted word early"
        );
        assert_eq!(
            super::shell_word(""),
            "''",
            "an empty word would vanish from the command"
        );
    }
}
