// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::vec::Vec;
use core::{cmp::Ordering, fmt};

use icu_normalizer::ComposingNormalizer;

use super::{CatalogBuilder, Message, SourceInfo, SourceSpan, analysis::collect_arguments};

mod inputs;
pub use inputs::InputMismatch;

/// A caller argument read by a translation but absent from the reference message.
///
/// Returned by [`CatalogBuilder::unexpected_arguments`].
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

fn compare_names(a: &str, b: &str) -> Ordering {
    let nfc = ComposingNormalizer::new_nfc();
    nfc.normalize_iter(a.chars())
        .cmp(nfc.normalize_iter(b.chars()))
}

// collect_arguments already sorted and deduplicated exact spellings.
fn names_are_nfc(names: &[&str]) -> bool {
    let nfc = ComposingNormalizer::new_nfc();
    names
        .iter()
        .all(|name| name.is_ascii() || nfc.is_normalized(name))
}

fn dedup_spellings(names: &mut Vec<&str>) {
    names.sort_unstable_by(|a, b| compare_names(a, b).then_with(|| a.cmp(b)));
    names.dedup_by(|a, b| compare_names(a, b).is_eq());
}

// Both lists are sorted and unique under the supplied comparison.
// Walk the reference once, consuming each match as we go.
fn retain_unexpected(
    actual: &mut Vec<&str>,
    mut allowed: &[&str],
    compare: impl Fn(&str, &str) -> Ordering,
) {
    actual.retain(|arg| {
        while let Some((name, rest)) = allowed.split_first() {
            match compare(name, arg) {
                Ordering::Less => allowed = rest,
                Ordering::Equal => {
                    allowed = rest;
                    return false;
                }
                Ordering::Greater => break,
            }
        }
        true
    });
}

// Compare normalized iterators only after a spelling mismatch. Keep a
// deterministic original spelling to point callers back to each source.
fn reconcile_spellings(actual: &mut Vec<&str>, allowed: &mut Vec<&str>) {
    let reference_is_nfc = names_are_nfc(allowed);
    let translation_is_nfc = names_are_nfc(actual);
    if reference_is_nfc && translation_is_nfc {
        return;
    }
    if !translation_is_nfc {
        dedup_spellings(actual);
    }
    if !reference_is_nfc {
        dedup_spellings(allowed);
    }
    retain_unexpected(actual, allowed, compare_names);
}

fn collect_inputs<'a>(message: &'a Message, names: &mut Vec<&'a str>) {
    collect_arguments(&message.parts, names);
    if names.len() > 1 && !names_are_nfc(names) {
        dedup_spellings(names);
    }
}

impl CatalogBuilder {
    /// Inspect each message ID and the caller argument names it reads.
    ///
    /// Use this before [compilation](Self::compile) to generate bindings or
    /// inspect a reference catalog. Messages appear in insertion order,
    /// including messages with no arguments. Each step collects a vector
    /// of names borrowed from the builder, without the `$` prefix.
    ///
    /// The list includes all branches, declarations, function options and
    /// markup options. Local bindings are excluded. Names are case-sensitive. As in
    /// [`Self::unexpected_arguments`], sorting and deduplication use Unicode
    /// Normalization Form C (NFC). For equivalent names the lexicographically
    /// first original spelling wins.
    ///
    /// An argument can be used on only one branch. Its presence here
    /// implies neither a required value on every call nor a Rust type.
    /// Compile the catalog to validate it, including uniqueness of IDs.
    ///
    /// ```
    /// use message_format::compiler::{CatalogBuilder, ResourceInput, SourceKind};
    ///
    /// let mut builder = CatalogBuilder::new();
    /// builder.add_resource_input(ResourceInput::new("en", SourceKind::Generated)
    ///     .message("welcome", "Hello, {$name}!")
    ///     .message("help", "Help"))?;
    /// let names: Vec<_> = builder.message_arguments().collect();
    /// assert_eq!(names, [("welcome", vec!["name"]), ("help", vec![])]);
    /// # Ok::<(), message_format::compiler::BuildError>(())
    /// ```
    pub fn message_arguments(&self) -> impl ExactSizeIterator<Item = (&str, Vec<&str>)> {
        self.messages.iter().map(|message| {
            let mut names = Vec::new();
            collect_inputs(message, &mut names);
            (message.id.as_str(), names)
        })
    }

    /// Find arguments a translation adds to messages shared with `reference`.
    ///
    /// Call on the translated catalog before [`Self::compile`]. The check is
    /// opt-in and borrows the parsed messages. It inspects every branch,
    /// including function and markup options, and excludes local bindings.
    /// Names are case-sensitive and compared in Unicode Normalization Form C
    /// (NFC), just like named arguments. Reports use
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
            if actual == allowed {
                continue;
            }
            retain_unexpected(&mut actual, &allowed, str::cmp);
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
        assert_eq!(
            child.message_arguments().next().unwrap().1,
            ["amount", "digits", "kind", "other", "url"]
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
    fn lists_inputs_in_message_order_with_one_spelling_per_name() {
        let mut builder = catalog("source", "{$é} {$z} {$e\u{301}} {$Z} {$é}");
        builder
            .add_message(Message::builder("about").text("About").build())
            .unwrap();
        let mut inputs = builder.message_arguments();
        assert_eq!(inputs.len(), 2);
        let (id, names) = inputs.next().unwrap();
        assert_eq!(id, "greeting");
        assert_eq!(names, ["Z", "z", "e\u{301}"]);
        let (id, names) = inputs.next().unwrap();
        assert_eq!(id, "about");
        assert!(names.is_empty());
    }

    #[test]
    fn reports_names_before_between_and_after_reference_arguments() {
        let parent = catalog("parent", "{$b} {$d} {$f} {$h}");
        let child = catalog("child", "{$a} {$d} {$e} {$h} {$i}");
        let issues = child.unexpected_arguments(&parent);
        let names: Vec<_> = issues.iter().map(|issue| issue.argument).collect();
        assert_eq!(names, ["a", "e", "i"]);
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
