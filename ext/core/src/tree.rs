//! JSON as the compiled spec holds it.
//!
//! [`Json`] is the tree a spec is compiled from: its children are reference counted, so a subtree
//! that appears in many places (the target of a `$ref`) is one node. Archived with `rkyv`, shared
//! children stay shared, and [`Node`] (the archived form) is read in place, from a file mapped
//! into memory, without parsing.

use std::rc::Rc;

use rkyv::rancor::Error;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Serialize};
use serde_json::{Map, Number, Value};

/// A JSON value with shared children.
#[derive(Archive, Serialize, Debug, Clone, PartialEq)]
#[rkyv(serialize_bounds(
    __S: rkyv::ser::Writer + rkyv::ser::Allocator + rkyv::ser::Sharing,
    __S::Error: rkyv::rancor::Source,
))]
#[rkyv(bytecheck(bounds(
    __C: rkyv::validation::ArchiveContext + rkyv::validation::SharedContext,
    __C::Error: rkyv::rancor::Source,
)))]
#[rkyv(derive(Debug))]
pub enum Json {
    Null,
    Bool(bool),
    /// An integer that fits `i64`. Larger ones are `UInt`.
    Int(i64),
    UInt(u64),
    Float(f64),
    String(String),
    Array(#[rkyv(omit_bounds)] Vec<Rc<Json>>),
    /// Keys in document order.
    Object(#[rkyv(omit_bounds)] Vec<Entry>),
}

/// A key of an object and its value.
#[derive(Archive, Serialize, Debug, Clone, PartialEq)]
#[rkyv(serialize_bounds(
    __S: rkyv::ser::Writer + rkyv::ser::Allocator + rkyv::ser::Sharing,
    __S::Error: rkyv::rancor::Source,
))]
#[rkyv(bytecheck(bounds(
    __C: rkyv::validation::ArchiveContext + rkyv::validation::SharedContext,
    __C::Error: rkyv::rancor::Source,
)))]
#[rkyv(derive(Debug))]
pub struct Entry {
    pub key: String,
    #[rkyv(omit_bounds)]
    pub value: Rc<Json>,
}

/// A JSON value in a compiled spec, read in place.
pub type Node = ArchivedJson;

