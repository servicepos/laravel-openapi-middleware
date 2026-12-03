//! The OpenAPI document: loading, `$ref` resolution and lookups, as `hkarlstrom/openapi-reader`
//! did them.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use indexmap::IndexMap;
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

/// The HTTP methods a path item can hold.
pub const METHODS: [&str; 8] = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];

/// A loaded OpenAPI document. Every resolvable `$ref` reads as what it points to.
///
/// References are resolved lazily, one second-level entry (such as one path item or
/// `components/schemas`) at a time, so a request only pays for the part of the document it uses.
/// A `$ref` that points back into itself (a recursive schema) is kept, and the validator resolves
/// it when it reaches it.
#[derive(Debug, Clone)]
pub struct Document {
    raw: Value,
    sections: IndexMap<String, Section>,
    /// Resolved `$ref` targets, by pointer, shared by all entries.
    targets: RefCell<HashMap<String, Value>>,
}

#[derive(Debug, Clone)]
enum Section {
    /// A top-level object: each entry resolves on its own, the whole only when asked for.
    Map {
        entries: IndexMap<String, OnceCell<Value>>,
        whole: OnceCell<Value>,
    },
    Leaf(OnceCell<Value>),
}

impl Document {
    /// Reads a `.json`, `.yaml` or `.yml` file.
    pub fn from_file(path: &str) -> Result<Self, String> {
        let lower = path.to_ascii_lowercase();
        let is_json = lower.ends_with(".json");
        let is_yaml = lower.ends_with(".yaml") || lower.ends_with(".yml");
        if !is_json && !is_yaml {
            return Err("OpenAPI file name must have .json, .yaml or .yml extension".into());
        }
        if !Path::new(path).exists() {
            let kind = if is_json { "JSON" } else { "YAML" };
            return Err(format!("{kind} file ({path}) does not exist"));
        }
        let content = std::fs::read_to_string(path).map_err(|e| format!("Could not read {path}: {e}"))?;
        if is_json {
            serde_json::from_str(&content)
                .map(Self::from_value)
                .map_err(|e| format!("JSON file ({path}) parsing failed: {e}"))
        } else {
            Self::from_yaml_str(&content).map_err(|e| format!("YAML file ({path}) parsing failed: {e}"))
        }
    }

    pub fn from_yaml_str(content: &str) -> Result<Self, String> {
        let yaml: serde_yaml::Value = serde_yaml::from_str(content).map_err(|e| e.to_string())?;
        Ok(Self::from_value(yaml_to_json(yaml)))
    }

    pub fn from_value(raw: Value) -> Self {
        let sections = match &raw {
            Value::Object(root) => root
                .iter()
                .map(|(key, value)| {
                    let section = match value {
                        Value::Object(map) => Section::Map {
                            entries: map.keys().map(|k| (k.clone(), OnceCell::new())).collect(),
                            whole: OnceCell::new(),
                        },
                        _ => Section::Leaf(OnceCell::new()),
                    };
                    (key.clone(), section)
                })
                .collect(),
            _ => IndexMap::new(),
        };
        Self {
            raw,
            sections,
            targets: RefCell::default(),
        }
    }

    fn resolve(&self, raw: &Value) -> Value {
        let mut targets = self.targets.borrow_mut();
        Resolver {
            raw: &self.raw,
            cache: &mut targets,
            stack: Vec::new(),
        }
        .extend(raw)
    }

