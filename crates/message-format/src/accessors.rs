// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

/// Declare typed methods for a group of messages.
///
/// Each text method calls [`PreparedMessage::format`](crate::PreparedMessage::format).
/// The first call resolves the ID and argument names. Later calls reuse that
/// binding, stored inline in the generated struct. Use a small group for
/// messages that are often rendered together. Values must convert into [`Value`](crate::Value), so
/// borrowed strings need only live for one call.
///
/// Optionally add a second method name after a comma to stream to a
/// [sink](crate::parts::FormatSink). Both methods reuse the same binding.
/// The streaming method takes the same arguments followed by the sink and
/// optional diagnostics. Like [`PreparedMessage::stream_to`](crate::PreparedMessage::stream_to),
/// it preserves markup and metadata for structured sinks and can produce
/// partial output on error. Recoverable errors are reported through diagnostics.
///
/// ```
/// # #[cfg(feature = "compile")]
/// # {
/// use message_format::{Catalog, messages};
///
/// messages! {
///     struct Labels {
///         welcome, welcome_to(name: &str) => "main",
///         help() => "help",
///     }
/// }
///
/// let catalog = Catalog::compile_str(message_format::locale!("en"), "Hello { $name }!").unwrap();
/// let mut labels = Labels::new(catalog.formatter(&"en".parse().unwrap()).unwrap());
/// assert_eq!(labels.welcome("Ada").unwrap(), "Hello \u{2068}Ada\u{2069}!");
/// let mut text = String::new();
/// labels.welcome_to("Ada", &mut text, None).unwrap();
/// assert_eq!(text, labels.welcome("Ada").unwrap());
/// assert!(labels.help().is_err()); // Missing IDs fail only when called.
/// # }
/// ```
///
/// ```compile_fail
/// message_format::messages! {
///     struct Cart { items(count: i64) => "cart.items" }
/// }
/// fn render(cart: &mut Cart<'_>) {
///     cart.items("3").unwrap(); // The declared input is an integer.
/// }
/// ```
///
/// The declaration chooses the Rust types and parameter order. Parameter
/// names default to the Rust spelling. Use `user_id as "user-id": &str` to
/// bind a different MF2 spelling without the `$`. Method names `new`,
/// `set_fuel`, `INPUTS` and `__formatter` are reserved.
///
/// To keep `build.rs` compiler-only, enable `compile` and generate this
/// declaration with `message_format::compiler::RustMessages`. Expand the
/// generated code in the application with `icu` enabled.
///
/// If you share a handwritten declaration with `build.rs` to call
/// `builder.check_inputs(Labels::INPUTS)?`, enable both `compile` and `icu`
/// on the build dependency. Expanding this macro creates formatter methods.
/// See the [embedded example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog).
#[macro_export]
macro_rules! messages {
    ($vis:vis struct $name:ident {
        $($method:ident $(, $to:ident)? ($($arg:ident $(as $key:literal)?: $ty:ty),* $(,)?) => $id:literal),+ $(,)?
    }) => {
        /// Typed messages sharing one formatter and its locale fallback chain.
        $vis struct $name<'a> {
            __formatter: $crate::Formatter<'a>,
            $($method: ::core::option::Option<$crate::PreparedMessage<'a,
                { <[&str]>::len(&[$($crate::messages!(@key $arg $(as $key)?)),*]) }>>,)*
        }

        impl<'a> $name<'a> {
            /// Declared message IDs and argument names, in declaration order.
            pub const INPUTS: &'static [(&'static str, &'static [&'static str])] =
                &[$(($id, &[$($crate::messages!(@key $arg $(as $key)?)),*]),)*];

            /// Wrap a formatter, resolving each message on first use.
            pub fn new(formatter: $crate::Formatter<'a>) -> Self {
                Self { __formatter: formatter, $($method: ::core::option::Option::None,)* }
            }

            /// Set the VM fuel budget per call, including table key comparisons.
            pub fn set_fuel(&mut self, fuel: ::core::option::Option<u64>) {
                self.__formatter.set_fuel(fuel);
            }

            $(
                #[doc = ::core::concat!("Format `", $id, "`, rejecting incomplete output.")]
                pub fn $method(&mut self, $($arg: $ty),*)
                    -> ::core::result::Result<$crate::__String, $crate::FormatError>
                {
                    let binding = $crate::messages!(@bind self, $method, $id, $($arg $(as $key)?),*);
                    binding.format(&mut self.__formatter, &[$($arg.into()),*])
                }

                $crate::messages!(@stream [$($to)?] $method, $id, $($arg $(as $key)?: $ty),*);
            )*
        }
    };
    (@key $arg:ident as $key:literal) => { $key };
    (@key $arg:ident) => { ::core::stringify!($arg) };
    (@bind $this:ident, $method:ident, $id:literal, $($arg:ident $(as $key:literal)?),*) => {
        match &$this.$method {
            ::core::option::Option::Some(binding) => binding,
            ::core::option::Option::None => $this.$method.insert(
                $this.__formatter.prepare($id, [$($crate::messages!(@key $arg $(as $key)?)),*])?
            ),
        }
    };
    (@stream [] $($rest:tt)*) => {};
    (@stream [$to:ident] $method:ident, $id:literal, $($arg:ident $(as $key:literal)?: $ty:ty),*) => {
        #[doc = ::core::concat!("Stream `", $id, "` to a sink with optional diagnostics.")]
        pub fn $to(
            &mut self,
            $($arg: $ty,)*
            sink: &mut (impl $crate::parts::FormatSink + ?Sized),
            diagnostics: ::core::option::Option<&mut dyn $crate::parts::DiagnosticsSink>,
        ) -> ::core::result::Result<(), $crate::FormatError> {
            let binding = $crate::messages!(@bind self, $method, $id, $($arg $(as $key)?),*);
            binding.stream_to(&mut self.__formatter, &[$($arg.into()),*], sink, diagnostics)
        }
    };
}

