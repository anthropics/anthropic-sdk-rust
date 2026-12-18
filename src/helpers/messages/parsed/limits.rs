// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Checks the ranges and lengths in the schema of a type.

use std::cmp::Ordering;

use schemars::{JsonSchema, SchemaGenerator};
use serde::de::{DeserializeOwned, Error};
use serde_json::{Number, Value};

use super::read;

/// Like [`read`], but the JSON also has to keep within the limits in the schema of `T`.
pub(super) fn read_within_limits<T: DeserializeOwned + JsonSchema>(
    text: &str,
) -> serde_json::Result<T> {
    let output = read(text)?;
    let schema = SchemaGenerator::default().into_root_schema_for::<T>();
    let root = schema.as_value();
    // Most types have no limits, and then the text is parsed only once. `T` is not read from the
    // `Value`, because it may skip what a `Value` cannot hold, such as the number 1e999.
    if has_limits(root)
        && let Ok(value) = crate::wire::parse::<Value>(text)
    {
        check(&value, root, "", root, &[]).map_err(Error::custom)?;
    }
    Ok(output)
}

/// Whether the schema has a limit other than the minimum of an unsigned integer, which the type
/// enforces itself.
fn has_limits(schema: &Value) -> bool {
    match schema {
        Value::Object(keywords) => keywords.iter().any(|(keyword, value)| {
            let is_limit = value.is_number()
                && ["min", "max", "exclusive"]
                    .iter()
                    .any(|prefix| keyword.starts_with(prefix));
            let is_unsigned = keyword == "minimum"
                && *value == 0
                && schema["format"]
                    .as_str()
                    .is_some_and(|format| format.starts_with("uint"));
            (is_limit && !is_unsigned) || has_limits(value)
        }),
        Value::Array(items) => items.iter().any(has_limits),
        _ => false,
    }
}

/// Returns an error only if the value breaks a limit for certain. `refs` are the references already
/// followed for this value, so that a type that only wraps itself doesn't recurse forever.
fn check(
    value: &Value,
    schema: &Value,
    path: &str,
    root: &Value,
    refs: &[&str],
) -> Result<(), String> {
    check_size(value, schema, path)?;
    match value {
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let first = schema["prefixItems"].get(index);
                let schema = first.unwrap_or(&schema["items"]);
                check(item, schema, &format!("{path}[{index}]"), root, &[])?;
            }
        }
        Value::Object(fields) => {
            for (name, field) in fields {
                if let Some(schema) = schema["properties"].get(name) {
                    let dot = if path.is_empty() { "" } else { "." };
                    check(field, schema, &format!("{path}{dot}{name}"), root, &[])?;
                }
            }
        }
        _ => {}
    }
    if let Some(reference) = schema["$ref"].as_str()
        && !refs.contains(&reference)
        && let Some(definition) = definition(schema, root)
    {
        let refs = [refs, &[reference]].concat();
        check(value, definition, path, root, &refs)?;
    }
    for subschema in schema["allOf"].as_array().into_iter().flatten() {
        check(value, subschema, path, root, refs)?;
    }
    for key in ["anyOf", "oneOf"] {
        let variants = schema[key].as_array().into_iter().flatten();
        let mut fitting = variants.filter(|variant| may_fit(value, variant, root, refs));
        // If several variants may fit, the one that `T` chose is unknown.
        if let (Some(variant), None) = (fitting.next(), fitting.next()) {
            check(value, variant, path, root, refs)?;
        }
    }
    Ok(())
}

