//! Generate the client from the vendored OpenAPI document.
//!
//! Ubiquiti publishes the document at `https://developer.ui.com/network/v<version>/openapi.json`.
//! It is checked in unmodified under `specs/`; the adjustments below are applied in memory, at
//! build time, so the diff against upstream is always visible and a new version is a one-file
//! swap. Each adjustment is lossless for the API surface:
//!
//! 1. `openapi: 3.1.0` becomes `3.0.3`. The document uses no 3.1-only constructs (no type arrays,
//!    `const`, or `nullable`), and progenitor accepts 3.0 only.
//! 2. `info.license: {}` is dropped: 3.0 requires a license `name`.
//! 3. Schemas that describe a type hierarchy (`discriminator.mapping` on a base schema whose
//!    subtypes use `allOf: [{$ref: base}, {...}]`) become plain tagged unions (`oneOf` over the
//!    subtypes, each with the base's properties inlined and the discriminator property pinned to
//!    its single value). progenitor's type generator handles `oneOf`; the inheritance form would
//!    otherwise collapse into untyped JSON.
//! 4. Numeric fields whose `default`, `example` or `enum` values are quoted strings are coerced.
//! 5. Schema names containing spaces or punctuation (`"Create or update Network"`) are rewritten
//!    to identifiers so the generated Rust names are predictable.

use std::{collections::BTreeMap, env, fs, path::Path};

use progenitor::{GenerationSettings, Generator, InterfaceStyle, TagStyle};
use serde_json::{Map, Value, json};

const SPEC: &str = "specs/network-v11.1.61.json";

fn main() {
    println!("cargo:rerun-if-changed={SPEC}");
    println!("cargo:rerun-if-changed=build.rs");

    let raw = fs::read_to_string(SPEC).expect("read vendored OpenAPI document");
    let mut doc: Value = serde_json::from_str(&raw).expect("parse OpenAPI document");
    normalize(&mut doc);

    let spec: openapiv3::OpenAPI =
        serde_json::from_value(doc).expect("normalized document is valid OpenAPI 3.0");

    let mut settings = GenerationSettings::new();
    settings
        .with_interface(InterfaceStyle::Builder)
        .with_tag(TagStyle::Merged);
    let generator = Generator::build(&settings, &spec).expect("build generator");
    let tokens = generator.generate_sdk().into_stream();
    let ast = syn::parse2(tokens).expect("generated code parses");
    let content = prettyplease::unparse(&ast);

    let out = Path::new(&env::var("OUT_DIR").unwrap()).join("codegen.rs");
    fs::write(out, content).expect("write generated client");
}

fn normalize(doc: &mut Value) {
    doc["openapi"] = json!("3.0.3");
    if let Some(info) = doc.get_mut("info").and_then(Value::as_object_mut)
        && info
            .get("license")
            .is_some_and(|l| l.as_object().is_some_and(Map::is_empty))
    {
        info.remove("license");
    }

    let schemas = doc
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
        .expect("components.schemas");
    flatten_hierarchies(schemas);
    coerce_numeric_literals(schemas);
    for path in doc["paths"].as_object_mut().expect("paths").values_mut() {
        coerce_numeric_literals_in(path);
    }
    rename_schemas(doc);
}

fn schema_name(reference: &str) -> &str {
    reference.rsplit('/').next().unwrap_or(reference)
}

/// Rewrite `base + allOf subtypes` into `oneOf` tagged unions.
fn flatten_hierarchies(schemas: &mut Map<String, Value>) {
    let bases: Vec<String> = schemas
        .iter()
        .filter(|(_, s)| {
            s.get("oneOf").is_none()
                && s.pointer("/discriminator/mapping")
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty())
        })
        .map(|(name, _)| name.clone())
        .collect();

    for base_name in bases {
        let base = schemas[&base_name].clone();
        let tag = base["discriminator"]["propertyName"]
            .as_str()
            .expect("discriminator.propertyName")
            .to_string();
        let mapping = base["discriminator"]["mapping"]
            .as_object()
            .expect("discriminator.mapping")
            .clone();

        let mut variants = Vec::with_capacity(mapping.len());
        for (tag_value, reference) in &mapping {
            let reference = reference.as_str().expect("mapping value is a $ref");
            let sub_name = schema_name(reference).to_string();
            let sub = schemas[&sub_name].clone();
            let merged = match sub.get("allOf").and_then(Value::as_array) {
                Some(parts) => merge_all_of(schemas, &base_name, &base, parts, &sub),
                None => sub,
            };
            let mut merged = merged;
            pin_tag(&mut merged, &tag, tag_value);
            schemas.insert(sub_name, merged);
            variants.push(json!({ "$ref": reference }));
        }

        let mut union = json!({
            "oneOf": variants,
            "discriminator": { "propertyName": tag, "mapping": mapping },
        });
        if let Some(d) = base.get("description") {
            union["description"] = d.clone();
        }
        schemas.insert(base_name, union);
    }
}

