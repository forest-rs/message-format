// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::vec::Vec;
use core::fmt;

use icu_normalizer::ComposingNormalizer;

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
    /// Reference argument spellings in lexical order by normalized name.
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

// Compare normalized iterators only after a spelling mismatch. Keep a
// deterministic original spelling to point callers back to each source.
fn reconcile_spellings(actual: &mut Vec<&str>, allowed: &mut Vec<&str>) {
    let nfc = ComposingNormalizer::new_nfc();
    let normalized = |name: &&str| name.is_ascii() || nfc.is_normalized(name);
    let reference_is_nfc = allowed.iter().all(normalized);
    let translation_is_nfc = actual.iter().all(normalized);
    if reference_is_nfc && translation_is_nfc {
        return;
    }
    let compare = |a: &str, b: &str| {
        nfc.normalize_iter(a.chars())
            .cmp(nfc.normalize_iter(b.chars()))
    };
    let dedup = |names: &mut Vec<&str>| {
        names.sort_unstable_by(|a, b| compare(a, b).then_with(|| a.cmp(b)));
        names.dedup_by(|a, b| compare(a, b).is_eq());
    };
    if !translation_is_nfc {
        dedup(actual);
    }
    if !reference_is_nfc {
        dedup(allowed);
    }
    actual.retain(|arg| allowed.binary_search_by(|name| compare(name, arg)).is_err());
}

impl CatalogBuilder {
    /// Find arguments a translation adds to messages shared with `reference`.
    ///
    /// Call on the translated catalog before [`Self::compile`]. The check is
    /// opt-in and borrows the parsed messages. It inspects every branch,
    /// including function and markup options, and excludes local bindings.
    /// Names are case-sensitive and compared in Unicode Normalization Form C
    /// (NFC), just like [named arguments](crate::MessageArgs). Reports use
    /// one original spelling per name, in lexical order by normalized name.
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
        let mut index = None;
        let mut issues = Vec::new();
        let mut allowed = Vec::new();
        let mut actual = Vec::new();
        for (i, translation) in self.messages.iter().enumerate() {
            // Parallel catalogs often have identical order. Build the lookup
            // table only if a message moves or a locale skips an entry.
            let original = match reference.messages.get(i) {
                Some(message) if message.id == translation.id => message,
                _ => {
                    let messages = index.get_or_insert_with(|| {
                        let mut messages: Vec<_> = reference.messages.iter().collect();
                        messages.sort_unstable_by_key(|message| &message.id);
                        messages
                    });
                    let Ok(pos) =
                        messages.binary_search_by(|message| message.id.cmp(&translation.id))
                    else {
                        continue;
                    };
                    messages[pos]
                }
            };
            collect_arguments(&translation.parts, &mut actual);
            if actual.is_empty() {
                continue;
            }
            collect_arguments(&original.parts, &mut allowed);
            actual.retain(|arg| allowed.binary_search(arg).is_err());
            if actual.is_empty() {
                continue;
            }
            reconcile_spellings(&mut actual, &mut allowed);
            for &argument in &actual {
                issues.push(UnexpectedArgument {
                    message_id: &translation.id,
                    argument,
                    reference_arguments: allowed.clone(),
                    translation: self.location(translation),
                    reference: reference.location(original),
                });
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
    fn compares_canonical_names_in_both_directions() {
        let parent = catalog("parent", "{$café} {$K}");
        let child = catalog("child", "{$cafe\u{301}} {$K}");
        assert!(child.unexpected_arguments(&parent).is_empty());
        assert!(parent.unexpected_arguments(&child).is_empty());
    }

    #[test]
    fn reports_each_name_once_with_its_source_spelling() {
        let parent = catalog("parent", "{$café} {$cafe\u{301}}");
        let child = catalog("child", "{$Café} {$Cafe\u{301}} {$café}");
        let issues = child.unexpected_arguments(&parent);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].argument, "Cafe\u{301}");
        assert_eq!(issues[0].reference_arguments, ["cafe\u{301}"]);
    }

    #[test]
    fn checks_message_ids_when_translations_change_order() {
        let mut parent = catalog("parent", "{$name}");
        parent
            .add_message(Message::builder("help").var("topic").build())
            .unwrap();
        let mut child = CatalogBuilder::new();
        child
            .add_message(Message::builder("help").var("topic").build())
            .unwrap();
        child
            .add_message(Message::builder("greeting").var("topic").build())
            .unwrap();
        let issues = child.unexpected_arguments(&parent);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].message_id, "greeting");
        assert_eq!(issues[0].reference_arguments, ["name"]);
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
