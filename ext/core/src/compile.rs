//! Compiles a spec into the archive [`crate::spec::Document`] reads in place.
//!
//! Everything a request would otherwise work out and cache per PHP worker is done here, once:
//! `$ref`s resolved, schemas converted to JSON Schema, the formats each schema uses, and the index
//! of paths by route. The result is archived with `rkyv`, with subtrees shared between schemas
//! stored once.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use rkyv::util::AlignedVec;
use rkyv::{Archive, Serialize};
use serde_json::Value;

use crate::schema::Converter;
use crate::spec::{normalize_path_template, pointer_keys};
use crate::tree::{self, Entry, Json};

/// Changes whenever the archive's layout or what is precomputed into it changes, so cached
/// archives of an older build are not read.
pub const FORMAT: u32 = 1;

/// A compiled spec.
#[derive(Archive, Serialize)]
pub struct Compiled {
    pub format: u32,
    /// The document with every resolvable `$ref` replaced by what it points to.
    pub root: Rc<Json>,
    /// Schemas converted to JSON Schema, by the key the validation step uses:
    /// `request:{path}:{method}:{media type}|false`, `form:...|false`,
    /// `response:{path}:{method}:{status}:{media type}|{strip}` and `ref:{pointer}`.
    pub converted: HashMap<String, Rc<Json>>,
    /// The `(type, format)` pairs the schema of a request or response body uses, by the same key
    /// without the `|{strip}` suffix.
    pub format_lists: HashMap<String, Vec<FormatPair>>,
    /// Spec paths by method, then by the path with its placeholder names removed.
    pub route_index: HashMap<String, HashMap<String, String>>,
}

#[derive(Archive, Serialize, Debug, Clone, PartialEq)]
pub struct FormatPair {
    pub ty: String,
    pub format: String,
}

/// Compiles a document and archives it.
pub fn compile(raw: &Value) -> AlignedVec {
    tree::archive(&build(raw))
}

pub fn build(raw: &Value) -> Compiled {
    let raw = Json::from_value(raw);
    let mut resolver = Resolver {
        raw: &raw,
        cache: HashMap::new(),
        stack: Vec::new(),
    };
    let root = resolver.extend(&raw);
    let mut converter = Converter::default();
    let mut converted = HashMap::new();
    let mut format_lists = HashMap::new();
    let null = Rc::new(Json::Null);

    let pairs = |list: &[(String, String)]| {
        list.iter()
            .map(|(ty, format)| FormatPair {
                ty: ty.clone(),
                format: format.clone(),
            })
            .collect::<Vec<_>>()
    };
    for item in object_entries(root.get("paths")) {
        for operation in object_entries(Some(&item.value)) {
            let request_content = operation.value.get("requestBody").and_then(|b| b.get("content"));
            for media in object_entries(request_content) {
                let schema = media.value.get("schema").cloned().unwrap_or_else(|| null.clone());
                let schema_converted = converter.openapi_to_json_schema(&schema);
                let key = format!("request:{}:{}:{}", item.key, operation.key, media.key);
                format_lists.insert(key.clone(), pairs(&converter.formats(&schema)));
                converted.insert(format!("{key}|false"), schema_converted.clone());
                converted.insert(format!("form:{}:{}:{}|false", item.key, operation.key, media.key), schema_converted);
            }
            for response in object_entries(operation.value.get("responses")) {
                for media in object_entries(response.value.get("content")) {
                    let schema = media
                        .value
                        .get("schema")
                        .filter(|s| !s.is_null())
                        .cloned()
                        .unwrap_or_else(|| null.clone());
                    let key = format!("response:{}:{}:{}:{}", item.key, operation.key, response.key, media.key);
                    format_lists.insert(key.clone(), pairs(&converter.formats(&schema)));
                    converted.insert(format!("{key}|false"), converter.openapi_to_json_schema(&schema));
                    let strict = converter.set_additional_properties(&schema, false);
                    converted.insert(format!("{key}|true"), converter.openapi_to_json_schema(&strict));
                }
            }
        }
    }

    // `$ref`s left in place (recursive schemas) are resolved by the validator when it reaches
    // them: convert every target any schema can lead to
    let mut seen = HashSet::new();
    let mut pending = Vec::new();
    collect_refs(&root, &mut seen, &mut pending);
    for schema in converted.values() {
        collect_refs(schema, &mut seen, &mut pending);
    }
    while let Some(pointer) = pending.pop() {
        let key = format!("ref:{pointer}");
        if converted.contains_key(&key) {
            continue;
        }
        if let Some(target) = lookup_resolved(&root, &pointer) {
            let schema = converter.openapi_to_json_schema(&target);
            collect_refs(&schema, &mut seen, &mut pending);
            converted.insert(key, schema);
        }
    }

    Compiled {
        format: FORMAT,
        route_index: route_index(&root),
        root,
        converted,
        format_lists,
    }
}