fn merge_all_of(
    schemas: &Map<String, Value>,
    base_name: &str,
    base: &Value,
    parts: &[Value],
    sub: &Value,
) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<Value> = Vec::new();
    let mut merged = json!({ "type": "object" });
    for part in parts {
        let source = match part.get("$ref").and_then(Value::as_str) {
            Some(r) if schema_name(r) == base_name => base,
            Some(r) => &schemas[schema_name(r)],
            None => part,
        };
        if let Some(p) = source.get("properties").and_then(Value::as_object) {
            properties.extend(p.clone());
        }
        if let Some(r) = source.get("required").and_then(Value::as_array) {
            required.extend(r.iter().cloned());
        }
        if part.get("$ref").is_none() {
            for key in ["description", "title"] {
                if let Some(v) = part.get(key) {
                    merged[key] = v.clone();
                }
            }
        }
    }
    if let Some(d) = sub.get("description") {
        merged["description"] = d.clone();
    }
    required.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    required.dedup();
    merged["properties"] = Value::Object(properties);
    merged["required"] = Value::Array(required);
    merged
}

fn pin_tag(schema: &mut Value, tag: &str, value: &str) {
    schema["properties"][tag] = json!({ "type": "string", "enum": [value] });
    let required = schema["required"].as_array_mut();
    match required {
        Some(r) if !r.iter().any(|v| v == tag) => r.push(json!(tag)),
        Some(_) => {}
        None => schema["required"] = json!([tag]),
    }
}

fn coerce_numeric_literals(schemas: &mut Map<String, Value>) {
    for schema in schemas.values_mut() {
        coerce_numeric_literals_in(schema);
    }
}

fn coerce_numeric_literals_in(node: &mut Value) {
    match node {
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str).map(str::to_owned);
            if let Some(ty) = ty.as_deref()
                && matches!(ty, "integer" | "number" | "boolean")
            {
                for key in ["default", "example"] {
                    if let Some(Value::String(s)) = map.get(key) {
                        match coerce(ty, s) {
                            Some(v) => {
                                map.insert(key.to_string(), v);
                            }
                            None => {
                                map.remove(key);
                            }
                        }
                    }
                }
                if let Some(Value::Array(values)) = map.get_mut("enum") {
                    for v in values.iter_mut() {
                        if let Value::String(s) = v
                            && let Some(c) = coerce(ty, s)
                        {
                            *v = c;
                        }
                    }
                }
            }
            for v in map.values_mut() {
                coerce_numeric_literals_in(v);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(coerce_numeric_literals_in),
        _ => {}
    }
}

fn coerce(ty: &str, s: &str) -> Option<Value> {
    match ty {
        "integer" => s.parse::<i64>().ok().map(Value::from),
        "number" => s.parse::<f64>().ok().map(Value::from),
        "boolean" => s.parse::<bool>().ok().map(Value::from),
        _ => None,
    }
}

/// `"Create or update Network"` -> `CreateOrUpdateNetwork`, keeping existing CamelCase intact.
fn identifier(name: &str) -> String {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            let first = chars
                .next()
                .map(|c| c.to_ascii_uppercase())
                .unwrap_or_default();
            format!("{first}{}", chars.as_str())
        })
        .collect()
}

fn rename_schemas(doc: &mut Value) {
    let schemas = doc
        .pointer("/components/schemas")
        .and_then(Value::as_object)
        .expect("components.schemas");
    let mut renames: BTreeMap<String, String> = BTreeMap::new();
    let mut taken: BTreeMap<String, String> = BTreeMap::new();
    for name in schemas.keys() {
        let base = identifier(name);
        let mut candidate = base.clone();
        let mut n = 2;
        while taken.contains_key(&candidate) {
            candidate = format!("{base}{n}");
            n += 1;
        }
        taken.insert(candidate.clone(), name.clone());
        renames.insert(name.clone(), candidate);
    }

    rewrite_refs(doc, &renames);
    let schemas = doc
        .pointer_mut("/components/schemas")
        .and_then(Value::as_object_mut)
        .expect("components.schemas");
    let old = std::mem::take(schemas);
    for (name, schema) in old {
        schemas.insert(renames[&name].clone(), schema);
    }
}

fn rewrite_refs(node: &mut Value, renames: &BTreeMap<String, String>) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref")
                && let Some(stripped) = r.strip_prefix("#/components/schemas/")
                && let Some(new) = renames.get(stripped)
            {
                *r = format!("#/components/schemas/{new}");
            }
            for v in map.values_mut() {
                rewrite_refs(v, renames);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|v| rewrite_refs(v, renames)),
        _ => {}
    }
}
