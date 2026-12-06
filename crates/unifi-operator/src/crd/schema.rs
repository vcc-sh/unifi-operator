//! Make union schemas acceptable to Kubernetes.
//!
//! The API describes many objects as discriminated unions (a network is gateway-managed,
//! switch-managed or unmanaged; a DNS policy is one of seven record types). schemars renders
//! them as `oneOf`/`anyOf` with one object schema per variant, and kube's structural-schema
//! rewriter hoists the variants' properties onto the parent object. Kubernetes allows a property
//! to appear in several variants only with one schema, and kube panics otherwise; but a union's
//! tag property has, by construction, a different single-value `enum` in every variant.
//!
//! [`unify_unions`] runs on the schemars output before kube's rewriter and gives every property
//! that appears in more than one variant a single schema: string enums become the union of
//! their values, objects the union of their properties, anything else an untyped
//! `x-kubernetes-preserve-unknown-fields`. The CRD still validates field names and types; the
//! correlation between a tag value and the fields that go with it is validated by the operator
//! when it deserializes `forProvider` into the API type.

use serde_json::{Map, Value};

/// A schemars `transform` entry point.
pub fn unify_unions(schema: &mut schemars::Schema) {
    if let Some(map) = schema.as_object_mut() {
        for v in map.values_mut() {
            unify_value(v);
        }
        normalize_union(map);
    }
}

fn unify_value(node: &mut Value) {
    let Value::Object(map) = node else {
        if let Value::Array(items) = node {
            items.iter_mut().for_each(unify_value);
        }
        return;
    };
    // Children first, so nested unions are already uniform when their parent is examined.
    for v in map.values_mut() {
        unify_value(v);
    }
    normalize_union(map);
}

/// Flatten nested unions, turn the option's null arm into `nullable`, and make the variants'
/// shared properties uniform. Kubernetes accepts neither a union variant that is itself a union
/// nor a bare `{nullable: true}` arm; kube's rewriter only handles the scalar cases.
fn normalize_union(map: &mut Map<String, Value>) {
    for key in ["oneOf", "anyOf"] {
        let Some(Value::Array(variants)) = map.get(key) else {
            continue;
        };
        let mut flat: Vec<Value> = Vec::new();
        let mut nullable = false;
        for v in variants.iter().flat_map(flatten_union) {
            if is_null_marker(&v) {
                nullable = true;
            } else if !flat.contains(&v) {
                flat.push(v);
            }
        }
        unify_variants(&mut flat);
        let mut distinct: Vec<Value> = Vec::new();
        for v in flat {
            if !distinct.contains(&v) {
                distinct.push(v);
            }
        }
        let flat = distinct;
        if nullable {
            map.insert("nullable".into(), Value::Bool(true));
        }
        map.insert(key.into(), Value::Array(flat));
    }
}

/// Give each property that occurs in several variants one schema in all of them.
fn unify_variants(variants: &mut [Value]) {
    let mut names: Vec<String> = Vec::new();
    for v in variants.iter() {
        if let Some(Value::Object(props)) = v.get("properties") {
            for k in props.keys() {
                if !names.contains(k) {
                    names.push(k.clone());
                }
            }
        }
    }
    for name in names {
        let occurrences: Vec<Value> = variants
            .iter()
            .filter_map(|v| v.get("properties")?.get(&name).cloned())
            .collect();
        if occurrences.len() < 2 || occurrences.windows(2).all(|w| w[0] == w[1]) {
            continue;
        }
        let unified = unify_schemas(&occurrences);
        for v in variants.iter_mut() {
            if let Some(Value::Object(props)) = v.get_mut("properties")
                && props.contains_key(&name)
            {
                props.insert(name.clone(), unified.clone());
            }
        }
    }
}

fn type_of(schema: &Value) -> Option<&str> {
    schema.get("type").and_then(Value::as_str)
}

/// schemars' OpenAPI 3 output marks `Option<T>` with `nullable: true` and may leave `type` out.
fn is_object(schema: &Value) -> bool {
    type_of(schema) == Some("object") || schema.get("properties").is_some()
}

fn union_key(schema: &Value) -> Option<&'static str> {
    ["oneOf", "anyOf"]
        .into_iter()
        .find(|k| schema.get(k).is_some_and(Value::is_array))
}

/// The variants of a union with nested unions spliced in: `anyOf[anyOf[a, b], c]` is `[a, b, c]`.
fn flatten_union(schema: &Value) -> Vec<Value> {
    match union_key(schema)
        .and_then(|k| schema.get(k))
        .and_then(Value::as_array)
    {
        Some(vs) if schema.get("properties").is_none() => {
            vs.iter().flat_map(flatten_union).collect()
        }
        _ => vec![schema.clone()],
    }
}

