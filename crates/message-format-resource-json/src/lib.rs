// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! JSON resource adapters for [`message_format::compiler::ResourceInput`].
//!
//! JSON localization data is not one format. Different tools and ecosystems use
//! different object layouts, metadata conventions, and nesting rules. This
//! crate keeps that complexity at the adapter boundary by exposing explicit
//! JSON profiles instead of pretending all JSON resource files are
//! interchangeable.
//!
//! Currently supported profiles:
//!
//! - [`JsonProfile::Flat`]
//!   A top-level object mapping each message id directly to one MF2 message
//!   string.
//!   Example:
//!   ```json
//!   {
//!     "app.title": "Example App",
//!     "user.greeting": "Hello { $name }"
//!   }
//!   ```
//! - [`JsonProfile::Chrome`]
//!   A Chrome-style `messages.json` object whose top-level keys map to objects
//!   with a required `"message"` string and optional metadata such as
//!   `"description"` or `"placeholders"`.
//!   Example:
//!   ```json
//!   {
//!     "cart.items": {
//!       "message": "{ $count :number } items",
//!       "description": "Number of items in the cart"
//!     }
//!   }
//!   ```
//!
//! Both profiles preserve container provenance for the message-value string
//! token itself, so compiler source maps can point back to the exact JSON value
//! that produced each message.

use std::fmt;

use json_spanned_value::{ErrorExt, spanned::Value as JsonValue};
use message_format::compiler::{MessageResource, ResourceInput, ResourceSpan, SourceKind};

/// Supported JSON resource/container profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonProfile {
    /// A flat top-level object: `{ "id": "message" }`.
    Flat,
    /// A Chrome-style `messages.json` object with `{ "id": { "message": ... } }` entries.
    Chrome,
}

impl JsonProfile {
    fn source_kind(self) -> SourceKind {
        match self {
            Self::Flat => SourceKind::Other(String::from("resource-json-flat")),
            Self::Chrome => SourceKind::Other(String::from("resource-json-chrome")),
        }
    }
}

/// Parse a JSON resource/container using one explicit [`JsonProfile`].
pub fn parse_json_resource(
    name: impl Into<String>,
    source: &str,
    profile: JsonProfile,
) -> Result<ResourceInput, ResourceJsonError> {
    #[cfg(feature = "profiling")]
    profiling::function_scope!();
    let root: JsonValue = json_spanned_value::from_str(source)
        .map_err(|err| ResourceJsonError::from_json(source, err))?;
    let entries = root
        .into_span_object()
        .map_err(|root| ResourceJsonError::ExpectedObject {
            detail: String::from("top-level JSON value must be an object"),
            span: Some(span_from_json_value(source, &root)),
        })?;
    if entries.is_empty() {
        return Err(ResourceJsonError::MissingMessages);
    }

    let mut input = ResourceInput::new(name, profile.source_kind());
    for (id, value) in entries {
        let id = id.into_inner();
        let value = match profile {
            JsonProfile::Flat => value,
            JsonProfile::Chrome => chrome_message_entry(source, &id, value)?,
        };
        let text = match value.into_span_string() {
            Ok(text) => text,
            Err(value) => {
                let span = Some(span_from_json_value(source, &value));
                return Err(match profile {
                    JsonProfile::Flat => ResourceJsonError::ExpectedStringValue {
                        message_id: id,
                        span,
                    },
                    JsonProfile::Chrome => ResourceJsonError::ExpectedChromeMessageString {
                        message_id: id,
                        span,
                    },
                });
            }
        };
        let origin = ResourceSpan {
            byte_start: text.start(),
            byte_end: text.end(),
            line: None,
            column: None,
        };
        input
            .resources
            .push(MessageResource::new(id, text.into_inner()).origin(origin));
    }
    locate_messages(source, &mut input.resources);
    Ok(input)
}

/// Parse a flat JSON object like `{ "id": "message" }`.
#[must_use = "resource parsing results should be handled explicitly"]
pub fn parse_flat_json_resource(
    name: impl Into<String>,
    source: &str,
) -> Result<ResourceInput, ResourceJsonError> {
    #[cfg(feature = "profiling")]
    profiling::function_scope!();
    parse_json_resource(name, source, JsonProfile::Flat)
}

