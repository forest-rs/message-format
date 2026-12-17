// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! High-level formatting wrappers around the bytecode VM.

use alloc::{boxed::Box, string::ToString, vec::Vec};
use core::fmt;

use crate::runtime::{
    catalog::Catalog,
    error::{FormatError, Trap},
    value::{Args, MessageArgs},
    vm::{DiagnosticsSink, FormatSink, Host, MessageHandle, VmState},
};

/// Execute catalog messages with caller-provided arguments and host functions.
///
/// Use [`Self::new`] to bind a [`Catalog`] to a [`Host`]. Pass the result
/// of [`Self::resolve`] to [`Self::format_to`] with [`MessageArgs`].
///
/// This example assumes a loaded catalog whose `"main"` message invokes a host
/// function and formats its result. A [`String`](alloc::string::String) collects
/// plain text. Implement [`FormatSink`] to receive markup or structured values.
///
/// ```rust,no_run
/// use message_format::runtime::{Catalog, FormatError, Formatter, HostFn, Value};
///
/// # fn render(catalog: &Catalog) -> Result<String, FormatError> {
/// let host = HostFn(|_fn_id, _args, _opts| Ok(Value::from("called")));
/// let mut formatter = Formatter::new(catalog, host)?;
/// let message = formatter.resolve("main")?;
/// let mut out = String::new();
/// formatter.format_to(message, &[], &mut out, None)?;
/// # Ok(out)
/// # }
/// ```
pub struct Formatter<'a, H: Host> {
    catalog: &'a Catalog,
    index: H::CatalogIndex,
    host: H,
    vm: VmState,
}

impl<H: Host> fmt::Debug for Formatter<'_, H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Formatter")
            .field("catalog", &self.catalog)
            .finish_non_exhaustive()
    }
}

impl<'a, H: Host> Formatter<'a, H> {
    /// Create a formatter for a loaded catalog.
    ///
    /// Calls [`Host::index`] to pre-compute catalog-specific data.
    pub fn new(catalog: &'a Catalog, mut host: H) -> Result<Self, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let index = host.index(catalog)?;
        Ok(Self {
            catalog,
            index,
            host,
            vm: VmState::default(),
        })
    }

    /// Set the VM fuel budget per message. Each instruction costs one unit,
    /// plus one per key compared within a literal match table.
    ///
    /// When the budget is exhausted, formatting returns
    /// [`FormatError::Trap`]. Pass `None` for unlimited execution (the
    /// default). Use this to defend against denial-of-service from untrusted
    /// catalogs that may contain infinite loops.
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.vm.fuel = fuel;
    }

    /// Resolve a message id to a reusable handle.
    pub fn resolve(&self, message_id: &str) -> Result<MessageHandle, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        MessageHandle::from_catalog(self.catalog, message_id)
    }

    /// Format one message from a previously resolved handle, dispatching events to a [`FormatSink`].
    ///
    /// Recoverable formatting diagnostics are collected into [`diagnostics`](DiagnosticsSink)
    /// during fallback rendering. Fatal execution failures are returned as `Err`.
    ///
    /// This is the runtime API that preserves structured markup. In contrast,
    /// string-oriented convenience helpers flatten only literal/expression text
    /// and drop markup events.
    pub fn format_to<S: FormatSink + ?Sized>(
        &mut self,
        message: MessageHandle,
        args: &dyn Args,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        self.vm.run(
            self.catalog,
            &mut self.host,
            &self.index,
            message.entry_pc,
            args,
            sink,
            diagnostics,
        )
    }
}

/// Resolved message handle for a [`MultiFormatter`].
///
/// Obtain it from [`MultiFormatter::resolve`]. Use [`MultiFormatter::args_for`]
/// to bind names in the selected catalog, then call [`MultiFormatter::format_to`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiMessageHandle {
    catalog_idx: u32,
    entry_pc: u32,
}

// Keep the translation tag with the same index used for message execution.
// A raw catalog has no authored locale, even when its host has one.
pub(crate) struct IndexedCatalog<'a, I, T> {
    pub(crate) catalog: &'a Catalog,
    pub(crate) index: I,
    #[cfg_attr(
        not(feature = "icu"),
        expect(dead_code, reason = "raw execution has no translation metadata")
    )]
    pub(crate) translation: T,
}

/// Formatter that can operate on multiple catalogs while sharing a single
/// [`Host`] and VM scratch state.
///
/// Each catalog gets its own [`Host::CatalogIndex`], computed at construction time.
/// The catalog list is fixed after construction — messages are resolved by
/// searching catalogs in the order they were provided.
pub struct MultiFormatter<'a, H: Host, L = ()> {
    catalogs: Box<[IndexedCatalog<'a, H::CatalogIndex, L>]>,
    host: H,
    vm: VmState,
}

