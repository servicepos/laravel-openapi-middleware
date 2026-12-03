//! The middleware's validation steps, on top of a loaded document.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::errors::flatten;
use crate::php::{array_get, array_keys, floatval, intval, is_numeric, loosely_null, to_php_string};
use crate::schema::{formats, json_remove, openapi_to_json_schema, set_additional_properties};
use crate::spec::{normalize_path_template, template_names, Document, FormatSet, Parameter};
use crate::validator::{self, Env, Failure};
use crate::{formats as builtin, Abort, ErrorMap, FormatHost};

/// The `(type, format)` pairs a schema uses.
type FormatList = Vec<(String, String)>;

/// Options of the middleware that change how validation works.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub additional_parameters: bool,
    pub set_default_parameters: bool,
    pub strict_empty_array: bool,
    pub strip_response: bool,
    pub strip_response_headers: bool,
}

/// A document with the caches validation uses.
///
/// [`Spec::fork`] makes a spec that shares the document and caches but has its own formats, so
/// one loaded document can serve validators with different custom formats.
pub struct Spec {
    doc: Rc<Document>,
    /// Formats the host validates, by type and name.
    host_formats: RefCell<FormatSet>,
    regexes: Rc<RefCell<HashMap<String, Rc<fancy_regex::Regex>>>>,
    /// Schemas converted to JSON Schema, by where they are in the document.
    converted: Rc<RefCell<HashMap<String, Rc<Value>>>>,
    /// The `(type, format)` pairs each cached schema uses, by the same key.
    format_lists: Rc<RefCell<HashMap<String, Rc<FormatList>>>>,
    route_index: Rc<OnceCell<HashMap<String, HashMap<String, String>>>>,
}

/// The data a parameter is read from.
pub struct RequestValues<'a> {
    /// Path parameter values, by their name in the spec.
    pub path: &'a Map<String, Value>,
    /// The query string, as PHP parsed it.
    pub query: &'a Value,
    /// Header values by lowercase name.
    pub headers: &'a Map<String, Value>,
}

pub struct ParameterResult {
    pub errors: Vec<ErrorMap>,
    /// The query after deserializing styles and setting defaults, when it changed.
    pub query: Option<Value>,
}

/// A request body, as the middleware read it from the request.
pub struct RequestBody<'a> {
    pub media_type: Option<&'a str>,
    /// Whether the request has a body at all.
    pub present: bool,
    /// The body as JSON, for JSON media types.
    pub json: Option<&'a str>,
    /// Form fields, for form media types.
    pub form: &'a Value,
    /// Client media types of uploaded files, by field name.
    pub files: &'a Map<String, Value>,
}

pub struct ResponseBodyResult {
    pub errors: Vec<ErrorMap>,
    /// The body with additional properties removed, when stripping is on.
    pub body: Option<Value>,
}

pub struct ResponseHeaderResult {
    pub errors: Vec<ErrorMap>,
    /// Headers the spec doesn't define, to remove when stripping is on.
    pub remove: Vec<String>,
}

struct Property {
    name: String,
    location: String,
    required: bool,
    schema: Value,
    value: Option<Value>,
}

impl Property {
    /// `new Property()`: values arrive as strings, so cast them to the schema's scalar type.
    fn new(name: &str, location: &str, required: bool, schema: Value, value: Option<Value>) -> Self {
        let value = value.filter(|v| !v.is_null()).map(|v| {
            if loosely_null(&v) {
                return v;
            }
            match schema.get("type").and_then(Value::as_str) {
                Some("integer") if is_numeric(&v) => intval(&v),
                Some("number") if is_numeric(&v) => floatval(&v),
                Some("string") if !v.is_string() => Value::String(to_php_string(&v)),
                _ => v,
            }
        });
        Self {
            name: name.to_string(),
            location: location.to_string(),
            required,
            schema,
            value,
        }
    }
}

struct Ctx<'a> {
    spec: &'a Spec,
    host: &'a dyn FormatHost,
}

