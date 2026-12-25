// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Schemas derived from types.
#![allow(dead_code)] // the types are only described

use std::collections::HashMap;

use anthropic::types::{
    beta::messages::{BetaJsonOutputFormat, BetaTool},
    messages::{JsonOutputFormat, Tool},
};
use schemars::JsonSchema;
use serde_json::{Value, json};

/// A person or a company
#[derive(JsonSchema)]
struct Party {
    name: String,
}

#[derive(JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Line {
    Goods { count: bool },
    Work,
}

fn output_schema<T: JsonSchema>() -> Value {
    let stable = json!(JsonOutputFormat::for_type::<T>());
    assert_eq!(stable, json!(BetaJsonOutputFormat::for_type::<T>()));
    assert_eq!(stable["type"], "json_schema");
    stable["schema"].clone()
}

/// Returns a strict object that requires all its fields.
fn object(fields: Value) -> Value {
    let names: Vec<_> = fields.as_object().unwrap().keys().collect();
    json!({
        "type": "object",
        "required": names,
        "properties": fields,
        "additionalProperties": false,
    })
}

#[test]
fn an_output_format_has_the_schema_in_strict_form() {
    /// A bill
    #[derive(JsonSchema)]
    struct Invoice {
        /// Who pays
        payer: Party,
        number: u32,
        lines: Vec<Line>,
        seller: Option<Party>,
    }
    let expected = json!({
        "title": "Invoice",
        "description": "A bill",
        "type": "object",
        "properties": {
            "payer": { "$ref": "#/$defs/Party", "description": "Who pays" },
            "number": { "type": "integer", "description": "{minimum: 0}" },
            "lines": { "type": "array", "items": { "$ref": "#/$defs/Line" } },
            "seller": { "anyOf": [{ "$ref": "#/$defs/Party" }, { "type": "null" }] },
        },
        "required": ["payer", "number", "lines"],
        "additionalProperties": false,
        "$defs": {
            "Party": {
                "description": "A person or a company",
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
                "additionalProperties": false,
            },
            "Line": {
                "anyOf": [
                    object(json!({
                        "kind": { "type": "string", "const": "goods" },
                        "count": { "type": "boolean" },
                    })),
                    object(json!({ "kind": { "type": "string", "const": "work" } })),
                ],
            },
        },
    });
    let schema = output_schema::<Invoice>();
    assert_eq!(schema, expected);
    let fields: Vec<_> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["payer", "number", "lines", "seller"]);
}

#[test]
fn only_text_has_a_format() {
    #[derive(JsonSchema)]
    struct Reading {
        #[schemars(extend("format" = "date"))]
        day: String,
        level: Option<i32>,
        ratio: f64,
    }
    assert_eq!(
        output_schema::<Reading>()["properties"],
        json!({
            "day": { "type": "string", "format": "date" },
            "level": { "type": ["integer", "null"] },
            "ratio": { "type": "number" },
        })
    );
}

#[test]
fn an_enum_at_the_root_contains_its_types() {
    #[derive(JsonSchema)]
    enum Event {
        Joined(Party),
        Left { party: Party },
    }
    let schema = output_schema::<Event>();
    assert_eq!(schema.get("$defs"), None);
    let party = &schema["anyOf"][0]["properties"]["Joined"];
    assert_eq!(party["properties"]["name"], json!({ "type": "string" }));
}

#[test]
fn the_tag_of_a_variant_comes_before_its_fields() {
    let goods = &output_schema::<Line>()["anyOf"][0]["properties"];
    let keys: Vec<_> = goods.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["kind", "count"]);
}

#[test]
fn a_struct_in_a_tagged_enum_has_the_tag() {
    #[derive(JsonSchema)]
    struct Ledger {
        event: Event,
    }
    #[derive(JsonSchema)]
    #[serde(tag = "event")]
    enum Event {
        /// Somebody came
        Joined(Guest),
        Sold(Line),
    }
    #[derive(JsonSchema)]
    struct Guest(Party);
    let variants = &output_schema::<Ledger>()["$defs"]["Event"]["anyOf"];
    let event = |name: &str| json!({ "type": "string", "const": name });
    let mut joined = object(json!({ "event": event("Joined"), "name": { "type": "string" } }));
    joined["description"] = "Somebody came".into();
    assert_eq!(variants[0], joined);
    assert_eq!(
        variants[1]["anyOf"][1],
        object(json!({ "event": event("Sold"), "kind": { "type": "string", "const": "work" } }))
    );
}

#[test]
fn a_flattened_enum_has_the_fields_around_it() {
    #[derive(JsonSchema)]
    struct Numbered {
        number: bool,
        #[serde(flatten)]
        line: Line,
    }
    let number = json!({ "type": "boolean" });
    let kind = |name: &str| json!({ "type": "string", "const": name });
    assert_eq!(
        output_schema::<Numbered>(),
        json!({
            "title": "Numbered",
            "anyOf": [
                object(json!({ "number": number, "kind": kind("goods"), "count": number })),
                object(json!({ "number": number, "kind": kind("work") })),
            ],
        })
    );
}

#[test]
fn a_map_stays_open() {
    assert_eq!(
        output_schema::<HashMap<String, bool>>()["additionalProperties"],
        json!({ "type": "boolean" })
    );
}

#[derive(JsonSchema)]
struct Folder {
    #[schemars(range(min = 1))]
    size: i64,
    #[schemars(regex(pattern = "^/"))]
    path: String,
    parent: Option<Box<Folder>>,
}

