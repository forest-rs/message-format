// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::vec::Vec;
use core::fmt;

use super::{CatalogBuilder, Message, SourceInfo, SourceSpan, analysis::collect_arguments};

/// A caller argument read by a translation but absent from the reference message.
///
/// Locations identify the whole message in its container. Each source ID
/// belongs to the catalog that supplied it.
#[derive(Debug, PartialEq, Eq)]
pub struct UnexpectedArgument<'a> {
    /// Message ID shared by the two catalogs.
    pub message_id: &'a str,
    /// Unexpected argument name without the `$` prefix.
    pub argument: &'a str,
    /// Names used by the reference message, in lexical order.
    pub reference_arguments: Vec<&'a str>,
    /// Translation source and message span, if supplied by the adapter.
    pub translation: Option<(&'a SourceInfo, &'a SourceSpan)>,
    /// Reference source and message span, if supplied by the adapter.
    pub reference: Option<(&'a SourceInfo, &'a SourceSpan)>,
}

fn write_location(
    f: &mut fmt::Formatter<'_>,
    source: &SourceInfo,
    span: &SourceSpan,
) -> fmt::Result {
    f.write_str(&source.name)?;
    if let (Some(line), Some(column)) = (span.line, span.column) {
        write!(f, ":{line}:{column}")?;
    }
    Ok(())
}

impl fmt::Display for UnexpectedArgument<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some((source, span)) = self.translation {
            write_location(f, source, span)?;
            f.write_str(": ")?;
        }
        writeln!(
            f,
            "message {:?} uses unexpected argument ${}",
            self.message_id, self.argument
        )?;
        if let Some((source, span)) = self.reference {
            write_location(f, source, span)?;
            f.write_str(": ")?;
        }
        if self.reference_arguments.is_empty() {
            return f.write_str("reference message uses no arguments");
        }
        f.write_str("reference message uses")?;
        for name in &self.reference_arguments {
            write!(f, " ${name}")?;
        }
        Ok(())
    }
}

impl CatalogBuilder {
    /// Find arguments a translation adds to messages shared with `reference`.
    ///
    /// Call on the translated catalog before [`Self::compile`]. The check is
    /// opt-in and borrows the parsed messages. It inspects every branch,
    /// including function and markup options, and excludes local bindings.
    /// Each unexpected name is reported once per message, in lexical order.
    ///
    /// A regional catalog may omit messages or use fewer arguments. IDs
    /// present in only one catalog are ignored. This compares names only.
    /// Compile both catalogs to check validity and uniqueness of message IDs.
    ///
    /// ```
    /// use message_format::compiler::{CatalogBuilder, ResourceInput, SourceKind};
    /// let mut parent = CatalogBuilder::new();
    /// parent.add_resource_input(ResourceInput::new("fr", SourceKind::Generated)
    ///     .message("welcome", "Bonjour {$name}").message("help", "Aide"))?;
    /// let mut region = CatalogBuilder::new();
    /// region.add_resource_input(ResourceInput::new("fr-CA", SourceKind::Generated)
    ///     .message("welcome", "Allô {$user}"))?;
    /// let issues = region.unexpected_arguments(&parent);
    /// assert_eq!(issues.len(), 1);
    /// assert_eq!(issues[0].argument, "user");
    /// assert_eq!(issues[0].reference_arguments, ["name"]);
    /// # Ok::<(), message_format::compiler::BuildError>(())
    /// ```
    #[must_use]
    pub fn unexpected_arguments<'a>(&'a self, reference: &'a Self) -> Vec<UnexpectedArgument<'a>> {
        let mut messages: Vec<_> = reference.messages.iter().collect();
        messages.sort_unstable_by_key(|message| &message.id);
        let mut issues = Vec::new();
        let mut allowed = Vec::new();
        let mut actual = Vec::new();
        for translation in &self.messages {
            let Ok(index) = messages.binary_search_by(|message| message.id.cmp(&translation.id))
            else {
                continue;
            };
            let original = messages[index];
            collect_arguments(&translation.parts, &mut actual);
            if actual.is_empty() {
                continue;
            }
            collect_arguments(&original.parts, &mut allowed);
            for &argument in &actual {
                if allowed.binary_search(&argument).is_err() {
                    issues.push(UnexpectedArgument {
                        message_id: &translation.id,
                        argument,
                        reference_arguments: allowed.clone(),
                        translation: self.location(translation),
                        reference: reference.location(original),
                    });
                }
            }
        }
        issues
    }

    fn location<'a>(&'a self, message: &'a Message) -> Option<(&'a SourceInfo, &'a SourceSpan)> {
        let span = message.origin.as_ref()?;
        let source = self.sources.get(span.source_id.0 as usize)?;
        Some((source, span))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{MessageResource, ResourceInput, SourceKind};
    use alloc::string::ToString;

    fn catalog(label: &str, source: &str) -> CatalogBuilder {
        let mut builder = CatalogBuilder::new();
        let input = ResourceInput::new(label, SourceKind::Generated).resource(
            MessageResource::new("greeting", source).origin(
                crate::compiler::ResourceSpan::from_source("🙂\n  text", 7..11),
            ),
        );
        builder.add_resource_input(input).unwrap();
        builder
    }

    #[test]
    fn compares_external_names_across_branches_options_and_markup() {
        let parent = catalog("parent", "{$kind} {$amount}");
        let child = catalog(
            "child",
            concat!(
                ".input {$kind :string}\n",
                ".local $copy = {$amount}\n",
                ".match $kind\n",
                "a {{{#link href=$url}{$copy :number minimumFractionDigits=$digits}{/link}}}\n",
                "* {{{ $other } { $other }}}",
            ),
        );
        let issues = child.unexpected_arguments(&parent);
        let names: Vec<_> = issues.iter().map(|issue| issue.argument).collect();
        assert_eq!(names, ["digits", "other", "url"]);
        assert_eq!(issues[0].reference_arguments, ["amount", "kind"]);
        assert_eq!(
            issues[0].to_string(),
            "child:2:3: message \"greeting\" uses unexpected argument $digits\nparent:2:3: reference message uses $amount $kind"
        );
        child.compile().into_result().unwrap();
    }

    #[test]
    fn permits_partial_catalogs_and_omitted_arguments() {
        let mut parent = catalog("parent", "{$name} {$title}");
        parent
            .add_message(Message::builder("help").text("Help").build())
            .unwrap();
        let mut child = catalog("child", ".local $alias = {$name}\n{{Bonjour {$alias}}}");
        child
            .add_message(Message::builder("other").var("only_here").build())
            .unwrap();
        assert!(child.unexpected_arguments(&parent).is_empty());
        child.compile().into_result().unwrap();
    }

    #[test]
    fn reports_an_argument_even_when_the_reference_is_literal() {
        let parent = catalog("parent", "Hello");
        let child = catalog("child", ".input {$new :string}\n.match $new\n* {{Hello}}");
        let issues = child.unexpected_arguments(&parent);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].argument, "new");
        assert!(issues[0].reference_arguments.is_empty());
    }
}
