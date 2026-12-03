//! String formats validated natively: the formats opis/json-schema ships with, plus `password`,
//! which the middleware registered as "any string" because it only hints at UI.

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

use regex::Regex;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid built-in regex"))
}

/// Whether `name` is a built-in format for values of type `ty`.
pub fn is_builtin(ty: &str, name: &str) -> bool {
    ty == "string" && validate(name, "").is_some()
}

/// Validates a string against a built-in format; `None` when the format isn't built in.
pub fn validate(name: &str, value: &str) -> Option<bool> {
    Some(match name {
        "date" => date(value),
        "time" => time(value),
        "date-time" => date_time(value),
        "duration" => duration(value),
        "uri" => uri(value, false, false),
        "uri-reference" => uri(value, true, false),
        "iri" => uri(value, false, true),
        "iri-reference" => uri(value, true, true),
        "uri-template" => uri_template(value),
        "regex" => fancy_regex::Regex::new(value).is_ok(),
        "ipv4" => ipv4(value),
        "ipv6" => value.parse::<Ipv6Addr>().is_ok(),
        "uuid" => uuid(value),
        "email" => email(value, false),
        "idn-email" => email(value, true),
        "hostname" => hostname(value, false),
        "idn-hostname" => hostname(value, true),
        "json-pointer" => json_pointer(value),
        "relative-json-pointer" => relative_json_pointer(value),
        "password" => true,
        _ => return None,
    })
}

fn check_date(year: &str, month: &str, day: &str) -> bool {
    let (Ok(y), Ok(m), Ok(d)) = (year.parse::<u32>(), month.parse::<u32>(), day.parse::<u32>()) else {
        return false;
    };
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    y >= 1 && (1..=days).contains(&d)
}

fn date(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^(\d{4})-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])$")
        .captures(value)
        .is_some_and(|c| check_date(&c[1], &c[2], &c[3]))
}

fn time(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)^([01][0-9]|2[0-3]):([0-5][0-9]):([0-5][0-9]|60)(\.[0-9]+)?(Z|(\+|-)([01][0-9]|2[0-3]):([0-5][0-9]))?$",
    )
    .is_match(value)
}

fn date_time(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)^(\d{4})-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])T([01][0-9]|2[0-3]):([0-5][0-9]):([0-5][0-9]|60)(\.[0-9]+)?(Z|(\+|-)([01][0-9]|2[0-3]):([0-5][0-9]))?$",
    )
    .captures(value)
    .is_some_and(|c| check_date(&c[1], &c[2], &c[3]))
}

/// An ISO 8601 duration. opis made the leading `P` optional; it is required here.
fn duration(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)^P((((\d+D)|((\d+M(\d+D)?)|(\d+Y(\d+M(\d+D)?)?)))(T((\d+S)|(\d+M(\d+S)?)|(\d+H(\d+M(\d+S)?)?)))?)|(T((\d+S)|(\d+M(\d+S)?)|(\d+H(\d+M(\d+S)?)?)))|(\d+W))$",
    )
    .is_match(value)
}

fn uuid(value: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").is_match(value)
}

/// PHP's FILTER_VALIDATE_IP with FILTER_FLAG_IPV4: four decimal octets without leading zeros.
fn ipv4(value: &str) -> bool {
    value.parse::<Ipv4Addr>().is_ok()
}

/// Hostnames as opis' `Uri::isValidHost()` accepts them: IP literals or dot-separated labels.
fn hostname(value: &str, idn: bool) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    if let Some(inner) = value.strip_prefix('[') {
        return inner.strip_suffix(']').is_some_and(|ip| ip.parse::<Ipv6Addr>().is_ok());
    }
    if value.split('.').count() == 4
        && value
            .split('.')
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return ipv4(value);
    }
    value.split('.').all(|label| {
        let len = label.chars().count();
        (1..=63).contains(&len)
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || (idn && !c.is_ascii() && c.is_alphanumeric()))
    })
}

/// An approximation of PHP's FILTER_VALIDATE_EMAIL: a dot-atom or quoted local part of at most
/// 64 characters, and a hostname or bracketed IP literal.
fn email(value: &str, idn: bool) -> bool {
    let Some(at) = value.rfind('@') else { return false };
    let (local, domain) = (&value[..at], &value[at + 1..]);
    if local.is_empty() || local.len() > 64 || value.len() > 320 {
        return false;
    }
    let local_ok = if local.len() >= 2 && local.starts_with('"') && local.ends_with('"') {
        local[1..local.len() - 1].chars().all(|c| c != '"' && c != '\\' && !c.is_control())
    } else {
        !local.starts_with('.')
            && !local.ends_with('.')
            && !local.contains("..")
            && local
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c) || (idn && !c.is_ascii() && !c.is_control()))
    };
    if !local_ok {
        return false;
    }
    if let Some(literal) = domain.strip_prefix('[').and_then(|d| d.strip_suffix(']')) {
        return match literal.strip_prefix("IPv6:") {
            Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
            None => ipv4(literal),
        };
    }
    hostname(domain, idn)
}