/// Checks a number itself, and the length of a string or an array.
fn check_size(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    type Limit = (&'static str, fn(Ordering) -> bool, &'static str);
    let (size, limits): (Number, &[Limit]) = match value {
        Value::Number(number) => (
            number.clone(),
            &[
                ("minimum", Ordering::is_ge, "be at least"),
                ("maximum", Ordering::is_le, "be at most"),
                ("exclusiveMinimum", Ordering::is_gt, "be more than"),
                ("exclusiveMaximum", Ordering::is_lt, "be less than"),
            ],
        ),
        Value::String(text) => (
            text.chars().count().into(),
            &[
                ("minLength", Ordering::is_ge, "have a length of at least"),
                ("maxLength", Ordering::is_le, "have a length of at most"),
            ],
        ),
        Value::Array(items) => (
            items.len().into(),
            &[
                ("minItems", Ordering::is_ge, "have a length of at least"),
                ("maxItems", Ordering::is_le, "have a length of at most"),
            ],
        ),
        _ => return Ok(()),
    };
    for (keyword, is_kept, rule) in limits {
        if let Value::Number(limit) = &schema[keyword]
            && compare(&size, limit).is_some_and(|order| !is_kept(order))
        {
            return Err(match path {
                "" => format!("it must {rule} {limit}, not {size}"),
                path => format!("`{path}` must {rule} {limit}, not {size}"),
            });
        }
    }
    Ok(())
}

/// Compares integers exactly, also those that an `f64` cannot represent.
fn compare(a: &Number, b: &Number) -> Option<Ordering> {
    match (a.as_i128(), b.as_i128()) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// Whether the value can be of this variant, going by its type, its tag and its required fields.
fn may_fit(value: &Value, schema: &Value, root: &Value, refs: &[&str]) -> bool {
    let is_of = |name: &Value| match value {
        Value::Null => name == "null",
        Value::Bool(_) => name == "boolean",
        Value::Number(number) => name == "number" || (name == "integer" && !number.is_f64()),
        Value::String(_) => name == "string",
        Value::Array(_) => name == "array",
        Value::Object(_) => name == "object",
    };
    let has_type = match &schema["type"] {
        Value::Null => true,
        Value::Array(names) => names.iter().any(is_of),
        name => is_of(name),
    };
    let mut required = schema["required"].as_array().into_iter().flatten();
    let mut properties = schema["properties"].as_object().into_iter().flatten();
    let mut all_of = schema["allOf"].as_array().into_iter().flatten();
    let fits_ref = schema["$ref"]
        .as_str()
        .filter(|reference| !refs.contains(reference))
        .and_then(|reference| Some((reference, definition(schema, root)?)))
        .is_none_or(|(reference, definition)| {
            let refs = [refs, &[reference]].concat();
            may_fit(value, definition, root, &refs)
        });
    has_type
        && required.all(|name| value.get(name.as_str().unwrap_or_default()).is_some())
        && properties.all(|(name, property)| match property.get("const") {
            Some(tag) => value.get(name).is_none_or(|value| value == tag),
            None => true,
        })
        && all_of.all(|subschema| may_fit(value, subschema, root, refs))
        && fits_ref
}

fn definition<'a>(schema: &Value, root: &'a Value) -> Option<&'a Value> {
    root.pointer(schema["$ref"].as_str()?.strip_prefix('#')?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(JsonSchema)]
    #[expect(dead_code, reason = "only its schema is used")]
    struct Person {
        name: String,
        age: u32,
        height: Option<f64>,
        pet: Pet,
        children: Vec<Person>,
    }

    #[derive(JsonSchema)]
    #[serde(tag = "kind")]
    #[expect(dead_code, reason = "only its schema is used")]
    enum Pet {
        Cat { lives: u64 },
        Fish { minimum: i32 },
    }

    #[derive(JsonSchema)]
    #[expect(dead_code, reason = "only its schema is used")]
    struct Crew {
        people: Vec<Person>,
        ship: Option<Box<Ship>>,
    }

    #[derive(JsonSchema)]
    #[expect(dead_code, reason = "only its schema is used")]
    struct Ship {
        #[schemars(range(max = 5))]
        masts: u32,
    }

    #[test]
    fn the_minimum_of_an_unsigned_integer_needs_no_check() {
        let person = SchemaGenerator::default().into_root_schema_for::<Person>();
        let crew = SchemaGenerator::default().into_root_schema_for::<Crew>();

        assert!(!has_limits(person.as_value()));
        assert!(has_limits(crew.as_value()));
    }
}
