//! PHP bindings for the OpenAPI validation core.
//!
//! Registers `C1st\OpenApiValidation\Spec`, which `C1st\Middleware\OpenApiValidation` uses for
//! everything that isn't Laravel glue, and the schema helper functions behind
//! `C1st\Middleware\OpenApiValidation\Helpers`.
#![cfg_attr(windows, feature(abi_vectorcall))]

use ext_php_rs::convert::IntoZval;
use ext_php_rs::exception::PhpException;
use ext_php_rs::prelude::*;
use ext_php_rs::types::{ArrayKey, ZendHashTable, ZendObject, Zval};
use ext_php_rs::zend::ExecutorGlobals;
use openapi_validation_core::ops::{self, Options, RequestBody, RequestValues};
use openapi_validation_core::spec::Document;
use openapi_validation_core::{schema, Abort, ErrorMap, FormatHost};
use serde_json::{Map, Number, Value};

// --- Conversions between zvals and JSON values ---

/// Converts a PHP value as `json_decode(json_encode($value))` would: lists become arrays, other
/// arrays and objects become objects.
fn to_json(zval: &Zval) -> Value {
    let zval = zval.dereference();
    if zval.is_null() {
        Value::Null
    } else if let Some(b) = zval.bool() {
        Value::Bool(b)
    } else if let Some(i) = zval.long() {
        Value::from(i)
    } else if let Some(f) = zval.double() {
        Number::from_f64(f).map_or(Value::Null, Value::Number)
    } else if let Some(s) = zval.zend_str() {
        Value::String(String::from_utf8_lossy(s.as_bytes()).into_owned())
    } else if let Some(ht) = zval.array() {
        hashtable_to_json(ht)
    } else if let Some(obj) = zval.object() {
        match obj.get_properties() {
            Ok(props) => match hashtable_to_json(props) {
                Value::Array(list) if list.is_empty() => Value::Object(Map::new()),
                Value::Array(list) => Value::Object(list.into_iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect()),
                other => other,
            },
            Err(_) => Value::Object(Map::new()),
        }
    } else {
        Value::Null
    }
}

fn key_to_string(key: &ArrayKey<'_>) -> String {
    match key {
        ArrayKey::Long(i) => i.to_string(),
        ArrayKey::String(s) => s.clone(),
        ArrayKey::Str(s) => (*s).to_string(),
        ArrayKey::ZendString(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
    }
}

fn hashtable_to_json(ht: &ZendHashTable) -> Value {
    if ht.has_sequential_keys() {
        Value::Array(ht.values().map(to_json).collect())
    } else {
        Value::Object(ht.iter().map(|(k, v)| (key_to_string(&k), to_json(v))).collect())
    }
}

fn hashtable_to_map(ht: &ZendHashTable) -> Map<String, Value> {
    ht.iter().map(|(k, v)| (key_to_string(&k), to_json(v))).collect()
}

/// Converts a JSON value as `json_decode($json, true)` would: objects become arrays.
fn to_zval(value: &Value) -> Zval {
    convert(value, false)
}

/// Converts a JSON value as `json_decode($json)` would: objects become `stdClass`, as format
/// validators received them from opis/json-schema.
fn to_decoded_zval(value: &Value) -> Zval {
    convert(value, true)
}

fn convert(value: &Value, objects: bool) -> Zval {
    let mut zval = Zval::new();
    match value {
        Value::Null => zval.set_null(),
        Value::Bool(b) => zval.set_bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => zval.set_long(i),
            None => zval.set_double(n.as_f64().unwrap_or(0.0)),
        },
        Value::String(s) => {
            let _ = zval.set_string(s, false);
        }
        Value::Array(list) => {
            let mut ht = ZendHashTable::with_capacity(u32::try_from(list.len()).unwrap_or(u32::MAX));
            for item in list {
                let _ = ht.push(convert(item, objects));
            }
            zval.set_hashtable(ht);
        }
        Value::Object(map) if objects => {
            let mut object = ZendObject::new_stdclass();
            for (key, value) in map {
                let _ = object.set_property(key, convert(value, true));
            }
            let _ = object.set_zval(&mut zval, false);
        }
        Value::Object(map) => zval.set_hashtable(map_to_hashtable(map)),
    }
    zval
}

