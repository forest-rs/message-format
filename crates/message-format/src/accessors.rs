// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

/// Declare typed methods for a group of messages.
///
/// Each method calls [`PreparedMessage::format_strict`](crate::PreparedMessage::format_strict).
/// The first call resolves the ID and argument names. Later calls reuse that
/// binding, stored inline in the generated struct. Use a small group for
/// messages that are often rendered together. Values must convert into [`Value`](crate::runtime::Value), so
/// borrowed strings need only live for one call.
///
/// ```
/// # #[cfg(feature = "compile")]
/// # {
/// use message_format::{Catalog, messages};
///
/// messages! {
///     struct Labels {
///         welcome(name: &str) => "main",
///         help() => "help",
///     }
/// }
///
/// let catalog = Catalog::compile_str("Hello { $name }!").unwrap();
/// let mut labels = Labels::new(catalog.formatter_for_locale(&"en".parse().unwrap()).unwrap());
/// assert_eq!(labels.welcome("Ada").unwrap(), "Hello \u{2068}Ada\u{2069}!");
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
/// names must match MF2 inputs without the `$`. Method names `new`,
/// `set_fuel`, `INPUTS` and `__formatter` are reserved. To check names at build
/// time, include the same declaration in `build.rs` and compare
/// `Labels::INPUTS` (ID and argument names in declaration order) with
/// `CatalogBuilder::message_arguments()`. The macro itself does no I/O.
/// See the [embedded example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog).
#[macro_export]
macro_rules! messages {
    ($vis:vis struct $name:ident {
        $($method:ident($($arg:ident: $ty:ty),* $(,)?) => $id:literal),+ $(,)?
    }) => {
        /// Typed messages sharing one formatter and its locale fallback chain.
        $vis struct $name<'a> {
            __formatter: $crate::MessageFormatter<'a>,
            $($method: ::core::option::Option<$crate::PreparedMessage<'a,
                { <[&str]>::len(&[$(::core::stringify!($arg)),*]) }>>,)*
        }

        impl<'a> $name<'a> {
            /// Declared message IDs and argument names, in declaration order.
            pub const INPUTS: &'static [(&'static str, &'static [&'static str])] =
                &[$(($id, &[$(::core::stringify!($arg)),*]),)*];

            /// Wrap a formatter, resolving each message on first use.
            pub fn new(formatter: $crate::MessageFormatter<'a>) -> Self {
                Self { __formatter: formatter, $($method: ::core::option::Option::None,)* }
            }

            /// Set the VM fuel budget per call, including table key comparisons.
            pub fn set_fuel(&mut self, fuel: ::core::option::Option<u64>) {
                self.__formatter.set_fuel(fuel);
            }

            $(
                #[doc = ::core::concat!("Format `", $id, "`, rejecting incomplete output.")]
                pub fn $method(&mut self, $($arg: $ty),*)
                    -> ::core::result::Result<$crate::__String, $crate::runtime::FormatError>
                {
                    let binding = match &self.$method {
                        ::core::option::Option::Some(binding) => binding,
                        ::core::option::Option::None => self.$method.insert(
                            self.__formatter.prepare($id, [$(::core::stringify!($arg)),*])?
                        ),
                    };
                    binding.format_strict(&mut self.__formatter, &[$($arg.into()),*])
                }
            )*
        }
    };
}
