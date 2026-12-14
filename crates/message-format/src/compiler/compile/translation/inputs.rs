// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};
use core::fmt;

use super::{CatalogBuilder, collect_inputs, compare_names, names_are_nfc};

/// A difference between a catalog and the declarations passed to
/// [`CatalogBuilder::check_inputs`]. The error owns the names so that a
/// build script can return it after dropping the builder.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InputMismatch {
    /// The same message ID was declared more than once.
    DuplicateDeclaration(String),
    /// The catalog contains multiple messages with this ID.
    DuplicateMessage(String),
    /// The catalog and declarations cover different messages.
    Messages {
        /// Declared IDs absent from the catalog.
        missing: Vec<String>,
        /// Catalog IDs with no declaration.
        extra: Vec<String>,
    },
    /// A message reads a different set of arguments.
    Arguments {
        /// Message with the mismatch.
        message_id: String,
        /// Declared parameter names.
        expected: Vec<String>,
        /// Names read by the message, including all branches.
        found: Vec<String>,
    },
}

impl fmt::Display for InputMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateDeclaration(id) => write!(f, "duplicate message declaration {id:?}"),
            Self::DuplicateMessage(id) => write!(f, "duplicate message ID {id:?} in catalog"),
            Self::Messages { missing, extra } => {
                write!(f, "missing messages {missing:?}, extra messages {extra:?}")
            }
            Self::Arguments {
                message_id,
                expected,
                found,
            } => write!(
                f,
                "message {message_id:?} expects inputs {expected:?}, found {found:?}"
            ),
        }
    }
}

impl core::error::Error for InputMismatch {}

fn sorted_unique<'a, T>(
    rows: impl Iterator<Item = (&'a str, T)>,
    duplicate: fn(String) -> InputMismatch,
) -> Result<Vec<(&'a str, T)>, InputMismatch> {
    let mut rows: Vec<_> = rows.collect();
    rows.sort_unstable_by_key(|&(id, _)| id);
    if let Some(pair) = rows.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(duplicate(pair[0].0.into()));
    }
    Ok(rows)
}

fn absent_ids<T, U>(rows: &[(&str, T)], other: &[(&str, U)]) -> Vec<String> {
    rows.iter()
        .filter(|(id, _)| other.binary_search_by_key(id, |&(key, _)| key).is_err())
        .map(|(id, _)| String::from(*id))
        .collect()
}

impl CatalogBuilder {
    /// Check that the catalog exactly matches a [`messages!`](crate::messages)
    /// declaration or the inputs of a complete reference catalog.
    ///
    /// Message IDs must be unique and match exactly. Argument names are
    /// case-sensitive and compared in Unicode NFC, without the `$` prefix.
    /// Order does not matter. Declare each name once. This checks names
    /// across all branches. The caller chooses Rust types. Compile the
    /// catalog separately to validate the rest of the message.
    /// For translations that may omit messages or arguments, use
    /// [`Self::unexpected_arguments`] instead.
    ///
    /// Returns duplicate IDs first, then all missing and extra IDs, then
    /// the first argument mismatch in message ID order.
    ///
    /// ```
    /// use message_format::compiler::{CatalogBuilder, ResourceInput, SourceKind};
    /// message_format::messages! {
    ///     struct Labels { greet(name: &str) => "hello" }
    /// }
    /// let mut source = CatalogBuilder::new();
    /// source.add_resource_input(ResourceInput::new("en", SourceKind::Generated)
    ///     .message("hello", "Hello, {$name}!"))?;
    /// source.check_inputs(Labels::INPUTS)?;
    /// let mut translation = CatalogBuilder::new();
    /// translation.add_resource_input(ResourceInput::new("fr", SourceKind::Generated)
    ///     .message("hello", "Bonjour, {$name} !"))?;
    /// let inputs: Vec<_> = source.message_arguments().collect();
    /// translation.check_inputs(&inputs)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn check_inputs<'a>(
        &self,
        inputs: &[(&str, impl AsRef<[&'a str]>)],
    ) -> Result<(), InputMismatch> {
        let declared = sorted_unique(
            inputs.iter().map(|(id, names)| (*id, names.as_ref())),
            InputMismatch::DuplicateDeclaration,
        )?;
        let messages = sorted_unique(
            self.messages.iter().map(|m| (m.id.as_str(), m)),
            InputMismatch::DuplicateMessage,
        )?;
        if declared
            .iter()
            .map(|r| r.0)
            .ne(messages.iter().map(|r| r.0))
        {
            return Err(InputMismatch::Messages {
                missing: absent_ids(&declared, &messages),
                extra: absent_ids(&messages, &declared),
            });
        }

        let mut expected = Vec::new();
        let mut found = Vec::new();
        for ((id, names), (_, message)) in declared.into_iter().zip(messages) {
            collect_inputs(message, &mut found);
            if found == names {
                continue;
            }
            expected.clear();
            expected.extend_from_slice(names);
            if names_are_nfc(names) && names_are_nfc(&found) {
                expected.sort_unstable();
                if expected == found {
                    continue;
                }
            } else {
                expected.sort_unstable_by(|a, b| compare_names(a, b));
                if expected.len() == found.len()
                    && expected
                        .iter()
                        .zip(&found)
                        .all(|(a, b)| compare_names(a, b).is_eq())
                {
                    continue;
                }
            }
            return Err(InputMismatch::Arguments {
                message_id: id.into(),
                expected: expected.into_iter().map(String::from).collect(),
                found: found.into_iter().map(String::from).collect(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{ResourceInput, SourceKind};

    fn catalog() -> CatalogBuilder {
        let mut builder = CatalogBuilder::new();
        builder
            .add_resource_input(
                ResourceInput::new("fr", SourceKind::Generated)
                    .message("title", "Titre")
                    .message("order", "{#tag code=$code}{$café}{$cafe\u{301}}{/tag}"),
            )
            .unwrap();
        builder
    }

    #[test]
    fn checks_all_inputs_across_spelling_and_order_changes() {
        let builder = catalog();
        let schema: &[(&str, &[&str])] = &[("order", &["code", "cafe\u{301}"]), ("title", &[])];
        builder.check_inputs(schema).unwrap();
        builder
            .check_inputs(&builder.message_arguments().collect::<Vec<_>>())
            .unwrap();
        for names in [
            &["café"][..],
            &["café", "code", "extra"],
            &["cafe\u{301}", "café", "code"],
        ] {
            let error = builder
                .check_inputs(&[("title", &[][..]), ("order", names)])
                .unwrap_err();
            let InputMismatch::Arguments {
                message_id,
                expected,
                found,
            } = error
            else {
                panic!("{error}")
            };
            assert_eq!(message_id, "order");
            assert_eq!(expected.len(), names.len());
            assert_eq!(found, ["cafe\u{301}", "code"]);
        }
    }

    #[test]
    fn distinguishes_missing_extra_and_duplicate_ids() {
        let mut builder = catalog();
        let row = ("heading", &[][..]);
        assert_eq!(
            builder.check_inputs(&[row]),
            Err(InputMismatch::Messages {
                missing: alloc::vec!["heading".into()],
                extra: alloc::vec!["order".into(), "title".into()],
            })
        );
        assert_eq!(
            builder.check_inputs(&[row, row]),
            Err(InputMismatch::DuplicateDeclaration("heading".into()))
        );
        builder
            .add_resource_input(
                ResourceInput::new("more", SourceKind::Generated).message("title", "Titre"),
            )
            .unwrap();
        assert_eq!(
            builder.check_inputs(&[row]),
            Err(InputMismatch::DuplicateMessage("title".into()))
        );
    }
}
