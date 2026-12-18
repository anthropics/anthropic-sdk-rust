// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Schemas derived from types with the `schemars` crate.

use schemars::{
    JsonSchema, Schema,
    generate::SchemaSettings,
    transform::{RecursiveTransform, Transform, transform_subschemas},
};
use serde_json::{Map, Value};

use super::transform;
use crate::types::{
    beta::messages::{BetaJsonOutputFormat, BetaTool, BetaToolInputSchema},
    messages::{JsonOutputFormat, Tool, ToolInputSchema},
};

impl JsonOutputFormat {
    /// Creates a format for [structured output](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
    /// from the schema of `T`, as rewritten by [`transform`].
    /// [Some types need care](crate::json_schema#from-rust-types-to-schemas).
    #[must_use]
    pub fn for_type<T: JsonSchema>() -> Self {
        Self::new(output_schema::<T>())
    }
}

impl BetaJsonOutputFormat {
    /// Creates a format for [structured output](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
    /// from the schema of `T`, as rewritten by [`transform`].
    /// [Some types need care](crate::json_schema#from-rust-types-to-schemas).
    #[must_use]
    pub fn for_type<T: JsonSchema>() -> Self {
        Self::new(output_schema::<T>())
    }
}

impl Tool {
    /// Creates a tool whose input is the struct `T`. The schema is a hint for the model, without
    /// number formats such as `int32`. For a strict tool, use
    /// [`strict_for_type`](Self::strict_for_type).
    ///
    /// The API rejects a flattened enum in `T`. Give the enum a field of its own.
    #[must_use]
    pub fn for_type<T: JsonSchema>(name: impl Into<String>) -> Self {
        let schema = ToolInputSchema::from_raw(input_schema::<T>().into());
        Self::builder().name(name).input_schema(schema).build()
    }

    /// Creates a strict tool: the API makes its input match the schema of the struct `T`, as
    /// rewritten by [`transform`].
    /// [Some types need care](crate::json_schema#from-rust-types-to-schemas).
    #[must_use]
    pub fn strict_for_type<T: JsonSchema>(name: impl Into<String>) -> Self {
        let schema = ToolInputSchema::from_raw(strict(input_schema::<T>()));
        Self::builder()
            .name(name)
            .input_schema(schema)
            .build()
            .strict(true)
    }
}

impl BetaTool {
    /// Creates a tool whose input is the struct `T`. The schema is a hint for the model, without
    /// number formats such as `int32`. For a strict tool, use
    /// [`strict_for_type`](Self::strict_for_type).
    ///
    /// The API rejects a flattened enum in `T`. Give the enum a field of its own.
    #[must_use]
    pub fn for_type<T: JsonSchema>(name: impl Into<String>) -> Self {
        let schema = BetaToolInputSchema::from_raw(input_schema::<T>().into());
        Self::builder().name(name).input_schema(schema).build()
    }

    /// Creates a strict tool: the API makes its input match the schema of the struct `T`, as
    /// rewritten by [`transform`].
    /// [Some types need care](crate::json_schema#from-rust-types-to-schemas).
    #[must_use]
    pub fn strict_for_type<T: JsonSchema>(name: impl Into<String>) -> Self {
        let schema = BetaToolInputSchema::from_raw(strict(input_schema::<T>()));
        Self::builder()
            .name(name)
            .input_schema(schema)
            .build()
            .strict(true)
    }
}

/// Returns the schema of a tool's input. A recursive type refers to itself in `$defs`, because with
/// the `#` of a root schema, the model's input did not follow the schema.
fn input_schema<T: JsonSchema>() -> Schema {
    let mut generator = SchemaSettings::draft2020_12().into_generator();
    let mut schema = T::json_schema(&mut generator);
    let definitions = generator.take_definitions(false);
    if !definitions.is_empty() {
        schema.insert("$defs".into(), definitions.into());
    }
    // A newtype struct is a `$ref`, and the API rejects a strict tool with `type` beside it.
    let root = schema.clone();
    resolve_ref(schema.ensure_object(), &root, &mut Vec::new());
    // A unit struct is `null`, but the API only accepts an object, and the model sends `{}`.
    if schema.get("type").is_some_and(|kind| kind == "null") {
        schema.insert("type".into(), "object".into());
    }
    RecursiveTransform(drop_number_format).transform(&mut schema);
    schema
}

