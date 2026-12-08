//! The OpenAPI document: loading, `$ref` resolution and lookups, as `hkarlstrom/openapi-reader`
//! did them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use indexmap::IndexMap;
use percent_encoding::percent_decode_str;
use rkyv::rancor::Error;
use rkyv::util::AlignedVec;
use serde_json::Value;

use crate::compile::{self, ArchivedCompiled};
use crate::tree::Node;

/// The HTTP methods a path item can hold.
pub const METHODS: [&str; 8] = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];

/// A loaded OpenAPI document. Every resolvable `$ref` reads as what it points to.
///
/// The document is compiled once ([`compile`]) and read in place. Loaded from a file, the
/// compiled form is cached as a file of its own that every process maps into memory: the PHP
/// workers of a server share one copy, which the first of them writes. A `$ref` that points back
/// into itself (a recursive schema) is kept, and the validator resolves it when it reaches it.
pub struct Document {
    bytes: Bytes,
}

enum Bytes {
    Mapped(memmap2::Mmap),
    Owned(AlignedVec),
}

impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.bytes {
            Bytes::Mapped(_) => "mapped",
            Bytes::Owned(_) => "owned",
        };
        write!(f, "Document({kind}, {} bytes)", self.as_bytes().len())
    }
}

impl Document {
    /// Reads a `.json`, `.yaml` or `.yml` file, through the cache of compiled documents.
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
        let cache = cache_file(path);
        if let Some(document) = cache.as_deref().and_then(|file| Self::map(file).ok()) {
            return Ok(document);
        }