fn object_entries(node: Option<&Rc<Json>>) -> &[Entry] {
    match node.map(|n| &**n) {
        Some(Json::Object(entries)) => entries,
        _ => &[],
    }
}

fn route_index(root: &Rc<Json>) -> HashMap<String, HashMap<String, String>> {
    let mut index: HashMap<String, HashMap<String, String>> = HashMap::new();
    for path in object_entries(root.get("paths")) {
        let normalized = normalize_path_template(&path.key);
        for method in object_entries(Some(&path.value)) {
            index
                .entry(method.key.clone())
                .or_default()
                .entry(normalized.clone())
                .or_insert_with(|| path.key.clone());
        }
    }
    index
}

/// The pointers of the `$ref`s under a node, each shared subtree visited once.
fn collect_refs(node: &Rc<Json>, seen: &mut HashSet<*const Json>, out: &mut Vec<String>) {
    if !seen.insert(Rc::as_ptr(node)) {
        return;
    }
    match &**node {
        Json::Object(entries) => {
            for entry in entries {
                if entry.key == "$ref" {
                    if let Some(pointer) = entry.value.as_str() {
                        out.push(pointer.to_string());
                    }
                }
                collect_refs(&entry.value, seen, out);
            }
        }
        Json::Array(list) => list.iter().for_each(|v| collect_refs(v, seen, out)),
        _ => {}
    }
}

/// Looks a pointer up, `None` for missing keys and `null` values (PHP's `isset`).
fn lookup_resolved(root: &Rc<Json>, pointer: &str) -> Option<Rc<Json>> {
    let mut node = root.clone();
    for key in pointer_keys(pointer) {
        let next = match &*node {
            Json::Object(_) => node.get(&key)?.clone(),
            Json::Array(list) => list.get(key.parse::<usize>().ok()?)?.clone(),
            _ => return None,
        };
        if next.is_null() {
            return None;
        }
        node = next;
    }
    Some(node)
}

/// `$ref` resolution as `hkarlstrom/openapi-reader` did it.
struct Resolver<'a> {
    raw: &'a Rc<Json>,
    /// Resolved targets, by pointer: each is resolved once and shared wherever it is used.
    cache: HashMap<String, Rc<Json>>,
    stack: Vec<String>,
}

impl Resolver<'_> {
    /// The target of a `$ref`, resolved. `None` when it points into a `$ref` being resolved
    /// (a recursive schema) or nowhere.
    fn target(&mut self, pointer: &str) -> Option<Rc<Json>> {
        if let Some(v) = self.cache.get(pointer) {
            return Some(v.clone());
        }
        if self.stack.iter().any(|p| p == pointer) {
            return None;
        }
        let target = lookup_resolved(self.raw, pointer)?;
        self.stack.push(pointer.to_string());
        let resolved = self.extend(&target);
        self.stack.pop();
        self.cache.insert(pointer.to_string(), resolved.clone());
        Some(resolved)
    }

    /// AbstractReader::extendRef(): the keys of a `$ref`'s target replace the `$ref` in place.
    fn extend(&mut self, data: &Rc<Json>) -> Rc<Json> {
        match &**data {
            Json::Object(entries) => {
                let mut out: Vec<Entry> = Vec::with_capacity(entries.len());
                for entry in entries {
                    if entry.value.is_non_empty_container() {
                        let value = self.extend(&entry.value);
                        tree::insert(&mut out, &entry.key, value);
                    } else if entry.key == "$ref" && entry.value.as_str().is_some() {
                        let target = self.target(entry.value.as_str().unwrap_or_default());
                        match target.as_deref() {
                            Some(Json::Object(target)) => {
                                for t in target {
                                    tree::insert(&mut out, &t.key, t.value.clone());
                                }
                            }
                            _ => tree::insert(&mut out, &entry.key, entry.value.clone()),
                        }
                    } else {
                        tree::insert(&mut out, &entry.key, entry.value.clone());
                    }
                }
                Rc::new(Json::Object(out))
            }
            Json::Array(list) => Rc::new(Json::Array(
                list.iter()
                    .map(|v| if v.is_non_empty_container() { self.extend(v) } else { v.clone() })
                    .collect(),
            )),
            _ => data.clone(),
        }
    }
}