fn output_schema<T: JsonSchema>() -> Value {
    let mut settings =
        SchemaSettings::draft2020_12().with_transform(RecursiveTransform(drop_number_format));
    let schema = strict_schema::<T>(settings.clone());
    if schema.get("anyOf").is_none() {
        return schema;
    }
    // The API rejects `$defs` beside variants, so they contain the types that they use.
    settings.inline_subschemas = true;
    strict_schema::<T>(settings)
}

fn strict_schema<T: JsonSchema>(settings: SchemaSettings) -> Value {
    strict(settings.into_generator().into_root_schema_for::<T>())
}

fn strict(mut schema: Schema) -> Value {
    let root = schema.clone();
    MergeFields {
        root: &root,
        seen: Vec::new(),
    }
    .transform(&mut schema);
    transform(schema.into())
}

/// Tracks resolved `$ref` targets along the current path so recursive schemas terminate.
struct MergeFields<'a> {
    root: &'a Schema,
    seen: Vec<String>,
}

impl Transform for MergeFields<'_> {
    fn transform(&mut self, schema: &mut Schema) {
        let saved = self.seen.len();
        merge_fields(schema, self.root, &mut self.seen);
        transform_subschemas(self, schema);
        self.seen.truncate(saved);
    }
}

/// Moves the fields beside a `$ref` or beside variants into them, because the API rejects both.
/// Derived schemas have the first for a struct in a tagged enum, and the second for an enum with
/// `#[serde(flatten)]`.
fn merge_fields(schema: &mut Schema, root: &Schema, seen: &mut Vec<String>) {
    let Some(schema) = schema.as_object_mut() else {
        return;
    };
    if !schema.contains_key("properties") {
        return;
    }
    resolve_ref(schema, root, seen);
    if schema.contains_key("$ref") {
        return;
    }
    let keys = ["anyOf", "oneOf"];
    let Some(variants) = keys.into_iter().find(|key| schema.contains_key(*key)) else {
        return;
    };
    let fields = ["type", "properties", "required"];
    let fields: Map<_, _> = fields
        .iter()
        .filter_map(|key| schema.remove_entry(*key))
        .collect();
    for variant in schema[variants].as_array_mut().into_iter().flatten() {
        let mut whole = fields.clone();
        add_keywords(&mut whole, variant);
        *variant = whole.into();
    }
}

fn resolve_ref(schema: &mut Map<String, Value>, root: &Schema, seen: &mut Vec<String>) {
    while let Some(path) = schema.get("$ref").and_then(Value::as_str) {
        if seen.iter().any(|visited| visited == path) {
            break;
        }
        let Some(definition) = path
            .strip_prefix('#')
            .and_then(|pointer| root.pointer(pointer))
        else {
            break;
        };
        seen.push(path.to_owned());
        schema.remove("$ref");
        add_keywords(schema, definition);
    }
}

/// Adds the keywords of `other`, and joins the `properties` and the `required` of both.
fn add_keywords(schema: &mut Map<String, Value>, other: &Value) {
    for (key, value) in other.as_object().into_iter().flatten() {
        match (schema.get_mut(key), value) {
            (Some(Value::Object(all)), Value::Object(more)) => all.extend(more.clone()),
            (Some(Value::Array(all)), Value::Array(more)) => all.extend(more.clone()),
            (Some(_), _) => {}
            (None, _) => {
                schema.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Drops formats such as `int32`, which `schemars` adds to every number. The API does not support
/// them, so they would end up in the description.
fn drop_number_format(schema: &mut Schema) {
    let types = schema.get("type");
    // An optional number has a list of types.
    let first = types.map(|types| types.get(0).unwrap_or(types));
    if first.is_some_and(|first| first == "integer" || first == "number") {
        schema.remove("format");
    }
}