    /// Looks a JSON pointer such as `#/components/schemas/Pet` up in the resolved document.
    pub fn pointer(&self, pointer: &str) -> Option<&Value> {
        let keys = pointer_keys(pointer);
        self.get(&keys.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Navigates object keys; `None` for missing keys and `null` values (PHP's `isset`).
    pub fn get(&self, keys: &[&str]) -> Option<&Value> {
        let (first, rest) = keys.split_first()?;
        let raw_section = self.raw.get(*first)?;
        let (mut node, rest) = match self.sections.get(*first)? {
            Section::Leaf(cell) => (cell.get_or_init(|| self.resolve(raw_section)), rest),
            Section::Map { entries, whole } => match rest.split_first() {
                None => (whole.get_or_init(|| self.resolve(raw_section)), rest),
                Some((second, rest)) => {
                    let raw_entry = raw_section.get(*second)?;
                    (entries.get(*second)?.get_or_init(|| self.resolve(raw_entry)), rest)
                }
            },
        };
        if node.is_null() {
            return None;
        }
        for key in rest {
            node = match node {
                Value::Object(map) => map.get(*key)?,
                Value::Array(list) => list.get(key.parse::<usize>().ok()?)?,
                _ => return None,
            };
            if node.is_null() {
                return None;
            }
        }
        Some(node)
    }

    /// The spec's paths with each path item's own keys (its methods). A path item that is a
    /// `$ref` is resolved; others are read as they are, as resolving does not change their keys.
    fn path_items(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.raw
            .get("paths")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(path, raw)| {
                let item = match raw.get("$ref") {
                    Some(_) => self.get(&["paths", path]).unwrap_or(&Value::Null),
                    None => raw,
                };
                (path, item)
            })
    }

    pub fn operation(&self, path: &str, method: &str) -> Option<&Value> {
        self.get(&["paths", path, method])
    }

    /// Path-level parameters followed by operation-level parameters, as the reader merged them.
    pub fn parameters(&self, path: &str, method: &str) -> Vec<Parameter> {
        let mut out = Vec::new();
        for keys in [vec!["paths", path, "parameters"], vec!["paths", path, method, "parameters"]] {
            if let Some(Value::Array(list)) = self.get(&keys) {
                out.extend(list.iter().filter_map(Parameter::from_value));
            }
        }
        out
    }

    pub fn request_body(&self, path: &str, method: &str) -> Option<&Value> {
        self.get(&["paths", path, method, "requestBody"])
    }

    /// The response object for a status code. Without a code, the first one listed.
    pub fn response(&self, path: &str, method: &str, status: Option<&str>) -> Option<(String, &Value)> {
        let responses = self.get(&["paths", path, method, "responses"])?.as_object()?;
        match status {
            Some(code) => responses.get(code).filter(|v| !v.is_null()).map(|v| (code.to_string(), v)),
            None => responses.iter().next().map(|(k, v)| (k.clone(), v)),
        }
    }

    /// The operation's security requirements, or the document's when the operation has none.
    pub fn security(&self, path: &str, method: &str) -> Value {
        self.get(&["paths", path, method, "security"])
            .or_else(|| self.get(&["security"]))
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()))
    }

    pub fn security_scheme(&self, name: &str) -> Option<&Value> {
        self.get(&["components", "securitySchemes", name])
    }

    /// OpenApiReader::getPathFromUri(): match the URI's path, then retry without leading segments
    /// (to skip a base path) until a segment looks like a placeholder.
    pub fn find_path(&self, uri: &str, method: &str) -> Option<(String, IndexMap<String, Value>)> {
        let path = uri_path(uri);
        if let Some(found) = self.match_path(path, method) {
            return Some(found);
        }
        let mut parts: Vec<&str> = path.split('/').collect();
        parts.drain(..parts.len().min(2));
        while !parts.is_empty() && !parts[0].contains('{') {
            let candidate = format!("/{}", parts.join("/"));
            if let Some(found) = self.match_path(&candidate, method) {
                return Some(found);
            }
            parts.remove(0);
        }
        None
    }

    fn match_path(&self, uri: &str, method: &str) -> Option<(String, IndexMap<String, Value>)> {
        for (path, item) in self.path_items() {
            if item.get(method).is_none_or(Value::is_null) {
                continue;
            }
            if uri == path {
                return Some((path.clone(), IndexMap::new()));
            }
            if let Some(params) = extract_template(path, uri) {
                return Some((path.clone(), params));
            }
        }
        None
    }