/// Parse a Chrome-style `messages.json` resource document.
#[must_use = "resource parsing results should be handled explicitly"]
pub fn parse_chrome_json_resource(
    name: impl Into<String>,
    source: &str,
) -> Result<ResourceInput, ResourceJsonError> {
    #[cfg(feature = "profiling")]
    profiling::function_scope!();
    parse_json_resource(name, source, JsonProfile::Chrome)
}

fn chrome_message_entry(
    source: &str,
    message_id: &str,
    value: JsonValue,
) -> Result<JsonValue, ResourceJsonError> {
    let mut object =
        value
            .into_span_object()
            .map_err(|value| ResourceJsonError::ExpectedObject {
                detail: format!("message entry {message_id:?} must be an object"),
                span: Some(span_from_json_value(source, &value)),
            })?;
    let Some(value) = object.get_mut().remove("message") else {
        return Err(ResourceJsonError::MissingChromeMessage {
            message_id: message_id.to_string(),
            span: Some(span_to_resource_span(source, object.start(), object.end())),
        });
    };
    Ok(value)
}

// Object iteration can follow key order. Sort only the references when
// necessary so diagnostics and the resource list keep their original order.
fn locate_messages(source: &str, messages: &mut [MessageResource]) {
    let count = messages.len();
    let ordered = messages.is_sorted_by_key(|m| m.origin.as_ref().map(|span| span.byte_start));
    let spans = messages.iter_mut().filter_map(|m| m.origin.as_mut());
    if ordered {
        locate_spans(source, spans);
    } else {
        let mut sorted = Vec::with_capacity(count);
        sorted.extend(spans);
        sorted.sort_unstable_by_key(|span| span.byte_start);
        locate_spans(source, sorted);
    }
}

// Visit each character at most once, even for a single-line JSON document.
fn locate_spans<'a>(source: &str, spans: impl IntoIterator<Item = &'a mut ResourceSpan>) {
    let (mut offset, mut line, mut column) = (0, 1, 1);
    for span in spans {
        for ch in source[offset..span.byte_start].chars() {
            if ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        span.line = Some(line);
        span.column = Some(column);
        offset = span.byte_start;
    }
}

fn span_to_resource_span(source: &str, byte_start: usize, byte_end: usize) -> ResourceSpan {
    let mut span = ResourceSpan {
        byte_start,
        byte_end,
        line: None,
        column: None,
    };
    locate_spans(source, [&mut span]);
    span
}

fn span_from_json_value(source: &str, value: &JsonValue) -> ResourceSpan {
    span_to_resource_span(source, value.start(), value.end())
}

/// JSON resource parse failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceJsonError {
    /// JSON decoding failed.
    InvalidJson {
        /// Human-readable parse detail.
        detail: String,
        /// Precise parser location when available.
        span: Option<ResourceSpan>,
    },
    /// Expected a JSON object in a specific position.
    ExpectedObject {
        /// Human-readable failure detail.
        detail: String,
        /// Span of the unexpected value when available.
        span: Option<ResourceSpan>,
    },
    /// The parsed document did not define any messages.
    MissingMessages,
    /// A flat JSON message value was not a string.
    ExpectedStringValue {
        /// Message id with the invalid value.
        message_id: String,
        /// Span of the invalid value when available.
        span: Option<ResourceSpan>,
    },
    /// A Chrome JSON message object was missing its `message` field.
    MissingChromeMessage {
        /// Message id with the missing field.
        message_id: String,
        /// Span of the containing message entry when available.
        span: Option<ResourceSpan>,
    },
    /// A Chrome JSON message object's `message` field was not a string.
    ExpectedChromeMessageString {
        /// Message id with the invalid field.
        message_id: String,
        /// Span of the invalid field value when available.
        span: Option<ResourceSpan>,
    },
}