#[test]
fn a_tool_has_the_schema_of_its_input() {
    let tool = json!(Tool::for_type::<Folder>("open"));
    let mut schema = json!({
        "type": "object",
        "properties": {
            "size": { "type": "integer", "minimum": 1 },
            "path": { "type": "string", "pattern": "^/" },
            "parent": { "anyOf": [{ "$ref": "#/$defs/Folder" }, { "type": "null" }] },
        },
        "required": ["size", "path"],
    });
    schema["$defs"] = json!({ "Folder": schema });
    assert_eq!(tool, json!({ "name": "open", "input_schema": schema }));
    assert_eq!(tool, json!(BetaTool::for_type::<Folder>("open")));
}

#[test]
fn a_strict_tool_has_the_schema_in_strict_form() {
    #[derive(JsonSchema)]
    struct Order {
        count: u32,
        buyer: Party,
    }
    let tool = json!(Tool::strict_for_type::<Order>("order"));
    let mut schema = object(json!({
        "count": { "type": "integer", "description": "{minimum: 0}" },
        "buyer": { "$ref": "#/$defs/Party" },
    }));
    schema["$defs"]["Party"] = object(json!({ "name": { "type": "string" } }));
    schema["$defs"]["Party"]["description"] = "A person or a company".into();
    assert_eq!(
        tool,
        json!({ "name": "order", "input_schema": schema, "strict": true })
    );
    assert_eq!(tool, json!(BetaTool::strict_for_type::<Order>("order")));
}

#[test]
fn a_tool_for_a_flat_struct_has_no_definitions() {
    let tool = json!(Tool::strict_for_type::<Party>("greet"));
    let mut schema = object(json!({ "name": { "type": "string" } }));
    schema["description"] = "A person or a company".into();
    assert_eq!(tool["input_schema"], schema);
}

#[test]
fn a_tool_for_a_newtype_struct_has_the_fields_of_the_inner_struct() {
    #[derive(JsonSchema)]
    struct Guest(Party);
    let mut tool = json!(Tool::strict_for_type::<Guest>("greet"));
    tool["input_schema"]
        .as_object_mut()
        .unwrap()
        .remove("$defs");
    assert_eq!(tool, json!(Tool::strict_for_type::<Party>("greet")));
}

#[test]
fn a_tool_without_arguments_has_an_object_as_its_input() {
    #[derive(JsonSchema)]
    struct Unit;
    #[derive(JsonSchema)]
    struct Newtype(Unit);
    #[derive(JsonSchema)]
    struct Braces {}

    fn check<T: JsonSchema>() {
        let tool = json!(Tool::for_type::<T>("get_time"));
        assert_eq!(tool["input_schema"]["type"], "object");
        assert_eq!(tool, json!(BetaTool::for_type::<T>("get_time")));

        let tool = json!(Tool::strict_for_type::<T>("get_time"));
        let mut schema = tool["input_schema"].clone();
        schema.as_object_mut().unwrap().remove("$defs");
        let expected = json!({ "type": "object", "properties": {}, "additionalProperties": false });
        assert_eq!(schema, expected);
        assert_eq!(tool, json!(BetaTool::strict_for_type::<T>("get_time")));
    }
    check::<Unit>();
    check::<Newtype>();
    check::<Braces>();
    check::<()>();
}

#[test]
fn a_recursive_output_refers_to_the_root() {
    let schema = output_schema::<Folder>();
    let parent = &schema["properties"]["parent"];
    assert_eq!(parent["anyOf"][0], json!({ "$ref": "#" }));
    assert_eq!(schema.get("$defs"), None);
}

#[test]
fn a_cyclic_newtype_terminates() {
    #[derive(JsonSchema)]
    struct Loop(Box<Loop>);

    #[derive(JsonSchema)]
    struct A(Box<B>);

    #[derive(JsonSchema)]
    struct B(Box<A>);

    for tool in [
        json!(Tool::for_type::<Loop>("loop")),
        json!(BetaTool::for_type::<Loop>("loop")),
        json!(Tool::strict_for_type::<Loop>("loop")),
        json!(BetaTool::strict_for_type::<Loop>("loop")),
        json!(Tool::for_type::<A>("mutual")),
        json!(BetaTool::for_type::<A>("mutual")),
        json!(Tool::strict_for_type::<A>("mutual")),
        json!(BetaTool::strict_for_type::<A>("mutual")),
    ] {
        assert!(tool["input_schema"].is_object(), "{tool}");
    }
    assert!(output_schema::<Loop>().is_object());
    assert!(output_schema::<A>().is_object());
}

#[test]
fn a_recursive_tagged_enum_terminates() {
    #[derive(JsonSchema)]
    #[serde(tag = "kind")]
    enum Node {
        Leaf { value: i32 },
        Wrap(Box<WrapNode>),
    }

    #[derive(JsonSchema)]
    struct WrapNode(Node);

    #[derive(JsonSchema)]
    struct Holder {
        node: Node,
    }

    assert!(output_schema::<Node>()["anyOf"].is_array());
    assert!(output_schema::<Holder>()["$defs"]["Node"]["anyOf"].is_array());
    for tool in [
        json!(Tool::strict_for_type::<Node>("node")),
        json!(BetaTool::strict_for_type::<Node>("node")),
        json!(Tool::strict_for_type::<Holder>("hold")),
        json!(BetaTool::strict_for_type::<Holder>("hold")),
    ] {
        assert!(tool["input_schema"].is_object(), "{tool}");
    }
}
