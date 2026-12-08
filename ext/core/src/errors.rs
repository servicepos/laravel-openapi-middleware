//! Flattening validation errors into the middleware's error arrays (`parseErrors()`).

use serde_json::{Map, Value};

use crate::php::{is_empty, to_php_string};
use crate::validator::ValidationError;
use crate::ErrorMap;

/// Turns an error tree into one error per leaf.
///
/// - `name` is the parameter or property name the data belongs to; it's prefixed to the leaf's
///   path, dot-separated. Errors at the root of a request body have no name.
/// - `enum_values` replaces `expected` of an `enum` error at the top level.
/// - Without `strict_empty_array`, an empty array where an object was expected is accepted:
///   PHP decodes both `[]` and `{}` to an empty array.
pub fn flatten(
    error: &ValidationError,
    name: Option<&str>,
    location: Option<&str>,
    enum_values: Option<&Value>,
    strict_empty_array: bool,
) -> Vec<ErrorMap> {
    let mut out = Vec::new();
    walk(error, name, location, enum_values, strict_empty_array, &mut out);
    out
}

fn walk(
    error: &ValidationError,
    name: Option<&str>,
    location: Option<&str>,
    enum_values: Option<&Value>,
    strict_empty_array: bool,
    out: &mut Vec<ErrorMap>,
) {
    if !error.sub_errors.is_empty() {
        for sub in &error.sub_errors {
            walk(sub, name, location, None, strict_empty_array, out);
        }
        return;
    }

    let mut full_name: Option<String> = name.map(str::to_string);
    if !error.path.is_empty() {
        let path: Vec<String> = error.path.iter().map(to_php_string).collect();
        let joined = format!("{}.{}", name.unwrap_or(""), path.join("."));
        full_name = Some(joined.trim_matches('.').to_string());
    }

    let mut err = Map::new();
    err.insert("name".into(), full_name.clone().map_or(Value::Null, Value::String));
    err.insert("code".into(), Value::String(format!("error_{}", error.keyword)));
    err.insert("value".into(), error.value.clone());
    if let Some(location) = location.filter(|l| !l.is_empty() && *l != "0") {
        err.insert("in".into(), Value::String(location.to_string()));
    }
    for (key, value) in &error.args {
        err.insert(key.clone(), value.clone());
    }

    let code = err["code"].as_str().unwrap_or_default().to_string();
    if code == "error_required" {
        let missing = err
            .get("missing")
            .and_then(Value::as_array)
            .and_then(|m| m.first())
            .map(to_php_string)
            .unwrap_or_default();
        let current = full_name.unwrap_or_default();
        let combined = if current.is_empty() {
            missing
        } else {
            format!("{current}.{missing}")
        };
        err.insert("name".into(), Value::String(combined));
        err.shift_remove("missing");
        err.shift_remove("value");
    }
    if code == "error_enum" {
        if let Some(values) = enum_values {
            err.insert("expected".into(), values.clone());
        }
    }
    if code == "error_$schema" {
        err.insert("code".into(), Value::String("error_additional".into()));
        err.shift_remove("schema");
    }
    if err.contains_key("expected") && !err.contains_key("used") {
        if let Some(ty) = err.get("type").filter(|t| !t.is_null()).cloned() {
            err.insert("used".into(), ty);
        }
    }
    if !strict_empty_array
        && code == "error_type"
        && is_empty(&err["value"])
        && err.get("expected") == Some(&Value::String("object".into()))
        && err.get("type") == Some(&Value::String("array".into()))
    {
        return;
    }
    out.push(err);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validator::ValidationError;
    use serde_json::json;

    fn leaf(keyword: &str, path: Vec<Value>, value: Value, args: Value) -> ValidationError {
        ValidationError {
            keyword: keyword.into(),
            path,
            value,
            args: args.as_object().cloned().unwrap_or_default(),
            sub_errors: Vec::new(),
        }
    }

    #[test]
    fn names_and_codes() {
        let e = leaf(
            "type",
            vec![json!("ids"), json!(1)],
            json!("aaa"),
            json!({"expected": "integer", "type": "string"}),
        );
        let out = flatten(&e, Some("filter"), Some("query"), None, false);
        assert_eq!(
            Value::Object(out[0].clone()),
            json!({"name": "filter.ids.1", "code": "error_type", "value": "aaa", "in": "query", "expected": "integer", "type": "string", "used": "string"})
        );
    }

    #[test]
    fn required_at_body_root() {
        let e = leaf("required", vec![], json!({}), json!({"missing": ["foo", "bar"]}));
        let out = flatten(&e, None, Some("body"), None, false);
        assert_eq!(
            Value::Object(out[0].clone()),
            json!({"name": "foo", "code": "error_required", "in": "body"})
        );
    }

    #[test]
    fn empty_array_for_object() {
        let e = leaf("type", vec![json!("m")], json!([]), json!({"expected": "object", "type": "array"}));
        assert!(flatten(&e, None, Some("body"), None, false).is_empty());
        assert_eq!(flatten(&e, None, Some("body"), None, true).len(), 1);
    }
}