/// The "absent" arm schemars gives an option. During generation it is `{type: "null"}`; after
/// schemars' `AddNullable` (which kube runs later) it would be `{enum: [null], nullable: true}`.
fn is_null_marker(schema: &Value) -> bool {
    let Value::Object(m) = schema else {
        return false;
    };
    let says_null =
        type_of(schema) == Some("null") || m.get("nullable").and_then(Value::as_bool) == Some(true);
    says_null
        && m.keys().all(|k| {
            matches!(
                k.as_str(),
                "nullable" | "description" | "type" | "enum" | "const"
            )
        })
        && type_of(schema).is_none_or(|t| t == "null")
        && m.get("enum")
            .and_then(Value::as_array)
            .is_none_or(|vs| vs.iter().all(Value::is_null))
        && m.get("const").is_none_or(Value::is_null)
}

fn property_names(schemas: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for s in schemas {
        if let Some(Value::Object(p)) = s.get("properties") {
            for k in p.keys() {
                if !names.contains(k) {
                    names.push(k.clone());
                }
            }
        }
    }
    names
}

/// One schema accepting everything each of `schemas` accepts.
fn unify_schemas(schemas: &[Value]) -> Value {
    let first = &schemas[0];
    let description = first.get("description").cloned();
    let mut nullable = schemas
        .iter()
        .any(|s| s.get("nullable").and_then(Value::as_bool) == Some(true));
    let all = |t: &str| schemas.iter().all(|s| type_of(s) == Some(t));
    let mut m = Map::new();
    if all("string") {
        let mut values: Vec<Value> = Vec::new();
        let mut enumerated = true;
        for s in schemas {
            match s.get("enum").and_then(Value::as_array) {
                Some(vs) => {
                    for v in vs {
                        if !values.contains(v) {
                            values.push(v.clone());
                        }
                    }
                }
                None => enumerated = false,
            }
        }
        m.insert("type".into(), "string".into());
        if enumerated {
            m.insert("enum".into(), Value::Array(values));
        }
    } else if schemas.iter().all(is_object) {
        let mut props: Map<String, Value> = Map::new();
        for name in property_names(schemas) {
            let occurrences: Vec<Value> = schemas
                .iter()
                .filter_map(|s| s.get("properties")?.get(&name).cloned())
                .collect();
            props.insert(name, unify_schemas(&occurrences));
        }
        let required: Vec<Value> = schemas
            .iter()
            .map(|s| {
                s.get("required")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            })
            .reduce(|a, r| a.into_iter().filter(|x| r.contains(x)).collect())
            .unwrap_or_default();
        m.insert("type".into(), "object".into());
        m.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            m.insert("required".into(), Value::Array(required));
        }
    } else if all("array") && schemas.iter().all(|s| s.get("items").is_some()) {
        let items: Vec<Value> = schemas
            .iter()
            .filter_map(|s| s.get("items").cloned())
            .collect();
        m.insert("type".into(), "array".into());
        m.insert("items".into(), unify_schemas(&items));
    } else if schemas.iter().all(|s| union_key(s).is_some()) {
        // Unions on both sides: one union over every variant, normalised like any other.
        let key = union_key(first).unwrap_or("anyOf");
        let mut all_variants: Vec<Value> = Vec::new();
        for s in schemas {
            if let Some(Value::Array(vs)) = s.get(union_key(s).unwrap_or("anyOf")) {
                all_variants.extend(vs.iter().cloned());
            }
        }
        m.insert(key.into(), Value::Array(all_variants));
        normalize_union(&mut m);
        nullable |= m.get("nullable").and_then(Value::as_bool) == Some(true);
    } else if let Some(t) = type_of(first).filter(|t| schemas.iter().all(|s| type_of(s) == Some(t)))
    {
        // Same scalar type, differing only in format/description/limits: keep the type.
        m.insert("type".into(), t.into());
    } else {
        m.insert(
            "x-kubernetes-preserve-unknown-fields".into(),
            Value::Bool(true),
        );
    }
    if nullable {
        m.insert("nullable".into(), Value::Bool(true));
    }
    if let Some(d) = description {
        m.insert("description".into(), d);
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tag_enums_are_unioned_and_other_fields_untouched() {
        let mut v = json!({
            "oneOf": [
                {"type": "object", "properties": {"mode": {"type": "string", "enum": ["SERVER"], "description": "a"}, "range": {"type": "string"}}, "required": ["mode", "range"]},
                {"type": "object", "properties": {"mode": {"type": "string", "enum": ["RELAY"], "description": "b"}, "servers": {"type": "array", "items": {"type": "string"}}}, "required": ["mode"]}
            ]
        });
        unify_value(&mut v);
        let modes: Vec<&Value> = v["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| &x["properties"]["mode"])
            .collect();
        assert_eq!(modes[0], modes[1]);
        assert_eq!(modes[0]["enum"], json!(["SERVER", "RELAY"]));
        assert_eq!(modes[0]["description"], "a");
        assert_eq!(
            v["oneOf"][0]["properties"]["range"],
            json!({"type": "string"})
        );
        assert_eq!(v["oneOf"][0]["required"], json!(["mode", "range"]));
    }

    #[test]
    fn differing_objects_merge_their_properties() {
        let mut v = json!({
            "anyOf": [
                {"type": "object", "properties": {"radius": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}}},
                {"type": "object", "properties": {"radius": {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "integer"}}, "required": ["a", "b"]}}}
            ]
        });
        unify_value(&mut v);
        let r = &v["anyOf"][0]["properties"]["radius"];
        assert_eq!(r["properties"]["b"], json!({"type": "integer"}));
        assert_eq!(r["required"], json!(["a"]));
        assert_eq!(
            v["anyOf"].as_array().unwrap().len(),
            1,
            "identical variants collapse"
        );
    }

    #[test]
    fn incompatible_shapes_fall_back_to_preserve_unknown() {
        let mut v = json!({
            "anyOf": [
                {"type": "object", "properties": {"x": {"type": "string"}}},
                {"type": "object", "properties": {"x": {"type": "object", "properties": {}}}}
            ]
        });
        unify_value(&mut v);
        assert_eq!(
            v["anyOf"][0]["properties"]["x"],
            json!({"x-kubernetes-preserve-unknown-fields": true})
        );
    }

    #[test]
    fn nullable_objects_without_type_merge() {
        let mut v = json!({
            "oneOf": [
                {"type": "object", "properties": {"cfg": {"nullable": true, "properties": {"a": {"type": "string"}}, "description": "x"}}},
                {"type": "object", "properties": {"cfg": {"nullable": true, "properties": {"a": {"type": "string"}, "b": {"type": "boolean"}}}}}
            ]
        });
        unify_value(&mut v);
        let c = &v["oneOf"][0]["properties"]["cfg"];
        assert_eq!(c["type"], "object");
        assert_eq!(c["nullable"], true);
        assert_eq!(c["properties"]["b"], json!({"type": "boolean"}));
        assert_eq!(
            v["oneOf"].as_array().unwrap().len(),
            1,
            "identical variants collapse"
        );
    }

    #[test]
    fn differing_unions_become_one_union_of_all_variants() {
        let mut v = json!({
            "anyOf": [
                {"type": "object", "properties": {"f": {"anyOf": [
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["A"]}, "a": {"type": "string"}}}
                ]}}},
                {"type": "object", "properties": {"f": {"anyOf": [
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["B"]}, "b": {"type": "integer"}}}
                ]}}}
            ]
        });
        unify_value(&mut v);
        let f = &v["anyOf"][0]["properties"]["f"];
        assert_eq!(f["anyOf"].as_array().unwrap().len(), 2);
        assert_eq!(f["anyOf"][0]["properties"]["t"]["enum"], json!(["A", "B"]));
        assert_eq!(
            v["anyOf"].as_array().unwrap().len(),
            1,
            "identical variants collapse"
        );
    }

    #[test]
    fn optional_nested_unions_flatten_and_keep_nullable() {
        let mut v = json!({
            "anyOf": [
                {"type": "object", "properties": {"f": {"anyOf": [
                    {"anyOf": [{"type": "object", "properties": {"t": {"type": "string", "enum": ["A"]}}}]},
                    {"type": "null"}
                ]}}},
                {"type": "object", "properties": {"f": {"anyOf": [
                    {"anyOf": [{"type": "object", "properties": {"t": {"type": "string", "enum": ["B"]}}}]},
                    {"enum": [null], "nullable": true}
                ]}}}
            ]
        });
        unify_value(&mut v);
        let f = &v["anyOf"][0]["properties"]["f"];
        assert_eq!(f["nullable"], true);
        let arms = f["anyOf"].as_array().unwrap();
        assert_eq!(arms.len(), 1, "{arms:?}");
        assert_eq!(arms[0]["properties"]["t"]["enum"], json!(["A", "B"]));
    }

    #[test]
    fn nested_unions_are_handled_before_parents() {
        let mut v = json!({
            "anyOf": [
                {"type": "object", "properties": {"inner": {"anyOf": [
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["A"]}}},
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["B"]}}}
                ]}}},
                {"type": "object", "properties": {"inner": {"anyOf": [
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["A"]}}},
                    {"type": "object", "properties": {"t": {"type": "string", "enum": ["B"]}}}
                ]}}}
            ]
        });
        unify_value(&mut v);
        assert_eq!(
            v["anyOf"].as_array().unwrap().len(),
            1,
            "identical variants collapse"
        );
        assert_eq!(
            v["anyOf"][0]["properties"]["inner"]["anyOf"][0]["properties"]["t"]["enum"],
            json!(["A", "B"])
        );
    }
}
