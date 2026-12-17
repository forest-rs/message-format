// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::string::String;

use super::{Formatter, ResolvedMessage, strict_text};
use crate::{
    FormatError, Value,
    parts::{DiagnosticsSink, FormatSink},
    runtime::{self, Args, StrId},
};

/// A resolved message with a fixed argument order.
///
/// Create one with [`Formatter::prepare`]. It borrows the catalog,
/// leaving the formatter free to prepare and render other messages.
/// Supply exactly `N` values in the order used at preparation time. A
/// string slice in that array only needs to live for the rendering call.
///
/// The [cached money example](https://github.com/forest-rs/message-format/blob/main/wind_tunnel/examples/cached_money.rs)
/// reuses a binding with exact [`Decimal`](crate::Decimal) amounts and currency codes.
///
/// Reuse with the original formatter. As with [`ResolvedMessage`], a change
/// in the winning catalog or its position returns
/// [`FormatError::IncompatibleFormatter`]. Prepare the message again on the
/// new formatter so argument names bind to the correct translation.
#[derive(Clone, Copy, Debug)]
pub struct PreparedMessage<'a, const N: usize> {
    message: ResolvedMessage<'a>,
    ids: [Option<StrId>; N],
}

impl<'a> Formatter<'a> {
    /// Resolve a message and its argument names once for repeated rendering.
    ///
    /// Names follow the same rules as [`MessageArgs`](crate::MessageArgs).
    /// Extra arguments are ignored, allowing a translation to omit an input.
    /// If names are canonically equivalent, the last value wins. Missing
    /// inputs are diagnosed when the message uses them during rendering.
    ///
    /// Returns [`FormatError::UnknownMessageId`] if lookup fails.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::Catalog;
    ///
    /// let catalog = Catalog::compile_str(message_format::locale!("en"), "{$name} ({$code})").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let heading = fmt.prepare("main", ["name", "code"]).unwrap();
    /// for (name, code) in [("Apple", "A"), ("Pear", "P")] {
    ///     let text = heading.format(&mut fmt, &[name.into(), code.into()]).unwrap();
    ///     assert_eq!(text, format!("\u{2068}{name}\u{2069} (\u{2068}{code}\u{2069})"));
    /// }
    /// # }
    /// ```
    pub fn prepare<const N: usize>(
        &self,
        message_id: &str,
        names: [&str; N],
    ) -> Result<PreparedMessage<'a, N>, FormatError> {
        let message = self.resolve(message_id)?;
        Ok(PreparedMessage {
            message,
            ids: names.map(|name| message.catalog.program().argument_id(name)),
        })
    }
}

impl<const N: usize> PreparedMessage<'_, N> {
    /// Render best-effort text, as in [`Formatter::format_best_effort`].
    pub fn format_best_effort(
        &self,
        formatter: &mut Formatter<'_>,
        values: &[Value<'_>; N],
    ) -> Result<String, FormatError> {
        let mut out = String::new();
        self.stream_to(formatter, values, &mut out, None)?;
        Ok(out)
    }

    /// Reject incomplete output, as in [`Formatter::format`].
    pub fn format(
        &self,
        formatter: &mut Formatter<'_>,
        values: &[Value<'_>; N],
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.stream_to(formatter, values, out, Some(first)))
    }

    /// Stream output and optional diagnostics, as in [`Formatter::stream_to`].
    /// Recoverable errors can produce fallback text and `Ok(())`. A fatal error
    /// can leave partial output in the sink. Use [`Self::format`] for strict text.
    pub fn stream_to<S: FormatSink + ?Sized>(
        &self,
        formatter: &mut Formatter<'_>,
        values: &[Value<'_>; N],
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        let handle = self.message.checked_handle(formatter)?;
        let args = PreparedArgs {
            catalog: self.message.catalog.program(),
            ids: &self.ids,
            values,
        };
        formatter.inner.stream_to(handle, &args, sink, diagnostics)
    }
}

struct PreparedArgs<'a, const N: usize> {
    catalog: &'a runtime::Program,
    ids: &'a [Option<StrId>; N],
    values: &'a [Value<'a>; N],
}

