use anyhow::{Context, Result, bail};
use serde_json::Value;
use serde_json::ser::PrettyFormatter;

/// A JSON or JSONC config, edited by splicing its text: an edit replaces the
/// bytes of one member and nothing else, so the comments, trailing commas,
/// layout and key order of the rest stay as the user wrote them. Adding a
/// member and then removing it gives back the text as it was.
pub(crate) struct JsoncText {
    text: String,
    /// The indent of the file's first indented line, so an added member keeps its style.
    indent: String,
}

/// The span of one `"key": value` member of an object.
struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    /// Just past the comma after the value, when one follows.
    comma_end: Option<usize>,
}

/// The span of one object: its braces and its members, in order.
struct Object {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

impl Object {
    fn find(&self, key: &str) -> Option<usize> {
        self.members.iter().position(|member| member.key == key)
    }
}

impl JsoncText {
    /// An empty file reads as an empty object.
    ///
    /// # Errors
    /// The text is not one JSON object, comments and trailing commas allowed.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let text = if text.trim().is_empty() {
            "{}\n".to_owned()
        } else {
            text.to_owned()
        };
        let indent = detect_indent(&text);
        let parsed = Self { text, indent };
        let top = parsed.top()?;
        if skip_trivia(parsed.bytes(), top.close + 1) != parsed.text.len() {
            bail!("the config has text after its object");
        }
        Ok(parsed)
    }

    pub(crate) fn into_string(self) -> String {
        self.text
    }

    /// Whether the object holds no member and no comment.
    pub(crate) fn is_empty(&self) -> bool {
        let compact: String = self.text.split_whitespace().collect();
        compact == "{}"
    }

    /// The value of `container.name`, comments and trailing commas dropped.
    ///
    /// # Errors
    /// `container` is not an object, or the value does not parse.
    pub(crate) fn get(&self, container: &str, name: &str) -> Result<Option<Value>> {
        let Some(plain) = self.get_plain(container, name)? else {
            return Ok(None);
        };
        serde_json::from_str(&plain)
            .map(Some)
            .with_context(|| format!("the `{name}` entry is not valid JSON"))
    }

    /// The text of `container.name` with its comments and trailing commas
    /// dropped and every other byte as written, so a caller can keep each
    /// part's own escapes.
    ///
    /// # Errors
    /// `container` is not an object, or the value does not end.
    pub(crate) fn get_plain(&self, container: &str, name: &str) -> Result<Option<String>> {
        let Some(inner) = self.container(container)? else {
            return Ok(None);
        };
        let Some(index) = inner.find(name) else {
            return Ok(None);
        };
        let member = &inner.members[index];
        plain(&self.text[member.value_start..member.value_end]).map(Some)
    }

    /// Set `container.name` to `value`, adding the container when it is
    /// missing.
    ///
    /// # Errors
    /// `container` is not an object.
    pub(crate) fn set(&mut self, container: &str, name: &str, value: &Value) -> Result<()> {
        let rendered = render(value, &self.indent, 2)?;
        self.set_raw(container, name, &rendered)
    }

    /// Set `container.name` to `raw`, JSON text written as it is: laid out for
    /// the depth of a member of `container` (see [`Self::indent`]).
    ///
    /// # Errors
    /// `container` is not an object.
    pub(crate) fn set_raw(&mut self, container: &str, name: &str, raw: &str) -> Result<()> {
        let key = serde_json::to_string(name).context("a key renders as JSON")?;
        let Some(inner) = self.container(container)? else {
            let nested = format!(
                "{{\n{}{key}: {raw}\n{}}}",
                self.indent.repeat(2),
                self.indent
            );
            let top = self.top()?;
            let outer = serde_json::to_string(container).context("a key renders as JSON")?;
            self.insert(&top, &format!("{outer}: {nested}"), 1);
            return Ok(());
        };
        if let Some(index) = inner.find(name) {
            let member = &inner.members[index];
            self.splice(member.value_start, member.value_end, raw);
        } else {
            self.insert(&inner, &format!("{key}: {raw}"), 2);
        }
        Ok(())
    }

    /// One level of the file's indent.
    pub(crate) fn indent(&self) -> &str {
        &self.indent
    }

    /// Remove `container.name`, and the container with it when that leaves it
    /// empty. Returns whether the member was there.
    ///
    /// # Errors
    /// `container` is not an object.
    pub(crate) fn remove(&mut self, container: &str, name: &str) -> Result<bool> {
        let Some(inner) = self.container(container)? else {
            return Ok(false);
        };
        let Some(index) = inner.find(name) else {
            return Ok(false);
        };
        if inner.members.len() == 1 {
            let top = self.top()?;
            let outer = top
                .find(container)
                .context("the container was just found in the top object")?;
            self.cut(&top, outer);
        } else {
            self.cut(&inner, index);
        }
        Ok(true)
    }

    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    fn top(&self) -> Result<Object> {
        let start = skip_trivia(self.bytes(), 0);
        if self.bytes().get(start) != Some(&b'{') {
            bail!("the config is not a JSON object");
        }
        parse_object(&self.text, start)
    }

    fn container(&self, container: &str) -> Result<Option<Object>> {
        let top = self.top()?;
        let Some(index) = top.find(container) else {
            return Ok(None);
        };
        let start = top.members[index].value_start;
        if self.bytes().get(start) != Some(&b'{') {
            bail!("`{container}` is not a JSON object");
        }
        parse_object(&self.text, start).map(Some)
    }

    /// Add `member` as the last member of `object`, on a line of its own at `depth`.
    fn insert(&mut self, object: &Object, member: &str, depth: usize) {
        let line = format!("{}{member}", self.indent.repeat(depth));
        let Some(last) = object.members.last() else {
            let close = format!("\n{line}\n{}", self.indent.repeat(depth - 1));
            self.splice(object.open + 1, object.close, &close);
            return;
        };
        // A trailing comma stays the file's style: the new last member gets one too. The new
        // line goes after a comment that ends the last member's line, so the comment stays on it.
        if let Some(comma_end) = last.comma_end {
            let at = line_end(self.bytes(), comma_end);
            self.splice(at, at, &format!("\n{line},"));
        } else {
            let at = line_end(self.bytes(), last.value_end);
            self.splice(at, at, &format!("\n{line}"));
            self.splice(last.value_end, last.value_end, ",");
        }
    }

    /// Remove member `index` of `object` with the comma and the line that
    /// [`insert`](Self::insert) adds with it.
    fn cut(&mut self, object: &Object, index: usize) {
        let member = &object.members[index];
        let Some(previous) = index.checked_sub(1).map(|before| &object.members[before]) else {
            let end = object
                .members
                .get(index + 1)
                .map_or(object.close, |next| next.key_start);
            let start = if end == object.close {
                object.open + 1
            } else {
                member.key_start
            };
            self.splice(start, end, "");
            return;
        };
        match (previous.comma_end, member.comma_end) {
            (Some(previous_comma), Some(comma_end)) => {
                let start = line_end(self.bytes(), previous_comma);
                self.splice(start, comma_end, "");
            }
            // The last member, in a file without trailing commas: the comma before it goes too.
            (Some(previous_comma), None) => {
                let start = line_end(self.bytes(), previous_comma);
                self.splice(start, member.value_end, "");
                self.splice(previous_comma - 1, previous_comma, "");
            }
            (None, _) => self.splice(previous.value_end, member.value_end, ""),
        }
    }

    fn splice(&mut self, start: usize, end: usize, with: &str) {
        self.text.replace_range(start..end, with);
    }
}

