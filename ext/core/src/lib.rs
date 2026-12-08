//! OpenAPI validation core for the `openapi_validation` PHP extension.
//!
//! This crate has no PHP bindings, so it can be tested with a plain `cargo test`. It reproduces
//! the behaviour of the PHP libraries the middleware used before:
//!
//! - `hkarlstrom/openapi-reader`: loading the document, resolving `$ref`, matching request URIs
//!   against path templates and reading operations ([`spec`]).
//! - `opis/json-schema`: validating data and the shape of its errors ([`validator`], [`errors`]).
//! - The middleware's own schema helpers ([`schema`]) and validation steps ([`ops`]).
//!
//! Formats that PHP provides (custom formats and Respect validators) go through [`FormatHost`].

pub mod compile;
pub mod errors;
pub mod formats;
pub mod ops;
pub mod php;
pub mod schema;
pub mod spec;
pub mod tree;
pub mod validator;

pub use serde_json::{Map, Value};

/// The host aborted validation, for example because a PHP callback threw an exception that must
/// now propagate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Abort;

/// Formats implemented outside of Rust.
pub trait FormatHost {
    /// Called for a format that is neither built in nor registered yet. Returns whether the host
    /// can validate it from now on. The host may abort, e.g. to throw a missing format exception.
    fn resolve(&self, ty: &str, format: &str) -> Result<bool, Abort>;

    /// Validates a value against a format the host registered.
    fn validate(&self, ty: &str, format: &str, value: &Value) -> Result<bool, Abort>;
}

/// A host without formats of its own: only the built-in formats are validated.
pub struct NoFormats;

impl FormatHost for NoFormats {
    fn resolve(&self, _ty: &str, _format: &str) -> Result<bool, Abort> {
        Ok(false)
    }

    fn validate(&self, _ty: &str, _format: &str, _value: &Value) -> Result<bool, Abort> {
        Ok(true)
    }
}

/// An error in the shape the middleware returns: `name`, `code`, `value`, `in` and the keyword
/// arguments, in that order.
pub type ErrorMap = Map<String, Value>;
