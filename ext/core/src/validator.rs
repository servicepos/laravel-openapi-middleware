//! A JSON Schema validator that reports errors the way `opis/json-schema` 2.x does with the
//! settings the middleware used (draft 2020-12, stop at the first error of a schema, at most 99
//! errors per keyword):
//!
//! - A schema's keywords run in groups: `type`, `const`, `enum`, `format` first; then the
//!   keywords of the data's type; then `if`, `anyOf`, `allOf`, `oneOf`, `not`. The first keyword
//!   that fails ends the schema's validation.
//! - Keywords that validate several values (`properties`, `items`, ...) collect an error for
//!   each failing value, as sub-errors.
//! - Numbers without a fraction are integers. `exclusiveMinimum: true` turns `minimum` exclusive
//!   (OpenAPI 3.0 style). Required properties with a `default` are not required.

use std::cmp::Ordering;
use std::rc::Rc;

use serde_json::{json, Map, Value};

use crate::php::{json_equals, json_type};
use crate::tree::Node;
use crate::Abort;

/// The most errors a keyword collects.
const MAX_ERRORS: usize = 99;

/// Why validation stopped without a result.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// The format host aborted.
    Abort,
    /// The schema is invalid, e.g. a `pattern` that doesn't compile.
    Schema(String),
}

impl From<Abort> for Failure {
    fn from(_: Abort) -> Self {
        Failure::Abort
    }
}

/// What the validator needs from its surroundings: `$ref` targets, regexes and formats.
pub trait Env {
    /// The schema a `$ref` points to, converted to JSON Schema.
    fn resolve_ref(&self, pointer: &str) -> Option<&Node>;
    /// A compiled regex, cached.
    fn regex(&self, pattern: &str) -> Result<Rc<fancy_regex::Regex>, String>;
    /// Validates a format for values of type `ty`; `None` when no validator exists for it.
    fn check_format(&self, ty: &str, format: &str, value: &Value) -> Result<Option<bool>, Abort>;
}

/// A validation error, as opis' `ValidationError`.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    pub keyword: String,
    /// Path from the validated value to the failing data: object keys and array indexes.
    pub path: Vec<Value>,
    /// The failing data.
    pub value: Value,
    pub args: Map<String, Value>,
    pub sub_errors: Vec<ValidationError>,
}

type Outcome = Result<Option<ValidationError>, Failure>;

/// Validates `data` against `schema`.
pub fn validate(env: &dyn Env, schema: &Node, data: &Value) -> Outcome {
    Run { env, path: Vec::new() }.schema(schema, data)
}

struct Run<'a> {
    env: &'a dyn Env,
    path: Vec<Value>,
}

fn args(pairs: Value) -> Map<String, Value> {
    match pairs {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn number(v: &Node, keyword: &str) -> Result<f64, Failure> {
    v.as_f64()
        .filter(|f| f.is_finite())
        .ok_or_else(|| Failure::Schema(format!("{keyword} must contain a valid number")))
}

/// Orders two numbers, exactly when both are integers: as floats, integers above 2^53 lose
/// precision. Anything else compares as a float.
fn compare(a: &Value, b: &Node) -> Ordering {
    let integer_a = a.as_i64().map(i128::from).or_else(|| a.as_u64().map(i128::from));
    let integer_b = b.as_i64().map(i128::from).or_else(|| b.as_u64().map(i128::from));
    match (integer_a, integer_b) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => {
            let (a, b) = (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0));
            a.partial_cmp(&b).unwrap_or(Ordering::Equal)
        }
    }
}

fn count(v: &Node, keyword: &str) -> Result<u64, Failure> {
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0 && f.fract() == 0.0).map(|f| f as u64))
        .ok_or_else(|| Failure::Schema(format!("{keyword} must be a non-negative integer")))
}

/// opis `Helper::isMultipleOf()`.
fn is_multiple_of(number: f64, divisor: f64) -> bool {
    if number == 0.0 || number == divisor {
        return true;
    }
    if divisor == 0.0 {
        return number == 0.0;
    }
    if number % divisor == 0.0 {
        return true;
    }
    let divisor = divisor.abs();
    if divisor == 1.0 {
        return false;
    }
    let number = number.abs();
    if divisor > number {
        return false;
    }
    let ratio = number / divisor;
    (ratio - ratio.round()).abs() < 1e-9 * ratio.abs().max(1.0)
}