fn map_to_hashtable(map: &Map<String, Value>) -> ext_php_rs::boxed::ZBox<ZendHashTable> {
    let mut ht = ZendHashTable::with_capacity(u32::try_from(map.len()).unwrap_or(u32::MAX));
    for (key, value) in map {
        // Numeric string keys become integer keys, as in PHP
        let _ = ht.insert(ArrayKey::from(key.clone()), to_zval(value));
    }
    ht
}

fn errors_to_zval(errors: &[ErrorMap]) -> Zval {
    to_zval(&Value::Array(errors.iter().cloned().map(Value::Object).collect()))
}

fn result_array(entries: Vec<(&str, Zval)>) -> Zval {
    let mut ht = ZendHashTable::new();
    for (key, value) in entries {
        let _ = ht.insert(key, value);
    }
    let mut zval = Zval::new();
    zval.set_hashtable(ht);
    zval
}

fn options(ht: &ZendHashTable) -> Options {
    let flag = |name: &str| ht.get(name).is_some_and(|v| v.dereference().coerce_to_bool());
    Options {
        additional_parameters: flag("additionalParameters"),
        set_default_parameters: flag("setDefaultParameters"),
        strict_empty_array: flag("strictEmptyArrayValidation"),
        strip_response: flag("stripResponse"),
        strip_response_headers: flag("stripResponseHeaders"),
    }
}

/// The exception for a validation the PHP side aborted: the exception it threw is pending and
/// propagates instead of this one.
fn aborted(_: Abort) -> PhpException {
    PhpException::from("Validation was aborted".to_string())
}

// --- Formats implemented in PHP ---

/// A PHP object with `resolve(string $type, string $format): bool` and
/// `validate(string $type, string $format, mixed $value): bool`.
struct PhpFormats<'a>(&'a ZendObject);

impl PhpFormats<'_> {
    fn call(&self, method: &str, args: Vec<&dyn ext_php_rs::convert::IntoZvalDyn>) -> Result<bool, Abort> {
        let result = self.0.try_call_method(method, args);
        if ExecutorGlobals::has_exception() {
            return Err(Abort);
        }
        result.map(|z| z.coerce_to_bool()).map_err(|_| Abort)
    }
}

impl FormatHost for PhpFormats<'_> {
    fn resolve(&self, ty: &str, format: &str) -> Result<bool, Abort> {
        self.call("resolve", vec![&ty, &format])
    }

    fn validate(&self, ty: &str, format: &str, value: &Value) -> Result<bool, Abort> {
        let value = to_decoded_zval(value);
        self.call("validate", vec![&ty, &format, &value])
    }
}

// --- The Spec class ---

/// A loaded OpenAPI document and the validation of requests and responses against it.
#[php_class]
#[php(name = "C1st\\OpenApiValidation\\Spec")]
pub struct Spec {
    inner: ops::Spec,
}

type FileStamp = Option<(Option<std::time::SystemTime>, u64)>;

thread_local! {
    /// Specs loaded from files, by path, with the file's modification time and size.
    static SPECS: std::cell::RefCell<std::collections::HashMap<String, (FileStamp, ops::Spec)>> = std::cell::RefCell::default();
}

#[php_impl]
impl Spec {
    /// Loads a `.json`, `.yaml` or `.yml` file.
    ///
    /// The file is compiled once into a cache file that every PHP process on the machine maps
    /// into memory and shares (see `Document::from_file`). A process keeps its loaded spec across
    /// requests until the file's modification time or size changes. Each call returns a fork of
    /// the cached spec, so formats registered on one never reach another.
    pub fn from_file(path: String) -> PhpResult<Self> {
        let stamp = std::fs::metadata(&path).ok().map(|m| (m.modified().ok(), m.len()));
        if let Some(spec) = SPECS.with_borrow(|specs| {
            specs
                .get(&path)
                .filter(|(s, _)| stamp.is_some() && *s == stamp)
                .map(|(_, spec)| spec.fork())
        }) {
            return Ok(Self { inner: spec });
        }
        let spec = ops::Spec::new(Document::from_file(&path).map_err(PhpException::from)?);
        let inner = spec.fork();
        SPECS.with_borrow_mut(|specs| specs.insert(path, (stamp, spec)));
        Ok(Self { inner })
    }