impl Env for Ctx<'_> {
    fn resolve_ref(&self, pointer: &str) -> Option<Rc<Value>> {
        let key = format!("ref:{pointer}");
        if let Some(found) = self.spec.converted.borrow().get(&key) {
            return Some(found.clone());
        }
        let converted = Rc::new(openapi_to_json_schema(self.spec.doc.pointer(pointer)?));
        self.spec.converted.borrow_mut().insert(key, converted.clone());
        Some(converted)
    }

    fn regex(&self, pattern: &str) -> Result<Rc<fancy_regex::Regex>, String> {
        if let Some(found) = self.spec.regexes.borrow().get(pattern) {
            return Ok(found.clone());
        }
        let regex = Rc::new(fancy_regex::Regex::new(pattern).map_err(|e| format!("Invalid pattern {pattern}: {e}"))?);
        self.spec.regexes.borrow_mut().insert(pattern.to_string(), regex.clone());
        Ok(regex)
    }

    fn check_format(&self, ty: &str, format: &str, value: &Value) -> Result<Option<bool>, Abort> {
        let types: &[&str] = if ty == "integer" { &["integer", "number"] } else { &[ty] };
        for t in types {
            if self.spec.host_formats.borrow().contains(t, format) {
                return self.host.validate(t, format, value).map(Some);
            }
            if builtin::is_builtin(t, format) {
                return Ok(builtin::validate(format, value.as_str().unwrap_or_default()));
            }
        }
        Ok(None)
    }
}

impl Spec {
    pub fn new(doc: Document) -> Self {
        Self {
            doc: Rc::new(doc),
            host_formats: RefCell::default(),
            regexes: Rc::default(),
            converted: Rc::default(),
            format_lists: Rc::default(),
            route_index: Rc::default(),
        }
    }

