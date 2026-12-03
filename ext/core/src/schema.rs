//! The middleware's schema helpers: OpenAPI schema to JSON Schema conversion, format discovery and
//! the response stripping helpers (formerly `Helpers\Schema` and `Helpers\Json`).

use serde_json::{Map, Value};

/// Merges like `Ckr\Util\ArrayMerger::doMerge($default, $precedence)`: objects merge by key with
/// the precedence side winning on scalars, lists are concatenated (default first).
pub fn array_merge(default: Value, precedence: Value) -> Value {
    match (default, precedence) {
        (Value::Object(mut d), Value::Object(p)) => {
            for (key, pv) in p {
                match d.get_mut(&key) {
                    Some(dv) => {
                        let taken = dv.take();
                        *dv = array_merge(taken, pv);
                    }
                    None => {
                        d.insert(key, pv);
                    }
                }
            }
            Value::Object(d)
        }
        (Value::Array(mut d), Value::Array(p)) => {
            d.extend(p);
            Value::Array(d)
        }
        (_, p) => p,
    }
}

/// `Helpers\Schema::openApiToJsonSchema()`: flatten `allOf` into the schema and turn
/// `nullable: true` into a `null` type, recursively.
pub fn openapi_to_json_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut map = map.clone();
            if let Some(Value::Array(all_of)) = map.get("allOf").cloned() {
                map.shift_remove("allOf");
                let mut items = all_of.into_iter();
                let mut merged = items.next().unwrap_or(Value::Null);
                for next in items {
                    merged = array_merge(next, merged);
                }
                if let Value::Object(_) = merged {
                    map = match array_merge(Value::Object(map), merged) {
                        Value::Object(m) => m,
                        _ => unreachable!(),
                    };
                }
            }
            if map.get("nullable").and_then(Value::as_bool) == Some(true) {
                map.shift_remove("nullable");
                if let Some(ty) = map.get_mut("type") {
                    *ty = Value::Array(vec![ty.take(), Value::String("null".into())]);
                } else if let Some(Value::Array(one_of)) = map.get_mut("oneOf") {
                    one_of.push(serde_json::json!({"type": "null"}));
                }
            }
            for value in map.values_mut() {
                if value.is_object() || value.is_array() {
                    *value = openapi_to_json_schema(value);
                }
            }
            Value::Object(map)
        }
        Value::Array(list) => Value::Array(list.iter().map(openapi_to_json_schema).collect()),
        other => other.clone(),
    }
}

/// String formats opis validates natively, which need no registration.
const NATIVE_STRING_FORMATS: [&str; 17] = [
    "date",
    "date-time",
    "email",
    "idn-email",
    "hostname",
    "idn-hostname",
    "ipv4",
    "ipv6",
    "json-pointer",
    "regex",
    "relative-json-pointer",
    "time",
    "uri",
    "uri-reference",
    "uri-template",
    "iri",
    "iri-reference",
];

/// `Helpers\Schema::getFormats()`: the distinct `(type, format)` pairs a schema uses, except the
/// native string formats. Nodes with a format but no single type are skipped.
pub fn formats(schema: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    collect_formats(schema, &mut out);
    out
}

fn collect_formats(node: &Value, out: &mut Vec<(String, String)>) {
    match node {
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str);
            if let Some(format) = map.get("format").and_then(Value::as_str) {
                let native = ty == Some("string") && NATIVE_STRING_FORMATS.contains(&format);
                if let (Some(ty), false) = (ty, native) {
                    if !out.iter().any(|(t, f)| t == ty && f == format) {
                        out.push((ty.to_string(), format.to_string()));
                    }
                }
            }
            map.values().for_each(|v| collect_formats(v, out));
        }
        Value::Array(list) => list.iter().for_each(|v| collect_formats(v, out)),
        _ => {}
    }
}

/// `Helpers\Json::additionalProperties()`: set `additionalProperties` on every node with
/// `properties`.
pub fn set_additional_properties(node: &Value, allow: bool) -> Value {
    match node {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len() + 1);
            for (k, v) in map {
                out.insert(k.clone(), set_additional_properties(v, allow));
            }
            if map.contains_key("properties") {
                out.insert("additionalProperties".into(), Value::Bool(allow));
            }
            Value::Object(out)
        }
        Value::Array(list) => Value::Array(list.iter().map(|v| set_additional_properties(v, allow)).collect()),
        other => other.clone(),
    }
}