impl ResourceJsonError {
    fn from_json(source: &str, error: impl fmt::Display + ErrorExt) -> Self {
        Self::InvalidJson {
            detail: error.to_string(),
            span: error.offset_within(source).map(|mut offset| {
                // A truncated string can point at the last byte of a multibyte
                // character. Anchor the diagnostic at the start of that character.
                while !source.is_char_boundary(offset) {
                    offset -= 1;
                }
                span_to_resource_span(source, offset, offset)
            }),
        }
    }

    /// Exact parser span when the adapter could determine one.
    #[must_use]
    pub fn span(&self) -> Option<&ResourceSpan> {
        match self {
            Self::InvalidJson { span, .. }
            | Self::ExpectedObject { span, .. }
            | Self::ExpectedStringValue { span, .. }
            | Self::MissingChromeMessage { span, .. }
            | Self::ExpectedChromeMessageString { span, .. } => span.as_ref(),
            Self::MissingMessages => None,
        }
    }
}

impl fmt::Display for ResourceJsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson { detail, .. } => {
                write!(f, "invalid JSON resource document: {detail}")
            }
            Self::ExpectedObject { detail, .. } => write!(f, "{detail}"),
            Self::MissingMessages => {
                write!(f, "resource document must define at least one message")
            }
            Self::ExpectedStringValue { message_id, .. } => {
                write!(f, "message {message_id:?} must map to a string value")
            }
            Self::MissingChromeMessage { message_id, .. } => {
                write!(
                    f,
                    "message {message_id:?} must define a string \"message\" field"
                )
            }
            Self::ExpectedChromeMessageString { message_id, .. } => {
                write!(
                    f,
                    "message {message_id:?} has a non-string \"message\" field"
                )
            }
        }
    }
}

impl std::error::Error for ResourceJsonError {}

#[cfg(test)]
mod tests {
    use super::*;
    use message_format::compiler::{CompileOptions, SourceId, SourceSpan, compile_resources};

    #[test]
    fn parse_json_resource_dispatches_flat_profile() {
        let input = parse_json_resource(
            "app.json",
            r#"{ "app.title": "Example App" }"#,
            JsonProfile::Flat,
        )
        .expect("parse");

        assert_eq!(
            input.kind,
            SourceKind::Other(String::from("resource-json-flat"))
        );
        assert_eq!(input.resources.len(), 1);
    }

    #[test]
    fn parse_json_resource_dispatches_chrome_profile() {
        let input = parse_json_resource(
            "app.json",
            r#"{ "app.title": { "message": "Example App" } }"#,
            JsonProfile::Chrome,
        )
        .expect("parse");

        assert_eq!(
            input.kind,
            SourceKind::Other(String::from("resource-json-chrome"))
        );
        assert_eq!(input.resources.len(), 1);
    }

    #[test]
    fn parse_flat_json_resource_reads_string_values_and_spans() {
        let source = r#"{ "app.title": "Example App", "user.greeting": "Hello { $name }" }"#;
        let input = parse_flat_json_resource("app.json", source).expect("parse");

        assert_eq!(
            input.kind,
            SourceKind::Other(String::from("resource-json-flat"))
        );
        assert_eq!(input.resources.len(), 2);
        assert_eq!(input.resources[0].id, "app.title");
        assert_eq!(input.resources[0].source, "Example App");
        let origin = input.resources[0].origin.as_ref().expect("origin");
        assert_eq!(
            &source[origin.byte_start..origin.byte_end],
            "\"Example App\""
        );
        assert_eq!(origin.line, Some(1));
        assert_eq!(origin.column, Some(16));
    }

    #[test]
    fn parse_chrome_json_resource_reads_message_field_and_spans() {
        let source = r#"
{
  "cart.items": {
    "message": "{ $count :number } items",
    "description": "Number of items in the cart"
  }
}
"#;
        let input = parse_chrome_json_resource("app.json", source).expect("parse");

        assert_eq!(
            input.kind,
            SourceKind::Other(String::from("resource-json-chrome"))
        );
        assert_eq!(input.resources.len(), 1);
        assert_eq!(input.resources[0].id, "cart.items");
        assert_eq!(input.resources[0].source, "{ $count :number } items");
        let origin = input.resources[0].origin.as_ref().expect("origin");
        assert_eq!(
            &source[origin.byte_start..origin.byte_end],
            "\"{ $count :number } items\""
        );
        assert_eq!(origin.line, Some(4));
        assert_eq!(origin.column, Some(16));
    }