    /// Spec paths keyed by method and by the path with its placeholder names removed.
    pub fn route_index(&self) -> HashMap<String, HashMap<String, String>> {
        let mut index: HashMap<String, HashMap<String, String>> = HashMap::new();
        for (path, item) in self.path_items() {
            let normalized = normalize_path_template(path);
            for method in item.as_object().into_iter().flat_map(|m| m.keys()) {
                index
                    .entry(method.clone())
                    .or_default()
                    .entry(normalized.clone())
                    .or_insert_with(|| path.clone());
            }
        }
        index
    }
}

/// A parameter object with the reader's defaults applied.
#[derive(Debug, Clone)]
pub struct Parameter {
    pub name: String,
    pub location: String,
    pub required: bool,
    pub style: String,
    pub explode: bool,
    pub schema: Value,
}

impl Parameter {
    fn from_value(v: &Value) -> Option<Self> {
        let name = v.get("name")?.as_str()?.to_string();
        let location = v.get("in")?.as_str()?.to_string();
        if !matches!(location.as_str(), "query" | "header" | "path" | "cookie") {
            return None;
        }
        let required = location == "path" || v.get("required").and_then(Value::as_bool).unwrap_or(false);
        let style = match v.get("style").and_then(Value::as_str) {
            Some(style) => style.to_string(),
            None => match location.as_str() {
                "query" | "cookie" => "form".to_string(),
                _ => "simple".to_string(),
            },
        };
        let explode = v.get("explode").and_then(Value::as_bool).unwrap_or(style == "form");
        let schema = v.get("schema").cloned().unwrap_or(Value::Null);
        Some(Self {
            name,
            location,
            required,
            style,
            explode,
            schema,
        })
    }
}

/// `/products/{id}` and `/products/{productId?}` both become `/products/{}`.
pub fn normalize_path_template(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        match rest[start + 1..].find('}') {
            Some(len) if len > 0 => {
                out.push_str(&rest[..start]);
                out.push_str("{}");
                rest = &rest[start + 1 + len + 1..];
            }
            _ => break,
        }
    }
    out.push_str(rest);
    out
}

/// The placeholder names of a path template, in order.
pub fn template_names(path: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = path;
    while let Some(start) = rest.find('{') {
        match rest[start + 1..].find('}') {
            Some(len) if len > 0 => {
                names.push(rest[start + 1..start + 1 + len].to_string());
                rest = &rest[start + 1 + len + 1..];
            }
            _ => break,
        }
    }
    names
}

/// The path part of a request URI, as `parse_url($uri)['path']`.
fn uri_path(uri: &str) -> &str {
    let mut s = uri;
    if let Some(idx) = s.find("://") {
        if s[..idx].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
            s = &s[idx + 3..];
            s = s.find('/').map_or("", |i| &s[i..]);
        }
    }
    let end = s.find(['?', '#']).unwrap_or(s.len());
    &s[..end]
}

/// Matches a URI path against a template of simple `{name}` expressions, as OpenAPI path
/// templates are, and returns the values of its placeholders.
///
/// A placeholder takes one or more RFC 3986 path characters other than `/`, as
/// `Rize\UriTemplate::extract($template, $uri, true)` did. Unlike Rize, a placeholder leaves what
/// the literal after it needs, so `/reports/{id}.json` matches `/reports/42.json`. Earlier
/// placeholders take as much as they can.
pub fn extract_template(template: &str, uri: &str) -> Option<IndexMap<String, Value>> {
    thread_local! {
        /// Compiled templates, by template: a spec's paths are few and requests reuse them.
        static TEMPLATES: RefCell<HashMap<String, Option<Rc<CompiledTemplate>>>> = RefCell::default();
    }
    let compiled = TEMPLATES.with_borrow_mut(|cache| {
        cache
            .entry(template.to_string())
            .or_insert_with(|| compile_template(template).map(Rc::new))
            .clone()
    })?;
    let (pattern, names) = &*compiled;
    let captures = pattern.captures(uri)?;
    Some(
        names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), template_value(captures.get(i + 1).map_or("", |m| m.as_str()))))
            .collect(),
    )
}

/// A template's anchored regex, with one group per placeholder, and the placeholder names.
type CompiledTemplate = (regex::Regex, Vec<String>);