/// `value` as text indented for `depth`, its first line unindented.
fn render(value: &Value, indent: &str, depth: usize) -> Result<String> {
    use serde::Serialize as _;

    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(
        &mut out,
        PrettyFormatter::with_indent(indent.as_bytes()),
    );
    value
        .serialize(&mut serializer)
        .context("rendering the config")?;
    let text = String::from_utf8(out).context("the rendered config is UTF-8")?;
    let lines: Vec<&str> = text.split('\n').collect();
    Ok(lines.join(&format!("\n{}", indent.repeat(depth))))
}

/// The indent of the file's first indented line, so the written file keeps
/// its style; two spaces for a new or one-line file.
fn detect_indent(text: &str) -> String {
    let mut indents = text.lines().skip(1).map(|line| {
        let rest = line.trim_start_matches([' ', '\t']);
        &line[..line.len() - rest.len()]
    });
    indents
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
        .to_owned()
}

fn parse_object(text: &str, open: usize) -> Result<Object> {
    let bytes = text.as_bytes();
    let mut members = Vec::new();
    let mut at = open + 1;
    loop {
        at = skip_trivia(bytes, at);
        match bytes.get(at) {
            Some(b'}') => {
                return Ok(Object {
                    open,
                    close: at,
                    members,
                });
            }
            Some(b'"') => {}
            _ => bail!("the config is not valid JSON near byte {at}"),
        }
        let key_start = at;
        let key_end = string_end(bytes, key_start)?;
        let key: String = serde_json::from_str(&text[key_start..key_end])
            .with_context(|| format!("a key near byte {key_start} is not a JSON string"))?;
        at = skip_trivia(bytes, key_end);
        if bytes.get(at) != Some(&b':') {
            bail!("the config is not valid JSON near byte {at}");
        }
        let value_start = skip_trivia(bytes, at + 1);
        let value_end = value_end(bytes, value_start)?;
        at = skip_trivia(bytes, value_end);
        let comma_end = match bytes.get(at) {
            Some(b',') => {
                at += 1;
                Some(at)
            }
            Some(b'}') => None,
            _ => bail!("the config is not valid JSON near byte {at}"),
        };
        members.push(Member {
            key,
            key_start,
            value_start,
            value_end,
            comma_end,
        });
    }
}

