// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use core::fmt::{self, Write};

use super::CatalogBuilder;
use crate::common::text::normalized_name;

/// Generate a `messages!` declaration from a source catalog in `build.rs`.
///
/// Generation needs only `compile`. Enable `icu` in the application that
/// includes the generated code.
///
/// Generate once from the complete source locale. A translation can reorder
/// or omit inputs without changing the Rust API. Check translations with
/// [`CatalogBuilder::unexpected_arguments`] or [`CatalogBuilder::check_inputs`].
///
/// ```
/// use message_format::compiler::{CatalogBuilder, ResourceInput, RustMessages, SourceKind};
///
/// let mut source = CatalogBuilder::new();
/// source.add_resource_input(ResourceInput::new("en", SourceKind::Generated)
///     .message("cart.items", "{$count :number} items")
///     .message("cart.owner", "For {$user-name}"))?;
/// let code = RustMessages::new("Cart")
///     .strip_prefix("cart.")
///     .argument_type("count", "i64")
///     .generate(&source)?;
/// assert!(code.contains("items, items_to(count: i64)"));
/// assert!(code.contains(r#"owner, owner_to(user_name as "user-name": &str)"#));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Write the result to `OUT_DIR` alongside the compiled catalogs. In the
/// application, `include!(concat!(env!("OUT_DIR"), "/cart.rs"));` provides
/// `Cart::new(formatter)`, `cart.items(3)?` for strict text and
/// `cart.items_to(3, &mut sink, None)?` for streaming with optional diagnostics.
/// Only the build dependency needs the `compile` feature.
///
/// Each instance stores one binding per message inline. Use a separate
/// source catalog for each group of messages used together. See the
/// [embedded example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog).
#[derive(Debug, Clone)]
#[must_use]
pub struct RustMessages<'a> {
    name: &'a str,
    prefixes: Vec<&'a str>,
    methods: BTreeMap<&'a str, (&'a str, bool)>,
    types: BTreeMap<String, (&'a str, bool)>,
}

impl<'a> RustMessages<'a> {
    /// Name the public struct to generate. Use an ASCII Rust identifier.
    pub fn new(name: &'a str) -> Self {
        Self {
            name,
            prefixes: Vec::new(),
            methods: BTreeMap::new(),
            types: BTreeMap::new(),
        }
    }

    /// Remove the longest matching prefix before deriving a method name.
    /// All messages are included, even when no prefix matches.
    pub fn strip_prefix(mut self, prefix: &'a str) -> Self {
        self.prefixes.push(prefix);
        self
    }

    /// Choose a Rust method name for one full message ID, overriding prefix removal.
    pub fn rename(mut self, id: &'a str, method: &'a str) -> Self {
        self.methods.insert(id, (method, false));
        self
    }

    /// Set the Rust type for this MF2 argument name (without `$`) in every message.
    ///
    /// Inputs default to `&str`. An annotation like `:number` can accept several
    /// Rust types, so the generator never guesses. Supply trusted Rust type
    /// syntax such as `i64` or `message_format::Decimal` from your build script.
    /// Rust checks that the type converts into [`Value`](crate::Value).
    pub fn argument_type(mut self, name: &str, ty: &'a str) -> Self {
        self.types
            .insert(normalized_name(name).into_owned(), (ty, false));
        self
    }

