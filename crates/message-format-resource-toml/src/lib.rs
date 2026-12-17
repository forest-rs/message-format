// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! TOML resource adapter for [`message_format::compiler::ResourceInput`].

use std::fmt;

use message_format::compiler::{MessageResource, ResourceInput, ResourceSpan, SourceKind};
use toml::de::{DeTable, DeValue};

/// Parse one project-owned TOML resource container into a compiler [`ResourceInput`].
///
/// Each message contains decoded MF2 text. Its origin covers the quoted TOML
/// value in the original source, including delimiters and escape sequences.
///
/// Use inline values
///
/// ```toml
/// [messages]
/// "app.title" = "Example App"
/// ```
///
/// or structured entries
///
/// ```toml
/// [messages."cart.items"]
/// value = "{ $count :number } items"
/// description = "Number of items in the cart"
/// ```
pub fn parse_resource_toml(
    name: impl Into<String>,
    source: &str,
) -> Result<ResourceInput, ResourceTomlError> {
    #[cfg(feature = "profiling")]
    profiling::function_scope!();
    let parsed = DeTable::parse(source).map_err(|err| ResourceTomlError::from_toml(source, err))?;
    let Some(DeValue::Table(messages)) = parsed
        .into_inner()
        .remove("messages")
        .map(toml::Spanned::into_inner)
    else {
        return Err(ResourceTomlError::MissingMessages);
    };
    if messages.is_empty() {
        return Err(ResourceTomlError::MissingMessages);
    }

    let mut input = ResourceInput::new(name, SourceKind::Other(String::from("resource-toml")));
    input.resources.reserve_exact(messages.len());
    for (id, entry) in messages {
        let id = id.into_inner().into_owned();
        let (text, origin) = message_value_from_entry(source, &id, entry)?;
        input
            .resources
            .push(MessageResource::new(id, text).origin(origin));
    }
    input.locate_origins(source);
    Ok(input)
}

fn message_value_from_entry(
    source: &str,
    message_id: &str,
    entry: toml::Spanned<DeValue<'_>>,
) -> Result<(String, ResourceSpan), ResourceTomlError> {
    let invalid = |detail, range| {
        ResourceTomlError::invalid_entry(
            message_id,
            detail,
            Some(ResourceSpan::from_source(source, range)),
        )
    };
    let span = entry.span();
    let mut table = match entry.into_inner() {
        DeValue::String(text) => return Ok((text.into_owned(), span.into())),
        DeValue::Table(table) => table,
        _ => return Err(invalid("entry must be a string or table", span)),
    };
    let value = table
        .remove("value")
        .ok_or_else(|| invalid("structured entry must define a string `value` field", span))?;
    let span = value.span();
    match value.into_inner() {
        DeValue::String(text) => Ok((text.into_owned(), span.into())),
        _ => Err(invalid("`value` must be a string", span)),
    }
}

/// A failure from [`parse_resource_toml`]. Use [`Self::span`] to highlight the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceTomlError {
    /// TOML decoding failed.
    InvalidToml {
        /// Human-readable parse detail.
        detail: String,
        /// Exact parser location when available.
        span: Option<ResourceSpan>,
    },
    /// The parsed document did not define any messages.
    MissingMessages,
}

impl ResourceTomlError {
    fn from_toml(source: &str, error: toml::de::Error) -> Self {
        Self::InvalidToml {
            detail: error.to_string(),
            span: error
                .span()
                .map(|span| ResourceSpan::from_source(source, span)),
        }
    }

    fn invalid_entry(message_id: &str, detail: &'static str, span: Option<ResourceSpan>) -> Self {
        Self::InvalidToml {
            detail: format!("invalid message entry {message_id:?}: {detail}"),
            span,
        }
    }

    /// Exact parser span when the adapter could determine one.
    #[must_use]
    pub fn span(&self) -> Option<&ResourceSpan> {
        match self {
            Self::InvalidToml { span, .. } => span.as_ref(),
            Self::MissingMessages => None,
        }
    }
}

impl fmt::Display for ResourceTomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidToml { detail, .. } => {
                write!(f, "invalid TOML resource document: {detail}")
            }
            Self::MissingMessages => {
                write!(f, "resource document must define at least one message")
            }
        }
    }
}

impl std::error::Error for ResourceTomlError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resource_toml_supports_inline_and_structured_entries() {
        let input = parse_resource_toml(
            "app.toml",
            r#"
[messages]
"app.title" = "Example App"

[messages."cart.items"]
value = "{ $count :number } items"
description = "Number of items in the cart"
"#,
        )
        .expect("parse");

