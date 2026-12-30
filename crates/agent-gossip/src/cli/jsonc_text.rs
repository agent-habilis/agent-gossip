use anyhow::{Context, Result, bail};
use serde_json::Value;
use serde_json::ser::PrettyFormatter;

/// A JSON or JSONC config, edited by splicing its text: an edit replaces the
/// bytes of one member and nothing else, so the comments, trailing commas,
/// layout and key order of the rest stay as the user wrote them. Adding a
/// member and then removing it gives back the text as it was.
pub(crate) struct JsoncText {
    text: String,
    /// The indent of the top object's first member, so an added member keeps
    /// the file's style. A comment's indent is no guide: a `/** ... */` block
    /// indents its lines by one space.
    indent: String,
    /// `\r\n` when the file's first line ends so, so an added line does not
    /// mix the two.
    newline: &'static str,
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
        let bytes = text.as_bytes();
        let top = top_object(&text)?;
        if skip_trivia(bytes, top.close + 1)? != text.len() {
            bail!("the config has text after its object");
        }
        let indent: String = top
            .members
            .first()
            .and_then(|first| {
                line_start(bytes, first.key_start).map(|start| &text[start..first.key_start])
            })
            .filter(|indent| !indent.is_empty())
            .unwrap_or("  ")
            .to_owned();
        let newline = match text.find('\n') {
            Some(at) if text[..at].ends_with('\r') => "\r\n",
            Some(_) | None => "\n",
        };
        Ok(Self {
            text,
            indent,
            newline,
        })
    }

    pub(crate) fn into_string(self) -> String {
        self.text
    }

    /// Whether the object holds no member and no comment.
    #[cfg(test)]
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
        let rendered = render(value, &self.indent, self.newline, 2)?;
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
            let newline = self.newline;
            let nested = format!(
                "{{{newline}{}{key}: {raw}{newline}{}}}",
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

    /// Drop from the list at `container.name` each entry whose raw text
    /// `drop` matches; every other entry keeps its bytes and its comments.
    ///
    /// # Errors
    /// `container` is not an object, or `container.name` is not a list.
    pub(crate) fn drop_from_list(
        &mut self,
        container: &str,
        name: &str,
        drop: impl Fn(&str) -> bool,
    ) -> Result<()> {
        // Each cut moves the bytes after it, so the list is read again after every one.
        while let Some(list) = self.list(container, name)? {
            let Some(index) = list
                .members
                .iter()
                .position(|entry| drop(&self.text[entry.value_start..entry.value_end]))
            else {
                break;
            };
            self.cut(&list, index);
        }
        Ok(())
    }

    /// Add `entry`, raw JSON written as it is, as the last entry of the list at
    /// `container.name`, adding the list when it is missing. Dropping it with
    /// [`Self::drop_from_list`] gives back the text as it was.
    ///
    /// # Errors
    /// `container` is not an object, or `container.name` is not a list.
    pub(crate) fn push_to_list(&mut self, container: &str, name: &str, entry: &str) -> Result<()> {
        let list = if let Some(list) = self.list(container, name)? {
            list
        } else {
            self.set_raw(container, name, "[]")?;
            self.list(container, name)?
                .context("the list was just added")?
        };
        self.insert(&list, entry, 3);
        Ok(())
    }

    /// Whether the list at `container.name` holds no entry and no comment.
    ///
    /// # Errors
    /// `container` is not an object, or `container.name` is not a list.
    pub(crate) fn list_is_bare(&self, container: &str, name: &str) -> Result<bool> {
        Ok(self.list(container, name)?.is_some_and(|list| {
            list.members.is_empty() && self.text[list.open + 1..list.close].trim().is_empty()
        }))
    }

    /// The list at `container.name`, its entries as members with no key.
    fn list(&self, container: &str, name: &str) -> Result<Option<Object>> {
        let Some(inner) = self.container(container)? else {
            return Ok(None);
        };
        let Some(index) = inner.find(name) else {
            return Ok(None);
        };
        let start = inner.members[index].value_start;
        if self.bytes().get(start) != Some(&b'[') {
            bail!("`{container}.{name}` is not a list");
        }
        parse_array(&self.text, start).map(Some)
    }

    /// Remove `container.name`, and the container with it when that leaves it
    /// bare: no member and no comment, as [`Self::set`] adds it. Returns
    /// whether the member was there.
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
        self.cut(&inner, index);
        let left = self
            .container(container)?
            .context("the container held the member just cut")?;
        if left.members.is_empty() && self.text[left.open + 1..left.close].trim().is_empty() {
            let top = self.top()?;
            let outer = top
                .find(container)
                .context("the container was just found in the top object")?;
            self.cut(&top, outer);
        }
        Ok(true)
    }

    fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    fn top(&self) -> Result<Object> {
        top_object(&self.text)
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

    /// Add `member` as the last member of `object`, on a line of its own at
    /// `depth`; [`cut`](Self::cut) takes out exactly what this adds.
    fn insert(&mut self, object: &Object, member: &str, depth: usize) {
        let newline = self.newline;
        let line = format!("{newline}{}{member}", self.indent.repeat(depth));
        let Some(last) = object.members.last() else {
            // Above the line of the closing brace, so a comment inside the braces stays.
            if let Some(start) = line_start(self.bytes(), object.close) {
                let at = line_break_before(self.bytes(), start);
                self.splice(at, at, &line);
            } else {
                let close = format!("{line}{newline}{}", self.indent.repeat(depth - 1));
                self.splice(object.close, object.close, &close);
            }
            return;
        };
        // A trailing comma stays the file's style: the new last member gets one too. The new
        // line goes after a comment that ends the last member's line, so the comment stays on it.
        if let Some(comma_end) = last.comma_end {
            let at = line_end(self.bytes(), comma_end);
            self.splice(at, at, &format!("{line},"));
        } else {
            let at = line_end(self.bytes(), last.value_end);
            self.splice(at, at, &line);
            self.splice(last.value_end, last.value_end, ",");
        }
    }

    /// Remove member `index` of `object` with its comma and the rest of its
    /// line. A comment on a line of its own stays, above or below: it may be
    /// the user's note on a neighbor.
    fn cut(&mut self, object: &Object, index: usize) {
        let member = &object.members[index];
        let end = line_end(self.bytes(), member.comma_end.unwrap_or(member.value_end));
        // A member on a line of its own goes with the line break that starts the line; one
        // that shares its line goes with the blanks before it.
        let start = line_start(self.bytes(), member.key_start).map_or_else(
            || blanks_before(self.bytes(), member.key_start),
            |start| line_break_before(self.bytes(), start),
        );
        self.splice(start, end, "");
        // The last member, in a file without trailing commas: the comma before it goes too.
        if member.comma_end.is_none()
            && let Some(previous_comma) = index
                .checked_sub(1)
                .and_then(|before| object.members[before].comma_end)
        {
            self.splice(previous_comma - 1, previous_comma, "");
        }
    }

    fn splice(&mut self, start: usize, end: usize, with: &str) {
        self.text.replace_range(start..end, with);
    }
}