    /// Emit Rust source without performing I/O. Compile the catalog separately
    /// to validate the messages. The runtime crate must be in scope as `message_format`.
    ///
    /// Method names use lowercase ASCII, separating words at punctuation and
    /// lowercase-to-uppercase transitions. Non-ASCII characters are encoded
    /// by code point. Leading digits get an underscore prefix. Keywords
    /// and reserved names get a trailing underscore.
    /// A collision with another method, including a streaming method ending in
    /// `_to`, requires an explicit [rename](Self::rename).
    ///
    /// Argument order is lexical by NFC name, as in [`CatalogBuilder::message_arguments`].
    /// Check positional callers when renaming inputs of the same type.
    /// Rust parameter names are disambiguated with underscores. Bindings and
    /// `INPUTS` keep the original MF2 names.
    pub fn generate(mut self, source: &CatalogBuilder) -> Result<String, RustMessageError> {
        use RustMessageError as Error;
        if !identifier(self.name) {
            return Err(Error::InvalidIdentifier(self.name.into()));
        }
        let mut output = format!(
            "message_format::messages! {{\n    pub struct {} {{\n",
            self.name
        );
        let mut methods = BTreeMap::new();
        let mut parameters = Vec::new();
        for (id, args) in source.message_arguments() {
            let method = if let Some((name, used)) = self.methods.get_mut(id) {
                *used = true;
                let name = *name;
                if !identifier(name) || reserved(name) {
                    return Err(Error::InvalidIdentifier(name.into()));
                }
                String::from(name)
            } else {
                let stem = self
                    .prefixes
                    .iter()
                    .filter_map(|p| id.strip_prefix(p))
                    .min_by_key(|s| s.len())
                    .unwrap_or(id);
                rust_name(stem)
            };
            let stream = format!("{}_to", method.trim_end_matches('_'));
            write!(output, "        {method}, {stream}(").unwrap();
            for name in [method, stream] {
                if let Some(&other) = methods.get(&name) {
                    return Err(Error::Collision {
                        method: name,
                        first: String::from(other),
                        second: id.into(),
                    });
                }
                methods.insert(name, id);
            }
            parameters.clear();
            for arg in args {
                if !parameters.is_empty() {
                    output.push_str(", ");
                }
                let mut name = rust_name(arg);
                while parameters.contains(&name) {
                    name.push('_');
                }
                output.push_str(&name);
                if name != arg {
                    write!(output, " as {arg:?}").unwrap();
                }
                parameters.push(name);
                let ty = self.types.get_mut(normalized_name(arg).as_ref()).map_or(
                    "&str",
                    |(ty, used)| {
                        *used = true;
                        *ty
                    },
                );
                write!(output, ": {ty}").unwrap();
            }
            writeln!(output, ") => {id:?},").unwrap();
        }
        if methods.is_empty() {
            return Err(Error::EmptyCatalog);
        }
        if let Some((id, _)) = self.methods.into_iter().find(|(_, (_, used))| !used) {
            return Err(Error::UnknownMessage(id.into()));
        }
        if let Some((name, _)) = self.types.into_iter().find(|(_, (_, used))| !used) {
            return Err(Error::UnknownArgument(name));
        }
        output.push_str("    }\n}\n");
        Ok(output)
    }
}

/// A catalog or naming problem preventing Rust helper generation.
///
/// Returned by [`RustMessages::generate`].
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RustMessageError {
    /// No messages were supplied.
    EmptyCatalog,
    /// An explicit struct or method name is invalid or reserved.
    InvalidIdentifier(String),
    /// A method override names an absent message.
    UnknownMessage(String),
    /// A type override names an argument that no message uses.
    UnknownArgument(String),
    /// Two message IDs would generate the same Rust method.
    Collision {
        /// Conflicting text or streaming method.
        method: String,
        /// First message ID in catalog order.
        first: String,
        /// Second message ID in catalog order.
        second: String,
    },
}

impl fmt::Display for RustMessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCatalog => f.write_str("cannot generate helpers for an empty catalog"),
            Self::InvalidIdentifier(name) => {
                write!(f, "invalid or reserved Rust identifier {name:?}")
            }
            Self::UnknownMessage(id) => write!(f, "cannot rename unknown message {id:?}"),
            Self::UnknownArgument(name) => {
                write!(f, "no message uses argument ${name} with a type override")
            }
            Self::Collision {
                method,
                first,
                second,
            } if first == second => write!(f, "duplicate message ID {first:?} for method {method}"),
            Self::Collision {
                method,
                first,
                second,
            } => write!(
                f,
                "messages {first:?} and {second:?} both generate {method}(), use RustMessages::rename"
            ),
        }
    }
}

impl core::error::Error for RustMessageError {}

fn reserved(name: &str) -> bool {
    matches!(name, "new" | "set_fuel" | "INPUTS" | "__formatter")
}