impl Json {
    pub fn from_value(value: &Value) -> Rc<Json> {
        Rc::new(match value {
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(*b),
            Value::Number(n) => match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => Json::Int(i),
                (None, Some(u)) => Json::UInt(u),
                _ => Json::Float(n.as_f64().unwrap_or(0.0)),
            },
            Value::String(s) => Json::String(s.clone()),
            Value::Array(list) => Json::Array(list.iter().map(Json::from_value).collect()),
            Value::Object(map) => Json::Object(
                map.iter()
                    .map(|(key, value)| Entry {
                        key: key.clone(),
                        value: Json::from_value(value),
                    })
                    .collect(),
            ),
        })
    }

    pub fn to_value(&self) -> Value {
        match self {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Int(i) => Value::from(*i),
            Json::UInt(u) => Value::from(*u),
            Json::Float(f) => Number::from_f64(*f).map_or(Value::Null, Value::Number),
            Json::String(s) => Value::String(s.clone()),
            Json::Array(list) => Value::Array(list.iter().map(|v| v.to_value()).collect()),
            Json::Object(entries) => Value::Object(entries.iter().map(|e| (e.key.clone(), e.value.to_value())).collect()),
        }
    }

    pub fn string(s: &str) -> Rc<Json> {
        Rc::new(Json::String(s.to_string()))
    }

    pub fn get(&self, key: &str) -> Option<&Rc<Json>> {
        match self {
            Json::Object(entries) => entries.iter().find(|e| e.key == key).map(|e| &e.value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    /// An object or array with something in it.
    pub fn is_non_empty_container(&self) -> bool {
        match self {
            Json::Object(entries) => !entries.is_empty(),
            Json::Array(list) => !list.is_empty(),
            _ => false,
        }
    }
}

/// Sets a key of an object's entries, in place when it exists, as `IndexMap::insert`.
pub fn insert(entries: &mut Vec<Entry>, key: &str, value: Rc<Json>) {
    match entries.iter_mut().find(|e| e.key == key) {
        Some(entry) => entry.value = value,
        None => entries.push(Entry {
            key: key.to_string(),
            value,
        }),
    }
}

/// Removes a key whose value is an array, and returns the array.
pub fn remove_array(entries: &mut Vec<Entry>, key: &str) -> Option<Vec<Rc<Json>>> {
    let index = entries.iter().position(|e| e.key == key && matches!(*e.value, Json::Array(_)))?;
    match &*entries.remove(index).value {
        Json::Array(list) => Some(list.clone()),
        _ => None,
    }
}

/// Removes a key, keeping the order of the others, as `IndexMap::shift_remove`.
pub fn remove(entries: &mut Vec<Entry>, key: &str) -> Option<Rc<Json>> {
    let index = entries.iter().position(|e| e.key == key)?;
    Some(entries.remove(index).value)
}

impl ArchivedJson {
    /// An object's value for a key.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            ArchivedJson::Object(entries) => entries.iter().find(|e| e.key.as_str() == key).map(|e| &*e.value),
            _ => None,
        }
    }

    /// The keys and values of an object, in order; nothing for other values.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &Node)> {
        let entries = match self {
            ArchivedJson::Object(entries) => entries.as_slice(),
            _ => &[],
        };
        entries.iter().map(|e| (e.key.as_str(), &*e.value))
    }

    /// The items of an array, in order; nothing for other values.
    pub fn items(&self) -> impl ExactSizeIterator<Item = &Node> {
        let items = match self {
            ArchivedJson::Array(items) => items.as_slice(),
            _ => &[],
        };
        items.iter().map(|v| &**v)
    }

    pub fn item(&self, index: usize) -> Option<&Node> {
        match self {
            ArchivedJson::Array(items) => items.get(index).map(|v| &**v),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            ArchivedJson::Object(entries) => entries.len(),
            ArchivedJson::Array(items) => items.len(),
            _ => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_object(&self) -> bool {
        matches!(self, ArchivedJson::Object(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, ArchivedJson::Array(_))
    }

    pub fn is_string(&self) -> bool {
        matches!(self, ArchivedJson::String(_))
    }

    pub fn is_boolean(&self) -> bool {
        matches!(self, ArchivedJson::Bool(_))
    }

    pub fn is_null(&self) -> bool {
        matches!(self, ArchivedJson::Null)
    }

    /// The literal `true` (or `false`): schemas that accept (or reject) everything.
    pub fn is_true(&self) -> bool {
        matches!(self, ArchivedJson::Bool(true))
    }

    pub fn is_false(&self) -> bool {
        matches!(self, ArchivedJson::Bool(false))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            ArchivedJson::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            ArchivedJson::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            ArchivedJson::Int(i) => Some(i.to_native()),
            ArchivedJson::UInt(u) => i64::try_from(u.to_native()).ok(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            ArchivedJson::Int(i) => u64::try_from(i.to_native()).ok(),
            ArchivedJson::UInt(u) => Some(u.to_native()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            ArchivedJson::Int(i) => Some(i.to_native() as f64),
            ArchivedJson::UInt(u) => Some(u.to_native() as f64),
            ArchivedJson::Float(f) => Some(f.to_native()),
            _ => None,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            ArchivedJson::Null => Value::Null,
            ArchivedJson::Bool(b) => Value::Bool(*b),
            ArchivedJson::Int(i) => Value::from(i.to_native()),
            ArchivedJson::UInt(u) => Value::from(u.to_native()),
            ArchivedJson::Float(f) => Number::from_f64(f.to_native()).map_or(Value::Null, Value::Number),
            ArchivedJson::String(s) => Value::String(s.as_str().to_string()),
            ArchivedJson::Array(_) => Value::Array(self.items().map(Node::to_value).collect()),
            ArchivedJson::Object(_) => Value::Object(self.entries().map(|(k, v)| (k.to_string(), v.to_value())).collect::<Map<_, _>>()),
        }
    }

    /// `null == $value` in PHP.
    pub fn loosely_null(&self) -> bool {
        match self {
            ArchivedJson::Null => true,
            ArchivedJson::Bool(b) => !b,
            ArchivedJson::Int(_) | ArchivedJson::UInt(_) | ArchivedJson::Float(_) => self.as_f64() == Some(0.0),
            ArchivedJson::String(s) => s.is_empty(),
            ArchivedJson::Array(_) | ArchivedJson::Object(_) => self.is_empty(),
        }
    }

    /// opis `Helper::equals()` between a schema value and data: numbers compare by value,
    /// objects regardless of key order.
    pub fn equals(&self, data: &Value) -> bool {
        match (self, data) {
            (ArchivedJson::Null, Value::Null) => true,
            (ArchivedJson::Bool(a), Value::Bool(b)) => a == b,
            (ArchivedJson::String(a), Value::String(b)) => a.as_str() == b,
            (ArchivedJson::Int(_) | ArchivedJson::UInt(_) | ArchivedJson::Float(_), Value::Number(n)) => {
                match (self.as_i64(), n.as_i64()) {
                    (Some(i), Some(j)) => i == j,
                    _ => match (self, n.as_u64()) {
                        (ArchivedJson::UInt(u), Some(v)) => u.to_native() == v,
                        _ => self.as_f64() == n.as_f64(),
                    },
                }
            }
            (ArchivedJson::Array(_), Value::Array(list)) => self.len() == list.len() && self.items().zip(list).all(|(a, b)| a.equals(b)),
            (ArchivedJson::Object(_), Value::Object(map)) => {
                self.len() == map.len() && self.entries().all(|(k, v)| map.get(k).is_some_and(|w| v.equals(w)))
            }
            _ => false,
        }
    }
}

/// Archives a tree.
pub fn archive<T>(value: &T) -> AlignedVec
where
    T: for<'a> Serialize<rkyv::api::high::HighSerializer<AlignedVec, rkyv::ser::allocator::ArenaHandle<'a>, Error>>,
{
    rkyv::to_bytes::<Error>(value).expect("archiving a JSON tree cannot fail")
}

/// Archives a JSON value as a [`Node`], for tests and one-off schemas.
pub fn archive_value(value: &Value) -> AlignedVec {
    archive(&*Json::from_value(value))
}

/// The root of bytes made by [`archive_value`].
pub fn node(bytes: &[u8]) -> &Node {
    rkyv::access::<Node, Error>(bytes).expect("bytes made by archive_value")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_and_reads_in_place() {
        let value = json!({"a": [1, -2, 1.5, 18446744073709551615u64, "x", null, true], "b": {"c": {}}});
        let bytes = archive_value(&value);
        let root = node(&bytes);
        assert_eq!(root.to_value(), value);
        assert_eq!(root.get("a").unwrap().item(3).unwrap().as_u64(), Some(u64::MAX));
        assert_eq!(root.get("a").unwrap().item(1).unwrap().as_i64(), Some(-2));
        assert!(root.get("b").unwrap().get("c").unwrap().is_object());
        assert_eq!(root.entries().map(|(k, _)| k).collect::<Vec<_>>(), ["a", "b"]);
        assert!(root.equals(&json!({"b": {"c": {}}, "a": [1.0, -2, 1.5, 18446744073709551615u64, "x", null, true]})));
        assert!(!root.equals(&json!({"a": [], "b": {"c": {}}})));
    }

    #[test]
    fn shared_children_are_stored_once() {
        let big = Json::from_value(&json!({"properties": {"x": {"type": "string", "description": "a long text to make it count"}}}));
        let tree = Json::Array((0..100).map(|_| big.clone()).collect());
        let shared = archive(&tree).len();
        let copied = archive_value(&tree.to_value()).len();
        assert!(shared * 10 < copied, "{shared} bytes shared, {copied} copied");
    }
}