impl<const N: usize> Args for PreparedArgs<'_, N> {
    fn get_ref(&self, key: StrId) -> Option<&runtime::Value<'_>> {
        if let Some(index) = self.ids.iter().rposition(|id| *id == Some(key)) {
            return Some(self.values[index].as_runtime());
        }
        let supplied = self
            .ids
            .iter()
            .zip(self.values)
            .rev()
            .filter_map(|(&id, value)| Some((id?, value.as_runtime())));
        self.catalog.equivalent_argument(key, supplied)
    }
}

#[cfg(all(test, feature = "compile"))]
mod tests {
    use super::*;
    use crate::Catalog;
    use crate::MessageArgs;

    #[test]
    fn preparation_binds_the_fallback_catalog_and_can_be_reused() {
        let regional = runtime::Program::compile_inputs(
            [crate::compiler::CompileInput {
                name: "ui",
                message_id: "other",
                source: "Other",
                kind: crate::compiler::SourceKind::MessageFormat,
            }],
            crate::compiler::CompileOptions::default(),
        )
        .unwrap()
        .0;
        let source = Catalog::compile_str(crate::locale!("en"), "{$name} ({$code})").unwrap();
        let fr: crate::Locale = "fr".parse().unwrap();
        let regional = Catalog::new(fr.clone(), regional);
        let mut fmt = Formatter::from_lookup(
            &fr,
            |locale| (*locale == fr).then_some(&regional),
            Some(&source),
        )
        .unwrap();
        let heading = fmt.prepare("main", ["code", "unused", "name"]).unwrap();
        let other = fmt.prepare("other", []).unwrap();
        for (name, code) in [("Apple", "A"), ("Pear", "P")] {
            let values = [code.into(), true.into(), name.into()];
            assert_eq!(
                heading.format(&mut fmt, &values).unwrap(),
                alloc::format!("\u{2068}{name}\u{2069} (\u{2068}{code}\u{2069})")
            );
            assert_eq!(other.format(&mut fmt, &[]).unwrap(), "Other");
        }
        assert!(matches!(
            fmt.prepare("absent", []),
            Err(FormatError::UnknownMessageId(_))
        ));
    }

    #[test]
    fn preparation_matches_named_binding_for_equivalent_names() {
        let catalog =
            Catalog::compile_str(crate::locale!("en"), "{$K} {$K} {$cafe\u{301}} {$café}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let names = ["K", "K", "café", "cafe\u{301}"];
        let values = [1_i64, 2, 3, 4].map(Value::from);
        let prepared = fmt.prepare("main", names).unwrap();
        let mut args = MessageArgs::new();
        for (name, value) in names.into_iter().zip(&values) {
            args.push(name, value.clone());
        }
        let text = prepared.format(&mut fmt, &values).unwrap();
        assert_eq!(
            text,
            "\u{2068}2\u{2069} \u{2068}2\u{2069} \u{2068}4\u{2069} \u{2068}4\u{2069}"
        );
        assert_eq!(text, fmt.format("main", &args).unwrap());
    }

    #[test]
    fn prepared_output_preserves_diagnostics_and_rejects_the_wrong_catalog() {
        let catalog = Catalog::compile_str(crate::locale!("en"), "Hi {$name}").unwrap();
        let en = "en".parse().unwrap();
        let mut fmt = catalog.formatter(&en).unwrap();
        let message = fmt.prepare("main", []).unwrap();
        let mut out = String::new();
        let mut errors = alloc::vec::Vec::new();
        message
            .stream_to(&mut fmt, &[], &mut out, Some(&mut errors))
            .unwrap();
        assert_eq!(out, "Hi \u{2068}{$name}\u{2069}");
        assert_eq!(errors, [FormatError::MissingArg("name".into())]);
        assert_eq!(
            message.format(&mut fmt, &[]),
            Err(FormatError::MissingArg("name".into()))
        );

        let other = Catalog::compile_str(crate::locale!("en"), "Unrelated").unwrap();
        let mut other_fmt = other.formatter(&en).unwrap();
        assert_eq!(
            message.format(&mut other_fmt, &[]),
            Err(FormatError::IncompatibleFormatter("main".into()))
        );
    }
}