fn identifier(name: &str) -> bool {
    const KEYWORDS: &str = "as break const continue crate else enum extern false fn for if impl in \
        let loop match mod move mut pub ref return self Self static struct super trait true type \
        unsafe use where while async await dyn abstract become box do final macro override priv \
        typeof unsized virtual yield try gen";
    !name.is_empty()
        && name != "_"
        && !name.as_bytes()[0].is_ascii_digit()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !KEYWORDS.split_ascii_whitespace().any(|word| word == name)
}

fn rust_name(source: &str) -> String {
    let mut name = String::with_capacity(source.len());
    let mut separator = false;
    let mut lower = false;
    for c in source.chars() {
        if c.is_ascii_alphanumeric() {
            if (name.is_empty() && c.is_ascii_digit())
                || separator
                || (lower && c.is_ascii_uppercase())
            {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        } else if c.is_ascii() {
            separator = !name.is_empty();
            continue;
        } else {
            write!(name, "_u{:x}", u32::from(c)).unwrap();
        }
        lower = c.is_ascii_lowercase();
        separator = false;
    }
    if name.is_empty() {
        name.push_str("message");
    }
    if !identifier(&name) || reserved(&name) {
        name.push('_');
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{ResourceInput, SourceKind};

    fn source(rows: &[(&str, &str)]) -> CatalogBuilder {
        let mut input = ResourceInput::new("en", SourceKind::Generated);
        for &(id, body) in rows {
            input = input.message(id, body);
        }
        let mut builder = CatalogBuilder::new();
        builder.add_resource_input(input).unwrap();
        builder
    }

    #[test]
    fn collisions_name_both_messages_and_can_be_resolved() {
        let builder = source(&[("cart.go", "Go"), ("cart.go-to", "Go to")]);
        let config = RustMessages::new("Cart").strip_prefix("cart.");
        assert_eq!(
            config.clone().generate(&builder),
            Err(RustMessageError::Collision {
                method: "go_to".into(),
                first: "cart.go".into(),
                second: "cart.go-to".into()
            })
        );
        let code = config
            .rename("cart.go-to", "navigate")
            .generate(&builder)
            .unwrap();
        assert!(code.contains(r#"navigate, navigate_to() => "cart.go-to""#));
    }

    #[test]
    fn names_and_types_follow_the_original_inputs() {
        let builder = source(&[("a.b.match", "{$type} {$user-id} {$user_id} {$café}")]);
        let code = RustMessages::new("Labels")
            .strip_prefix("a.")
            .strip_prefix("a.b.")
            .argument_type("cafe\u{301}", "i64")
            .generate(&builder)
            .unwrap();
        assert!(code.contains("match_, match_to("));
        assert!(code.contains(r#"as "café": i64, type_ as "type": &str"#));
        assert!(code.contains(r#"user_id as "user-id": &str, user_id_ as "user_id": &str"#));
    }

    #[test]
    fn catalog_text_only_appears_as_escaped_literals_or_identifiers() {
        let id = "7-day.PassCode\"\n}\\";
        let code = RustMessages::new("Labels")
            .generate(&source(&[(id, "body")]))
            .unwrap();
        assert!(
            code.contains(r#"_7_day_pass_code, _7_day_pass_code_to() => "7-day.PassCode\"\n}\\""#)
        );
        assert!(!code.contains("body"));
    }

    #[test]
    fn stale_and_invalid_configuration_fails_in_the_build_script() {
        let builder = source(&[("a", "{$n}")]);
        let config = RustMessages::new("Labels");
        assert_eq!(
            config.clone().generate(&source(&[])),
            Err(RustMessageError::EmptyCatalog)
        );
        assert_eq!(
            config.clone().rename("a", "new").generate(&builder),
            Err(RustMessageError::InvalidIdentifier("new".into()))
        );
        assert_eq!(
            config.clone().rename("b", "hello").generate(&builder),
            Err(RustMessageError::UnknownMessage("b".into()))
        );
        assert_eq!(
            config.argument_type("count", "i64").generate(&builder),
            Err(RustMessageError::UnknownArgument("count".into()))
        );
    }
}
