//! PHP semantics the old implementation relied on, for values held as JSON.

use serde_json::{Number, Value};

/// The leading whitespace PHP allows in numeric strings.
fn is_php_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Parses a string the way PHP's `is_numeric()` accepts it (PHP 8: leading and trailing
/// whitespace allowed). Returns the number as an integer when it has no fraction or exponent.
fn parse_numeric_str(s: &str) -> Option<Number> {
    let t = s.trim_start_matches(is_php_ws).trim_end_matches(is_php_ws);
    if t.is_empty() {
        return None;
    }
    let bytes = t.as_bytes();
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut is_float = false;
    let mut frac_digits = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        is_float = true;
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == exp_start {
            return None;
        }
        is_float = true;
        i = j;
    }
    if i != bytes.len() {
        return None;
    }
    if !is_float {
        if let Ok(n) = t.parse::<i64>() {
            return Some(Number::from(n));
        }
    }
    t.parse::<f64>().ok().and_then(Number::from_f64)
}

/// PHP `is_numeric()`.
pub fn is_numeric(v: &Value) -> bool {
    match v {
        Value::Number(_) => true,
        Value::String(s) => parse_numeric_str(s).is_some(),
        _ => false,
    }
}

fn f64_to_i64(f: f64) -> i64 {
    if f.is_nan() {
        0
    } else {
        // `as` saturates, which is the closest well-defined behaviour to PHP's cast
        f.trunc() as i64
    }
}

/// PHP `intval()` for numeric values.
pub fn intval(v: &Value) -> Value {
    let n = match v {
        Value::Number(n) => n.as_i64().unwrap_or_else(|| f64_to_i64(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => match parse_numeric_str(s) {
            Some(n) => n.as_i64().unwrap_or_else(|| f64_to_i64(n.as_f64().unwrap_or(0.0))),
            None => 0,
        },
        Value::Bool(b) => i64::from(*b),
        _ => 0,
    };
    Value::from(n)
}

/// PHP `floatval()` for numeric values.
pub fn floatval(v: &Value) -> Value {
    let f = match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => parse_numeric_str(s).and_then(|n| n.as_f64()).unwrap_or(0.0),
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => 0.0,
    };
    Number::from_f64(f).map_or(Value::Null, Value::Number)
}

/// PHP's `(string)` cast. Arrays become "Array", as PHP does (with a warning).
pub fn to_php_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(true) => "1".into(),
        Value::Bool(false) => String::new(),
        Value::Number(n) => number_to_php_string(n),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => "Array".into(),
    }
}

fn number_to_php_string(n: &Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    if f.fract() == 0.0 && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

/// `null == $value` in PHP.
pub fn loosely_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// PHP `empty()`.
pub fn is_empty(v: &Value) -> bool {
    match v {
        Value::String(s) => s.is_empty() || s == "0",
        other => loosely_null(other),
    }
}

/// opis `Helper::getJsonType()`: numbers without a fraction are integers.
pub fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                if f.is_finite() && f.fract() == 0.0 {
                    "integer"
                } else {
                    "number"
                }
            }
        }
    }
}

/// opis `Helper::equals()`: numbers compare by value, objects regardless of key order.
pub fn json_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(i), Some(j)) = (x.as_i64(), y.as_i64()) {
                i == j
            } else {
                x.as_f64() == y.as_f64()
            }
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_equals(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_equals(v, w))),
        _ => a == b,
    }
}

/// Reads `$array[$key]` from a JSON value that stands for a PHP array.
pub fn array_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => map.get(key),
        Value::Array(list) => key.parse::<usize>().ok().and_then(|i| list.get(i)),
        _ => None,
    }
}

/// The keys of a JSON value that stands for a PHP array.
pub fn array_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Object(map) => map.keys().cloned().collect(),
        Value::Array(list) => (0..list.len()).map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_strings() {
        assert!(is_numeric(&json!("12")));
        assert!(is_numeric(&json!(" 12")));
        assert!(is_numeric(&json!("12 ")));
        assert!(is_numeric(&json!("1.5")));
        assert!(is_numeric(&json!(".5")));
        assert!(is_numeric(&json!("1e3")));
        assert!(is_numeric(&json!("-3")));
        assert!(!is_numeric(&json!("abc")));
        assert!(!is_numeric(&json!("1e")));
        assert!(!is_numeric(&json!("")));
        assert!(!is_numeric(&json!(".")));
        assert!(!is_numeric(&json!("0x1A")));
        assert_eq!(intval(&json!("1.9")), json!(1));
        assert_eq!(intval(&json!("1e3")), json!(1000));
        assert_eq!(floatval(&json!("2")), json!(2.0));
    }

    #[test]
    fn types() {
        assert_eq!(json_type(&json!(1.0)), "integer");
        assert_eq!(json_type(&json!(1.5)), "number");
        assert_eq!(json_type(&json!(3)), "integer");
        assert!(json_equals(&json!(1), &json!(1.0)));
        assert!(json_equals(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1})));
    }

    #[test]
    fn strings() {
        assert_eq!(to_php_string(&json!(5)), "5");
        assert_eq!(to_php_string(&json!(1.5)), "1.5");
        assert_eq!(to_php_string(&json!(true)), "1");
        assert_eq!(to_php_string(&json!([1])), "Array");
    }
}