/// The anchored regex for a template, with one group per placeholder, and the placeholder names.
/// `None` for templates with operator expressions (`{+x}`, `{?x}`, ...), which paths do not use.
fn compile_template(template: &str) -> Option<CompiledTemplate> {
    const PLACEHOLDER: &str = r"([A-Za-z0-9\-._~!$&'()*+,;=%:@]+)";
    let mut pattern = String::from("^");
    let mut names = Vec::new();
    let mut tpl = template;
    while !tpl.is_empty() {
        let literal_end = tpl.find('{').unwrap_or(tpl.len());
        if literal_end > 0 {
            pattern.push_str(&regex::escape(&tpl[..literal_end]));
            tpl = &tpl[literal_end..];
            continue;
        }
        let close = tpl.find('}')?;
        let expr = &tpl[1..close];
        if expr.is_empty() || expr.starts_with(['+', '#', '.', '/', ';', '?', '&']) {
            return None;
        }
        names.push(expr.trim_end_matches('*').to_string());
        pattern.push_str(PLACEHOLDER);
        tpl = &tpl[close + 1..];
    }
    pattern.push('$');
    regex::Regex::new(&pattern).ok().map(|re| (re, names))
}

fn decode(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn template_value(raw: &str) -> Value {
    if raw.contains(',') {
        Value::Array(
            raw.split(',')
                .filter(|v| !v.is_empty() && *v != "0")
                .map(|v| Value::String(decode(v)))
                .collect(),
        )
    } else {
        Value::String(decode(raw))
    }
}

fn pointer_keys(pointer: &str) -> Vec<String> {
    pointer
        .replace("#/", "")
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~").replace("%7B", "{").replace("%7D", "}"))
        .collect()
}

fn lookup<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    let mut node = root;
    for key in pointer_keys(pointer) {
        node = match node {
            Value::Object(map) => map.get(&key)?,
            Value::Array(list) => list.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
        if node.is_null() {
            return None;
        }
    }
    Some(node)
}

struct Resolver<'a> {
    raw: &'a Value,
    cache: &'a mut HashMap<String, Value>,
    stack: Vec<String>,
}

impl Resolver<'_> {
    /// The target of a `$ref`, resolved. `None` when it points into a `$ref` being resolved
    /// (a recursive schema) or nowhere.
    fn target(&mut self, pointer: &str) -> Option<Value> {
        if let Some(v) = self.cache.get(pointer) {
            return Some(v.clone());
        }
        if self.stack.iter().any(|p| p == pointer) {
            return None;
        }
        let target = lookup(self.raw, pointer)?;
        self.stack.push(pointer.to_string());
        let resolved = self.extend(target);
        self.stack.pop();
        self.cache.insert(pointer.to_string(), resolved.clone());
        Some(resolved)
    }

    /// AbstractReader::extendRef(): the keys of a `$ref`'s target replace the `$ref` in place.
    fn extend(&mut self, data: &Value) -> Value {
        match data {
            Value::Object(map) => {
                let mut out = Map::with_capacity(map.len());
                for (key, value) in map {
                    if is_non_empty_container(value) {
                        out.insert(key.clone(), self.extend(value));
                    } else if key == "$ref" && value.is_string() {
                        match self.target(value.as_str().unwrap_or_default()) {
                            Some(Value::Object(target)) => out.extend(target),
                            _ => {
                                out.insert(key.clone(), value.clone());
                            }
                        }
                    } else {
                        out.insert(key.clone(), value.clone());
                    }
                }
                Value::Object(out)
            }
            Value::Array(list) => Value::Array(
                list.iter()
                    .map(|v| if is_non_empty_container(v) { self.extend(v) } else { v.clone() })
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn is_non_empty_container(v: &Value) -> bool {
    match v {
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => false,
    }
}

fn yaml_to_json(v: serde_yaml::Value) -> Value {
    match v {
        serde_yaml::Value::Null => Value::Null,
        serde_yaml::Value::Bool(b) => Value::Bool(b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::from(i)
            } else if let Some(u) = n.as_u64() {
                Value::from(u)
            } else {
                n.as_f64().and_then(serde_json::Number::from_f64).map_or(Value::Null, Value::Number)
            }
        }
        serde_yaml::Value::String(s) => Value::String(s),
        serde_yaml::Value::Sequence(seq) => Value::Array(seq.into_iter().map(yaml_to_json).collect()),
        serde_yaml::Value::Mapping(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    let key = match yaml_to_json(k) {
                        Value::String(s) => s,
                        Value::Null => String::new(),
                        other => crate::php::to_php_string(&other),
                    };
                    (key, yaml_to_json(v))
                })
                .collect(),
        ),
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(tagged.value),
    }
}