const JSON_TYPES: [&str; 7] = ["null", "boolean", "object", "array", "number", "string", "integer"];

fn type_matches(data_type: &str, allowed: &[&str]) -> bool {
    allowed.contains(&data_type) || (data_type == "integer" && allowed.contains(&"number"))
}

/// The keywords of a schema object, read in one pass over its keys rather than by a hash lookup
/// for every keyword at every value.
#[derive(Default)]
struct Keywords<'a> {
    ref_: Option<&'a Node>,
    additional_properties: Option<&'a Node>,
    all_of: Option<&'a Node>,
    any_of: Option<&'a Node>,
    const_: Option<&'a Node>,
    contains: Option<&'a Node>,
    min_contains: Option<&'a Node>,
    max_contains: Option<&'a Node>,
    dependent_required: Option<&'a Node>,
    else_: Option<&'a Node>,
    enum_: Option<&'a Node>,
    exclusive_maximum: Option<&'a Node>,
    exclusive_minimum: Option<&'a Node>,
    format: Option<&'a Node>,
    if_: Option<&'a Node>,
    items: Option<&'a Node>,
    max_items: Option<&'a Node>,
    max_length: Option<&'a Node>,
    max_properties: Option<&'a Node>,
    maximum: Option<&'a Node>,
    min_items: Option<&'a Node>,
    min_length: Option<&'a Node>,
    min_properties: Option<&'a Node>,
    minimum: Option<&'a Node>,
    multiple_of: Option<&'a Node>,
    not_: Option<&'a Node>,
    one_of: Option<&'a Node>,
    pattern: Option<&'a Node>,
    pattern_properties: Option<&'a Node>,
    prefix_items: Option<&'a Node>,
    properties: Option<&'a Node>,
    property_names: Option<&'a Node>,
    required: Option<&'a Node>,
    then: Option<&'a Node>,
    type_: Option<&'a Node>,
    unique_items: Option<&'a Node>,
}

impl<'a> Keywords<'a> {
    fn new(schema: &'a Node) -> Self {
        let mut k = Self::default();
        for (key, value) in schema.entries() {
            let slot = match key {
                "$ref" => &mut k.ref_,
                "additionalProperties" => &mut k.additional_properties,
                "allOf" => &mut k.all_of,
                "anyOf" => &mut k.any_of,
                "const" => &mut k.const_,
                "contains" => &mut k.contains,
                "minContains" => &mut k.min_contains,
                "maxContains" => &mut k.max_contains,
                "dependentRequired" => &mut k.dependent_required,
                "else" => &mut k.else_,
                "enum" => &mut k.enum_,
                "exclusiveMaximum" => &mut k.exclusive_maximum,
                "exclusiveMinimum" => &mut k.exclusive_minimum,
                "format" => &mut k.format,
                "if" => &mut k.if_,
                "items" => &mut k.items,
                "maxItems" => &mut k.max_items,
                "maxLength" => &mut k.max_length,
                "maxProperties" => &mut k.max_properties,
                "maximum" => &mut k.maximum,
                "minItems" => &mut k.min_items,
                "minLength" => &mut k.min_length,
                "minProperties" => &mut k.min_properties,
                "minimum" => &mut k.minimum,
                "multipleOf" => &mut k.multiple_of,
                "not" => &mut k.not_,
                "oneOf" => &mut k.one_of,
                "pattern" => &mut k.pattern,
                "patternProperties" => &mut k.pattern_properties,
                "prefixItems" => &mut k.prefix_items,
                "properties" => &mut k.properties,
                "propertyNames" => &mut k.property_names,
                "required" => &mut k.required,
                "then" => &mut k.then,
                "type" => &mut k.type_,
                "uniqueItems" => &mut k.unique_items,
                _ => continue,
            };
            *slot = Some(value);
        }
        k
    }
}