/// `Helpers\Json::remove()`. Its first path segment is a wildcard: the rest of the path is removed
/// from every child. A path of one segment removes that key.
pub fn json_remove(node: &mut Value, path: &[String]) {
    if path.len() == 1 {
        unset(node, &path[0]);
        return;
    }
    let rest = &path[1..];
    match node {
        Value::Object(map) => map
            .values_mut()
            .filter(|v| v.is_object() || v.is_array())
            .for_each(|v| json_remove(v, rest)),
        Value::Array(list) => list
            .iter_mut()
            .filter(|v| v.is_object() || v.is_array())
            .for_each(|v| json_remove(v, rest)),
        _ => {}
    }
}

/// `unset($array[$key])`. Removing an item other than the last one from a list leaves a PHP array
/// that json_encode() writes as an object, so it becomes one here too.
fn unset(node: &mut Value, key: &str) {
    match node {
        Value::Object(map) => {
            map.shift_remove(key);
        }
        Value::Array(list) => {
            let Ok(index) = key.parse::<usize>() else { return };
            if index >= list.len() || index.to_string() != key {
                return;
            }
            if index + 1 == list.len() {
                list.pop();
            } else {
                let map: Map<String, Value> = list
                    .drain(..)
                    .enumerate()
                    .filter(|(i, _)| *i != index)
                    .map(|(i, v)| (i.to_string(), v))
                    .collect();
                *node = Value::Object(map);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flattens_all_of_like_array_merger() {
        let schema = json!({
            "type": "object",
            "allOf": [
                {"required": ["id"], "properties": {"id": {"type": "integer"}}},
                {"required": ["e_mail"], "properties": {"e_mail": {"type": "string"}}}
            ]
        });
        let converted = openapi_to_json_schema(&schema);
        assert_eq!(converted["required"], json!(["e_mail", "id"]));
        assert_eq!(converted["type"], json!("object"));
        assert!(converted.get("allOf").is_none());
        assert_eq!(converted["properties"]["id"], json!({"type": "integer"}));
    }

    #[test]
    fn nullable() {
        assert_eq!(
            openapi_to_json_schema(&json!({"type": "string", "nullable": true})),
            json!({"type": ["string", "null"]})
        );
        assert_eq!(
            openapi_to_json_schema(&json!({"oneOf": [{"type": "string"}], "nullable": true})),
            json!({"oneOf": [{"type": "string"}, {"type": "null"}]})
        );
    }

    #[test]
    fn finds_formats() {
        let schema = json!({"type": "object", "properties": {
            "a": {"type": "string", "format": "email"},
            "b": {"type": "integer", "format": "between(1,2)"},
            "c": {"type": "string", "format": "phone"},
            "d": {"type": "string", "format": "phone"}
        }});
        assert_eq!(
            formats(&schema),
            vec![("integer".into(), "between(1,2)".into()), ("string".into(), "phone".into())]
        );
    }

    #[test]
    fn removes_like_the_php_helper() {
        let mut data = json!({"foo": {"bar": 1, "extra": 2}, "other": {"extra": 3}});
        json_remove(&mut data, &["foo".into(), "extra".into()]);
        assert_eq!(data, json!({"foo": {"bar": 1}, "other": {}}));

        let mut list = json!([{"a": 1, "x": 1}, {"a": 2, "x": 2}]);
        json_remove(&mut list, &["0".into(), "x".into()]);
        assert_eq!(list, json!([{"a": 1}, {"a": 2}]));

        let mut holes = json!({"items": [1, 2, 3]});
        json_remove(&mut holes, &["items".into(), "0".into()]);
        assert_eq!(holes, json!({"items": {"1": 2, "2": 3}}));
    }

    #[test]
    fn additional_properties() {
        let schema = json!({"type": "object", "properties": {"foo": {"type": "object", "properties": {"bar": {"type": "number"}}}}});
        let out = set_additional_properties(&schema, false);
        assert_eq!(out["additionalProperties"], json!(false));
        assert_eq!(out["properties"]["foo"]["additionalProperties"], json!(false));
    }
}