/// The end of the line at `at` when only blanks and a `//` comment are left
/// on it, else `at`.
fn line_end(bytes: &[u8], at: usize) -> usize {
    let mut end = at;
    while matches!(bytes.get(end), Some(b' ' | b'\t')) {
        end += 1;
    }
    if bytes[end..].starts_with(b"//") {
        while bytes.get(end).is_some_and(|byte| *byte != b'\n') {
            end += 1;
        }
    }
    if matches!(bytes.get(end), Some(b'\n') | None) {
        end
    } else {
        at
    }
}

/// The index past the whitespace and comments at `at`.
fn skip_trivia(bytes: &[u8], mut at: usize) -> usize {
    loop {
        match (bytes.get(at), bytes.get(at + 1)) {
            (Some(byte), _) if byte.is_ascii_whitespace() => at += 1,
            (Some(b'/'), Some(b'/')) => {
                while bytes.get(at).is_some_and(|byte| *byte != b'\n') {
                    at += 1;
                }
            }
            (Some(b'/'), Some(b'*')) => {
                at += 2;
                while at < bytes.len() && !bytes[at..].starts_with(b"*/") {
                    at += 1;
                }
                at = (at + 2).min(bytes.len());
            }
            _ => return at,
        }
    }
}

/// The index past the string that opens at `start`.
fn string_end(bytes: &[u8], start: usize) -> Result<usize> {
    let mut at = start + 1;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'\\' => at += 2,
            b'"' => return Ok(at + 1),
            _ => at += 1,
        }
    }
    bail!("a string near byte {start} does not end")
}

/// The index past the value that starts at `start`.
fn value_end(bytes: &[u8], start: usize) -> Result<usize> {
    match bytes.get(start) {
        Some(b'"') => string_end(bytes, start),
        Some(b'{' | b'[') => bracket_end(bytes, start),
        Some(_) => {
            let mut at = start;
            while bytes
                .get(at)
                .is_some_and(|byte| !byte.is_ascii_whitespace() && !b",}]/".contains(byte))
            {
                at += 1;
            }
            if at == start {
                bail!("the config is not valid JSON near byte {start}");
            }
            Ok(at)
        }
        None => bail!("the config ends where a value should be"),
    }
}

/// The index past the object or array that opens at `start`.
fn bracket_end(bytes: &[u8], start: usize) -> Result<usize> {
    let mut depth = 0usize;
    let mut at = start;
    while let Some(byte) = bytes.get(at) {
        at = match byte {
            b'"' => string_end(bytes, at)?,
            b'/' if matches!(bytes.get(at + 1), Some(b'/' | b'*')) => skip_trivia(bytes, at),
            b'{' | b'[' => {
                depth += 1;
                at + 1
            }
            b'}' | b']' if depth == 1 => return Ok(at + 1),
            b'}' | b']' => {
                depth -= 1;
                at + 1
            }
            _ => at + 1,
        };
    }
    bail!("a value near byte {start} does not end")
}

