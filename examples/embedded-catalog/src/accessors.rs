// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Expand the application's message declarations into typed methods.

use message_format::{MessageFormatter, PreparedMessage, runtime::FormatError};

macro_rules! messages {
    ($($method:ident($($arg:ident: $ty:ty),*) => $id:literal,)*) => {
        pub(super) struct Messages<'a> {
            formatter: MessageFormatter<'a>,
            $($method: PreparedMessage<'a, { <[&str]>::len(&[$(stringify!($arg)),*]) }>,)*
        }

        impl<'a> Messages<'a> {
            pub(super) fn new(formatter: MessageFormatter<'a>) -> Result<Self, FormatError> {
                Ok(Self {
                    $($method: formatter.prepare($id, [$(stringify!($arg)),*])?,)*
                    formatter,
                })
            }

            $(
                pub(super) fn $method(&mut self, $($arg: $ty),*) -> Result<String, FormatError> {
                    self.$method.format_strict(&mut self.formatter, &[$($arg.into()),*])
                }
            )*
        }
    };
}

include!("../messages.rs");