        let content = fs::read_to_string(path).map_err(|e| format!("Could not read {path}: {e}"))?;
        let raw = if is_json {
            serde_json::from_str(&content).map_err(|e| format!("JSON file ({path}) parsing failed: {e}"))?
        } else {
            yaml_value(&content).map_err(|e| format!("YAML file ({path}) parsing failed: {e}"))?
        };
        let bytes = compile::compile(&raw);
        if let Some(file) = cache.as_deref() {
            if write_atomically(file, &bytes).is_ok() {
                remove_stale(file);
                if let Ok(document) = Self::map(file) {
                    return Ok(document);
                }
            }
        }
        Ok(Self {
            bytes: Bytes::Owned(bytes),
        })
    }

    pub fn from_yaml_str(content: &str) -> Result<Self, String> {
        Ok(Self::from_value(yaml_value(content)?))
    }

    /// Compiles a document held in memory, without the cache.
    pub fn from_value(raw: Value) -> Self {
        Self {
            bytes: Bytes::Owned(compile::compile(&raw)),
        }
    }

    /// Maps a compiled document, checking that it is one of this build.
    fn map(file: &Path) -> Result<Self, String> {
        let handle = fs::File::open(file).map_err(|e| e.to_string())?;
        let meta = handle.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || !owned_and_not_shared(&meta) {
            return Err("not a file of this user's alone".into());
        }
        // Safety: cache files are only ever replaced by renaming a new file over them, never
        // changed in place, so the mapped bytes stay as they are.
        let map = unsafe { memmap2::Mmap::map(&handle) }.map_err(|e| e.to_string())?;
        let compiled = rkyv::access::<ArchivedCompiled, Error>(&map).map_err(|e| e.to_string())?;
        if compiled.format.to_native() != compile::FORMAT {
            return Err("compiled by another version".into());
        }
        Ok(Self { bytes: Bytes::Mapped(map) })
    }

    fn as_bytes(&self) -> &[u8] {
        match &self.bytes {
            Bytes::Mapped(map) => map,
            Bytes::Owned(bytes) => bytes,
        }
    }

    fn compiled(&self) -> &ArchivedCompiled {
        // Safety: the bytes were checked when mapped, or archived by this build
        unsafe { rkyv::access_unchecked::<ArchivedCompiled>(self.as_bytes()) }
    }

    /// Whether the document is read from a cache file shared between processes.
    pub fn is_shared(&self) -> bool {
        matches!(self.bytes, Bytes::Mapped(_))
    }

    /// The resolved document.
    pub fn root(&self) -> &Node {
        &self.compiled().root
    }

    /// A schema converted to JSON Schema, by its key (see [`compile::Compiled::converted`]).
    pub fn converted(&self, key: &str) -> Option<&Node> {
        self.compiled().converted.get(key).map(|v| &**v)
    }

    /// The `(type, format)` pairs a request or response body schema uses.
    pub fn format_list(&self, key: &str) -> impl Iterator<Item = (&str, &str)> {
        self.compiled()
            .format_lists
            .get(key)
            .map(|list| list.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|pair| (pair.ty.as_str(), pair.format.as_str()))
    }

    /// The spec path of a method and a path with its placeholder names removed.
    pub fn route(&self, method: &str, normalized: &str) -> Option<&str> {
        self.compiled().route_index.get(method)?.get(normalized).map(|p| p.as_str())
    }

    /// Looks a JSON pointer such as `#/components/schemas/Pet` up in the resolved document.
    pub fn pointer(&self, pointer: &str) -> Option<&Node> {
        let keys = pointer_keys(pointer);
        self.get(&keys.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Navigates object keys; `None` for missing keys and `null` values (PHP's `isset`).
    pub fn get(&self, keys: &[&str]) -> Option<&Node> {
        let mut node = self.root();
        for key in keys {
            node = if node.is_array() {
                node.item(key.parse::<usize>().ok()?)?
            } else {
                node.get(key)?
            };
            if node.is_null() {
                return None;
            }
        }
        Some(node)
    }

    /// The spec's paths and their path items.
    fn path_items(&self) -> impl Iterator<Item = (&str, &Node)> {
        self.root().get("paths").into_iter().flat_map(Node::entries)
    }

    pub fn operation(&self, path: &str, method: &str) -> Option<&Node> {
        self.get(&["paths", path, method])
    }

    /// Path-level parameters followed by operation-level parameters, as the reader merged them.
    pub fn parameters(&self, path: &str, method: &str) -> Vec<Parameter<'_>> {
        let mut out = Vec::new();
        for keys in [vec!["paths", path, "parameters"], vec!["paths", path, method, "parameters"]] {
            if let Some(list) = self.get(&keys).filter(|l| l.is_array()) {
                out.extend(list.items().filter_map(Parameter::from_node));
            }
        }
        out
    }

    pub fn request_body(&self, path: &str, method: &str) -> Option<&Node> {
        self.get(&["paths", path, method, "requestBody"])
    }

    /// The response object for a status code. Without a code, the first one listed.
    pub fn response(&self, path: &str, method: &str, status: Option<&str>) -> Option<(String, &Node)> {
        let responses = self.get(&["paths", path, method, "responses"]).filter(|r| r.is_object())?;
        match status {
            Some(code) => responses.get(code).filter(|v| !v.is_null()).map(|v| (code.to_string(), v)),
            None => responses.entries().next().map(|(k, v)| (k.to_string(), v)),
        }
    }

    /// The operation's security requirements, or the document's when the operation has none.
    pub fn security(&self, path: &str, method: &str) -> Value {
        self.get(&["paths", path, method, "security"])
            .or_else(|| self.get(&["security"]))
            .map(Node::to_value)
            .unwrap_or_else(|| Value::Array(Vec::new()))
    }

    pub fn security_scheme(&self, name: &str) -> Option<&Node> {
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
            if item.get(method).is_none_or(Node::is_null) {
                continue;
            }
            if uri == path {
                return Some((path.to_string(), IndexMap::new()));
            }
            if let Some(params) = extract_template(path, uri) {
                return Some((path.to_string(), params));
            }
        }
        None
    }
}

/// Where the compiled form of a spec file is cached: a file per spec path, named after the
/// spec's modification time and size and the archive format, in a directory of the current
/// user. `OPENAPI_VALIDATION_CACHE_DIR` sets the directory; `off` turns the cache off.
fn cache_file(path: &str) -> Option<PathBuf> {
    let dir = match std::env::var("OPENAPI_VALIDATION_CACHE_DIR") {
        Ok(dir) if dir == "off" => return None,
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::temp_dir().join(format!("openapi-validation-{}", user_id())),
    };
    let canonical = fs::canonicalize(path).ok()?;
    let meta = fs::metadata(&canonical).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let hash = |parts: &dyn Fn(&mut DefaultHasher)| {
        let mut hasher = DefaultHasher::new();
        parts(&mut hasher);
        hasher.finish()
    };
    let spec = hash(&|h| canonical.hash(h));
    let version = hash(&|h| {
        (modified.as_nanos(), meta.len(), compile::FORMAT, env!("CARGO_PKG_VERSION")).hash(h);
    });
    if !private_dir(&dir) {
        return None;
    }
    Some(dir.join(format!("{spec:016x}-{version:016x}.rkyv")))
}

