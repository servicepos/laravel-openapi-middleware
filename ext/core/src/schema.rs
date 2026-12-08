//! The middleware's schema helpers: OpenAPI schema to JSON Schema conversion, format discovery and
//! the response stripping helpers (formerly `Helpers\Schema` and `Helpers\Json`).

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{Map, Value};

use crate::tree::{self, Entry, Json};

/// Merges like `Ckr\Util\ArrayMerger::doMerge($default, $precedence)`: objects merge by key with
/// the precedence side winning on scalars, lists are concatenated (default first).
pub fn array_merge(default: &Rc<Json>, precedence: &Rc<Json>) -> Rc<Json> {
    match (&**default, &**precedence) {
        (Json::Object(d), Json::Object(p)) => {
            let mut out = d.clone();
            for entry in p {
                match out.iter_mut().find(|e| e.key == entry.key) {
                    Some(existing) => existing.value = array_merge(&existing.value, &entry.value),
                    None => out.push(entry.clone()),
                }
            }
            Rc::new(Json::Object(out))
        }
        (Json::Array(d), Json::Array(p)) => Rc::new(Json::Array(d.iter().chain(p).cloned().collect())),
        _ => precedence.clone(),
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

/// A cached result, with the node it was computed from.
type Memo<T> = (Rc<Json>, T);

/// The `(type, format)` pairs a schema uses.
pub type Formats = Rc<Vec<(String, String)>>;

/// The schema conversions, remembered per node: a subtree that many schemas share (the target of
/// a `$ref`) is converted once, and its result is shared in turn.
#[derive(Default)]
pub struct Converter {
    /// Inputs are kept alongside their results, so a node's address is not reused while cached.
    json_schema: HashMap<*const Json, Memo<Rc<Json>>>,
    additional: HashMap<(*const Json, bool), Memo<Rc<Json>>>,
    formats: HashMap<*const Json, Memo<Formats>>,
}

impl Converter {
    /// `Helpers\Schema::openApiToJsonSchema()`: flatten `allOf` into the schema and turn
    /// `nullable: true` into a `null` type, recursively.
    pub fn openapi_to_json_schema(&mut self, schema: &Rc<Json>) -> Rc<Json> {
        if let Some((_, out)) = self.json_schema.get(&Rc::as_ptr(schema)) {
            return out.clone();
        }
        let out = match &**schema {
            Json::Object(entries) => {
                let mut map = entries.clone();
                if let Some(all_of) = tree::remove_array(&mut map, "allOf") {
                    let mut items = all_of.iter();
                    let mut merged = items.next().cloned().unwrap_or_else(|| Rc::new(Json::Null));
                    for next in items {
                        merged = array_merge(next, &merged);
                    }
                    if let Json::Object(_) = &*merged {
                        if let Json::Object(m) = &*array_merge(&Rc::new(Json::Object(map.clone())), &merged) {
                            map = m.clone();
                        }
                    }
                }
                if map.iter().any(|e| e.key == "nullable" && e.value.as_bool() == Some(true)) {
                    tree::remove(&mut map, "nullable");
                    if let Some(entry) = map.iter_mut().find(|e| e.key == "type") {
                        entry.value = Rc::new(Json::Array(vec![entry.value.clone(), Json::string("null")]));
                    } else if let Some(entry) = map.iter_mut().find(|e| e.key == "oneOf" && matches!(*e.value, Json::Array(_))) {
                        if let Json::Array(list) = &*entry.value {
                            let mut list = list.clone();
                            list.push(Rc::new(Json::Object(vec![Entry {
                                key: "type".into(),
                                value: Json::string("null"),
                            }])));
                            entry.value = Rc::new(Json::Array(list));
                        }
                    }
                }
                for entry in &mut map {
                    if matches!(*entry.value, Json::Object(_) | Json::Array(_)) {
                        entry.value = self.openapi_to_json_schema(&entry.value);
                    }
                }
                Rc::new(Json::Object(map))
            }
            Json::Array(list) => Rc::new(Json::Array(list.iter().map(|v| self.openapi_to_json_schema(v)).collect())),
            _ => schema.clone(),
        };
        self.json_schema.insert(Rc::as_ptr(schema), (schema.clone(), out.clone()));
        out
    }

    /// `Helpers\Json::additionalProperties()`: set `additionalProperties` on every node with
    /// `properties`.
    pub fn set_additional_properties(&mut self, node: &Rc<Json>, allow: bool) -> Rc<Json> {
        let key = (Rc::as_ptr(node), allow);
        if let Some((_, out)) = self.additional.get(&key) {
            return out.clone();
        }
        let out = match &**node {
            Json::Object(entries) => {
                let mut out: Vec<Entry> = Vec::with_capacity(entries.len() + 1);
                for entry in entries {
                    let value = self.set_additional_properties(&entry.value, allow);
                    tree::insert(&mut out, &entry.key, value);
                }
                if entries.iter().any(|e| e.key == "properties") {
                    tree::insert(&mut out, "additionalProperties", Rc::new(Json::Bool(allow)));
                }
                Rc::new(Json::Object(out))
            }
            Json::Array(list) => Rc::new(Json::Array(list.iter().map(|v| self.set_additional_properties(v, allow)).collect())),
            _ => node.clone(),
        };
        self.additional.insert(key, (node.clone(), out.clone()));
        out
    }

    /// `Helpers\Schema::getFormats()`: the distinct `(type, format)` pairs a schema uses, except
    /// the native string formats. Nodes with a format but no single type are skipped.
    pub fn formats(&mut self, node: &Rc<Json>) -> Rc<Vec<(String, String)>> {
        if let Some((_, out)) = self.formats.get(&Rc::as_ptr(node)) {
            return out.clone();
        }
        let mut out: Vec<(String, String)> = Vec::new();
        let add = |out: &mut Vec<(String, String)>, pairs: &[(String, String)]| {
            for pair in pairs {
                if !out.contains(pair) {
                    out.push(pair.clone());
                }
            }
        };
        match &**node {
            Json::Object(entries) => {
                let ty = node.get("type").and_then(|t| t.as_str());
                if let Some(format) = node.get("format").and_then(|f| f.as_str()) {
                    let native = ty == Some("string") && NATIVE_STRING_FORMATS.contains(&format);
                    if let (Some(ty), false) = (ty, native) {
                        add(&mut out, &[(ty.to_string(), format.to_string())]);
                    }
                }
                for entry in entries {
                    let pairs = self.formats(&entry.value);
                    add(&mut out, &pairs);
                }
            }
            Json::Array(list) => {
                for item in list {
                    let pairs = self.formats(item);
                    add(&mut out, &pairs);
                }
            }
            _ => {}
        }
        let out = Rc::new(out);
        self.formats.insert(Rc::as_ptr(node), (node.clone(), out.clone()));
        out
    }
}

/// [`Converter::openapi_to_json_schema`] for a JSON value.
pub fn openapi_to_json_schema(schema: &Value) -> Value {
    Converter::default().openapi_to_json_schema(&Json::from_value(schema)).to_value()
}

/// [`Converter::formats`] for a JSON value.
pub fn formats(schema: &Value) -> Vec<(String, String)> {
    Converter::default().formats(&Json::from_value(schema)).to_vec()
}

/// [`Converter::set_additional_properties`] for a JSON value.
pub fn set_additional_properties(node: &Value, allow: bool) -> Value {
    Converter::default()
        .set_additional_properties(&Json::from_value(node), allow)
        .to_value()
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