impl Run<'_> {
    fn error(&self, keyword: &str, data: &Value, args: Map<String, Value>, sub_errors: Vec<ValidationError>) -> ValidationError {
        ValidationError {
            keyword: keyword.to_string(),
            path: self.path.clone(),
            value: data.clone(),
            args,
            sub_errors,
        }
    }

    fn at(&mut self, segment: Value, schema: &Node, data: &Value) -> Outcome {
        self.path.push(segment);
        let result = self.schema(schema, data);
        self.path.pop();
        result
    }

    /// Validates without recording anything: whether the data matches.
    fn matches(&mut self, schema: &Node, data: &Value) -> Result<bool, Failure> {
        Ok(self.schema(schema, data)?.is_none())
    }

    fn schema(&mut self, schema: &Node, data: &Value) -> Outcome {
        if schema.is_false() {
            return Ok(Some(self.error("", data, Map::new(), Vec::new())));
        }
        if schema.is_object() {
            return self.object_schema(schema, data);
        }
        Ok(None)
    }

    fn object_schema(&mut self, schema: &Node, data: &Value) -> Outcome {
        let s = &Keywords::new(schema);
        let data_type = json_type(data);

        if let Some(e) = self.generic(s, data, data_type)? {
            return Ok(Some(e));
        }
        let specific = match data_type {
            "string" => self.string(s, data)?,
            "integer" | "number" => self.number(s, data)?,
            "array" => self.array(s, data)?,
            "object" => self.object(s, data)?,
            _ => None,
        };
        if specific.is_some() {
            return Ok(specific);
        }
        if let Some(e) = self.conditionals(s, data)? {
            return Ok(Some(e));
        }
        if let Some(pointer) = s.ref_.and_then(Node::as_str) {
            let env = self.env;
            if let Some(target) = env.resolve_ref(pointer) {
                return self.schema(target, data);
            }
        }
        Ok(None)
    }

    fn generic(&mut self, s: &Keywords, data: &Value, data_type: &str) -> Outcome {
        if let Some(ty) = s.type_ {
            let invalid = || Failure::Schema("type can only be a string or an array of string".into());
            let single = ty.is_string().then_some(ty);
            let list = ty.is_array().then_some(ty);
            if single.is_none() && list.is_none() {
                return Err(invalid());
            }
            let types = || single.into_iter().chain(list.into_iter().flat_map(Node::items));
            if !types().all(Node::is_string) {
                return Err(invalid());
            }
            let mut matched = false;
            for t in types().filter_map(Node::as_str) {
                if !JSON_TYPES.contains(&t) {
                    return Err(Failure::Schema(format!("type contains invalid json type: {t}")));
                }
                matched = matched || type_matches(data_type, &[t]);
            }
            if types().next().is_none() {
                return Err(Failure::Schema("type cannot be an empty array".into()));
            }
            if !matched {
                let mut allowed: Vec<&str> = Vec::new();
                for t in types().filter_map(Node::as_str) {
                    if !allowed.contains(&t) {
                        allowed.push(t);
                    }
                }
                let expected = if allowed.len() == 1 { json!(allowed[0]) } else { json!(allowed) };
                return Ok(Some(self.error(
                    "type",
                    data,
                    args(json!({"expected": expected, "type": data_type})),
                    Vec::new(),
                )));
            }
        }
        if let Some(constant) = s.const_ {
            if !constant.equals(data) {
                return Ok(Some(self.error(
                    "const",
                    data,
                    args(json!({"const": constant.to_value()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(values) = s.enum_ {
            if !values.is_array() || values.is_empty() {
                return Err(Failure::Schema("enum must be a non-empty array".into()));
            }
            if !values.items().any(|v| v.equals(data)) {
                return Ok(Some(self.error("enum", data, Map::new(), Vec::new())));
            }
        }
        if let Some(format) = s.format {
            let format = format.as_str().ok_or_else(|| Failure::Schema("format must be a string".into()))?;
            if self.env.check_format(data_type, format, data)? == Some(false) {
                return Ok(Some(self.error(
                    "format",
                    data,
                    args(json!({"format": format, "type": data_type})),
                    Vec::new(),
                )));
            }
        }
        Ok(None)
    }

    fn string(&mut self, s: &Keywords, data: &Value) -> Outcome {
        let text = data.as_str().unwrap_or_default();
        let length = || text.chars().count() as u64;
        if let Some(min) = s.min_length {
            let min = count(min, "minLength")?;
            if min > 0 && length() < min {
                return Ok(Some(self.error(
                    "minLength",
                    data,
                    args(json!({"min": min, "length": length()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(max) = s.max_length {
            let max = count(max, "maxLength")?;
            if length() > max {
                return Ok(Some(self.error(
                    "maxLength",
                    data,
                    args(json!({"max": max, "length": length()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(pattern) = s.pattern {
            let pattern = pattern.as_str().ok_or_else(|| Failure::Schema("pattern must be a string".into()))?;
            let regex = self.env.regex(pattern).map_err(Failure::Schema)?;
            if !regex.is_match(text).unwrap_or(false) {
                return Ok(Some(self.error("pattern", data, args(json!({"pattern": pattern})), Vec::new())));
            }
        }
        Ok(None)
    }

    fn number(&mut self, s: &Keywords, data: &Value) -> Outcome {
        let x = data.as_f64().unwrap_or(0.0);
        if let Some(min) = s.minimum {
            number(min, "minimum")?;
            if s.exclusive_minimum.is_some_and(Node::is_true) {
                if compare(data, min) != Ordering::Greater {
                    return Ok(Some(self.error(
                        "exclusiveMinimum",
                        data,
                        args(json!({"min": min.to_value()})),
                        Vec::new(),
                    )));
                }
            } else if compare(data, min) == Ordering::Less {
                return Ok(Some(self.error("minimum", data, args(json!({"min": min.to_value()})), Vec::new())));
            }
        }
        if let Some(max) = s.maximum {
            number(max, "maximum")?;
            if s.exclusive_maximum.is_some_and(Node::is_true) {
                if compare(data, max) != Ordering::Less {
                    return Ok(Some(self.error(
                        "exclusiveMaximum",
                        data,
                        args(json!({"max": max.to_value()})),
                        Vec::new(),
                    )));
                }
            } else if compare(data, max) == Ordering::Greater {
                return Ok(Some(self.error("maximum", data, args(json!({"max": max.to_value()})), Vec::new())));
            }
        }
        if let Some(min) = s.exclusive_minimum.filter(|v| !v.is_boolean()) {
            number(min, "exclusiveMinimum")?;
            if compare(data, min) != Ordering::Greater {
                return Ok(Some(self.error(
                    "exclusiveMinimum",
                    data,
                    args(json!({"min": min.to_value()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(max) = s.exclusive_maximum.filter(|v| !v.is_boolean()) {
            number(max, "exclusiveMaximum")?;
            if compare(data, max) != Ordering::Less {
                return Ok(Some(self.error(
                    "exclusiveMaximum",
                    data,
                    args(json!({"max": max.to_value()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(divisor) = s.multiple_of {
            let d = number(divisor, "multipleOf")?;
            if d <= 0.0 {
                return Err(Failure::Schema("multipleOf must be greater than 0".into()));
            }
            if !is_multiple_of(x, d) {
                return Ok(Some(self.error(
                    "multipleOf",
                    data,
                    args(json!({"divisor": divisor.to_value()})),
                    Vec::new(),
                )));
            }
        }
        Ok(None)
    }

    fn array(&mut self, s: &Keywords, data: &Value) -> Outcome {
        let items = data.as_array().map(Vec::as_slice).unwrap_or_default();
        let len = items.len() as u64;
        if let Some(min) = s.min_items {
            let min = count(min, "minItems")?;
            if len < min {
                return Ok(Some(self.error(
                    "minItems",
                    data,
                    args(json!({"min": min, "count": len})),
                    Vec::new(),
                )));
            }
        }
        if let Some(max) = s.max_items {
            let max = count(max, "maxItems")?;
            if len > max {
                return Ok(Some(self.error(
                    "maxItems",
                    data,
                    args(json!({"max": max, "count": len})),
                    Vec::new(),
                )));
            }
        }
        if s.unique_items.is_some_and(Node::is_true) {
            for i in 0..items.len() {
                for j in i + 1..items.len() {
                    if json_equals(&items[i], &items[j]) {
                        return Ok(Some(self.error(
                            "uniqueItems",
                            data,
                            args(json!({"duplicate": items[i], "indexes": [i, j]})),
                            Vec::new(),
                        )));
                    }
                }
            }
        }
        if let Some(contains) = s.contains {
            let min = s.min_contains.map(|v| count(v, "minContains")).transpose()?;
            let max = s.max_contains.map(|v| count(v, "maxContains")).transpose()?;
            if let (Some(min), Some(max)) = (min, max) {
                if max < min {
                    return Err(Failure::Schema("maxContains must be greater than minContains".into()));
                }
            }
            let total = items.len() as u64;
            if min.is_some_and(|min| min > total) {
                return Ok(Some(self.error(
                    "minContains",
                    data,
                    args(json!({"min": min, "count": total})),
                    Vec::new(),
                )));
            }
            // Without bounds the first match is enough; with them every item counts
            let enough = if min.is_none() && max.is_none() { 1 } else { u64::MAX };
            let mut matched = 0;
            for (i, item) in items.iter().enumerate() {
                self.path.push(json!(i));
                let ok = self.matches(contains, item);
                self.path.pop();
                if ok? {
                    matched += 1;
                    if matched >= enough {
                        break;
                    }
                }
            }
            match min {
                Some(min) if matched < min => {
                    return Ok(Some(self.error(
                        "minContains",
                        data,
                        args(json!({"min": min, "count": matched})),
                        Vec::new(),
                    )));
                }
                None if matched == 0 => return Ok(Some(self.error("contains", data, Map::new(), Vec::new()))),
                _ => {}
            }
            if let Some(max) = max.filter(|max| matched > *max) {
                return Ok(Some(self.error(
                    "maxContains",
                    data,
                    args(json!({"max": max, "count": matched})),
                    Vec::new(),
                )));
            }
        }
        // `items` as a list is the pre-2020 form of `prefixItems`
        let (prefix_keyword, prefix) = match (s.prefix_items, s.items) {
            (Some(p), _) if p.is_array() => ("prefixItems", Some(p)),
            (None, Some(p)) if p.is_array() => ("items", Some(p)),
            _ => ("prefixItems", None),
        };
        let mut start = 0;
        if let Some(prefix) = prefix {
            start = prefix.len();
            let mut errors = Vec::new();
            for (i, (schema, item)) in prefix.items().zip(items).enumerate() {
                if schema.is_false() {
                    return Ok(Some(self.error(prefix_keyword, data, args(json!({"index": i})), Vec::new())));
                }
                if let Some(e) = self.at(json!(i), schema, item)? {
                    errors.push(e);
                    if errors.len() >= MAX_ERRORS {
                        break;
                    }
                }
            }
            if !errors.is_empty() {
                return Ok(Some(self.error(prefix_keyword, data, Map::new(), errors)));
            }
        }
        if let Some(schema) = s.items.filter(|v| v.is_object() || v.is_boolean()) {
            if start < items.len() {
                if schema.is_false() {
                    return Ok(Some(self.error("items", data, Map::new(), Vec::new())));
                }
                let mut errors = Vec::new();
                for (i, item) in items.iter().enumerate().skip(start) {
                    if let Some(e) = self.at(json!(i), schema, item)? {
                        errors.push(e);
                        if errors.len() >= MAX_ERRORS {
                            break;
                        }
                    }
                }
                if !errors.is_empty() {
                    return Ok(Some(self.error("items", data, Map::new(), errors)));
                }
            }
        }
        Ok(None)
    }

    fn object(&mut self, s: &Keywords, data: &Value) -> Outcome {
        let empty = Map::new();
        let obj = data.as_object().unwrap_or(&empty);
        let props = s.properties.filter(|p| p.is_object());

        if let Some(min) = s.min_properties {
            let min = count(min, "minProperties")?;
            if (obj.len() as u64) < min {
                return Ok(Some(self.error(
                    "minProperties",
                    data,
                    args(json!({"min": min, "count": obj.len()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(max) = s.max_properties {
            let max = count(max, "maxProperties")?;
            if obj.len() as u64 > max {
                return Ok(Some(self.error(
                    "maxProperties",
                    data,
                    args(json!({"max": max, "count": obj.len()})),
                    Vec::new(),
                )));
            }
        }
        if let Some(required) = s.required {
            if !required.is_array() {
                return Err(Failure::Schema("required must be an array of strings".into()));
            }
            let mut missing: Vec<&str> = Vec::new();
            for name in required.items() {
                let name = name
                    .as_str()
                    .ok_or_else(|| Failure::Schema("required must be an array of strings".into()))?;
                // A property with a default is filled in rather than required
                let has_default = props
                    .and_then(|p| p.get(name))
                    .filter(|p| p.is_object())
                    .is_some_and(|p| p.get("default").is_some());
                if !has_default && !obj.contains_key(name) && !missing.contains(&name) {
                    missing.push(name);
                    if missing.len() >= MAX_ERRORS {
                        break;
                    }
                }
            }
            if !missing.is_empty() {
                return Ok(Some(self.error("required", data, args(json!({"missing": missing})), Vec::new())));
            }
        }
        if let Some(dependent) = s.dependent_required.filter(|d| d.is_object()) {
            for (name, needs) in dependent.entries() {
                if !obj.contains_key(name) {
                    continue;
                }
                let missing: Vec<&str> = needs.items().filter_map(Node::as_str).filter(|n| !obj.contains_key(*n)).collect();
                if !missing.is_empty() {
                    return Ok(Some(self.error(
                        "dependentRequired",
                        data,
                        args(json!({"property": name, "missing": missing})),
                        Vec::new(),
                    )));
                }
            }
        }
        if let Some(names) = s.property_names {
            for key in obj.keys() {
                if let Some(e) = self.schema(names, &Value::String(key.clone()))? {
                    return Ok(Some(self.error("propertyNames", data, args(json!({"property": key})), vec![e])));
                }
            }
        }

        let mut checked: Vec<&str> = Vec::new();
        if let Some(props) = props {
            let mut errors = Vec::new();
            let mut failed = Vec::new();
            for (name, schema) in props.entries() {
                let Some(value) = obj.get(name) else { continue };
                checked.push(name);
                if schema.is_false() {
                    return Ok(Some(self.error("properties", data, args(json!({"property": name})), Vec::new())));
                }
                if let Some(e) = self.at(json!(name), schema, value)? {
                    errors.push(e);
                    failed.push(name.to_string());
                    if errors.len() >= MAX_ERRORS {
                        break;
                    }
                }
            }
            if !errors.is_empty() {
                return Ok(Some(self.error("properties", data, args(json!({"properties": failed})), errors)));
            }
        }
        if let Some(patterns) = s.pattern_properties.filter(|p| p.is_object()) {
            for (pattern, schema) in patterns.entries() {
                let regex = self.env.regex(pattern).map_err(Failure::Schema)?;
                let matched: Vec<&String> = obj.keys().filter(|k| regex.is_match(k).unwrap_or(false)).collect();
                for key in &matched {
                    if !checked.contains(&key.as_str()) {
                        checked.push(key);
                    }
                }
                if schema.is_false() {
                    if !matched.is_empty() {
                        return Ok(Some(self.error(
                            "patternProperties",
                            data,
                            args(json!({"pattern": pattern, "forbidden": matched})),
                            Vec::new(),
                        )));
                    }
                    continue;
                }
                let mut errors = Vec::new();
                for key in matched {
                    if let Some(e) = self.at(json!(key), schema, &obj[key.as_str()])? {
                        errors.push(e);
                        if errors.len() >= MAX_ERRORS {
                            break;
                        }
                    }
                }
                if !errors.is_empty() {
                    return Ok(Some(self.error(
                        "patternProperties",
                        data,
                        args(json!({"pattern": pattern})),
                        errors,
                    )));
                }
            }
        }
        if let Some(additional) = s.additional_properties {
            if !additional.is_true() {
                let unchecked: Vec<&String> = obj.keys().filter(|k| !checked.contains(&k.as_str())).collect();
                if !unchecked.is_empty() {
                    if additional.is_false() {
                        return Ok(Some(self.error(
                            "additionalProperties",
                            data,
                            args(json!({"properties": unchecked})),
                            Vec::new(),
                        )));
                    }
                    let mut errors = Vec::new();
                    for key in &unchecked {
                        if let Some(e) = self.at(json!(key), additional, &obj[key.as_str()])? {
                            errors.push(e);
                        }
                    }
                    errors.truncate(MAX_ERRORS);
                    if !errors.is_empty() {
                        return Ok(Some(self.error(
                            "additionalProperties",
                            data,
                            args(json!({"properties": unchecked})),
                            errors,
                        )));
                    }
                }
            }
        }
        Ok(None)
    }

    fn conditionals(&mut self, s: &Keywords, data: &Value) -> Outcome {
        if let Some(condition) = s.if_ {
            let (branch, branch_schema) = if self.matches(condition, data)? {
                ("then", s.then)
            } else {
                ("else", s.else_)
            };
            if let Some(schema) = branch_schema {
                if schema.is_false() {
                    return Ok(Some(self.error(branch, data, args(json!({"branch": branch})), Vec::new())));
                }
                if let Some(e) = self.schema(schema, data)? {
                    return Ok(Some(self.error(branch, data, args(json!({"branch": branch})), vec![e])));
                }
            }
        }
        if let Some(schemas) = s.any_of.filter(|v| v.is_array()) {
            let mut errors = Vec::new();
            let mut ok = false;
            for schema in schemas.items() {
                match self.schema(schema, data)? {
                    Some(e) => errors.push(e),
                    None => {
                        ok = true;
                        break;
                    }
                }
            }
            if !ok {
                return Ok(Some(self.error("anyOf", data, Map::new(), errors)));
            }
        }
        if let Some(schemas) = s.all_of.filter(|v| v.is_array()) {
            for (index, schema) in schemas.items().enumerate() {
                if let Some(e) = self.schema(schema, data)? {
                    return Ok(Some(self.error("allOf", data, args(json!({"index": index})), vec![e])));
                }
            }
        }
        if let Some(schemas) = s.one_of.filter(|v| v.is_array()) {
            let mut errors = Vec::new();
            let mut matched: Option<usize> = None;
            for (index, schema) in schemas.items().enumerate() {
                match self.schema(schema, data)? {
                    Some(e) => errors.push(e),
                    None => {
                        if let Some(first) = matched {
                            return Ok(Some(self.error(
                                "oneOf",
                                data,
                                args(json!({"matched": [first, index]})),
                                Vec::new(),
                            )));
                        }
                        matched = Some(index);
                    }
                }
            }
            if matched.is_none() {
                return Ok(Some(self.error("oneOf", data, args(json!({"matched": []})), errors)));
            }
        }
        if let Some(not) = s.not_ {
            if self.matches(not, data)? {
                return Ok(Some(self.error("not", data, Map::new(), Vec::new())));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct TestEnv {
        regexes: RefCell<HashMap<String, Rc<fancy_regex::Regex>>>,
    }

    impl Env for TestEnv {
        fn resolve_ref(&self, _pointer: &str) -> Option<&Node> {
            None
        }
        fn regex(&self, pattern: &str) -> Result<Rc<fancy_regex::Regex>, String> {
            let mut cache = self.regexes.borrow_mut();
            if let Some(r) = cache.get(pattern) {
                return Ok(r.clone());
            }
            let r = Rc::new(fancy_regex::Regex::new(pattern).map_err(|e| e.to_string())?);
            cache.insert(pattern.into(), r.clone());
            Ok(r)
        }
        fn check_format(&self, ty: &str, format: &str, value: &Value) -> Result<Option<bool>, Abort> {
            Ok(if ty == "string" {
                crate::formats::validate(format, value.as_str().unwrap_or(""))
            } else {
                None
            })
        }
    }

    fn check(schema: Value, data: Value) -> Option<ValidationError> {
        let bytes = crate::tree::archive_value(&schema);
        validate(&TestEnv::default(), crate::tree::node(&bytes), &data).unwrap()
    }

    #[test]
    fn type_errors() {
        let e = check(json!({"type": "integer"}), json!("a")).unwrap();
        assert_eq!(e.keyword, "type");
        assert_eq!(e.args, args(json!({"expected": "integer", "type": "string"})));
        assert!(check(json!({"type": "number"}), json!(1)).is_none());
        assert!(check(json!({"type": "integer"}), json!(1.0)).is_none());
        assert!(check(json!({"type": ["string", "null"]}), json!(null)).is_none());
    }

    #[test]
    fn stops_at_first_keyword_but_collects_properties() {
        let schema = json!({
            "type": "object",
            "required": ["name"],
            "properties": {"foo": {"type": "string"}, "bar": {"type": "integer"}}
        });
        let e = check(schema.clone(), json!({"foo": 1})).unwrap();
        assert_eq!(e.keyword, "required");
        let e = check(schema, json!({"name": "x", "foo": 1, "bar": "y"})).unwrap();
        assert_eq!(e.keyword, "properties");
        assert_eq!(e.sub_errors.len(), 2);
        assert_eq!(e.sub_errors[0].path, vec![json!("foo")]);
    }

    #[test]
    fn additional_properties_and_defaults() {
        let schema =
            json!({"type": "object", "required": ["a", "b"], "properties": {"a": {}, "b": {"default": 1}}, "additionalProperties": false});
        let e = check(schema.clone(), json!({})).unwrap();
        assert_eq!(e.args["missing"], json!(["a"]));
        let e = check(schema, json!({"a": 1, "x": 2})).unwrap();
        assert_eq!(e.keyword, "additionalProperties");
        assert_eq!(e.args["properties"], json!(["x"]));
    }

    #[test]
    fn combinators() {
        assert!(check(json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}), json!(15)).is_none());
        let e = check(json!({"oneOf": [{"type": "integer"}, {"type": "number"}]}), json!(1)).unwrap();
        assert_eq!(e.args["matched"], json!([0, 1]));
        assert!(check(json!({"oneOf": [{"type": "string"}, {"type": "null"}]}), json!(null)).is_none());
        assert_eq!(check(json!({"not": {"type": "string"}}), json!("a")).unwrap().keyword, "not");
    }

    #[test]
    fn numbers_and_strings() {
        assert_eq!(
            check(json!({"minimum": 5, "exclusiveMinimum": true}), json!(5)).unwrap().keyword,
            "exclusiveMinimum"
        );
        assert_eq!(check(json!({"maximum": 5}), json!(6)).unwrap().args["max"], json!(5));
        assert!(check(json!({"multipleOf": 0.1}), json!(0.3)).is_none());
        assert_eq!(check(json!({"pattern": "^[0-9]{3}$"}), json!("1234")).unwrap().keyword, "pattern");
        assert_eq!(check(json!({"minLength": 2}), json!("é")).unwrap().args["length"], json!(1));
        assert_eq!(check(json!({"format": "date"}), json!("2014-02-31")).unwrap().keyword, "format");
        let bytes = crate::tree::archive_value(&json!({"pattern": "("}));
        assert!(validate(&TestEnv::default(), crate::tree::node(&bytes), &json!("a")).is_err());
    }

    #[test]
    fn arrays() {
        let e = check(json!({"items": {"type": "integer"}}), json!([1, "a", 2, "b"])).unwrap();
        assert_eq!(e.keyword, "items");
        assert_eq!(e.sub_errors.len(), 2);
        assert_eq!(e.sub_errors[1].path, vec![json!(3)]);
        assert_eq!(
            check(json!({"uniqueItems": true}), json!([1, 2, 1])).unwrap().args["indexes"],
            json!([0, 2])
        );
    }

    #[test]
    fn contains_counts() {
        let ints = |extra: Value| {
            let mut schema = json!({"contains": {"type": "integer"}});
            schema.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            schema
        };
        assert_eq!(check(ints(json!({})), json!(["a"])).unwrap().keyword, "contains");
        assert!(check(ints(json!({})), json!(["a", 1])).is_none());
        assert_eq!(check(ints(json!({"minContains": 2})), json!([1])).unwrap().keyword, "minContains");
        assert_eq!(
            check(ints(json!({"minContains": 2})), json!([1, "a", "b"])).unwrap().keyword,
            "minContains"
        );
        assert!(check(ints(json!({"minContains": 2})), json!([1, "a", 2])).is_none());
        assert!(check(ints(json!({"minContains": 0})), json!(["a"])).is_none());
        assert!(check(ints(json!({"minContains": 0, "maxContains": 1})), json!(["a"])).is_none());
        assert_eq!(
            check(ints(json!({"maxContains": 1})), json!([1, 2])).unwrap().keyword,
            "maxContains"
        );
        assert_eq!(check(ints(json!({"maxContains": 1})), json!(["a"])).unwrap().keyword, "contains");
    }

    #[test]
    fn integer_bounds_are_exact() {
        let big = |schema: Value, n: u64| check(schema, json!(n)).map(|e| e.keyword);
        assert_eq!(
            big(json!({"maximum": 9007199254740992u64}), 9007199254740993),
            Some("maximum".into())
        );
        assert_eq!(
            big(json!({"minimum": 9007199254740993u64}), 9007199254740992),
            Some("minimum".into())
        );
        assert_eq!(big(json!({"exclusiveMaximum": 9007199254740993u64}), 9007199254740992), None);
        assert_eq!(big(json!({"maximum": 18446744073709551615u64}), 18446744073709551615), None);
        assert_eq!(check(json!({"minimum": -5}), json!(18446744073709551615u64)), None);
        assert_eq!(check(json!({"maximum": 1.5}), json!(2)).unwrap().keyword, "maximum");
    }
}