#[cfg(unix)]
fn user_id() -> u32 {
    // Safety: geteuid() has no preconditions and cannot fail
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn user_id() -> u32 {
    0
}

/// Creates the cache directory, readable by the current user only, if it is missing, and checks
/// that only that user can put files in it: a directory another user created first (say in a
/// shared `/tmp`) could otherwise hand this process their compiled spec, or a symlink to write
/// through. Anything else turns the cache off.
fn private_dir(dir: &Path) -> bool {
    if fs::symlink_metadata(dir).is_err() {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if let Some(parent) = dir.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Another worker may create it at the same time: check whatever is there either way
        let _ = builder.create(dir);
    }
    fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && owned_and_not_shared(&meta))
}

/// Owned by the current user and writable by no one else.
#[cfg(unix)]
fn owned_and_not_shared(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == user_id() && meta.mode() & 0o022 == 0
}

#[cfg(not(unix))]
fn owned_and_not_shared(_: &fs::Metadata) -> bool {
    true
}

/// Writes a file under a temporary name and renames it into place, so that a reader sees the
/// whole file or none, and a file mapped by a running process is never changed.
fn write_atomically(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = file.with_extension(format!("{}.tmp", std::process::id()));
    // A leftover of a process that had the same id: create_new then never follows a symlink
    let _ = fs::remove_file(&temporary);
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&temporary, file));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Removes cached compilations of the same spec file other than this one.
fn remove_stale(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let Some(prefix) = name.split('-').next() else { return };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let other = entry.file_name();
        let other = other.to_string_lossy();
        if other != name && other.starts_with(prefix) && other.ends_with(".rkyv") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn yaml_value(content: &str) -> Result<Value, String> {
    let yaml: serde_yaml::Value = serde_yaml::from_str(content).map_err(|e| e.to_string())?;
    Ok(yaml_to_json(yaml))
}

/// A parameter object with the reader's defaults applied.
#[derive(Debug, Clone)]
pub struct Parameter<'a> {
    pub name: &'a str,
    pub location: &'a str,
    pub required: bool,
    pub style: &'a str,
    pub explode: bool,
    pub schema: Option<&'a Node>,
}

impl<'a> Parameter<'a> {
    fn from_node(v: &'a Node) -> Option<Self> {
        let name = v.get("name")?.as_str()?;
        let location = v.get("in")?.as_str()?;
        if !matches!(location, "query" | "header" | "path" | "cookie") {
            return None;
        }
        let required = location == "path" || v.get("required").and_then(Node::as_bool).unwrap_or(false);
        let style = match v.get("style").and_then(Node::as_str) {
            Some(style) => style,
            None => match location {
                "query" | "cookie" => "form",
                _ => "simple",
            },
        };
        let explode = v.get("explode").and_then(Node::as_bool).unwrap_or(style == "form");
        Some(Self {
            name,
            location,
            required,
            style,
            explode,
            schema: v.get("schema"),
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

pub(crate) fn pointer_keys(pointer: &str) -> Vec<String> {
    pointer
        .replace("#/", "")
        .split('/')
        .map(|p| p.replace("~1", "/").replace("~0", "~").replace("%7B", "{").replace("%7D", "}"))
        .collect()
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
        assert_eq!(
            schema.to_value(),
            json!({"type": "object", "properties": {"name": {"type": "string"}}})
        );
        let node = doc.pointer("#/components/schemas/Node").unwrap().to_value();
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

    #[cfg(unix)]
    #[test]
    fn cache_dir_must_be_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("openapi-validation-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        let dir = base.join("new");
        assert!(private_dir(&dir), "a directory it creates");
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);

        let shared = base.join("shared");
        fs::create_dir(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!private_dir(&shared), "a directory others can write to");

        let link = base.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(!private_dir(&link), "a symlink, even to a private directory");

        let file = dir.join("spec.rkyv");
        fs::write(&file, b"x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(
            Document::map(&file).unwrap_err().contains("this user's alone"),
            "a file others can write to"
        );

        fs::remove_dir_all(&base).unwrap();
    }
}