fn top_object(text: &str) -> Result<Object> {
    let start = skip_trivia(text.as_bytes(), 0)?;
    if text.as_bytes().get(start) != Some(&b'{') {
        bail!("the config is not a JSON object");
    }
    parse_object(text, start)
}

/// `value` as text indented for `depth`, its first line unindented.
fn render(value: &Value, indent: &str, newline: &str, depth: usize) -> Result<String> {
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
    Ok(lines.join(&format!("{newline}{}", indent.repeat(depth))))
}

fn parse_object(text: &str, open: usize) -> Result<Object> {
    let bytes = text.as_bytes();
    let mut members = Vec::new();
    let mut at = open + 1;
    loop {
        at = skip_trivia(bytes, at)?;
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
        at = skip_trivia(bytes, key_end)?;
        if bytes.get(at) != Some(&b':') {
            bail!("the config is not valid JSON near byte {at}");
        }
        let value_start = skip_trivia(bytes, at + 1)?;
        let value_end = value_end(bytes, value_start)?;
        at = skip_trivia(bytes, value_end)?;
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

/// A list as an [`Object`] whose members have no key, so [`JsoncText::insert`]
/// and [`JsoncText::cut`] edit its entries as they edit members.
fn parse_array(text: &str, open: usize) -> Result<Object> {
    let bytes = text.as_bytes();
    let mut members = Vec::new();
    let mut at = open + 1;
    loop {
        at = skip_trivia(bytes, at)?;
        if bytes.get(at) == Some(&b']') {
            return Ok(Object {
                open,
                close: at,
                members,
            });
        }
        let value_start = at;
        let value_end = value_end(bytes, value_start)?;
        at = skip_trivia(bytes, value_end)?;
        let comma_end = match bytes.get(at) {
            Some(b',') => {
                at += 1;
                Some(at)
            }
            Some(b']') => None,
            _ => bail!("the config is not valid JSON near byte {at}"),
        };
        members.push(Member {
            key: String::new(),
            key_start: value_start,
            value_start,
            value_end,
            comma_end,
        });
    }
}

/// The start of the line that holds `at`, when only blanks come before `at`
/// on it.
fn line_start(bytes: &[u8], at: usize) -> Option<usize> {
    let start = blanks_before(bytes, at);
    (start > 0 && bytes[start - 1] == b'\n').then_some(start)
}

/// The line break that ends the line before the one starting at `start`.
fn line_break_before(bytes: &[u8], start: usize) -> usize {
    let at = start - 1;
    if at > 0 && bytes[at - 1] == b'\r' {
        at - 1
    } else {
        at
    }
}

fn blanks_before(bytes: &[u8], mut at: usize) -> usize {
    while at > 0 && matches!(bytes[at - 1], b' ' | b'\t') {
        at -= 1;
    }
    at
}

/// The end of the line at `at`, before its `\r\n` or `\n`, when only blanks
/// and comments are left on it; else `at`.
fn line_end(bytes: &[u8], at: usize) -> usize {
    let mut end = at;
    loop {
        while matches!(bytes.get(end), Some(b' ' | b'\t')) {
            end += 1;
        }
        let rest = &bytes[end..];
        if rest.starts_with(b"//") {
            let comment = rest
                .iter()
                .position(|byte| *byte == b'\n')
                .unwrap_or(rest.len());
            let line = &bytes[..end + comment];
            return line.strip_suffix(b"\r").map_or(line.len(), <[u8]>::len);
        }
        if !rest.starts_with(b"/*") {
            break;
        }
        match rest[2..].windows(2).position(|pair| pair == b"*/") {
            Some(close) if !rest[..close + 2].contains(&b'\n') => end += close + 4,
            // A comment that runs on to the next line leaves this one unfinished.
            Some(_) | None => return at,
        }
    }
    let rest = &bytes[end..];
    if rest.is_empty() || rest.starts_with(b"\n") || rest.starts_with(b"\r\n") {
        end
    } else {
        at
    }
}

/// The index past the whitespace and comments at `at`.
fn skip_trivia(bytes: &[u8], mut at: usize) -> Result<usize> {
    loop {
        match (bytes.get(at), bytes.get(at + 1)) {
            (Some(byte), _) if byte.is_ascii_whitespace() => at += 1,
            (Some(b'/'), Some(b'/')) => {
                while bytes.get(at).is_some_and(|byte| *byte != b'\n') {
                    at += 1;
                }
            }
            (Some(b'/'), Some(b'*')) => {
                let Some(close) = bytes[at + 2..].windows(2).position(|pair| pair == b"*/") else {
                    bail!("a comment near byte {at} does not end");
                };
                at += close + 4;
            }
            _ => return Ok(at),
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
            b'/' if matches!(bytes.get(at + 1), Some(b'/' | b'*')) => skip_trivia(bytes, at)?,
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
                at = skip_trivia(bytes, at)?;
                plain.push(' ');
            }
            b',' if matches!(bytes.get(skip_trivia(bytes, at + 1)?), Some(b'}' | b']')) => {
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

    /// What `remove` leaves of `before` once `set` put `agent-gossip` into `mcp`.
    fn round_trip(before: &str) -> String {
        let mut config = JsoncText::parse(before).expect("the test config is valid JSONC");
        config
            .set("mcp", "agent-gossip", &json!({"a": 1}))
            .expect("`mcp` is an object or missing");
        let added = config.into_string();
        let mut again = JsoncText::parse(&added).expect("the written config is valid JSONC");
        assert!(
            again
                .remove("mcp", "agent-gossip")
                .expect("the written config is valid JSONC"),
            "the entry was there to remove:\n{added}"
        );
        again.into_string()
    }

    #[test]
    fn a_comment_inside_an_object_with_no_other_member_stays() {
        for before in [
            "{\n  // user notes\n}\n",
            "{\n  \"mcp\": {\n    // my servers\n  }\n}\n",
            "{\n  \"mcp\": { // my servers\n  }\n}\n",
        ] {
            assert_eq!(round_trip(before), before, "the comment is kept");
        }
        let mut config =
            JsoncText::parse("{\n  // keep\n  \"mcp\": {\n    \"agent-gossip\": 1\n  }\n}\n")
                .expect("the test config is valid JSONC");
        config
            .remove("mcp", "agent-gossip")
            .expect("`mcp` is an object");
        assert!(!config.is_empty(), "a comment is not nothing");
        assert_eq!(
            config.into_string(),
            "{\n  // keep\n}\n",
            "a comment on a line of its own is the user's note"
        );
    }

    #[test]
    fn a_cut_keeps_the_neighbors_comments_and_takes_its_own_line() {
        let cases = [
            (
                "{\n  \"mcp\": {\n    \"agent-gossip\": 1,\n    // about b\n    \"b\": 2\n  }\n}\n",
                "{\n  \"mcp\": {\n    // about b\n    \"b\": 2\n  }\n}\n",
            ),
            (
                "{\n  \"mcp\": {\n    \"a\": 1, /* keep */\n    \"agent-gossip\": 2 // ours\n  }\n}\n",
                "{\n  \"mcp\": {\n    \"a\": 1 /* keep */\n  }\n}\n",
            ),
            (
                "{\n  \"mcp\": {\n    \"a\": 1,\n    \"agent-gossip\": 2, // ours\n    \"b\": 3\n  }\n}\n",
                "{\n  \"mcp\": {\n    \"a\": 1,\n    \"b\": 3\n  }\n}\n",
            ),
        ];
        for (before, after) in cases {
            let mut config = JsoncText::parse(before).expect("the test config is valid JSONC");
            config
                .remove("mcp", "agent-gossip")
                .expect("`mcp` is an object");
            assert_eq!(
                config.into_string(),
                after,
                "only the member's own line goes"
            );
        }
    }

    #[test]
    fn an_inline_block_comment_and_crlf_line_ends_round_trip() {
        for before in [
            "{\n  \"mcp\": {\n    \"a\": 1, /* keep */\n  }\n}\n",
            "{\n  \"mcp\": {\n    \"a\": 1 /* keep */\n  }\n}\n",
            "{\r\n  \"mcp\": {\r\n    \"a\": 1 // note\r\n  }\r\n}\r\n",
            "{\r\n  \"theme\": \"dark\"\r\n}\r\n",
        ] {
            let mut config = JsoncText::parse(before).expect("the test config is valid JSONC");
            config
                .set("mcp", "agent-gossip", &json!({"x": [1]}))
                .expect("`mcp` is an object or missing");
            let added = config.into_string();
            if before.contains('\r') {
                assert!(
                    added
                        .split_inclusive('\n')
                        .all(|line| line.ends_with("\r\n")),
                    "every added line ends with \\r\\n: {added:?}"
                );
            }
            assert_eq!(round_trip(before), before, "{added:?}");
        }
    }

    #[test]
    fn the_indent_comes_from_the_first_member_not_a_doc_comment() {
        let before = "/**\n * my config\n */\n{\n    \"theme\": \"dark\"\n}\n";
        let mut config = JsoncText::parse(before).expect("the test config is valid JSONC");
        assert_eq!(
            config.indent, "    ",
            "a `/**` block's one-space indent is not the file's"
        );
        config
            .set("mcp", "agent-gossip", &json!(1))
            .expect("there is no `mcp` yet");
        assert!(
            config
                .into_string()
                .contains("\n    \"mcp\": {\n        \"agent-gossip\": 1\n    }"),
            "the new member takes the 4-space indent"
        );
    }

    #[test]
    fn an_unclosed_block_comment_is_refused() {
        for broken in ["{} /* open", "{\"a\": 1 /* open}", "{\"a\": [1 /* open]}"] {
            assert!(
                JsoncText::parse(broken).is_err(),
                "a comment that never ends means a broken file: {broken:?}"
            );
        }
    }
}

#[cfg(test)]
mod properties {
    use arbitrary::{Result, Unstructured};
    use habilis_network_property::Property;

    use super::JsoncText;
    use crate::property_input;

    fn scalar(input: &mut Unstructured<'_>) -> Result<serde_json::Value> {
        Ok(match input.int_in_range(0_u8..=3)? {
            0 => serde_json::Value::Null,
            1 => serde_json::Value::from(input.arbitrary::<bool>()?),
            2 => serde_json::Value::from(input.arbitrary::<i64>()?),
            _ => serde_json::Value::from(habilis_network_property::unicode_text(input, 0..=12)?),
        })
    }

    fn member(input: &mut Unstructured<'_>) -> Result<String> {
        let name = habilis_network_property::text(input, 1..=2, "abc")?;
        let value = scalar(input)?;
        Ok(format!("    \"{name}\": {value}, // note\n"))
    }

    /// A config with a comment and a trailing comma, the forms that the editor keeps.
    fn config(input: &mut Unstructured<'_>) -> Result<String> {
        let members: Vec<String> = habilis_network_property::collection(input, 0..=3, member)?;
        Ok(format!(
            "{{\n  /* top */\n  \"servers\": {{\n{}  }},\n}}\n",
            members.concat()
        ))
    }

    #[test]
    fn prop_a_set_value_reads_back_and_no_text_panics_the_editor() {
        Property::new(4096).check(|input| {
            let source = config(input)?;
            let name = habilis_network_property::text(input, 1..=2, "abc")?;
            let value = scalar(input)?;

            let mut edited = JsoncText::parse(&source).expect("the config is valid");
            edited
                .set("servers", &name, &value)
                .expect("servers is an object");
            let written = edited.into_string();
            let reread = JsoncText::parse(&written).expect("an edit keeps the file valid");
            let read = reread.get("servers", &name).expect("the entry parses");
            assert_eq!(read, Some(value.clone()), "the value changed: {written:?}");

            if let Ok(mut other) = JsoncText::parse(&property_input::near(input, &source)?) {
                let _ = other.get("servers", &name);
                let _ = other.set("servers", &name, &value);
                let _ = other.remove("servers", &name);
            }
            Ok(())
        });
    }
}