/// Formats registered by the host, by type and name.
#[derive(Debug, Default)]
pub struct FormatSet(HashMap<String, HashSet<String>>);

impl FormatSet {
    pub fn insert(&mut self, ty: &str, name: &str) {
        self.0.entry(ty.to_string()).or_default().insert(name.to_string());
    }

    pub fn contains(&self, ty: &str, name: &str) -> bool {
        self.0.get(ty).is_some_and(|names| names.contains(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_refs_including_recursive_ones() {
        let doc = Document::from_value(json!({
            "components": {"schemas": {
                "Pet": {"type": "object", "properties": {"name": {"$ref": "#/components/schemas/Name"}}},
                "Name": {"type": "string"},
                "Node": {"type": "object", "properties": {"child": {"$ref": "#/components/schemas/Node"}}}
            }},
            "paths": {"/pets": {"get": {"responses": {"200": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Pet"}}}}}}}}
        }));
        let schema = doc
            .get(&["paths", "/pets", "get", "responses", "200", "content", "application/json", "schema"])
            .unwrap();
        assert_eq!(schema, &json!({"type": "object", "properties": {"name": {"type": "string"}}}));
        let node = doc.pointer("#/components/schemas/Node").unwrap();
        assert_eq!(
            node["properties"]["child"]["properties"]["child"],
            json!({"$ref": "#/components/schemas/Node"})
        );
    }

    #[test]
    fn matches_templates() {
        let p = extract_template("/path/{foo}/path/{bar}", "/path/100/path/200").unwrap();
        assert_eq!(p["foo"], json!("100"));
        assert_eq!(p["bar"], json!("200"));
        assert!(extract_template("/path/{foo}", "/path/").is_none());
        assert!(extract_template("/path/{foo}", "/path/1/2").is_none());
        assert_eq!(extract_template("/a/{b}", "/a/x%20y").unwrap()["b"], json!("x y"));
        assert_eq!(extract_template("/a/{b}", "/a/1,2").unwrap()["b"], json!(["1", "2"]));
        assert_eq!(
            extract_template("/reports/{id}.json", "/reports/42.json").unwrap()["id"],
            json!("42")
        );
        assert!(extract_template("/reports/{id}.json", "/reports/42.xml").is_none());
        assert!(extract_template("/reports/{id}.json", "/reports/.json").is_none());
        let p = extract_template("/files/{name}.{ext}", "/files/a.b.tar.gz").unwrap();
        assert_eq!((p["name"].clone(), p["ext"].clone()), (json!("a.b.tar"), json!("gz")));
        let p = extract_template("/range/{from}-{to}/x", "/range/2026-01-2026-12/x").unwrap();
        assert_eq!((p["from"].clone(), p["to"].clone()), (json!("2026-01-2026"), json!("12")));
    }

    #[test]
    fn finds_paths_behind_a_base_path() {
        let doc = Document::from_value(json!({"paths": {
            "/users/{id}": {"get": {}},
            "/users": {"get": {}, "post": {}}
        }}));
        assert_eq!(doc.find_path("/users?x=1", "get").unwrap().0, "/users");
        assert_eq!(doc.find_path("/api/v1/users/5", "get").unwrap().0, "/users/{id}");
        assert!(doc.find_path("/users/5", "post").is_none());
    }

    #[test]
    fn normalizes_templates() {
        assert_eq!(normalize_path_template("/products/{id}/x/{y?}"), "/products/{}/x/{}");
        assert_eq!(template_names("/products/{id}/x/{y}"), vec!["id", "y"]);
    }
}