/// RFC 3986 URIs, or IRIs (RFC 3987) when non-ASCII characters are allowed.
fn uri(value: &str, allow_relative: bool, iri: bool) -> bool {
    let allowed = |c: char| {
        c.is_ascii_alphanumeric()
            || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
            || (iri && !c.is_ascii() && !c.is_control() && !c.is_whitespace())
    };
    if !value.chars().all(allowed) {
        return false;
    }
    // Every `%` must start a percent-encoded octet
    let bytes = value.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'%' && !(bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)) {
            return false;
        }
    }
    static SCHEME: OnceLock<Regex> = OnceLock::new();
    let scheme = re(&SCHEME, r"^[A-Za-z][A-Za-z0-9+.\-]*:");
    let has_scheme = scheme.is_match(value);
    if !has_scheme && !allow_relative {
        return false;
    }
    // The fragment may hold `#` only once
    if value.matches('#').count() > 1 {
        return false;
    }
    let rest = if has_scheme {
        &value[value.find(':').unwrap_or(0) + 1..]
    } else {
        value
    };
    if let Some(authority) = rest.strip_prefix("//") {
        let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        let authority = &authority[..end];
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = if host_port.starts_with('[') {
            match host_port.find(']') {
                Some(close) => {
                    let port = &host_port[close + 1..];
                    if !(port.is_empty() || port.strip_prefix(':').is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))) {
                        return false;
                    }
                    &host_port[..=close]
                }
                None => return false,
            }
        } else {
            match host_port.rsplit_once(':') {
                Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
                Some(_) => return false,
                None => host_port,
            }
        };
        if host.starts_with('[') && host[1..host.len() - 1].parse::<Ipv6Addr>().is_err() && !host[1..].starts_with('v') {
            return false;
        }
    } else if !has_scheme {
        // A relative reference's first segment may not contain `:`
        let first = rest.split(['/', '?', '#']).next().unwrap_or("");
        if first.contains(':') {
            return false;
        }
    }
    true
}

fn uri_template(value: &str) -> bool {
    let mut open = false;
    for c in value.chars() {
        match c {
            '{' if open => return false,
            '{' => open = true,
            '}' if !open => return false,
            '}' => open = false,
            _ => {}
        }
    }
    !open
}

fn json_pointer(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    if !value.starts_with('/') {
        return false;
    }
    let bytes = value.as_bytes();
    bytes
        .iter()
        .enumerate()
        .all(|(i, b)| *b != b'~' || matches!(bytes.get(i + 1), Some(b'0' | b'1')))
}

fn relative_json_pointer(value: &str) -> bool {
    let digits = value.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || (digits > 1 && value.starts_with('0')) {
        return false;
    }
    let rest = &value[digits..];
    rest == "#" || json_pointer(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(validate("date", "2014-12-23"), Some(true));
        assert_eq!(validate("date", "2014-02-31"), Some(false));
        assert_eq!(validate("date", "2016-02-29"), Some(true));
        assert_eq!(validate("date-time", "2014-12-23T10:00:00Z"), Some(true));
        assert_eq!(validate("date-time", "2014-12-23t10:00:00.5+02:00"), Some(true));
        assert_eq!(validate("date-time", "2014-12-23 10:00:00"), Some(false));
        assert_eq!(validate("time", "10:00:00"), Some(true));
        assert_eq!(validate("duration", "P1Y2M"), Some(true));
        assert_eq!(validate("duration", "PT1H"), Some(true));
        assert_eq!(validate("duration", "P2W"), Some(true));
        assert_eq!(validate("duration", "1D"), Some(false));
        assert_eq!(validate("duration", "T1H"), Some(false));
        assert_eq!(validate("duration", "1W"), Some(false));
        assert_eq!(validate("unknown", "x"), None);
    }

    #[test]
    fn network() {
        assert_eq!(validate("email", "foo@bar.com"), Some(true));
        assert_eq!(validate("email", "aaaaa.com"), Some(false));
        assert_eq!(validate("email", "a..b@bar.com"), Some(false));
        assert_eq!(validate("ipv4", "127.0.0.1"), Some(true));
        assert_eq!(validate("ipv4", "256.0.0.1"), Some(false));
        assert_eq!(validate("ipv6", "::1"), Some(true));
        assert_eq!(validate("hostname", "example.com"), Some(true));
        assert_eq!(validate("hostname", "-bad.com"), Some(false));
        assert_eq!(validate("uri", "https://example.com/a?b#c"), Some(true));
        assert_eq!(validate("uri", "/relative"), Some(false));
        assert_eq!(validate("uri-reference", "/relative"), Some(true));
        assert_eq!(validate("uri", "http://exa mple.com"), Some(false));
        assert_eq!(validate("uuid", "123e4567-e89b-12d3-a456-426614174000"), Some(true));
        assert_eq!(validate("json-pointer", "/a~1b"), Some(true));
        assert_eq!(validate("json-pointer", "/a~2b"), Some(false));
        assert_eq!(validate("relative-json-pointer", "1/a"), Some(true));
        assert!(is_builtin("string", "password"));
        assert!(!is_builtin("integer", "date"));
    }
}