impl<H: Host, L> fmt::Debug for MultiFormatter<'_, H, L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MultiFormatter")
            .field("catalog_count", &self.catalogs.len())
            .finish_non_exhaustive()
    }
}

impl<'a, H: Host> MultiFormatter<'a, H> {
    /// Search an ordered list of untagged catalogs with one shared [`Host`].
    ///
    /// Calls [`Host::index`] for each catalog to build its catalog-specific
    /// index. [`Self::resolve`] uses the first catalog containing the message ID.
    /// For example, put application overrides before the default messages.
    ///
    /// The host receives no translation tags. This constructor leaves locale
    /// selection to the host.
    #[cfg_attr(
        feature = "icu",
        doc = "A shared [`crate::runtime::BuiltinHost`] uses its own plural rules for every catalog. For language fallback with per-translation plurals, use [`crate::CatalogSet::formatter`]."
    )]
    pub fn new(
        catalogs: impl IntoIterator<Item = &'a Catalog>,
        host: H,
    ) -> Result<Self, FormatError> {
        Self::new_with_index(catalogs, host, |host, catalog| {
            Ok(IndexedCatalog {
                catalog,
                index: host.index(catalog)?,
                translation: (),
            })
        })
    }
}

impl<'a, H: Host, L> MultiFormatter<'a, H, L> {
    pub(crate) fn new_with_index<T>(
        catalogs: impl IntoIterator<Item = T>,
        mut host: H,
        mut index: impl FnMut(&mut H, T) -> Result<IndexedCatalog<'a, H::CatalogIndex, L>, FormatError>,
    ) -> Result<Self, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let catalogs = catalogs.into_iter();
        // Collecting through Result loses the lower bound, forcing even a
        // single catalog to grow a vector and shrink it to a boxed slice.
        let count = catalogs.size_hint().0;
        if count > u32::MAX as usize {
            return Err(FormatError::Trap(Trap::InvalidCatalogIndex));
        }
        let mut indexed = Vec::with_capacity(count);
        for catalog in catalogs {
            indexed.push(index(&mut host, catalog)?);
        }
        let catalogs = indexed.into_boxed_slice();
        if catalogs.len() > u32::MAX as usize {
            return Err(FormatError::Trap(Trap::InvalidCatalogIndex));
        }
        Ok(Self {
            catalogs,
            host,
            vm: VmState::default(),
        })
    }

    // Query the same per-catalog indexes used by execution. The built-in
    // host always knows whether a function is registered.
    #[cfg(feature = "icu")]
    pub(crate) fn unsupported_functions(&self) -> Vec<&'a str> {
        let mut missing = Vec::new();
        for entry in &self.catalogs {
            let catalog = entry.catalog;
            for id in (0_u16..=u16::MAX).take(catalog.func_count()) {
                if self.host.function_is_known(catalog, &entry.index, id) == Some(false) {
                    let entry = catalog.func(id).expect("in-range function ID");
                    missing.push(
                        catalog
                            .string(entry.name_str_id)
                            .expect("verified function name"),
                    );
                }
            }
        }
        missing.sort_unstable();
        missing.dedup();
        missing
    }

    /// Set the VM fuel budget per message. Each instruction costs one unit,
    /// plus one per key compared within a literal match table.
    ///
    /// When the budget is exhausted, formatting returns
    /// [`FormatError::Trap`]. Pass `None` for unlimited execution (the
    /// default).
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.vm.fuel = fuel;
    }

    /// Resolve a message id by searching catalogs in order.
    ///
    /// Returns a handle to the first catalog that contains the message.
    pub fn resolve(&self, message_id: &str) -> Result<MultiMessageHandle, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        for (idx, entry) in self.catalogs.iter().enumerate() {
            if let Some(entry_pc) = entry.catalog.message_pc(message_id) {
                return Ok(MultiMessageHandle {
                    #[allow(
                        clippy::cast_possible_truncation,
                        reason = "catalog count is checked in the constructor"
                    )]
                    catalog_idx: idx as u32,
                    entry_pc,
                });
            }
        }
        Err(FormatError::UnknownMessageId(message_id.to_string()))
    }

    /// Returns the catalog that a resolved handle points into.
    ///
    /// Useful when building a custom [`Args`] implementation against the
    /// correct string pool. For the common case, prefer [`Self::args_for`].
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::Trap`] if the catalog slot index is out of
    /// range. Note that handles do not carry formatter identity, so a handle
    /// from another `MultiFormatter` whose slot index happens to be in range
    /// will be accepted — the caller must ensure handles are used with the
    /// formatter that produced them.
    pub fn catalog_for(&self, handle: MultiMessageHandle) -> Result<&'a Catalog, FormatError> {
        Ok(self.indexed_catalog_for(handle)?.catalog)
    }

    pub(crate) fn indexed_catalog_for(
        &self,
        handle: MultiMessageHandle,
    ) -> Result<&IndexedCatalog<'a, H::CatalogIndex, L>, FormatError> {
        self.catalogs
            .get(handle.catalog_idx as usize)
            .ok_or(FormatError::Trap(Trap::InvalidCatalogIndex))
    }

    /// Returns an empty [`MessageArgs`] bound to the catalog that `handle`
    /// was resolved from.
    ///
    /// String-pool ids are per-catalog, so args must be built against the
    /// same catalog that owns the message.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::Trap`] if the catalog slot index is out of
    /// range. See [`Self::catalog_for`] for the handle-provenance caveat.
    pub fn args_for(&self, handle: MultiMessageHandle) -> Result<MessageArgs<'a>, FormatError> {
        self.catalog_for(handle).map(MessageArgs::new)
    }

    /// Format one message, dispatching events to a [`FormatSink`].
    ///
    /// Recoverable formatting diagnostics are collected into [`diagnostics`](DiagnosticsSink)
    /// during fallback rendering. Fatal execution failures are returned as `Err`.
    ///
    /// The handle identifies both the catalog and the message entry point.
    ///
    /// # Args safety
    ///
    /// `args` must carry [`StrId`](crate::runtime::StrId) keys from the same catalog
    /// that owns the message (see [`Self::args_for`] / [`Self::catalog_for`]).
    /// Passing ids from a different catalog will not panic, but will silently
    /// misbind or miss arguments — the same contract as
    /// [`Formatter::format_to`].
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::Trap`] if the catalog slot index is out of
    /// range. See [`Self::catalog_for`] for the handle-provenance caveat.
    pub fn format_to<S: FormatSink + ?Sized>(
        &mut self,
        message: MultiMessageHandle,
        args: &dyn Args,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let entry = self
            .catalogs
            .get(message.catalog_idx as usize)
            .ok_or(FormatError::Trap(Trap::InvalidCatalogIndex))?;
        self.vm.run(
            entry.catalog,
            &mut self.host,
            &entry.index,
            message.entry_pc,
            args,
            sink,
            diagnostics,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::runtime::Value;
    use alloc::{string::String, vec, vec::Vec};

    use super::*;
    use crate::runtime::catalog::{MessageEntry, build_catalog};
    use crate::runtime::vm::NoopHost;

    /// Build a minimal catalog with one message named by `strings[0]`.
    fn one_message_catalog(strings: &[&str], literals: &str, code: &[u8]) -> Catalog {
        let bytes = build_catalog(
            strings,
            literals,
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            code,
        );
        Catalog::from_bytes(&bytes).expect("valid catalog")
    }

    fn local_catalog(message_name: &str, code: &[u8]) -> Catalog {
        one_message_catalog(&[message_name, "value"], "", code)
    }

    use crate::runtime::schema::TestOps;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn rejects_an_unrepresentable_catalog_count_before_reserving() {
        let catalog = local_catalog("main", &TestOps::new().halt().build());
        let many = core::iter::repeat_n(&catalog, u32::MAX as usize + 1);
        assert_eq!(
            MultiFormatter::new(many, NoopHost).unwrap_err(),
            FormatError::Trap(Trap::InvalidCatalogIndex)
        );
    }

    #[test]
    fn first_match_resolution_order() {
        // Both catalogs define "greet" — resolve should pick the first.
        let code = TestOps::new().out_lit(0).halt().build();
        let cat1 = one_message_catalog(&["greet"], "", &code);
        let cat2 = one_message_catalog(&["greet"], "", &code);

        let mf = MultiFormatter::new([&cat1, &cat2], NoopHost).unwrap();
        let handle = mf.resolve("greet").unwrap();
        assert_eq!(handle.catalog_idx, 0);
    }

    #[test]
    fn fallback_to_second_catalog() {
        // First has "greet", second has "farewell".
        let code = TestOps::new().out_lit(0).halt().build();
        let cat1 = one_message_catalog(&["greet"], "", &code);
        let cat2 = one_message_catalog(&["farewell"], "", &code);

        let mf = MultiFormatter::new([&cat1, &cat2], NoopHost).unwrap();
        let handle = mf.resolve("farewell").unwrap();
        assert_eq!(handle.catalog_idx, 1);
    }

    #[test]
    fn unknown_message_across_all_catalogs() {
        let code = TestOps::new().out_lit(0).halt().build();
        let cat1 = one_message_catalog(&["a"], "", &code);
        let cat2 = one_message_catalog(&["b"], "", &code);

        let mf = MultiFormatter::new([&cat1, &cat2], NoopHost).unwrap();
        let err = mf.resolve("missing").unwrap_err();
        assert_eq!(err, FormatError::UnknownMessageId("missing".into()));
    }

    /// Handles only carry a slot index, not formatter identity, so
    /// cross-formatter misuse with an in-range index is *not* detected
    /// (same contract as `MessageHandle` / `Formatter`). This test
    /// verifies the bounds check that *is* performed.
    #[test]
    fn out_of_range_catalog_index() {
        let code = TestOps::new().out_lit(0).halt().build();
        let cat = one_message_catalog(&["a"], "", &code);

        let mf = MultiFormatter::new([&cat], NoopHost).unwrap();

        let bad_handle = MultiMessageHandle {
            catalog_idx: 99,
            entry_pc: 0,
        };

        assert_eq!(
            mf.catalog_for(bad_handle).unwrap_err(),
            FormatError::Trap(Trap::InvalidCatalogIndex)
        );

        let mut mf = mf;
        let mut sink = String::new();
        assert_eq!(
            mf.format_to(
                bad_handle,
                &vec![] as &Vec<(u32, Value<'_>)>,
                &mut sink,
                None
            )
            .unwrap_err(),
            FormatError::Trap(Trap::InvalidCatalogIndex)
        );
    }

    #[test]
    fn args_bound_to_matched_catalog() {
        // cat1 strings: ["greet"]         → "who" is not interned
        // cat2 strings: ["farewell", "who"] → "who" is str_id 1
        //
        // cat2's message is: OUT_ARG(str_id=1) HALT — it outputs arg "who".
        // If args_for returned a MessageArgs bound to cat1, inserting "who"
        // would fail (not interned), so we'd get the fallback "{$who}".
        let code_noop = TestOps::new().out_lit(0).halt().build();
        let cat1 = one_message_catalog(&["greet"], "", &code_noop);

        let code_arg = TestOps::new().out_arg(1).halt().build();
        let cat2 = one_message_catalog(&["farewell", "who"], "", &code_arg);

        let mut mf = MultiFormatter::new([&cat1, &cat2], NoopHost).unwrap();

        let handle = mf.resolve("farewell").unwrap();
        let mut args = mf.args_for(handle).unwrap();
        // This insert succeeds because args_for bound to cat2 where "who"
        // is interned. Against cat1 it would return ArgNameError.
        args.insert("who", "world").expect("arg interned in cat2");

        let mut sink = String::new();
        let mut diagnostics = vec![];
        mf.format_to(handle, &args, &mut sink, Some(&mut diagnostics))
            .unwrap();
        assert!(diagnostics.is_empty());
        assert_eq!(sink, "world");
    }

    #[test]
    fn formatter_reuses_execution_storage_capacity() {
        let code = TestOps::new()
            .push_const(1)
            .store_local(0)
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let catalog = local_catalog("main", &code);
        let mut formatter = Formatter::new(&catalog, NoopHost).unwrap();
        let message = formatter.resolve("main").unwrap();
        let mut first = String::new();
        formatter
            .format_to(message, &vec![] as &Vec<(u32, Value<'_>)>, &mut first, None)
            .unwrap();
        let values_capacity = formatter.vm.values.capacity();
        let stack_capacity = formatter.vm.stack.capacity();
        let locals_capacity = formatter.vm.locals.capacity();
        assert!(values_capacity >= 1);
        assert!(stack_capacity >= 1);
        assert!(locals_capacity >= 1);
        assert!(formatter.vm.values.is_empty());
        assert!(formatter.vm.stack.is_empty());
        assert!(formatter.vm.locals.is_empty());

        let mut second = String::new();
        formatter
            .format_to(
                message,
                &vec![] as &Vec<(u32, Value<'_>)>,
                &mut second,
                None,
            )
            .unwrap();
        assert_eq!(formatter.vm.values.capacity(), values_capacity);
        assert_eq!(formatter.vm.stack.capacity(), stack_capacity);
        assert_eq!(formatter.vm.locals.capacity(), locals_capacity);
        assert_eq!(first, "value");
        assert_eq!(second, "value");
    }

    #[test]
    fn formatter_clears_execution_storage_after_trap() {
        let first_code = TestOps::new().push_const(1).store_local(0).halt().build();
        let second_code = TestOps::new().push_const(2).store_local(0).halt().build();
        let mut code = first_code.clone();
        let second_entry = u32::try_from(code.len()).unwrap();
        code.extend_from_slice(&second_code);
        let bytes = build_catalog(
            &["first", "second", "value"],
            "",
            &[
                MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                },
                MessageEntry {
                    name_str_id: 1,
                    entry_pc: second_entry,
                },
            ],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).unwrap();
        let mut formatter = Formatter::new(&catalog, NoopHost).unwrap();
        let first = formatter.resolve("first").unwrap();
        let second = formatter.resolve("second").unwrap();
        let mut sink = String::new();
        formatter
            .format_to(first, &vec![] as &Vec<(u32, Value<'_>)>, &mut sink, None)
            .unwrap();
        let values_capacity = formatter.vm.values.capacity();
        let stack_capacity = formatter.vm.stack.capacity();
        let locals_capacity = formatter.vm.locals.capacity();
        assert!(values_capacity >= 1);
        assert!(stack_capacity >= 1);
        assert!(locals_capacity >= 1);
        assert!(formatter.vm.values.is_empty());
        assert!(formatter.vm.stack.is_empty());
        assert!(formatter.vm.locals.is_empty());

        formatter.set_fuel(Some(2));
        assert_eq!(
            formatter
                .format_to(second, &vec![] as &Vec<(u32, Value<'_>)>, &mut sink, None)
                .unwrap_err(),
            FormatError::Trap(Trap::FuelExhausted)
        );
        assert!(formatter.vm.values.is_empty());
        assert!(formatter.vm.stack.is_empty());
        assert!(formatter.vm.locals.is_empty());
        assert_eq!(formatter.vm.values.capacity(), values_capacity);
        assert_eq!(formatter.vm.stack.capacity(), stack_capacity);
        assert_eq!(formatter.vm.locals.capacity(), locals_capacity);

        formatter.set_fuel(None);
        formatter
            .format_to(second, &vec![] as &Vec<(u32, Value<'_>)>, &mut sink, None)
            .expect("rerun after clearing fuel");
        assert!(formatter.vm.values.is_empty());
        assert!(formatter.vm.stack.is_empty());
        assert!(formatter.vm.locals.is_empty());
        assert_eq!(formatter.vm.values.capacity(), values_capacity);
        assert_eq!(formatter.vm.stack.capacity(), stack_capacity);
        assert_eq!(formatter.vm.locals.capacity(), locals_capacity);
    }

    #[test]
    fn multi_formatter_does_not_share_locals_between_catalogs() {
        let store_first = TestOps::new()
            .push_const(1)
            .store_local(0)
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let store_second = TestOps::new()
            .push_const(1)
            .store_local(0)
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let first = one_message_catalog(&["first", "value"], "", &store_first);
        let second = one_message_catalog(&["second", "other"], "", &store_second);
        let mut formatter = MultiFormatter::new([&first, &second], NoopHost).unwrap();
        let first_handle = formatter.resolve("first").unwrap();
        let second_handle = formatter.resolve("second").unwrap();
        let mut sink = String::new();
        formatter
            .format_to(
                first_handle,
                &vec![] as &Vec<(u32, Value<'_>)>,
                &mut sink,
                None,
            )
            .unwrap();
        let capacity = formatter.vm.locals.capacity();
        assert!(capacity >= 1);
        assert!(formatter.vm.locals.is_empty());
        formatter.set_fuel(Some(1));
        assert_eq!(
            formatter
                .format_to(
                    second_handle,
                    &vec![] as &Vec<(u32, Value<'_>)>,
                    &mut sink,
                    None,
                )
                .unwrap_err(),
            FormatError::Trap(Trap::FuelExhausted)
        );
        assert!(formatter.vm.locals.is_empty());
        assert_eq!(formatter.vm.locals.capacity(), capacity);
        sink.clear();
        formatter.set_fuel(None);
        formatter
            .format_to(
                second_handle,
                &vec![] as &Vec<(u32, Value<'_>)>,
                &mut sink,
                None,
            )
            .expect("second catalog formats");
        assert_eq!(sink, "other");
        assert!(formatter.vm.locals.is_empty());
        assert_eq!(formatter.vm.locals.capacity(), capacity);
    }
}