#[cfg(all(test, feature = "compile"))]
mod tests {
    use crate::{
        Catalog,
        parts::{FormatFieldKind, FormatOption, FormatSink, FormattedValue},
    };
    use alloc::{string::String, vec::Vec};

    #[test]
    #[expect(
        unreachable_pub,
        reason = "the generated public methods are local to this test"
    )]
    fn typed_stream_preserves_markup_fields_and_recovery() {
        messages! {
            struct Labels {
                price, price_to(amount as "unit-price": &str) => "main",
                missing, missing_to() => "missing",
            }
        }
        #[derive(Default)]
        struct Parts(String);
        impl FormatSink for Parts {
            fn wants_structured_output(&self) -> bool {
                true
            }
            fn literal(&mut self, _: &str) {}
            fn expression(&mut self, _: &str) {}
            fn markup_open(&mut self, name: &str, _: &[FormatOption<'_>]) {
                self.0.push_str(name);
            }
            fn formatted_value(&mut self, value: &FormattedValue<'_>) {
                assert_eq!(value.fields[0].kind, FormatFieldKind::INTEGER);
                self.0.push_str(&value.fields[0].value);
            }
            fn markup_close(&mut self, name: &str, _: &[FormatOption<'_>]) {
                self.0.push_str(name);
            }
        }

        let catalog =
            Catalog::compile_str(crate::locale!("en"), "{#b}{$unit-price :number}{/b}").unwrap();
        let mut labels = Labels::new(catalog.formatter(&"en".parse().unwrap()).unwrap());
        let mut parts = Parts::default();
        let mut errors = Vec::new();
        labels
            .price_to("42", &mut parts as &mut dyn FormatSink, Some(&mut errors))
            .unwrap();
        assert_eq!(parts.0, "b42b");
        assert!(errors.is_empty());
        assert!(labels.price.is_some());
        assert!(labels.price("42").unwrap().contains("42"));
        assert!(labels.price("bad").is_err());
        labels
            .price_to("bad", &mut parts, Some(&mut errors))
            .unwrap();
        assert_eq!(errors.len(), 1);
        assert!(labels.missing_to(&mut parts, None).is_err());
        assert!(labels.missing().is_err());
        labels.set_fuel(Some(0));
        assert!(labels.price_to("42", &mut parts, None).is_err());
        assert_eq!(Labels::INPUTS[0], ("main", &["unit-price"][..]));
    }
}
