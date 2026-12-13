// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

// The application owns the Rust method names, input types and argument order.
// The build script checks this same declaration against the source messages.
message_format::messages! {
    pub struct Messages {
        welcome(name: &str) => "welcome",
        help() => "help",
        items(count: i64) => "cart.items",
    }
}
