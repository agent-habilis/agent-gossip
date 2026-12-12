use serde::{Deserialize, Deserializer};

/// An optional text argument where `""` or blanks say nothing: a weak model fills an unused optional
/// field with `""`, and taken as given it misroutes the call (an empty `file` names the working
/// directory).
pub(crate) fn blank_is_absent<'de, Source>(
    deserializer: Source,
) -> Result<Option<String>, Source::Error>
where
    Source: Deserializer<'de>,
{
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.filter(|text| !text.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Args {
        #[serde(default, deserialize_with = "super::blank_is_absent")]
        file: Option<String>,
    }

    fn file_of(json: serde_json::Value) -> Option<String> {
        serde_json::from_value::<Args>(json)
            .expect("each value is a string, null or absent")
            .file
    }

    #[test]
    fn a_blank_text_reads_as_left_out() {
        for blank in [
            serde_json::json!({"file": ""}),
            serde_json::json!({"file": "  "}),
        ] {
            assert_eq!(file_of(blank.clone()), None, "{blank} names no file");
        }
        assert_eq!(file_of(serde_json::json!({})), None, "absent stays absent");
        assert_eq!(
            file_of(serde_json::json!({"file": null})),
            None,
            "null stays absent"
        );
        assert_eq!(
            file_of(serde_json::json!({"file": "notes.md"})),
            Some("notes.md".to_owned()),
            "a real path is kept as given"
        );
    }
}
