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
        for key in ["oneOf", "anyOf"] {
            if let Some(Value::Array(variants)) = map.get_mut(key) {
                unify_variants(variants);
            }
        }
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
    for key in ["oneOf", "anyOf"] {
        if let Some(Value::Array(variants)) = map.get_mut(key) {
            unify_variants(variants);
        }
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

/// One schema accepting everything each of `schemas` accepts.
fn unify_schemas(schemas: &[Value]) -> Value {
    let first = &schemas[0];
    let description = first.get("description").cloned();
    let all = |t: &str| schemas.iter().all(|s| type_of(s) == Some(t));
    let mut unified = if all("string") {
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
        let mut m = Map::new();
        m.insert("type".into(), "string".into());
        if enumerated {
            m.insert("enum".into(), Value::Array(values));
        }
        Value::Object(m)
    } else if all("object") && schemas.iter().all(|s| s.get("properties").is_some()) {
        let mut props: Map<String, Value> = Map::new();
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
        for name in names {
            let occurrences: Vec<Value> = schemas
                .iter()
                .filter_map(|s| s.get("properties")?.get(&name).cloned())
                .collect();
            props.insert(name, unify_schemas(&occurrences));
        }
        let required: Vec<Value> = schemas
            .iter()
            .filter_map(|s| s.get("required").and_then(Value::as_array))
            .fold(None::<Vec<Value>>, |acc, r| {
                Some(match acc {
                    None => r.clone(),
                    Some(a) => a.into_iter().filter(|x| r.contains(x)).collect(),
                })
            })
            .unwrap_or_default();
        let mut m = Map::new();
        m.insert("type".into(), "object".into());
        m.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            m.insert("required".into(), Value::Array(required));
        }
        Value::Object(m)
    } else if all("array") && schemas.iter().all(|s| s.get("items").is_some()) {
        let items: Vec<Value> = schemas
            .iter()
            .filter_map(|s| s.get("items").cloned())
            .collect();
        let mut m = Map::new();
        m.insert("type".into(), "array".into());
        m.insert("items".into(), unify_schemas(&items));
        Value::Object(m)
    } else if schemas.iter().all(|s| type_of(s) == type_of(first)) && type_of(first).is_some() {
        // Same scalar type, differing only in format/description/limits: keep the type.
        let mut m = Map::new();
        m.insert("type".into(), type_of(first).unwrap().into());
        Value::Object(m)
    } else {
        let mut m = Map::new();
        m.insert(
            "x-kubernetes-preserve-unknown-fields".into(),
            Value::Bool(true),
        );
        Value::Object(m)
    };
    if let (Some(d), Value::Object(m)) = (description, &mut unified) {
        m.insert("description".into(), d);
    }
    unified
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
        assert_eq!(r, &v["anyOf"][1]["properties"]["radius"]);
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
            v["anyOf"][0]["properties"]["inner"],
            v["anyOf"][1]["properties"]["inner"]
        );
        assert_eq!(
            v["anyOf"][0]["properties"]["inner"]["anyOf"][0]["properties"]["t"]["enum"],
            json!(["A", "B"])
        );
    }
}
