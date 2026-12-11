//! Object-valued tool arguments that weak models get wrong in two ways: they send the object as its
//! JSON text, and they fill an unused optional object with `""`, `"null"` or `{}`. The schema still
//! says `object` (schemars reads the field's type, not its deserializer), so a constrained client
//! sends a real object; these deserializers make the loose ones land too.

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

/// A required object: an object, or JSON text holding one. Anything else is refused by its JSON
/// type, never echoed, so a large wrong value does not flood the model's context.
pub(crate) fn object_or_json_text<'de, Source>(
    deserializer: Source,
) -> Result<Map<String, Value>, Source::Error>
where
    Source: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match decode(value).map_err(serde::de::Error::custom)? {
        Some(map) => Ok(map),
        None => Err(serde::de::Error::custom(
            "must be a JSON object, not empty or null",
        )),
    }
}

/// An optional object where nothing is said by leaving it out, `null`, `""`, `"null"` or an empty
/// object: all of them read as absent, so a filler value never overrides the other arguments.
pub(crate) fn optional_object_or_json_text<'de, Source>(
    deserializer: Source,
) -> Result<Option<Map<String, Value>>, Source::Error>
where
    Source: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    let Some(value) = value else {
        return Ok(None);
    };
    let decoded = decode(value).map_err(serde::de::Error::custom)?;
    Ok(decoded.filter(|map| !map.is_empty()))
}

/// The object a value holds, `None` for null or blank, or why it holds none.
fn decode(value: Value) -> Result<Option<Map<String, Value>>, String> {
    let value = match value {
        Value::String(text) if text.trim().is_empty() => return Ok(None),
        Value::String(text) => serde_json::from_str::<Value>(&text)
            .map_err(|_| "must be a JSON object, not text that is not JSON".to_owned())?,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            value
        }
    };
    match value {
        Value::Null => Ok(None),
        Value::Object(map) => Ok(Some(map)),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            Err(format!("must be a JSON object, not {}", json_type(&value)))
        }
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Map, Value, json};

    #[derive(Debug, Deserialize)]
    struct Required {
        #[serde(deserialize_with = "super::object_or_json_text")]
        merge: Map<String, Value>,
    }

    #[derive(Debug, Deserialize)]
    struct Optional {
        #[serde(default, deserialize_with = "super::optional_object_or_json_text")]
        params: Option<Map<String, Value>>,
    }

    #[test]
    fn a_required_object_reads_from_an_object_or_its_json_text() {
        for merge in [json!({"turn": "b"}), json!("{\"turn\": \"b\"}")] {
            let read: Required = serde_json::from_value(json!({ "merge": merge }))
                .expect("loose clients send the object as its text");
            assert_eq!(
                read.merge["turn"], "b",
                "the object's keys reach the caller"
            );
        }
    }

    #[test]
    fn a_required_object_refuses_null_and_names_a_wrong_type_without_its_value() {
        for merge in [json!(null), json!(""), json!("null")] {
            let refused = serde_json::from_value::<Required>(json!({ "merge": merge.clone() }));
            assert!(
                refused.is_err(),
                "{merge} gives the daemon no keys to patch"
            );
        }
        let error = serde_json::from_value::<Required>(json!({ "merge": "[1, 2, 3]" }))
            .expect_err("a merge patch must be an object at the top");
        let message = error.to_string();
        assert!(
            message.contains("an array"),
            "a model can fix its call from the kind of value alone: {message}"
        );
        assert!(
            !message.contains("1, 2"),
            "the error does not echo the value: {message}"
        );
    }

    #[test]
    fn filler_values_for_an_optional_object_read_as_absent() {
        for params in [
            json!(null),
            json!(""),
            json!("  "),
            json!("null"),
            json!({}),
            json!("{}"),
        ] {
            let read: Optional = serde_json::from_value(json!({ "params": params.clone() }))
                .expect("weak models send these for an unused argument");
            assert!(
                read.params.is_none(),
                "{params} must not override text, task_id or label"
            );
        }
        let read: Optional = serde_json::from_value(json!({ "params": "{\"id\": \"x\"}" }))
            .expect("loose clients send the object as its text");
        let params = read
            .params
            .expect("only an empty object stands for no params");
        assert_eq!(params["id"], "x", "decoding loses no key");
    }
}