    #[test]
    fn origins_follow_the_source_even_when_keys_are_out_of_order() {
        for (profile, source) in [
            (
                JsonProfile::Flat,
                "{\r\n\"z\":\"🙂\", \"a\":\"\\u00e9\",\n\"m\":\"last\"}",
            ),
            (
                JsonProfile::Chrome,
                "{\r\n\"z\":{\"message\":\"🙂\"}, \"a\":{\"message\":\"\\u00e9\"},\n\"m\":{\"message\":\"last\"}}",
            ),
        ] {
            let input = parse_json_resource("messages.json", source, profile).expect("parse");
            for entry in &input.resources {
                let (raw, decoded) = match entry.id.as_str() {
                    "z" => ("\"🙂\"", "🙂"),
                    "a" => ("\"\\u00e9\"", "é"),
                    "m" => ("\"last\"", "last"),
                    _ => unreachable!(),
                };
                assert_eq!(entry.source, decoded);
                let span = entry.origin.as_ref().expect("message span");
                assert_eq!(&source[span.byte_start..span.byte_end], raw);
                let before = &source[..span.byte_start];
                assert_eq!(span.line, Some(before.split('\n').count()));
                assert_eq!(
                    span.column,
                    Some(before.rsplit('\n').next().unwrap().chars().count() + 1)
                );
            }
        }
    }

    #[test]
    fn chrome_json_requires_message_field() {
        let err =
            parse_chrome_json_resource("app.json", r#"{ "app.title": { "description": "..." } }"#)
                .expect_err("must fail");
        match err {
            ResourceJsonError::MissingChromeMessage { message_id, span } => {
                assert_eq!(message_id, "app.title");
                let span = span.expect("span");
                assert_eq!(span.line, Some(1));
                assert!(span.column.is_some_and(|column| column > 10));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn chrome_json_requires_entries() {
        let err = parse_chrome_json_resource("empty.json", "{}").expect_err("must fail");
        assert_eq!(err, ResourceJsonError::MissingMessages);
    }

    #[test]
    fn flat_json_type_error_carries_value_span() {
        let err =
            parse_flat_json_resource("app.json", r#"{ "app.title": 42 }"#).expect_err("must fail");
        match err {
            ResourceJsonError::ExpectedStringValue { message_id, span } => {
                assert_eq!(message_id, "app.title");
                let span = span.expect("span");
                assert_eq!(span.line, Some(1));
                assert_eq!(span.column, Some(16));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn truncated_json_points_to_the_last_character() {
        let source = "{\r\n  \"id\": \"é🙂";
        let error = parse_flat_json_resource("app.json", source).expect_err("unterminated string");
        let span = error.span().expect("parser location");
        assert_eq!(&source[span.byte_start..], "🙂");
        assert_eq!(span.byte_end, span.byte_start);
        assert_eq!((span.line, span.column), (Some(2), Some(11)));
    }

    #[test]
    fn invalid_json_carries_parser_span() {
        let err = parse_flat_json_resource("app.json", "{").expect_err("must fail");
        match err {
            ResourceJsonError::InvalidJson { span, .. } => {
                let span = span.expect("span");
                assert_eq!(span.line, Some(1));
                assert_eq!(span.column, Some(1));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn parsed_json_resource_preserves_origin_through_compilation() {
        let input = parse_chrome_json_resource(
            "app.json",
            r#"{ "app.title": { "message": "Example App" } }"#,
        )
        .expect("parse");

        let compiled = compile_resources([input], CompileOptions::default())
            .into_result()
            .expect("compile");
        assert_eq!(
            compiled.source_map.messages[0].origin,
            Some(SourceSpan {
                source_id: SourceId(0),
                byte_start: 28,
                byte_end: 41,
                line: Some(1),
                column: Some(29),
            })
        );
    }
}