    /// Loads a document given as an array.
    pub fn from_array(spec: &ZendHashTable) -> Self {
        Self {
            inner: ops::Spec::new(Document::from_value(hashtable_to_json(spec))),
        }
    }

    /// A spec sharing this one's document and caches, without registered formats.
    pub fn fork(&self) -> Self {
        Self { inner: self.inner.fork() }
    }

    /// Registers a format that the format host given to the validate methods validates.
    pub fn register_format(&self, r#type: String, format: String) {
        self.inner.register_format(&r#type, &format);
    }

    /// The spec path matching a request URI: `['path' => ..., 'parameters' => [...]]`, or null.
    pub fn find_path(&self, uri: String, method: String) -> Zval {
        match self.inner.find_path(&uri, &method) {
            Some((path, params)) => {
                let params: Map<String, Value> = params.into_iter().collect();
                result_array(vec![
                    ("path", to_zval(&Value::String(path))),
                    ("parameters", to_zval(&Value::Object(params))),
                ])
            }
            None => Zval::null(),
        }
    }

    /// The spec path for a route URI without prefix: `['path' => ..., 'names' => [...]]`, or null.
    pub fn find_route_path(&self, route_uri: String, method: String) -> Zval {
        match self.inner.find_route_path(&route_uri, &method) {
            Some((path, names)) => result_array(vec![
                ("path", to_zval(&Value::String(path))),
                ("names", to_zval(&Value::Array(names.into_iter().map(Value::String).collect()))),
            ]),
            None => Zval::null(),
        }
    }

    /// The operation's security requirements, or the document's.
    pub fn security(&self, path: String, method: String) -> Zval {
        to_zval(&self.inner.document().security(&path, &method))
    }

    /// A security scheme from `components.securitySchemes`, or null.
    pub fn security_scheme(&self, name: String) -> Zval {
        self.inner
            .document()
            .security_scheme(&name)
            .map_or_else(Zval::null, |scheme| to_zval(&scheme.to_value()))
    }

    /// Validates parameters: `['errors' => [...], 'query' => ?array]`, where `query` is the
    /// query after deserialization and defaults when it changed.
    #[allow(clippy::too_many_arguments)]
    pub fn validate_parameters(
        &self,
        path: String,
        method: String,
        path_values: &ZendHashTable,
        query: &ZendHashTable,
        headers: &ZendHashTable,
        options: &ZendHashTable,
        formats: &ZendObject,
    ) -> PhpResult<Zval> {
        let path_values = hashtable_to_map(path_values);
        let query = hashtable_to_json(query);
        let headers: Map<String, Value> = hashtable_to_map(headers).into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect();
        let values = RequestValues {
            path: &path_values,
            query: &query,
            headers: &headers,
        };
        let result = self
            .inner
            .validate_parameters(&PhpFormats(formats), &path, &method, values, self::options(options))
            .map_err(aborted)?;
        Ok(result_array(vec![
            ("errors", errors_to_zval(&result.errors)),
            ("query", result.query.as_ref().map_or_else(Zval::null, to_zval)),
        ]))
    }

    /// Validates a request body. `json` is the body for JSON media types, `form` and `files`
    /// (client media types by field) are for form media types. Returns the errors.
    #[allow(clippy::too_many_arguments)]
    pub fn validate_request_body(
        &self,
        path: String,
        method: String,
        media_type: Option<String>,
        present: bool,
        json: Option<String>,
        form: &ZendHashTable,
        files: &ZendHashTable,
        options: &ZendHashTable,
        formats: &ZendObject,
    ) -> PhpResult<Zval> {
        let form = hashtable_to_json(form);
        let files = hashtable_to_map(files);
        let body = RequestBody {
            media_type: media_type.as_deref(),
            present,
            json: json.as_deref(),
            form: &form,
            files: &files,
        };
        let errors = self
            .inner
            .validate_request_body(&PhpFormats(formats), &path, &method, body, self::options(options))
            .map_err(aborted)?;
        Ok(errors_to_zval(&errors))
    }

    /// Validates a response body: `['errors' => [...], 'body' => ?string]`, where `body` is the
    /// stripped body as JSON when `stripResponse` is on.
    #[allow(clippy::too_many_arguments)]
    pub fn validate_response_body(
        &self,
        path: String,
        method: String,
        status: i64,
        media_type: Option<String>,
        content: String,
        options: &ZendHashTable,
        formats: &ZendObject,
    ) -> PhpResult<Zval> {
        let result = self
            .inner
            .validate_response_body(
                &PhpFormats(formats),
                &path,
                &method,
                &status.to_string(),
                media_type.as_deref(),
                &content,
                self::options(options),
            )
            .map_err(aborted)?;
        let body = match result.body {
            Some(body) => serde_json::to_string(&body).map_or_else(|_| Zval::null(), |json| to_zval(&Value::String(json))),
            None => Zval::null(),
        };
        Ok(result_array(vec![("errors", errors_to_zval(&result.errors)), ("body", body)]))
    }

    /// Validates response headers (lowercase name => list of values):
    /// `['errors' => [...], 'remove' => [...]]` with the headers to strip.
    pub fn validate_response_headers(
        &self,
        path: String,
        method: String,
        status: i64,
        headers: &ZendHashTable,
        options: &ZendHashTable,
        formats: &ZendObject,
    ) -> PhpResult<Zval> {
        let headers = hashtable_to_map(headers);
        let result = self
            .inner
            .validate_response_headers(
                &PhpFormats(formats),
                &path,
                &method,
                &status.to_string(),
                &headers,
                self::options(options),
            )
            .map_err(aborted)?;
        Ok(result_array(vec![
            ("errors", errors_to_zval(&result.errors)),
            (
                "remove",
                to_zval(&Value::Array(result.remove.into_iter().map(Value::String).collect())),
            ),
        ]))
    }

    /// The first response's example: `['status' => int, 'mediaType' => string, 'example' => mixed]`.
    pub fn example_response(&self, path: String, method: String, media_type: Option<String>) -> Zval {
        match self.inner.example_response(&path, &method, media_type.as_deref()) {
            Some((status, media_type, example)) => result_array(vec![
                ("status", to_zval(&status)),
                ("mediaType", to_zval(&Value::String(media_type))),
                ("example", to_zval(&example)),
            ]),
            None => Zval::null(),
        }
    }
}

// --- Schema helpers ---

/// Flattens `allOf` and converts `nullable`, turning an OpenAPI schema into JSON Schema.
#[php_function]
#[php(name = "C1st\\OpenApiValidation\\openapi_to_json_schema")]
pub fn openapi_to_json_schema(schema: &ZendHashTable) -> Zval {
    to_zval(&schema::openapi_to_json_schema(&hashtable_to_json(schema)))
}

/// The `['type' => ..., 'format' => ...]` pairs a schema uses, except the native string formats.
#[php_function]
#[php(name = "C1st\\OpenApiValidation\\schema_formats")]
pub fn schema_formats(schema: &ZendHashTable) -> Zval {
    let list = schema::formats(&hashtable_to_json(schema))
        .into_iter()
        .map(|(ty, format)| serde_json::json!({"type": ty, "format": format}))
        .collect();
    to_zval(&Value::Array(list))
}

/// Sets `additionalProperties` on every node of a schema that has `properties`.
#[php_function]
#[php(name = "C1st\\OpenApiValidation\\json_additional_properties")]
pub fn json_additional_properties(json: &ZendHashTable, allow: bool) -> Zval {
    to_zval(&schema::set_additional_properties(&hashtable_to_json(json), allow))
}

/// Removes a path from an array; its first segment matches every key.
#[php_function]
#[php(name = "C1st\\OpenApiValidation\\json_remove")]
pub fn json_remove(json: &ZendHashTable, path: &ZendHashTable) -> Zval {
    let mut data = hashtable_to_json(json);
    let path: Vec<String> = path
        .values()
        .map(|v| v.dereference().coerce_to_string().unwrap_or_default())
        .collect();
    if !path.is_empty() {
        schema::json_remove(&mut data, &path);
    }
    to_zval(&data)
}

#[php_module]
pub fn module(module: ModuleBuilder) -> ModuleBuilder {
    module
        .class::<Spec>()
        .function(wrap_function!(openapi_to_json_schema))
        .function(wrap_function!(schema_formats))
        .function(wrap_function!(json_additional_properties))
        .function(wrap_function!(json_remove))
}