    /// A spec sharing this one's document and caches, without registered formats.
    pub fn fork(&self) -> Self {
        Self {
            doc: self.doc.clone(),
            host_formats: RefCell::default(),
            regexes: self.regexes.clone(),
            converted: self.converted.clone(),
            format_lists: self.format_lists.clone(),
            route_index: self.route_index.clone(),
        }
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    /// Registers a format the host validates.
    pub fn register_format(&self, ty: &str, format: &str) {
        self.host_formats.borrow_mut().insert(ty, format);
    }

    /// `checkFormat()`: makes sure a validator exists for a format the schema uses, asking the
    /// host for formats that are neither built in nor registered.
    fn ensure_format(&self, host: &dyn FormatHost, ty: &str, format: &str) -> Result<(), Abort> {
        if builtin::is_builtin(ty, format) || self.host_formats.borrow().contains(ty, format) {
            return Ok(());
        }
        if host.resolve(ty, format)? {
            self.register_format(ty, format);
        }
        Ok(())
    }

    fn converted(&self, key: &str, schema: &Value, strip: bool) -> Rc<Value> {
        let key = format!("{key}|{strip}");
        if let Some(found) = self.converted.borrow().get(&key) {
            return found.clone();
        }
        let source = if strip {
            set_additional_properties(schema, false)
        } else {
            schema.clone()
        };
        let converted = Rc::new(openapi_to_json_schema(&source));
        self.converted.borrow_mut().insert(key, converted.clone());
        converted
    }

    /// The spec path for a Laravel route URI (without prefix), and its placeholder names.
    pub fn find_route_path(&self, route_uri: &str, method: &str) -> Option<(String, Vec<String>)> {
        let index = self.route_index.get_or_init(|| self.doc.route_index());
        let path = index.get(method)?.get(&normalize_path_template(route_uri))?;
        Some((path.clone(), template_names(path)))
    }

    pub fn find_path(&self, uri: &str, method: &str) -> Option<(String, IndexMap<String, Value>)> {
        self.doc.find_path(uri, method)
    }

    /// `validateProperties()`.
    fn validate_properties(&self, host: &dyn FormatHost, properties: &[Property], strict: bool) -> Result<Vec<ErrorMap>, Abort> {
        for p in properties {
            let ty = match p.schema.get("type") {
                Some(Value::String(t)) => Some(t.as_str()),
                Some(Value::Array(list)) => list.first().and_then(Value::as_str),
                _ => None,
            };
            if let (Some(ty), Some(format)) = (ty, p.schema.get("format").and_then(Value::as_str)) {
                self.ensure_format(host, ty, format)?;
            }
        }

        let ctx = Ctx { spec: self, host };
        let mut errors = Vec::new();
        for p in properties {
            let Some(value) = &p.value else {
                if p.required {
                    let mut err = Map::new();
                    err.insert("name".into(), json!(p.name));
                    err.insert("code".into(), json!("error_required"));
                    err.insert("in".into(), json!(p.location));
                    errors.push(err);
                }
                continue;
            };
            let error = match validator::validate(&ctx, &p.schema, value) {
                Ok(error) => error,
                Err(Failure::Abort) => return Err(Abort),
                // The old implementation ignored schemas the validator couldn't parse
                Err(Failure::Schema(_)) => None,
            };
            let Some(error) = error else { continue };
            for parsed in flatten(&error, Some(&p.name), Some(&p.location), p.schema.get("enum"), strict) {
                if !discard_query_type_error(&parsed) {
                    errors.push(parsed);
                }
            }
        }
        Ok(errors)
    }

    /// `validateObject()`: validates JSON against an OpenAPI schema.
    fn validate_json(
        &self,
        host: &dyn FormatHost,
        key: &str,
        schema: &Value,
        json: &Value,
        strip: bool,
        strict: bool,
    ) -> Result<Vec<ErrorMap>, Abort> {
        let list = self.format_lists.borrow().get(key).cloned();
        let list = list.unwrap_or_else(|| {
            let list = Rc::new(formats(schema));
            self.format_lists.borrow_mut().insert(key.to_string(), list.clone());
            list
        });
        for (ty, format) in list.iter() {
            self.ensure_format(host, ty, format)?;
        }
        let converted = self.converted(key, schema, strip);
        let ctx = Ctx { spec: self, host };
        match validator::validate(&ctx, &converted, json) {
            Ok(None) => Ok(Vec::new()),
            Ok(Some(error)) => Ok(flatten(&error, None, Some("body"), None, strict)),
            Err(Failure::Abort) => Err(Abort),
            Err(Failure::Schema(message)) => {
                let mut err = Map::new();
                err.insert("name".into(), json!("server"));
                err.insert("code".into(), json!("error_server"));
                err.insert("message".into(), json!(message));
                Ok(vec![err])
            }
        }
    }

    /// `validateRequest()` up to the body: style deserialization, additional and default
    /// parameters, and parameter values.
    pub fn validate_parameters(
        &self,
        host: &dyn FormatHost,
        path: &str,
        method: &str,
        values: RequestValues<'_>,
        options: Options,
    ) -> Result<ParameterResult, Abort> {
        let parameters = self.doc.parameters(path, method);
        let mut query = values.query.clone();
        let mut changed = false;

        // deserialize(): split delimited query values of array and object parameters
        for p in &parameters {
            if p.location != "query" || !matches!(p.schema.get("type").and_then(Value::as_str), Some("array" | "object")) {
                continue;
            }
            if let Some(Value::String(raw)) = array_get(&query, &p.name) {
                let styled = style_value(p, raw);
                if &styled != array_get(&query, &p.name).unwrap_or(&Value::Null) {
                    set_query(&mut query, &p.name, styled);
                    changed = true;
                }
            }
        }

        let mut errors = Vec::new();
        if !options.additional_parameters {
            errors.extend(additional_parameters(&parameters, values.path, &query));
        }
        if options.set_default_parameters {
            for p in &parameters {
                if p.location != "query" || array_get(&query, &p.name).is_some_and(|v| !v.is_null()) {
                    continue;
                }
                if let Some(default) = p.schema.get("default").filter(|d| !d.is_null()) {
                    set_query(&mut query, &p.name, default.clone());
                    changed = true;
                }
            }
        }

        let properties: Vec<Property> = parameters
            .iter()
            .map(|p| {
                let value = match p.location.as_str() {
                    "header" => values.headers.get(&p.name.to_lowercase()).and_then(first_header_value),
                    "path" => values.path.get(&p.name).cloned(),
                    "query" => array_get(&query, &p.name).cloned(),
                    _ => None,
                };
                Property::new(&p.name, &p.location, p.required, p.schema.clone(), value)
            })
            .collect();
        errors.extend(self.validate_properties(host, &properties, options.strict_empty_array)?);

        Ok(ParameterResult {
            errors,
            query: changed.then_some(query),
        })
    }

    /// The request body part of `validateRequest()`.
    pub fn validate_request_body(
        &self,
        host: &dyn FormatHost,
        path: &str,
        method: &str,
        body: RequestBody<'_>,
        options: Options,
    ) -> Result<Vec<ErrorMap>, Abort> {
        let Some(request_body) = self.doc.request_body(path, method) else {
            return Ok(Vec::new());
        };
        let Some(content) = request_body.get("content").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        // RequestBody::getContent(): the request's media type, or else the first one
        let (media_key, media) = match body.media_type.and_then(|m| content.get_key_value(m)) {
            Some(found) => found,
            None => match content.iter().next() {
                Some(first) => first,
                None => return Ok(Vec::new()),
            },
        };
        if media.is_null() {
            return Ok(Vec::new());
        }
        let required = request_body.get("required").and_then(Value::as_bool).unwrap_or(false);
        let schema = media.get("schema").cloned().unwrap_or(Value::Null);
        let media_type = body.media_type.unwrap_or_default();

        if !body.present && required {
            let mut err = Map::new();
            err.insert("name".into(), json!("requestBody"));
            err.insert("code".into(), json!("error_required"));
            return Ok(vec![err]);
        }
        if body.present && is_json_media_type(media_type) {
            let data = body.json.and_then(|j| serde_json::from_str(j).ok()).unwrap_or(Value::Null);
            let key = format!("request:{path}:{method}:{media_key}");
            return self.validate_json(host, &key, &schema, &data, false, options.strict_empty_array);
        }
        if media_type == "multipart/form-data" || media_type == "application/x-www-form-urlencoded" {
            let key = format!("form:{path}:{method}:{media_key}");
            return self.validate_form_data(host, &key, &schema, media.get("encoding"), &body, options);
        }
        Ok(Vec::new())
    }

    fn validate_form_data(
        &self,
        host: &dyn FormatHost,
        key: &str,
        schema: &Value,
        encoding: Option<&Value>,
        body: &RequestBody<'_>,
        options: Options,
    ) -> Result<Vec<ErrorMap>, Abort> {
        let schema = self.converted(key, schema, false);
        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut errors = Vec::new();
        let mut properties = Vec::new();
        for (name, property) in schema.get("properties").and_then(Value::as_object).into_iter().flatten() {
            let is_file = matches!(property.get("format").and_then(Value::as_str), Some("binary" | "base64"));
            if is_file {
                let mime = body.files.get(name);
                match mime {
                    None if required.contains(&name.as_str()) => {
                        let mut err = Map::new();
                        err.insert("name".into(), json!(name));
                        err.insert("code".into(), json!("error_required"));
                        errors.push(err);
                    }
                    Some(mime) => {
                        let content_type = encoding
                            .and_then(|e| e.get(name))
                            .and_then(|e| e.get("contentType"))
                            .and_then(Value::as_str);
                        if let Some(content_type) = content_type {
                            let types: Vec<&str> = split_media_types(content_type);
                            let used = to_php_string(mime);
                            if !types.contains(&used.as_str()) {
                                let mut err = Map::new();
                                err.insert("name".into(), json!(name));
                                err.insert("code".into(), json!("error_content_type"));
                                err.insert("expected".into(), if types.len() == 1 { json!(types[0]) } else { json!(types) });
                                err.insert("type".into(), json!(used));
                                errors.push(err);
                            }
                        }
                    }
                    None => {}
                }
            } else {
                properties.push(Property::new(
                    name,
                    "form-data",
                    required.contains(&name.as_str()),
                    property.clone(),
                    array_get(body.form, name).cloned(),
                ));
            }
        }
        if !properties.is_empty() {
            errors.extend(self.validate_properties(host, &properties, options.strict_empty_array)?);
        }
        Ok(errors)
    }

    /// `validateResponseBody()`.
    #[allow(clippy::too_many_arguments)]
    pub fn validate_response_body(
        &self,
        host: &dyn FormatHost,
        path: &str,
        method: &str,
        status: &str,
        media_type: Option<&str>,
        content: &str,
        options: Options,
    ) -> Result<ResponseBodyResult, Abort> {
        let none = ResponseBodyResult {
            errors: Vec::new(),
            body: None,
        };
        let Some((_, response)) = self.doc.response(path, method, Some(status)) else {
            return Ok(none);
        };
        let content_map = response.get("content").and_then(Value::as_object);
        let mut media_type = media_type.map(str::to_string);
        let mut schema = media_type
            .as_deref()
            .and_then(|m| content_map?.get(m))
            .and_then(|c| c.get("schema"))
            .filter(|s| !s.is_null());
        if schema.is_none() {
            let default = content_map.and_then(|c| c.iter().next());
            media_type = default.map(|(k, _)| k.clone());
            schema = default.and_then(|(_, c)| c.get("schema")).filter(|s| !s.is_null());
        }
        if media_type.as_deref() != Some("application/json") {
            return Ok(none);
        }
        let media_type = media_type.unwrap_or_default();
        let data: Value = serde_json::from_str(content).unwrap_or(Value::Null);
        let has_schema = schema.is_some_and(|s| !loosely_null(s));
        if data.is_null() && has_schema {
            let mut err = Map::new();
            err.insert("name".into(), json!("responseBody"));
            err.insert("code".into(), json!("error_required"));
            return Ok(ResponseBodyResult {
                errors: vec![err],
                body: None,
            });
        }
        let schema = schema.unwrap_or(&Value::Null);
        let key = format!("response:{path}:{method}:{status}:{media_type}");
        let errors = self.validate_json(host, &key, schema, &data, options.strip_response, options.strict_empty_array)?;
        if !options.strip_response {
            return Ok(ResponseBodyResult { errors, body: None });
        }

        let mut data = data;
        let mut kept = Vec::new();
        for error in errors {
            let code = error.get("code").and_then(Value::as_str).unwrap_or_default();
            let name = error.get("name").and_then(Value::as_str);
            let props = error.get("properties").and_then(Value::as_array);
            if code == "error_additional" || code == "error_additionalProperties" {
                match (name, props) {
                    (Some(name), Some(props)) => {
                        for prop in props {
                            let mut full = split_name(name);
                            full.push(to_php_string(prop));
                            json_remove(&mut data, &full);
                        }
                    }
                    (Some(name), None) => json_remove(&mut data, &split_name(name)),
                    (None, Some(props)) => {
                        for prop in props {
                            json_remove(&mut data, &[to_php_string(prop)]);
                        }
                    }
                    (None, None) => {}
                }
            } else if code == "error_type" && error.get("type") == Some(&json!("null")) && error.get("value") == Some(&Value::Null) {
                json_remove(&mut data, &split_name(name.unwrap_or_default()));
            } else {
                kept.push(error);
            }
        }
        Ok(ResponseBodyResult {
            errors: kept,
            body: Some(data),
        })
    }

    /// `validateResponseHeaders()`. `headers` maps lowercase names to lists of values.
    pub fn validate_response_headers(
        &self,
        host: &dyn FormatHost,
        path: &str,
        method: &str,
        status: &str,
        headers: &Map<String, Value>,
        options: Options,
    ) -> Result<ResponseHeaderResult, Abort> {
        let Some((_, response)) = self.doc.response(path, method, Some(status)) else {
            return Ok(ResponseHeaderResult {
                errors: Vec::new(),
                remove: Vec::new(),
            });
        };
        // Response::getHeaders(): a header named Content-Type is ignored
        let specified: Vec<(&String, &Value)> = response
            .get("headers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.to_lowercase() != "content-type")
            .collect();
        let specified_lower: Vec<String> = specified.iter().map(|(name, _)| name.to_lowercase()).collect();

        let mut remove = Vec::new();
        if options.strip_response_headers {
            for name in headers.keys() {
                let lower = name.to_lowercase();
                if lower != "content-type" && !specified_lower.contains(&lower) {
                    remove.push(name.clone());
                }
            }
        }
        if specified.is_empty() {
            return Ok(ResponseHeaderResult {
                errors: Vec::new(),
                remove,
            });
        }

        let normalized: HashMap<String, &Value> = headers
            .iter()
            .filter(|(name, _)| name.to_lowercase() != "content-type")
            .map(|(name, v)| (name.to_lowercase(), v))
            .collect();
        let properties: Vec<Property> = specified
            .iter()
            .zip(&specified_lower)
            .map(|((name, header), lower)| {
                let required = header.get("required").and_then(Value::as_bool).unwrap_or(false);
                let schema = header.get("schema").cloned().unwrap_or(Value::Null);
                let value = normalized.get(lower).and_then(|v| first_header_value(v));
                Property::new(name, "header", required, schema, value)
            })
            .collect();
        let errors = self.validate_properties(host, &properties, options.strict_empty_array)?;
        Ok(ResponseHeaderResult { errors, remove })
    }

    /// The example response for `exampleResponse`: status code, media type and example.
    pub fn example_response(&self, path: &str, method: &str, media_type: Option<&str>) -> Option<(Value, String, Value)> {
        let (status, response) = self.doc.response(path, method, None)?;
        let content = response.get("content").and_then(Value::as_object)?;
        let (media_type, media) = match media_type.and_then(|m| content.get_key_value(m)) {
            Some(found) => found,
            None => content.iter().next()?,
        };
        let example = media
            .get("example")
            .filter(|e| !e.is_null())
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let status = status.parse::<i64>().map_or(json!(200), Value::from);
        Some((status, media_type.clone(), example))
    }
}

/// Query values are always strings, so type errors for strings that read as the expected
/// integer or boolean are dropped.
fn discard_query_type_error(err: &ErrorMap) -> bool {
    if err.get("in") != Some(&json!("query")) || err.get("code") != Some(&json!("error_type")) || err.get("type") != Some(&json!("string"))
    {
        return false;
    }
    let value = err.get("value").and_then(Value::as_str).unwrap_or_default();
    match err.get("expected").and_then(Value::as_str) {
        Some("integer") => value.len() == 1 && value.as_bytes()[0].is_ascii_digit(),
        Some("boolean") => matches!(value.to_lowercase().as_str(), "0" | "1" | "true" | "false"),
        _ => false,
    }
}

fn style_value(p: &Parameter, raw: &str) -> Value {
    let split = |sep: char| Value::Array(raw.split(sep).map(|s| Value::String(s.to_string())).collect());
    match p.style.as_str() {
        "form" if !p.explode => split(','),
        "spaceDelimited" => split(' '),
        "pipeDelimited" => split('|'),
        _ => Value::String(raw.to_string()),
    }
}

fn set_query(query: &mut Value, name: &str, value: Value) {
    match query {
        Value::Object(map) => {
            map.insert(name.to_string(), value);
        }
        Value::Array(list) => match name.parse::<usize>() {
            Ok(i) if i < list.len() => list[i] = value,
            Ok(i) if i == list.len() => list.push(value),
            _ => {
                let mut map: Map<String, Value> = list.drain(..).enumerate().map(|(i, v)| (i.to_string(), v)).collect();
                map.insert(name.to_string(), value);
                *query = Value::Object(map);
            }
        },
        _ => {
            let mut map = Map::new();
            map.insert(name.to_string(), value);
            *query = Value::Object(map);
        }
    }
}

fn additional_parameters(parameters: &[Parameter], path: &Map<String, Value>, query: &Value) -> Vec<ErrorMap> {
    let defined = |location: &str, name: &str| parameters.iter().any(|p| p.location == location && p.name == name);
    let mut errors = Vec::new();
    let path_names: Vec<String> = path.keys().cloned().collect();
    for (location, names) in [("path", path_names), ("query", array_keys(query))] {
        for name in names {
            if !defined(location, &name) {
                let mut err = Map::new();
                err.insert("name".into(), json!(name));
                err.insert("code".into(), json!("error_additional"));
                err.insert("in".into(), json!(location));
                errors.push(err);
            }
        }
    }
    errors
}

fn first_header_value(v: &Value) -> Option<Value> {
    match v {
        Value::Array(list) => list.first().cloned(),
        Value::Null => None,
        other => Some(other.clone()),
    }
}

fn split_name(name: &str) -> Vec<String> {
    name.split('.').map(str::to_string).collect()
}

/// Encoding::$contentTypes: the content type split on `,` and `;`.
fn split_media_types(content_type: &str) -> Vec<&str> {
    content_type.split([',', ';']).map(str::trim).collect()
}

/// JSON, and JSON-based types such as JSON:API's `application/vnd.api+json`.
pub fn is_json_media_type(media_type: &str) -> bool {
    media_type == "application/json" || media_type.contains("+json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoFormats;

    fn spec() -> Spec {
        let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/testapi.json")).unwrap();
        Spec::new(Document::from_value(serde_json::from_str(&raw).unwrap()))
    }

    fn params(spec: &Spec, path: &str, query: Value) -> ParameterResult {
        let empty = Map::new();
        let values = RequestValues {
            path: &empty,
            query: &query,
            headers: &empty,
        };
        spec.validate_parameters(&NoFormats, path, "get", values, Options::default())
            .unwrap()
    }

    #[test]
    fn required_and_enum_parameters() {
        let s = spec();
        let r = params(&s, "/parameters", json!({}));
        assert_eq!(r.errors[0]["name"], json!("foo"));
        assert_eq!(r.errors[0]["code"], json!("error_required"));

        let r = params(&s, "/parameters", json!({"foo": "ccc"}));
        assert_eq!(r.errors[0]["code"], json!("error_enum"));
        assert_eq!(r.errors[0]["expected"], json!(["aaa", "bbb"]));

        assert!(params(&s, "/parameters", json!({"foo": "aaa", "boolean": "TrUe"}))
            .errors
            .is_empty());
        let r = params(&s, "/parameters", json!({"foo": "aaa", "boolean": "3"}));
        assert_eq!(r.errors[0]["value"], json!("3"));
    }

    #[test]
    fn styles_and_deep_objects() {
        let s = spec();
        let r = params(&s, "/parameters", json!({"foo": "aaa", "list": "item1,item3"}));
        assert_eq!(r.errors[0]["value"], json!("item3"));
        assert_eq!(r.query.unwrap()["list"], json!(["item1", "item3"]));
        let r = params(&s, "/parameters", json!({"foo": "aaa", "filter": {"ids": ["1", "aaa", "2"]}}));
        assert_eq!(r.errors[0]["name"], json!("filter.ids.1"));
        assert_eq!(r.errors[0]["used"], json!("string"));
    }

    #[test]
    fn request_body_errors_in_order() {
        let s = spec();
        let json = r#"{"foo":123,"bar":"test","person":{"email":"aaaaa.com","extra":"hmm"},"custom":"NOT"}"#;
        let empty = Map::new();
        let body = RequestBody {
            media_type: Some("application/json"),
            present: true,
            json: Some(json),
            form: &Value::Null,
            files: &empty,
        };
        let errors = s
            .validate_request_body(&NoFormats, "/request/body", "post", body, Options::default())
            .unwrap();
        let codes: Vec<&str> = errors.iter().map(|e| e["code"].as_str().unwrap()).collect();
        assert_eq!(&codes[..3], ["error_type", "error_type", "error_required"]);
    }

    #[test]
    fn all_of_required_order() {
        let s = spec();
        let json = r#"{"data":{"id":"a","first_name":"Jane","last_name":"Doe","phone":"3333-11111111","nationality":"IE"}}"#;
        let empty = Map::new();
        let body = RequestBody {
            media_type: Some("application/json"),
            present: true,
            json: Some(json),
            form: &Value::Null,
            files: &empty,
        };
        let errors = s
            .validate_request_body(&NoFormats, "/all/of", "put", body, Options::default())
            .unwrap();
        assert_eq!(errors[0]["name"], json!("data.e_mail"));
        assert_eq!(errors[0]["code"], json!("error_required"));
    }
}