        assert_eq!(input.name, "app.toml");
        assert_eq!(input.kind, SourceKind::Other(String::from("resource-toml")));
        assert_eq!(input.resources.len(), 2);
        assert_eq!(input.resources[0].id, "app.title");
        assert_eq!(input.resources[0].source, "Example App");
        assert_eq!(
            input.resources[0]
                .origin
                .as_ref()
                .expect("inline origin")
                .line,
            Some(3)
        );
        assert_eq!(
            input.resources[0]
                .origin
                .as_ref()
                .expect("inline origin")
                .column,
            Some(15)
        );
        assert_eq!(input.resources[1].id, "cart.items");
        assert_eq!(input.resources[1].source, "{ $count :number } items");
        assert_eq!(
            input.resources[1]
                .origin
                .as_ref()
                .expect("structured origin")
                .line,
            Some(6)
        );
        assert_eq!(
            input.resources[1]
                .origin
                .as_ref()
                .expect("structured origin")
                .column,
            Some(9)
        );
    }

    #[test]
    fn parse_resource_toml_preserves_value_byte_spans() {
        let source = r#"
[messages]
"app.title" = "Example App"

[messages."cart.items"]
value = "{ $count :number } items"
"#;
        let input = parse_resource_toml("app.toml", source).expect("parse");

        let inline = input.resources[0].origin.as_ref().expect("inline origin");
        assert_eq!(
            &source[inline.byte_start..inline.byte_end],
            "\"Example App\""
        );

        let structured = input.resources[1]
            .origin
            .as_ref()
            .expect("structured origin");
        assert_eq!(
            &source[structured.byte_start..structured.byte_end],
            "\"{ $count :number } items\""
        );
    }

    #[test]
    fn origins_follow_the_encoded_values_in_mixed_tables() {
        let source = concat!(
            "[messages]\r\n",
            "\"z🙂\" = \"\\u00e9\"\r\n",
            "m = 'second'\r\n",
            "b = \"third\"\r\n",
            "d = \"fourth\"\r\n",
            "[messages.a]\r\n",
            "value = \"\"\"one\r\ntwo\"\"\"\r\n",
        );
        let input = parse_resource_toml("app.toml", source).expect("mixed entries");
        assert_eq!(input.resources.len(), 5);
        let find = |id: &str| input.resources.iter().find(|m| m.id == id).unwrap();
        let inline = find("z🙂");
        assert_eq!(inline.source, "é");
        let span = inline.origin.as_ref().unwrap();
        assert_eq!(&source[span.byte_start..span.byte_end], "\"\\u00e9\"");
        assert_eq!((span.line, span.column), (Some(2), Some(8)));
        let span = find("a").origin.as_ref().unwrap();
        assert_eq!(
            &source[span.byte_start..span.byte_end],
            "\"\"\"one\r\ntwo\"\"\""
        );
        assert_eq!((span.line, span.column), (Some(7), Some(9)));
    }

    #[test]
    fn invalid_structured_entry_points_to_the_field_or_table() {
        for (entry, token) in [
            ("{ value = 42 }", "42"),
            ("{ description = 'missing' }", "{ description = 'missing' }"),
        ] {
            let source = format!("[messages]\nitem = {entry}");
            let error = parse_resource_toml("app.toml", &source).unwrap_err();
            let span = error.span().expect("error span");
            assert_eq!(&source[span.byte_start..span.byte_end], token);
            assert_eq!(span.line, Some(2));
        }
    }

    #[test]
    fn parse_resource_toml_requires_messages() {
        let err = parse_resource_toml("empty.toml", "").expect_err("must fail");
        assert_eq!(err, ResourceTomlError::MissingMessages);
    }

    #[test]
    fn parse_resource_toml_invalid_entry_carries_span() {
        let err = parse_resource_toml(
            "app.toml",
            r#"
[messages]
"app.title" = 42
"#,
        )
        .expect_err("must fail");

        match err {
            ResourceTomlError::InvalidToml { span, .. } => {
                let span = span.expect("span");
                assert_eq!(span.line, Some(3));
                assert_eq!(span.column, Some(15));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn parse_resource_toml_syntax_error_carries_span() {
        let err = parse_resource_toml("broken.toml", "[messages").expect_err("must fail");
        match err {
            ResourceTomlError::InvalidToml { span, .. } => {
                let span = span.expect("span");
                assert_eq!(span.line, Some(1));
                assert_eq!(span.column, Some(10));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