/// A JSONC value as plain JSON: comments and trailing commas dropped, every
/// other byte kept.
fn plain(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    let mut plain = String::with_capacity(text.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => {
                let end = string_end(bytes, at)?;
                plain.push_str(&text[at..end]);
                at = end;
            }
            b'/' if matches!(bytes.get(at + 1), Some(b'/' | b'*')) => {
                at = skip_trivia(bytes, at);
                plain.push(' ');
            }
            b',' if matches!(bytes.get(skip_trivia(bytes, at + 1)), Some(b'}' | b']')) => {
                at += 1;
            }
            _ => {
                let next = text[at..].chars().next().map_or(1, char::len_utf8);
                plain.push_str(&text[at..at + next]);
                at += next;
            }
        }
    }
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::JsoncText;

    const OPENCODE: &str = r#"{
  // my opencode config
  "theme": "dark", /* inline */
  "mcp": {
    "other": { "type": "local", "command": ["other"], }, // keep
  },
}
"#;

    #[test]
    fn a_jsonc_config_keeps_its_comments_and_round_trips() {
        let mut config = JsoncText::parse(OPENCODE).expect("the test config is valid JSONC");
        let entry = json!({"type": "local", "command": ["/bin/agent-gossip", "mcp"]});
        config
            .set("mcp", "agent-gossip", &entry)
            .expect("`mcp` is an object");
        let added = config.into_string();
        assert!(
            added.contains("// my opencode config") && added.contains("// keep"),
            "comments stay:\n{added}"
        );
        let mut again = JsoncText::parse(&added).expect("the written config is valid JSONC");
        assert_eq!(
            again.get("mcp", "agent-gossip").expect("the entry parses"),
            Some(entry),
            "the entry reads back"
        );
        assert!(
            again
                .remove("mcp", "agent-gossip")
                .expect("`mcp` is an object"),
            "the entry was there"
        );
        assert_eq!(
            again.into_string(),
            OPENCODE,
            "removing gives back the file"
        );
    }

    #[test]
    fn a_missing_container_is_added_and_goes_with_its_last_member() {
        for before in ["", "{}\n", "{\n  \"theme\": \"dark\"\n}\n"] {
            let mut config = JsoncText::parse(before).expect("the test config is valid JSON");
            config
                .set("mcp", "agent-gossip", &json!({"a": 1}))
                .expect("there is no `mcp` yet");
            let added = config.into_string();
            let mut again = JsoncText::parse(&added).expect("the written config is valid JSON");
            assert!(
                again
                    .get("mcp", "agent-gossip")
                    .expect("the written config is valid JSONC")
                    .is_some(),
                "the entry reads back from the new container:\n{added}"
            );
            assert!(
                again
                    .remove("mcp", "agent-gossip")
                    .expect("the written config is valid JSONC"),
                "the entry was there to remove"
            );
            let left = again.into_string();
            if before.contains("theme") {
                assert_eq!(left, before, "the file is given back");
            } else {
                assert!(
                    JsoncText::parse(&left)
                        .expect("the written config is valid JSONC")
                        .is_empty(),
                    "nothing is left: {left:?}"
                );
            }
        }
    }

    #[test]
    fn a_comment_after_the_last_member_stays_on_its_line() {
        let before = "{\n  \"mcp\": {\n    \"a\": 1 // note\n  }\n}\n";
        let mut config = JsoncText::parse(before).expect("the test config is valid JSONC");
        config
            .set("mcp", "agent-gossip", &json!(2))
            .expect("`mcp` is an object");
        let added = config.into_string();
        assert!(
            added.contains("\"a\": 1, // note\n    \"agent-gossip\": 2\n"),
            "{added}"
        );
        let mut again = JsoncText::parse(&added).expect("the test config is valid JSONC");
        assert!(
            again
                .remove("mcp", "agent-gossip")
                .expect("the written config is valid JSONC"),
            "the entry was there to remove"
        );
        assert_eq!(again.into_string(), before, "the file is given back");
    }

    #[test]
    fn a_member_in_the_middle_is_cut_cleanly() {
        let mut config = JsoncText::parse("{\"m\": {\"a\": 1, \"agent-gossip\": 2, \"b\": 3}}")
            .expect("the test config is valid JSON");
        assert!(
            config
                .remove("m", "agent-gossip")
                .expect("the written config is valid JSONC"),
            "the entry was there to remove"
        );
        assert_eq!(
            config.into_string(),
            "{\"m\": {\"a\": 1, \"b\": 3}}",
            "the member, its comma and the space before the next go"
        );
    }

    #[test]
    fn what_is_not_an_object_is_refused() {
        assert!(
            JsoncText::parse("[]").is_err(),
            "a config holds its servers in an object, never an array"
        );
        assert!(
            JsoncText::parse("{} x").is_err(),
            "trailing junk means a broken file, so it is not edited"
        );
        let mut config = JsoncText::parse(r#"{"mcp": []}"#).expect("the test config is valid JSON");
        assert!(
            config.set("mcp", "agent-gossip", &json!({})).is_err(),
            "a non-object container is not replaced"
        );
    }
}
