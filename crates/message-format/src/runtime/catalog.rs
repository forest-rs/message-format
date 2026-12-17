// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Catalog model and decoding APIs.

use alloc::{borrow::Cow, collections::binary_heap::BinaryHeap, vec::Vec};
use core::{cmp::Ordering, ops::Range, str};

pub use crate::runtime::schema::{FuncEntry, MessageEntry};
use crate::runtime::{
    error::CatalogError,
    schema::{self as vm, Opcode},
    value::StrId,
};

const MAGIC: [u8; 8] = *b"MFCAT\0\0\x01";
const VERSION_MAJOR: u16 = 1;
const VERSION_MINOR: u16 = 0;
const HEADER_LEN: usize = 24;
const CHUNK_ENTRY_LEN: usize = 16;

const TAG_STRL: [u8; 4] = *b"STRL";
const TAG_LITS: [u8; 4] = *b"LITS";
const TAG_MSGS: [u8; 4] = *b"MSGS";
const TAG_CODE: [u8; 4] = *b"CODE";
const TAG_FUNC: [u8; 4] = *b"FUNC";

#[derive(Debug, Clone)]
struct StringPool {
    // Each boundary is both the end of one string and the start of the next.
    // A nonempty pool starts at zero and ends at the length of its text.
    offsets: Vec<u32>,
    start: usize,
    strictly_sorted: bool,
}

impl StringPool {
    fn count(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    fn get<'a>(&self, bytes: &'a [u8], id: StrId) -> Option<&'a [u8]> {
        let &[start, end] = self.offsets.get(id as usize..)?.first_chunk()?;
        bytes.get(self.start + start as usize..self.start + end as usize)
    }

    #[inline]
    fn find(&self, bytes: &[u8], key: &[u8]) -> Option<usize> {
        // Scan small pools and common early names. Unordered pools may
        // contain duplicate strings, in which case the first ID wins.
        let prefix = if self.strictly_sorted {
            self.offsets.len().min(16 + 1) // 16 strings and their final boundary
        } else {
            self.offsets.len()
        };
        let data = &bytes[self.start..];
        if let Some(index) = self.offsets[..prefix].windows(2).position(|pair| {
            (pair[1] - pair[0]) as usize == key.len()
                && &data[pair[0] as usize..pair[1] as usize] == key
        }) {
            return Some(index);
        }
        if prefix == self.offsets.len() {
            return None;
        }
        let mut lo = prefix - 1;
        let mut hi = self.count();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.at(data, mid).cmp(key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    // The caller has already checked the ID or is searching a verified table.
    fn at<'a>(&self, data: &'a [u8], index: usize) -> &'a [u8] {
        &data[self.offsets[index] as usize..self.offsets[index + 1] as usize]
    }
}

/// A verified collection of messages, independent of the formatting locale.
///
/// Use [`Self::from_static`] for embedded bytes, [`Self::from_vec`] to take
/// ownership or [`Self::from_bytes`] to copy a temporary buffer.
#[cfg_attr(
    feature = "compile",
    doc = "Use [`Self::compile_str`] to compile a single message."
)]
///
/// Reuse the catalog across requests or combine translations in a [`crate::CatalogSet`].
#[cfg_attr(
    feature = "icu",
    doc = "Call [`Self::formatter`] to format messages from this catalog."
)]
/// [`Self::message_ids`] and [`Self::contains`] inspect coverage without formatting.
#[derive(Debug, Clone)]
pub struct Catalog {
    bytes: Cow<'static, [u8]>,
    tables: CatalogTables,
}

#[derive(Debug, Clone)]
struct CatalogTables {
    strings: StringPool,
    lits_bytes: Option<Range<usize>>,
    messages: Vec<MessageEntry>,
    funcs: Vec<FuncEntry>,
    code_bytes: Range<usize>,
}

impl Catalog {
    /// Decode and verify a catalog from a slice, copying its bytes into the catalog.
    ///
    /// Use [`Self::from_vec`] for an owned buffer or [`Self::from_static`] for
    /// embedded bytes.
    ///
    /// This reader accepts version 1 catalogs, including later minor versions
    /// that use supported instructions. It skips unknown chunks after checking
    /// their bounds and rejects unknown instructions with
    /// [`CatalogError::UnknownOpcode`]. A different major version returns
    /// [`CatalogError::UnsupportedVersion`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CatalogError> {
        Ok(Self {
            tables: CatalogTables::decode(bytes)?,
            bytes: Cow::Owned(bytes.to_vec()),
        })
    }

    /// Verify embedded bytes in place, allocating only the lookup tables and
    /// verification scratch space. Clones share the bytes and copy the tables.
    ///
    /// Use this for a single `include_bytes!` catalog.
    pub fn from_static(bytes: &'static [u8]) -> Result<Self, CatalogError> {
        Ok(Self {
            tables: CatalogTables::decode(bytes)?,
            bytes: Cow::Borrowed(bytes),
        })
    }

    /// Decode and verify a catalog, taking ownership of the byte buffer.
    ///
    /// This performs the same checks as [`Self::from_bytes`] and reuses the
    /// vector's allocation, including any spare capacity. The catalog still
    /// allocates its lookup tables.
    ///
    /// ```no_run
    /// use message_format::Catalog;
    ///
    /// let bytes = std::fs::read("messages.mfcat")?;
    /// let catalog = Catalog::from_vec(bytes)?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn from_vec(bytes: Vec<u8>) -> Result<Self, CatalogError> {
        Ok(Self {
            tables: CatalogTables::decode(&bytes)?,
            bytes: Cow::Owned(bytes),
        })
    }
}

impl CatalogTables {
    fn decode(bytes: &[u8]) -> Result<Self, CatalogError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        if bytes.len() < HEADER_LEN {
            return Err(CatalogError::ChunkOutOfBounds);
        }
        if bytes[0..8] != MAGIC {
            return Err(CatalogError::BadMagic);
        }

        let version_major = read_u16(bytes, 8)?;
        let version_minor = read_u16(bytes, 10)?;
        if version_major != VERSION_MAJOR {
            return Err(CatalogError::UnsupportedVersion {
                major: version_major,
                minor: version_minor,
            });
        }

        let chunk_count = read_u32(bytes, 16)? as usize;
        let chunk_table_offset = read_u32(bytes, 20)? as usize;
        let chunk_table_len = chunk_count
            .checked_mul(CHUNK_ENTRY_LEN)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        let chunk_table_end = chunk_table_offset
            .checked_add(chunk_table_len)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        let (chunk_table, []) = bytes
            .get(chunk_table_offset..chunk_table_end)
            .ok_or(CatalogError::ChunkOutOfBounds)?
            .as_chunks::<CHUNK_ENTRY_LEN>()
        else {
            return Err(CatalogError::ChunkOutOfBounds);
        };

        // The writer emits at most five chunks. Extended tables must also
        // check unknown chunks for overlap, so retain space for every range.
        let mut inline = [const { 0..0 }; 5];
        let mut extended;
        let chunks = if let Some(ranges) = inline.get_mut(..chunk_count) {
            ranges
        } else {
            extended = alloc::vec![0..0; chunk_count];
            &mut extended[..]
        };
        let mut strings_range = None;
        let mut msgs_range = None;
        let mut code_range = None;
        let mut lits_range = None;
        let mut func_range = None;

        for (entry, slot) in chunk_table.iter().zip(chunks.iter_mut()) {
            let tag: [u8; 4] = entry[0..4].try_into().unwrap();
            let offset = u32::from_le_bytes(entry[4..8].try_into().unwrap()) as usize;
            let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let end = offset
                .checked_add(length)
                .ok_or(CatalogError::ChunkOutOfBounds)?;
            if end > bytes.len() {
                return Err(CatalogError::ChunkOutOfBounds);
            }
            if offset < chunk_table_end {
                return Err(CatalogError::ChunkOutOfBounds);
            }
            let range = offset..end;

            fn set_range(
                slot: &mut Option<Range<usize>>,
                range: &Range<usize>,
            ) -> Result<(), CatalogError> {
                if slot.replace(range.clone()).is_some() {
                    Err(CatalogError::ChunkOutOfBounds)
                } else {
                    Ok(())
                }
            }
            match tag {
                TAG_STRL => set_range(&mut strings_range, &range)?,
                TAG_MSGS => set_range(&mut msgs_range, &range)?,
                TAG_CODE => set_range(&mut code_range, &range)?,
                TAG_LITS => set_range(&mut lits_range, &range)?,
                TAG_FUNC => set_range(&mut func_range, &range)?,
                _ => {}
            };

            *slot = range;
        }
        if has_overlapping_chunks(chunks) {
            return Err(CatalogError::ChunkOutOfBounds);
        }

        let strings_range = strings_range.ok_or(CatalogError::MissingChunk("STRL"))?;
        let msgs_range = msgs_range.ok_or(CatalogError::MissingChunk("MSGS"))?;
        let code_range = code_range.ok_or(CatalogError::MissingChunk("CODE"))?;

        let strings = decode_strings(bytes, &strings_range)?;

        let messages = decode_messages(bytes, &msgs_range)?;
        let funcs = if let Some(ref range) = func_range {
            decode_funcs(bytes, range)?
        } else {
            Vec::new()
        };
        let code_body_rel = decode_code_range(bytes, &code_range)?;
        let code_bytes =
            (code_range.start + code_body_rel.start)..(code_range.start + code_body_rel.end);

        validate_message_table(bytes, &strings, &messages)?;
        validate_func_table(strings.count(), &funcs)?;

        let literals = lits_range
            .as_ref()
            .map(|range| str::from_utf8(&bytes[range.clone()]))
            .transpose()
            .map_err(|_| CatalogError::InvalidUtf8)?;
        verify_code(
            &bytes[code_bytes.clone()],
            &messages,
            strings.count(),
            literals,
            funcs.len(),
        )?;
        Ok(Self {
            strings,
            lits_bytes: lits_range,
            messages,
            funcs,
            code_bytes,
        })
    }
}

impl Catalog {
    /// Get the entry point in [`Self::code`] for a message ID.
    ///
    /// Multiple message IDs can share the same program counter.
    #[must_use]
    pub fn message_pc(&self, message_id: &str) -> Option<u32> {
        let strings = &self.tables.strings;
        let data = &self.bytes[strings.start..];
        self.tables
            .messages
            .binary_search_by(|entry| {
                strings
                    .at(data, entry.name_str_id as usize)
                    .cmp(message_id.as_bytes())
            })
            .ok()
            .map(|idx| self.tables.messages[idx].entry_pc)
    }

    /// Resolve a string-pool ID by exact string contents.
    ///
    /// This also covers literal text, so canonically equivalent Unicode
    /// spellings can have distinct IDs. Use [`super::MessageArgs`] for
    /// argument lookup by name.
    ///
    /// This is intended for setup-time resolution of ids that callers can cache
    /// across repeated formatting calls. If a string occurs more than once,
    /// this returns its lowest ID.
    #[must_use]
    #[inline]
    pub fn string_id(&self, value: &str) -> Option<StrId> {
        let index = self.tables.strings.find(&self.bytes, value.as_bytes())?;
        StrId::try_from(index).ok()
    }

    /// Return all message entries.
    #[must_use]
    pub fn messages(&self) -> &[MessageEntry] {
        &self.tables.messages
    }

    /// Number of entries in the string pool.
    #[must_use]
    pub fn string_count(&self) -> usize {
        self.tables.strings.count()
    }

    /// Number of entries in the function table.
    #[must_use]
    pub fn func_count(&self) -> usize {
        self.tables.funcs.len()
    }

    /// Get a function table entry by index.
    #[must_use]
    pub fn func(&self, fn_id: u16) -> Option<&FuncEntry> {
        self.tables.funcs.get(fn_id as usize)
    }

    /// Get a string pool entry by id.
    #[inline]
    pub fn string(&self, id: u32) -> Result<&str, CatalogError> {
        let slice = self
            .tables
            .strings
            .get(&self.bytes, id)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        // SAFETY: decode_strings validates every indexed slice as UTF-8.
        Ok(unsafe { str::from_utf8_unchecked(slice) })
    }

    /// Resolve a literal slice from the `LITS` chunk.
    pub fn literal(&self, off: u32, len: u32) -> Result<&str, CatalogError> {
        self.literal_slice(off, len)
    }

    /// Return code bytes.
    #[must_use]
    pub fn code(&self) -> &[u8] {
        &self.bytes[self.tables.code_bytes.clone()]
    }

    pub(crate) fn pool_string_opt(&self, id: u32) -> Option<&str> {
        self.string(id).ok()
    }

    pub(crate) fn literal_opt(&self, off: u32, len: u32) -> Option<&str> {
        self.literal(off, len).ok()
    }
}

impl Catalog {
    fn literal_slice(&self, off: u32, len: u32) -> Result<&str, CatalogError> {
        let lits = self
            .tables
            .lits_bytes
            .as_ref()
            .ok_or(CatalogError::MissingChunk("LITS"))?;
        let offset = off as usize;
        let length = len as usize;
        let end_offset = offset
            .checked_add(length)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        let lits_len = lits.end - lits.start;
        if end_offset > lits_len {
            return Err(CatalogError::ChunkOutOfBounds);
        }
        let literals = self.literals().ok_or(CatalogError::MissingChunk("LITS"))?;
        literals
            .get(offset..end_offset)
            .ok_or(CatalogError::InvalidUtf8)
    }

    fn literals(&self) -> Option<&str> {
        let range = self.tables.lits_bytes.as_ref()?;
        // SAFETY: decode verifies the complete LITS chunk as
        // UTF-8 before calling this helper or returning the catalog.
        Some(unsafe { str::from_utf8_unchecked(&self.bytes[range.clone()]) })
    }
}

fn decode_strings(bytes: &[u8], range: &Range<usize>) -> Result<StringPool, CatalogError> {
    let body = bytes
        .get(range.clone())
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    let count = read_u32(body, 0)? as usize;
    let mut remaining = &body[4..];
    // Each string needs at least its length byte, even when empty.
    if count > remaining.len() {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    let mut offsets = Vec::new();
    if count != 0 {
        offsets
            .try_reserve_exact(count + 1)
            .map_err(|_| CatalogError::ChunkOutOfBounds)?;
        offsets.resize(count + 1, 0);
    }
    let mut offset = 0_u32;
    for end in offsets.iter_mut().skip(1) {
        let &short = remaining
            .split_off_first()
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        let len = if short == u8::MAX {
            let wide = read_u32(remaining, 0)?;
            remaining = &remaining[4..];
            wide
        } else {
            u32::from(short)
        };
        offset = offset
            .checked_add(len)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        *end = offset;
    }
    if remaining.len() != offset as usize {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    let start = range.end - remaining.len();
    // ASCII can be split anywhere. For other pools check every boundary,
    // even when the ordering check below stops at the first inversion.
    if !remaining.is_ascii() {
        let data = str::from_utf8(remaining).map_err(|_| CatalogError::InvalidUtf8)?;
        if offsets
            .iter()
            .any(|&off| !data.is_char_boundary(off as usize))
        {
            return Err(CatalogError::InvalidUtf8);
        }
    }
    let strictly_sorted = offsets
        .windows(2)
        .map(|pair| string_order_key(remaining, pair[0], pair[1]))
        .is_sorted_by(|a, b| a < b);

    Ok(StringPool {
        offsets,
        start,
        strictly_sorted,
    })
}

// Compare the first eight bytes as one big-endian integer to avoid a
// memcmp per pair of short names. Break ties with the original string,
// including longer names and keys that differ only by trailing NULs.
fn string_order_key(pool: &[u8], start: u32, end: u32) -> (u64, &[u8]) {
    let tail = &pool[start as usize..];
    let len = end - start;
    let key = &tail[..len as usize];
    let prefix = match (len, tail.first_chunk::<8>()) {
        (0, _) => 0,
        // Mask out bytes belonging to the next string.
        (_, Some(word)) => u64::from_be_bytes(*word) & (u64::MAX << ((8 - len.min(8)) * 8)),
        _ => {
            let mut word = [0; 8];
            word[..key.len()].copy_from_slice(key);
            u64::from_be_bytes(word)
        }
    };
    (prefix, key)
}

fn decode_messages(bytes: &[u8], range: &Range<usize>) -> Result<Vec<MessageEntry>, CatalogError> {
    let body = bytes
        .get(range.clone())
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    if body.len() < 4 {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    let count = read_u32(body, 0)? as usize;
    let total = 4_usize
        .checked_add(count.checked_mul(8).ok_or(CatalogError::ChunkOutOfBounds)?)
        .ok_or(CatalogError::ChunkOutOfBounds)?;

    let (index, []) = body
        .get(4..total)
        .ok_or(CatalogError::ChunkOutOfBounds)?
        .as_chunks::<8>()
    else {
        return Err(CatalogError::ChunkOutOfBounds)?;
    };

    Ok(index
        .iter()
        .map(|entry| MessageEntry {
            name_str_id: u32::from_le_bytes(entry[0..4].try_into().unwrap()),
            entry_pc: u32::from_le_bytes(entry[4..8].try_into().unwrap()),
        })
        .collect())
}

fn decode_funcs(bytes: &[u8], range: &Range<usize>) -> Result<Vec<FuncEntry>, CatalogError> {
    let body = bytes
        .get(range.clone())
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    if body.len() < 4 {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    let count = read_u32(body, 0)? as usize;
    let mut pos = 4_usize;
    let mut funcs = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 8 > body.len() {
            return Err(CatalogError::ChunkOutOfBounds);
        }
        let name_str_id = read_u32(body, pos)?;
        let opt_count = read_u32(body, pos + 4)? as usize;
        pos += 8;
        let opts_len = opt_count
            .checked_mul(8)
            .ok_or(CatalogError::ChunkOutOfBounds)?;
        if pos
            .checked_add(opts_len)
            .ok_or(CatalogError::ChunkOutOfBounds)?
            > body.len()
        {
            return Err(CatalogError::ChunkOutOfBounds);
        }
        let mut static_options = Vec::with_capacity(opt_count);
        for _ in 0..opt_count {
            let key_str_id = read_u32(body, pos)?;
            let value_str_id = read_u32(body, pos + 4)?;
            static_options.push((key_str_id, value_str_id));
            pos += 8;
        }
        funcs.push(FuncEntry {
            name_str_id,
            static_options,
        });
    }
    Ok(funcs)
}

fn decode_code_range(bytes: &[u8], range: &Range<usize>) -> Result<Range<usize>, CatalogError> {
    let body = bytes
        .get(range.clone())
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    if body.len() < 4 {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    let code_len = read_u32(body, 0)? as usize;
    let code_start: usize = 4;
    let code_end = code_start
        .checked_add(code_len)
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    if code_end > body.len() {
        return Err(CatalogError::ChunkOutOfBounds);
    }
    Ok(code_start..code_end)
}

fn validate_message_table(
    bytes: &[u8],
    strings: &StringPool,
    messages: &[MessageEntry],
) -> Result<(), CatalogError> {
    let mut previous = None;
    for (index, message) in messages.iter().enumerate() {
        let id = message.name_str_id;
        if id as usize >= strings.count() {
            return Err(CatalogError::InvalidMessageNameRef { index, id });
        }
        // For a strictly ordered pool the IDs already give the byte order.
        if previous.is_some_and(|prev| {
            if strings.strictly_sorted {
                prev >= id
            } else {
                strings.get(bytes, prev) >= strings.get(bytes, id)
            }
        }) {
            return Err(CatalogError::InvalidMessageOrder { index });
        }
        previous = Some(id);
    }
    Ok(())
}

fn validate_func_table(string_count: usize, funcs: &[FuncEntry]) -> Result<(), CatalogError> {
    for (index, func) in funcs.iter().enumerate() {
        if func.name_str_id as usize >= string_count {
            return Err(CatalogError::InvalidFunctionNameRef {
                index,
                id: func.name_str_id,
            });
        }
        for &(key_id, value_id) in &func.static_options {
            if key_id as usize >= string_count {
                return Err(CatalogError::InvalidFunctionOptionKeyRef { index, id: key_id });
            }
            if value_id as usize >= string_count {
                return Err(CatalogError::InvalidFunctionOptionValueRef {
                    index,
                    id: value_id,
                });
            }
        }
    }
    Ok(())
}

fn verify_code(
    code: &[u8],
    messages: &[MessageEntry],
    string_count: usize,
    literals: Option<&str>,
    func_count: usize,
) -> Result<(), CatalogError> {
    use bitvec::prelude::*;

    let mut inline = bitarr![0; 512];
    let mut extended;
    let valid_pcs = if code.len() <= inline.len() {
        &mut inline[..code.len()]
    } else {
        extended = bitvec![0; code.len()];
        extended.as_mut_bitslice()
    };
    let mut expr_fallback_pending = false;
    let mut instructions = 0_usize;
    let mut has_jumps = false;
    let mut out_of_bounds = false;
    let mut output_only = true;
    let mut ends_in_halt = false;
    let mut pc = 0_u32;
    while (pc as usize) < code.len() {
        valid_pcs.set(pc as usize, true);
        let decoded = vm::decode(code, pc)?;
        instructions += 1;
        if let Some(target) = decoded.jump_target() {
            has_jumps = true;
            if let Ok(index) = usize::try_from(target)
                && index < code.len()
            {
                valid_pcs.set(index, true);
            } else {
                out_of_bounds = true;
            }
        }
        output_only &= matches!(
            decoded.opcode,
            Opcode::OutSlice
                | Opcode::OutSliceHalt
                | Opcode::OutArg
                | Opcode::OutArgIsolated
                | Opcode::OutExpr
                | Opcode::OutExprIsolated
                | Opcode::OutLit
                | Opcode::Halt
        );
        ends_in_halt = decoded.flow_kind() == vm::FlowKind::Stop;
        validate_instruction_operands(code, decoded, string_count, literals, func_count)?;

        match decoded.opcode {
            Opcode::ExprFallback if !expr_fallback_pending => expr_fallback_pending = true,
            Opcode::CallFunc | Opcode::CallSelect | Opcode::ResolveString | Opcode::StoreLocal => {
                expr_fallback_pending = false;
            }
            _ => {
                if expr_fallback_pending {
                    return Err(CatalogError::InvalidExprFallbackSequence { pc });
                }
            }
        };

        pc = decoded.next_pc;
    }
    if pc as usize != code.len() {
        return Err(CatalogError::TruncatedInstruction { pc });
    }
    if expr_fallback_pending {
        return Err(CatalogError::InvalidExprFallbackSequence { pc });
    }

    // Every instruction set one distinct bit. A jump into an operand
    // adds an extra bit, even when no entry can reach that jump.
    if out_of_bounds || (has_jumps && valid_pcs.count_ones() != instructions) {
        return find_bad_jump(code, valid_pcs);
    }

    for message in messages {
        if valid_pcs.get(message.entry_pc as usize).as_deref() != Some(&true) {
            return Err(CatalogError::BadPc {
                pc: message.entry_pc,
            });
        }
    }

    // With only stateless output instructions every entry reaches a halt
    // without touching the stack, selectors or locals.
    if output_only && ends_in_halt {
        return Ok(());
    }

    // All entry points start with the same empty state. Once every target
    // has passed the boundary check, reuse those bits to visit each PC once.
    let mut aev = AbstractExecutionVerifier::default();
    for message in messages {
        if valid_pcs.replace(message.entry_pc as usize, false) {
            aev.verify(code, message.entry_pc)?;
        }
    }

    Ok(())
}

// Recover the precise source and target only for malformed bytecode.
#[cold]
fn find_bad_jump(
    code: &[u8],
    boundaries: &mut bitvec::slice::BitSlice,
) -> Result<(), CatalogError> {
    boundaries.fill(false);
    let mut pc = 0;
    while (pc as usize) < code.len() {
        boundaries.set(pc as usize, true);
        pc = vm::decode(code, pc)?.next_pc;
    }
    pc = 0;
    while (pc as usize) < code.len() {
        let decoded = vm::decode(code, pc)?;
        if let Some(target) = decoded.jump_target()
            && usize::try_from(target)
                .ok()
                .and_then(|i| boundaries.get(i))
                .as_deref()
                != Some(&true)
        {
            return Err(CatalogError::BadJump {
                from_pc: pc,
                to_pc: target,
            });
        }
        pc = decoded.next_pc;
    }
    unreachable!("the target set contains a non-boundary")
}

fn validate_instruction_operands(
    code: &[u8],
    decoded: vm::Decoded,
    string_count: usize,
    literals: Option<&str>,
    func_count: usize,
) -> Result<(), CatalogError> {
    let base = decoded.pc as usize;
    match decoded.opcode {
        Opcode::PushConst
        | Opcode::LoadArg
        | Opcode::OutLit
        | Opcode::OutArg
        | Opcode::OutArgIsolated
        | Opcode::SelectArg
        | Opcode::SelectStringArg
        | Opcode::CaseStr
        | Opcode::ExprFallback => {
            let id = read_u32(code, base + 1)?;
            if id as usize >= string_count {
                return Err(CatalogError::InvalidStringRef { pc: decoded.pc, id });
            }
        }
        Opcode::CaseTable => {
            let table = vm::CaseTable::from_instruction(&code[base..decoded.next_pc as usize]);
            for key in table.primary.iter().chain(table.secondary) {
                let id = u32::from(u16::from_le_bytes(*key));
                if id as usize >= string_count {
                    return Err(CatalogError::InvalidStringRef { pc: decoded.pc, id });
                }
            }
            for &slice in table.literals {
                let (offset, len) = vm::CaseTable::literal(slice);
                validate_literal_ref(decoded.pc, offset, len, literals)?;
            }
        }
        Opcode::JmpIfLocalMiss => {
            let id = u32::from(read_u16(code, base + 3)?);
            if id as usize >= string_count {
                return Err(CatalogError::InvalidStringRef { pc: decoded.pc, id });
            }
        }
        Opcode::LoadOptionArg => {
            let arg_id = read_u32(code, base + 1)?;
            let fallback_id = read_u32(code, base + 5)?;
            for id in [arg_id, fallback_id] {
                if id as usize >= string_count {
                    return Err(CatalogError::InvalidStringRef { pc: decoded.pc, id });
                }
            }
        }
        Opcode::CheckSelector | Opcode::StoreLocal | Opcode::LoadLocal | Opcode::SelectLocal => {
            // The runtime validates dense-slot ordering because the valid
            // range depends on the execution path. Decoding still checks the
            // complete u32 operand here, including truncated instructions.
            let _ = read_u32(code, base + 1)?;
        }
        Opcode::OutSliceHalt | Opcode::OutSliceJump => {
            let offset = read_u32(code, base + 1)?;
            validate_literal_ref(decoded.pc, offset, u32::from(code[base + 5]), literals)?;
        }
        Opcode::OutSlice | Opcode::OutExpr | Opcode::OutExprIsolated => {
            let offset = read_u32(code, base + 1)?;
            let len = read_u32(code, base + 5)?;
            validate_literal_ref(decoded.pc, offset, len, literals)?;
        }
        Opcode::MarkupOpen | Opcode::MarkupClose | Opcode::MarkupStandalone => {
            let id = read_u32(code, base + 1)?;
            if id as usize >= string_count {
                return Err(CatalogError::InvalidStringRef { pc: decoded.pc, id });
            }
        }
        Opcode::CallFunc | Opcode::CallSelect | Opcode::ProjectSelect => {
            let fn_id = read_u16(code, base + 1)?;
            if usize::from(fn_id) >= func_count {
                return Err(CatalogError::InvalidFunctionRef {
                    pc: decoded.pc,
                    fn_id,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_literal_ref(
    pc: u32,
    offset: u32,
    len: u32,
    literals: Option<&str>,
) -> Result<(), CatalogError> {
    let start = offset as usize;
    let Some(end) = start.checked_add(len as usize) else {
        return Err(CatalogError::InvalidLiteralRef { pc, offset, len });
    };
    let Some(literals) = literals else {
        return Err(CatalogError::InvalidLiteralRef { pc, offset, len });
    };
    if end > literals.len() || !literals.is_char_boundary(start) || !literals.is_char_boundary(end)
    {
        return Err(CatalogError::InvalidLiteralRef { pc, offset, len });
    }
    Ok(())
}

fn stack_effect(code: &[u8], decoded: vm::Decoded) -> (u32, u32) {
    let base = decoded.pc as usize;
    match decoded.opcode {
        Opcode::JmpIfFalse
        | Opcode::OutVal
        | Opcode::OutValIsolated
        | Opcode::SelectBegin
        | Opcode::StoreLocal => (1, 0),
        Opcode::PushConst | Opcode::LoadArg | Opcode::LoadOptionArg => (0, 1),
        Opcode::LoadLocal => (0, 1),
        Opcode::CheckSelector
        | Opcode::OutArg
        | Opcode::OutArgIsolated
        | Opcode::SelectArg
        | Opcode::SelectStringArg
        | Opcode::SelectLocal => (0, 0),
        Opcode::CallFunc | Opcode::CallSelect => {
            let arg_count = u32::from(code[base + 3]);
            let optc = u32::from(code[base + 4]);
            let pops = arg_count + optc.saturating_mul(2);
            (pops, 1)
        }
        Opcode::ProjectSelect | Opcode::ResolveString => (1, 1),
        Opcode::MarkupOpen | Opcode::MarkupClose | Opcode::MarkupStandalone => {
            let optc = u32::from(code[base + 5]);
            let pops = optc.saturating_mul(2);
            (pops, 0)
        }
        _ => (0, 0),
    }
}

fn has_overlapping_chunks(ranges: &mut [Range<usize>]) -> bool {
    ranges.sort_by_key(|range| range.start);
    ranges.windows(2).any(|pair| pair[0].end > pair[1].start)
}

#[derive(Default)]
struct AbstractExecutionVerifier {
    /// Have to use [`core::cmp::Reverse`] to make a min-heap instead of a max-heap.
    heap: BinaryHeap<core::cmp::Reverse<AbstractExecutionState>>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct AbstractExecutionState {
    /// Starts at 0 and only incremented for backwards jumps.
    ///
    /// Thus, `pc` remains in ascending order within a given cycle.
    cycle: u16,
    pc: u32,
    /// Minimum stack depth
    min_stack_depth: u32,
    /// Number of contiguous local slots definitely initialized on every path.
    initialized_locals: u32,
    /// Select depth
    select_depth: u8,
}

impl AbstractExecutionState {
    fn from_pc(pc: u32) -> Self {
        Self {
            cycle: 0,
            pc,
            min_stack_depth: 0,
            initialized_locals: 0,
            select_depth: 0,
        }
    }
}

impl AbstractExecutionVerifier {
    /// Verifies some expensive code invariants via abstract execution.
    ///
    /// - Termination
    /// - Stack depth >= 0 at all times
    /// - Local slots are loaded only after definite dense-prefix initialization
    /// - Select depth >= 0 at all times
    /// - Select sequencing (begin, case*, end) and termination
    ///
    /// Halting problem is avoided by limiting evaluation depth across backwards jumps to `1 << 16`.
    ///
    /// Note that this creates a theoretical opportunity for denial of service via malicious catalogs;
    /// see `many_acyclic_backward_jumps_are_accepted` test.
    fn verify(&mut self, code: &[u8], entry_pc: u32) -> Result<(), CatalogError> {
        use core::cmp::Reverse;

        let heap = &mut self.heap;
        heap.clear();
        // Execute the entry directly. Only a conditional branch needs
        // storage for a second path.
        let mut state = AbstractExecutionState::from_pc(entry_pc);
        loop {
            let pc = state.pc;
            // At a join, only the stack and locals present on both paths
            // are guaranteed. A conditional may have changed the heap head.
            while let Some(Reverse(other)) = heap.peek()
                && other.pc == pc
                && other.cycle <= state.cycle
                && other.select_depth == state.select_depth
            {
                state.min_stack_depth = state.min_stack_depth.min(other.min_stack_depth);
                state.initialized_locals = state.initialized_locals.min(other.initialized_locals);
                heap.pop();
            }

            let decoded = vm::decode(code, pc)?;

            update_select_depth(&mut state.select_depth, decoded)?;

            let (pops, pushes) = stack_effect(code, decoded);
            match decoded.opcode {
                Opcode::CaseTable => {
                    let table = vm::CaseTable::from_instruction(
                        &code[pc as usize..decoded.next_pc as usize],
                    );
                    for &slot in table.slots {
                        let slot = u32::from(u16::from_le_bytes(slot));
                        if slot >= state.initialized_locals {
                            return Err(CatalogError::InvalidLocalSlot { pc, slot });
                        }
                    }
                }
                Opcode::CheckSelector
                | Opcode::LoadLocal
                | Opcode::SelectLocal
                | Opcode::JmpIfLocalMiss => {
                    let slot = if decoded.opcode == Opcode::JmpIfLocalMiss {
                        u32::from(read_u16(code, pc as usize + 1)?)
                    } else {
                        read_u32(code, pc as usize + 1)?
                    };
                    if slot >= state.initialized_locals {
                        return Err(CatalogError::InvalidLocalSlot { pc, slot });
                    }
                }
                Opcode::StoreLocal => {
                    let slot = read_u32(code, pc as usize + 1)?;
                    if slot > state.initialized_locals {
                        return Err(CatalogError::InvalidLocalSlot { pc, slot });
                    }
                    if slot == state.initialized_locals {
                        state.initialized_locals = state
                            .initialized_locals
                            .checked_add(1)
                            .ok_or(CatalogError::InvalidLocalSlot { pc, slot })?;
                    }
                }
                _ => {}
            }
            if (pops, pushes) != (0, 0) {
                if state.min_stack_depth < pops {
                    return Err(CatalogError::BadPc { pc });
                }
                state.min_stack_depth = state.min_stack_depth - pops + pushes;
            }
            if decoded.flow_kind() == vm::FlowKind::Stop {
                if state.select_depth != 0 {
                    return Err(CatalogError::InvalidSelectSequence {
                        pc,
                        opcode: decoded.opcode,
                    });
                }
                let Some(Reverse(next)) = heap.pop() else {
                    return Ok(());
                };
                state = next;
                continue;
            }
            if let Some(target) = decoded.jump_target() {
                let target = u32::try_from(target).map_err(|_| CatalogError::BadJump {
                    from_pc: pc,
                    to_pc: target,
                })?;
                if target <= pc {
                    state.cycle = state
                        .cycle
                        .checked_add(1)
                        .ok_or(CatalogError::AmbiguouslyTerminatedEntry { entry_pc })?;
                }
                if decoded.flow_kind() == vm::FlowKind::JumpOnly {
                    state.pc = target;
                    continue;
                }
                let branch = Reverse(AbstractExecutionState {
                    pc: target,
                    ..state
                });
                // Consecutive local tests can all miss to the same fallback.
                // A forward edge often stays at the end of the heap. An
                // exact match there is already pending regardless of order.
                if heap.as_slice().last() != Some(&branch) {
                    heap.push(branch);
                }
            }
            if decoded.next_pc as usize >= code.len() {
                return Err(CatalogError::UnterminatedEntry { entry_pc });
            }
            state.pc = decoded.next_pc;
        }
    }
}

fn update_select_depth(select_depth: &mut u8, decoded: vm::Decoded) -> Result<(), CatalogError> {
    match decoded.opcode {
        Opcode::SelectArg | Opcode::SelectStringArg | Opcode::SelectLocal | Opcode::SelectBegin => {
            *select_depth =
                select_depth
                    .checked_add(1)
                    .ok_or(CatalogError::InvalidSelectSequence {
                        pc: decoded.pc,
                        opcode: decoded.opcode,
                    })?;
        }
        Opcode::CaseStr | Opcode::CaseDefault | Opcode::CaseTable if *select_depth == 0 => {
            return Err(CatalogError::InvalidSelectSequence {
                pc: decoded.pc,
                opcode: decoded.opcode,
            });
        }
        Opcode::SelectEnd => {
            *select_depth =
                select_depth
                    .checked_sub(1)
                    .ok_or(CatalogError::InvalidSelectSequence {
                        pc: decoded.pc,
                        opcode: decoded.opcode,
                    })?;
        }
        _ => {}
    }
    Ok(())
}

fn read_u16(bytes: &[u8], pos: usize) -> Result<u16, CatalogError> {
    let raw = bytes
        .get(pos..pos + 2)
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], pos: usize) -> Result<u32, CatalogError> {
    let raw = bytes
        .get(pos..pos + 4)
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

pub(crate) fn read_i32(bytes: &[u8], pos: usize) -> Result<i32, CatalogError> {
    let raw = bytes
        .get(pos..pos + 4)
        .ok_or(CatalogError::ChunkOutOfBounds)?;
    Ok(i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

/// Build a deterministic minimal catalog for internal tests or bootstrap paths.
///
/// Hidden from normal docs because general callers should obtain catalogs from
/// the compiler, not assemble them through the runtime module.
#[doc(hidden)]
#[must_use]
pub fn build_catalog(
    strings: &[&str],
    literals: &str,
    messages: &[MessageEntry],
    code: &[u8],
) -> Vec<u8> {
    build_catalog_with_funcs(strings, literals, messages, code, &[])
}

/// Build a catalog with an optional `FUNC` chunk for structured function entries.
///
/// Hidden from normal docs because general callers should obtain catalogs from
/// the compiler, not assemble them through the runtime module.
#[doc(hidden)]
#[must_use]
pub fn build_catalog_with_funcs(
    strings: &[&str],
    literals: &str,
    messages: &[MessageEntry],
    code: &[u8],
    funcs: &[FuncEntry],
) -> Vec<u8> {
    encode_catalog(strings, literals, messages, code, funcs)
        .expect("catalog data exceeds u32 addressable limits")
}

// The compiler and the bootstrap builders must write the same wire format.
// Check every chunk length and the final offset before allocating the output.
pub(crate) fn encode_catalog(
    strings: &[&str],
    literals: &str,
    messages: &[MessageEntry],
    code: &[u8],
    funcs: &[FuncEntry],
) -> Result<Vec<u8>, &'static str> {
    fn size(n: usize) -> Result<u32, &'static str> {
        u32::try_from(n).map_err(|_| "catalog section")
    }

    fn write_pair(out: &mut Vec<u8>, first: u32, second: u32) {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&first.to_le_bytes());
        bytes[4..].copy_from_slice(&second.to_le_bytes());
        out.extend_from_slice(&bytes);
    }

    // A count followed by pairs of u32 values. Each function contributes
    // one (name, option count) pair followed by its static option pairs.
    fn table_len(count: usize) -> Result<u32, &'static str> {
        size(count)?
            .checked_mul(8)
            .and_then(|n| n.checked_add(4))
            .ok_or("catalog section")
    }

    let strings_len = strings.iter().try_fold(4_u32, |n, value| {
        let len = size(value.len())?;
        let prefix = if len < u32::from(u8::MAX) { 1 } else { 5 };
        n.checked_add(prefix)
            .and_then(|n| n.checked_add(len))
            .ok_or("catalog section")
    })?;
    let function_pairs = funcs.iter().try_fold(funcs.len(), |n, entry| {
        n.checked_add(entry.static_options.len())
            .ok_or("catalog section")
    })?;
    let chunks = [
        (TAG_STRL, strings_len),
        (TAG_LITS, size(literals.len())?),
        (TAG_MSGS, table_len(messages.len())?),
        (
            TAG_CODE,
            size(code.len())?.checked_add(4).ok_or("catalog section")?,
        ),
        (TAG_FUNC, table_len(function_pairs)?),
    ];
    let chunks = if funcs.is_empty() {
        &chunks[..4]
    } else {
        &chunks[..]
    };
    let mut offset = size(HEADER_LEN + CHUNK_ENTRY_LEN * chunks.len())?;
    let total = chunks.iter().try_fold(offset, |n, (_, len)| {
        n.checked_add(*len).ok_or("catalog body offset")
    })?;
    let capacity = usize::try_from(total).map_err(|_| "catalog body offset")?;
    if capacity > isize::MAX as usize {
        return Err("catalog body offset");
    }
    let mut out = Vec::with_capacity(capacity);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&VERSION_MAJOR.to_le_bytes());
    out.extend_from_slice(&VERSION_MINOR.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&size(chunks.len())?.to_le_bytes());
    out.extend_from_slice(&size(HEADER_LEN)?.to_le_bytes());

    for (tag, len) in chunks {
        out.extend_from_slice(tag);
        write_pair(&mut out, offset, *len);
        out.extend_from_slice(&0_u32.to_le_bytes());
        offset += len;
    }

    out.extend_from_slice(&size(strings.len())?.to_le_bytes());
    for value in strings {
        let short = u8::try_from(value.len()).unwrap_or(u8::MAX);
        out.push(short);
        if short == u8::MAX {
            out.extend_from_slice(&size(value.len())?.to_le_bytes());
        }
    }
    for value in strings {
        out.extend_from_slice(value.as_bytes());
    }
    out.extend_from_slice(literals.as_bytes());

    out.extend_from_slice(&size(messages.len())?.to_le_bytes());
    for message in messages {
        write_pair(&mut out, message.name_str_id, message.entry_pc);
    }

    out.extend_from_slice(&size(code.len())?.to_le_bytes());
    out.extend_from_slice(code);
    if !funcs.is_empty() {
        out.extend_from_slice(&size(funcs.len())?.to_le_bytes());
        for entry in funcs {
            write_pair(
                &mut out,
                entry.name_str_id,
                size(entry.static_options.len())?,
            );
            for (key_id, val_id) in &entry.static_options {
                write_pair(&mut out, *key_id, *val_id);
            }
        }
    }
    debug_assert_eq!(
        out.len(),
        capacity,
        "catalog body must match the chunk table"
    );
    Ok(out)
}

/// Deterministic ordering helper for compiler-emitted message entries.
#[doc(hidden)]
pub fn sort_messages(entries: &mut [MessageEntry]) {
    entries.sort_by(
        |left, right| match left.name_str_id.cmp(&right.name_str_id) {
            Ordering::Equal => left.entry_pc.cmp(&right.entry_pc),
            other => other,
        },
    );
}

#[cfg(test)]
mod tests {
    use alloc::{format, vec};
    use core::mem::size_of;

    use super::*;
    use crate::runtime::schema::Opcode;
    use crate::runtime::schema::TestOps;

    fn chunk_entry_offset(index: usize) -> usize {
        HEADER_LEN + (index * CHUNK_ENTRY_LEN)
    }

    #[test]
    fn catalog_round_trip_minimal() {
        let code = TestOps::new().out_slice(0, 5).halt().build();
        let bytes = build_catalog(
            &["hello"],
            "Hello",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.message_pc("hello"), Some(0));
        assert_eq!(catalog.string(0).expect("string 0"), "hello");
        assert_eq!(catalog.literal(0, 5).expect("lit"), "Hello");
    }

    #[test]
    fn pool_order_matches_string_order_even_when_prefixes_tie() {
        let keys = [
            "",
            "\0",
            "a",
            "a\0",
            "a\0\0",
            "ab",
            "abcdefg",
            "abcdefgh",
            "abcdefghx",
            "abcdefghy",
            "é",
            "🍋",
        ];
        for left in keys {
            for right in keys {
                for tail in ["", "zzzzzzzz"] {
                    let bytes = [left, right, tail].concat();
                    let mid = u32::try_from(left.len()).unwrap();
                    let end = mid + u32::try_from(right.len()).unwrap();
                    let first = string_order_key(bytes.as_bytes(), 0, mid);
                    let second = string_order_key(bytes.as_bytes(), mid, end);
                    assert_eq!(first.cmp(&second), left.cmp(right), "{left:?} {right:?}");
                }
            }
        }
    }

    #[test]
    fn empty_strings_share_boundaries_without_creating_extra_ids() {
        for pool in [&[][..], &[""], &["", "é", "", "", "b", ""]] {
            let bytes = build_catalog(pool, "", &[], &[Opcode::Halt as u8]);
            let catalog = Catalog::from_vec(bytes).unwrap();
            assert_eq!(catalog.string_count(), pool.len());
            assert_eq!(catalog.string_id(""), (!pool.is_empty()).then_some(0));
            for (id, &text) in pool.iter().enumerate() {
                assert_eq!(catalog.string(StrId::try_from(id).unwrap()).unwrap(), text);
            }
            for id in [StrId::try_from(pool.len()).unwrap(), StrId::MAX] {
                assert!(matches!(
                    catalog.string(id),
                    Err(CatalogError::ChunkOutOfBounds)
                ));
            }
        }
    }

    #[test]
    fn lookup_preserves_the_first_id_in_any_pool_order() {
        let names: Vec<_> = (0..64).map(|n| format!("clé_{n:02}")).collect();
        let mut strings: Vec<_> = names.iter().map(|name| name.as_str()).collect();
        let check = |pool: &[&str]| {
            let bytes = build_catalog(pool, "", &[], &[Opcode::Halt as u8]);
            let catalog = Catalog::from_vec(bytes).unwrap();
            for &key in pool {
                let expected = pool.iter().position(|&s| s == key).unwrap();
                assert_eq!(
                    catalog.string_id(key),
                    Some(StrId::try_from(expected).unwrap())
                );
            }
            for missing in ["", "clé_20a", "clé_64"] {
                assert_eq!(catalog.string_id(missing), None);
            }
        };
        check(&strings);
        strings[41] = strings[40];
        check(&strings);
        strings.reverse();
        check(&strings);
    }

    #[test]
    fn message_order_follows_names_even_when_ids_are_out_of_order() {
        let messages = [1, 0].map(|name_str_id| MessageEntry {
            name_str_id,
            entry_pc: 0,
        });
        let load = |pool: &[&str]| {
            Catalog::from_vec(build_catalog(pool, "", &messages, &[Opcode::Halt as u8]))
        };
        let catalog = load(&["z", "a"]).unwrap();
        assert_eq!(catalog.message_pc("a"), Some(0));
        for pool in [["a", "z"], ["a", "a"]] {
            assert_eq!(
                load(&pool).unwrap_err(),
                CatalogError::InvalidMessageOrder { index: 1 }
            );
        }
    }

    #[test]
    fn static_catalog_borrows_verified_bytes_even_when_cloned() {
        let bytes = include_bytes!("testdata/catalog-v1.mfcat");
        let catalog = Catalog::from_static(bytes).unwrap();
        assert_eq!(catalog.bytes.as_ptr(), bytes.as_ptr());
        assert_eq!(catalog.clone().code().as_ptr(), catalog.code().as_ptr());
        assert_eq!(catalog.code(), Catalog::from_bytes(bytes).unwrap().code());
        assert_eq!(
            Catalog::from_static(&bytes[..32]).unwrap_err(),
            CatalogError::ChunkOutOfBounds
        );
    }

    #[test]
    fn owned_catalog_keeps_the_input_allocation() {
        let mut bytes = include_bytes!("testdata/catalog-v1.mfcat").to_vec();
        bytes.reserve(128);
        let original = bytes.as_ptr();
        let catalog = Catalog::from_vec(bytes).expect("valid catalog");
        assert_eq!(catalog.bytes.as_ptr(), original);
        assert!(catalog.message_pc("greeting").is_some());
    }

    #[test]
    #[cfg(feature = "icu")]
    fn loads_fixed_catalog_with_compact_strings() {
        // Independent wire fixture. Do not regenerate with the reader under test.
        // {"greeting":"Hello {$name}!","price":"Total {$n :number minimumFractionDigits=2}"}
        let bytes = include_bytes!("testdata/catalog-v1.mfcat");
        let catalog = Catalog::from_bytes(bytes).expect("version 1.0");
        let mut formatter = catalog.formatter(&"en-US".parse().unwrap()).unwrap();
        let mut args = crate::MessageArgs::new();
        args.insert("name", "Ada");
        args.insert("n", 42_i64);
        assert_eq!(
            formatter.format_args("greeting", &args).unwrap(),
            "Hello Ada!"
        );
        assert_eq!(
            formatter.format_args("price", &args).unwrap(),
            "Total 42.00"
        );
    }

    #[test]
    fn newer_minor_versions_still_require_known_instructions() {
        let message = MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        };
        let mut bytes = build_catalog(&["main"], "", &[message], &[Opcode::Halt as u8]);
        bytes[10..12].copy_from_slice(&1_u16.to_le_bytes());
        Catalog::from_bytes(&bytes).expect("known instructions");
        let mut unsupported = build_catalog(&["main"], "", &[message], &[0xff]);
        unsupported[10..12].copy_from_slice(&1_u16.to_le_bytes());
        let expected = CatalogError::UnknownOpcode {
            pc: 0,
            opcode: 0xff,
        };
        assert_eq!(Catalog::from_bytes(&unsupported).unwrap_err(), expected);
        assert_eq!(Catalog::from_vec(unsupported).unwrap_err(), expected);
    }

    #[test]
    fn unsupported_version_is_rejected() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        bytes[8..10].copy_from_slice(&2_u16.to_le_bytes());
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::UnsupportedVersion { major: 2, minor: 0 });
    }

    #[test]
    fn missing_required_chunk_is_rejected() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        bytes[chunk_entry_offset(0)..chunk_entry_offset(0) + 4].copy_from_slice(b"JUNK");
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::MissingChunk("STRL"));
    }

    #[test]
    fn shared_entries_still_check_each_distinct_start_from_an_empty_stack() {
        let code = TestOps::new().load_arg(0).out_val().halt().build();
        let check = |third| {
            let entries = [0, 0, third].map(|entry_pc| MessageEntry {
                name_str_id: 0,
                entry_pc,
            });
            verify_code(&code, &entries, 1, None, 0)
        };
        assert_eq!(check(0), Ok(()));
        assert_eq!(check(1), Err(CatalogError::BadPc { pc: 1 }));
        // OutVal succeeds from pc 0 but needs a value when entered directly.
        assert_eq!(check(5), Err(CatalogError::BadPc { pc: 5 }));
    }

    #[test]
    fn straight_line_verification_needs_no_pending_paths() {
        let mut verifier = AbstractExecutionVerifier::default();
        let code = TestOps::new().load_arg(0).out_val().halt().build();
        verifier.verify(&code, 0).unwrap();
        assert_eq!(verifier.heap.capacity(), 0);
    }

    #[test]
    fn output_only_code_still_checks_entries_and_termination() {
        let code = TestOps::new().out_slice(0, 1).halt().build();
        let check = |code: &[u8], entry_pc| {
            let entry = MessageEntry {
                name_str_id: 0,
                entry_pc,
            };
            verify_code(code, &[entry], 1, Some("x"), 0)
        };
        assert_eq!(check(&code, 1), Err(CatalogError::BadPc { pc: 1 }));
        // The operand ends with a zero byte, but it is not a Halt.
        assert_eq!(
            check(&code[..9], 0),
            Err(CatalogError::UnterminatedEntry { entry_pc: 0 })
        );
        assert_eq!(check(&code, 9), Ok(()));
    }

    #[test]
    fn duplicate_targets_cannot_hide_a_jump_into_an_operand() {
        let code = TestOps::new()
            .jmp_rel(10)
            .jmp_rel(5)
            .jmp_rel(1)
            .out_slice(0, 1)
            .halt()
            .build();
        assert_eq!(
            verify_code(&code, &[], 1, Some("x"), 0),
            Err(CatalogError::BadJump {
                from_pc: 10,
                to_pc: 16
            })
        );
    }

    #[test]
    fn unreachable_jump_still_requires_an_instruction_boundary() {
        let code = TestOps::new().halt().jmp_rel(-1).build();
        assert_eq!(
            verify_code(&code, &[], 0, None, 0),
            Err(CatalogError::BadJump {
                from_pc: 1,
                to_pc: 5
            }),
        );
    }

    #[test]
    fn local_miss_checks_the_slot_key_and_target() {
        let entry = [MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }];
        let check = |code: &[u8]| verify_code(code, &entry, 1, None, 0);
        let code = TestOps::new()
            .jmp_if_local_miss_rel(256, 0, 0)
            .halt()
            .build();
        assert_eq!(
            check(&code[..8]),
            Err(CatalogError::TruncatedInstruction { pc: 0 })
        );
        assert_eq!(
            check(&code),
            Err(CatalogError::InvalidLocalSlot { pc: 0, slot: 256 })
        );
        let code = TestOps::new()
            .jmp_if_local_miss_rel(0, 512, 0)
            .halt()
            .build();
        assert_eq!(
            check(&code),
            Err(CatalogError::InvalidStringRef { pc: 0, id: 512 })
        );
        let code = TestOps::new()
            .jmp_if_local_miss_rel(0, 0, -1)
            .halt()
            .build();
        assert_eq!(
            check(&code),
            Err(CatalogError::BadJump {
                from_pc: 0,
                to_pc: 8
            })
        );
    }

    #[test]
    fn local_miss_verifies_both_successors() {
        let entry = [MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }];
        for (hit, miss, pc) in [
            (Opcode::Halt, Opcode::OutVal, 20),
            (Opcode::OutVal, Opcode::Halt, 19),
        ] {
            let mut code = TestOps::new()
                .load_arg(0)
                .store_local(0)
                .jmp_if_local_miss_rel(0, 0, 1)
                .build();
            code.extend_from_slice(&[hit as u8, miss as u8]);
            assert_eq!(
                verify_code(&code, &entry, 1, None, 0),
                Err(CatalogError::BadPc { pc })
            );
        }
    }

    #[test]
    fn pending_paths_with_different_stack_depths_are_distinct() {
        let code = TestOps::new()
            .push_const(0)
            .push_const(0)
            .jmp_if_false("out")
            .jmp_if_false("out")
            .halt()
            .label("out")
            .out_val()
            .halt()
            .build();
        let entry = [MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }];
        assert_eq!(
            verify_code(&code, &entry, 1, None, 0),
            Err(CatalogError::BadPc { pc: 21 })
        );
    }

    #[test]
    fn bad_jump_fails_verification() {
        let code = TestOps::new().halt().jmp_rel(99).build();
        let bytes = build_catalog(
            &["hello"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::BadJump { .. }));
    }

    #[test]
    fn overlapping_chunks_fail_verification() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let strings_off = read_u32(&bytes, chunk_entry_offset(0) + 4).expect("strings offset");
        bytes[chunk_entry_offset(1) + 4..chunk_entry_offset(1) + 8]
            .copy_from_slice(&strings_off.to_le_bytes());
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::ChunkOutOfBounds));
    }

    #[test]
    fn duplicate_required_chunk_fails_verification() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        bytes[chunk_entry_offset(1)..chunk_entry_offset(1) + 4].copy_from_slice(b"STRL");
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::ChunkOutOfBounds));
    }

    #[test]
    fn truncated_code_chunk_fails_decode() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let code_len_pos = read_u32(&bytes, chunk_entry_offset(3) + 4).expect("code off") as usize;
        bytes[code_len_pos..code_len_pos + 4].copy_from_slice(&10_u32.to_le_bytes());
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::ChunkOutOfBounds));
    }

    #[test]
    fn truncated_local_operand_fails_decode() {
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &[Opcode::LoadLocal as u8, 0, 0],
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must reject truncated operand");
        assert!(matches!(err, CatalogError::TruncatedInstruction { pc: 0 }));
    }

    #[test]
    fn truncated_local_selector_operands_fail_decode() {
        for opcode in [Opcode::CheckSelector, Opcode::SelectLocal] {
            let bytes = build_catalog(
                &["main"],
                "",
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                &[opcode as u8, 0, 0],
            );
            let err = Catalog::from_bytes(&bytes).expect_err("must reject truncated operand");
            assert!(matches!(err, CatalogError::TruncatedInstruction { pc: 0 }));
        }
    }

    #[test]
    fn local_load_before_store_is_rejected() {
        let code = [Opcode::LoadLocal as u8, 0, 0, 0, 0, Opcode::Halt as u8];
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        assert_eq!(
            Catalog::from_bytes(&bytes).expect_err("load must follow store"),
            CatalogError::InvalidLocalSlot { pc: 0, slot: 0 }
        );
    }

    #[test]
    fn local_selector_before_store_is_rejected() {
        for opcode in [Opcode::CheckSelector, Opcode::SelectLocal] {
            let code = [opcode as u8, 0, 0, 0, 0, Opcode::Halt as u8];
            let bytes = build_catalog(
                &["main"],
                "",
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                &code,
            );
            assert_eq!(
                Catalog::from_bytes(&bytes).expect_err("selector must follow store"),
                CatalogError::InvalidLocalSlot { pc: 0, slot: 0 }
            );
        }
    }

    #[test]
    fn local_store_cannot_skip_dense_slot() {
        let code = [
            Opcode::PushConst as u8,
            1,
            0,
            0,
            0,
            Opcode::StoreLocal as u8,
            1,
            0,
            0,
            0,
            Opcode::Halt as u8,
        ];
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        assert_eq!(
            Catalog::from_bytes(&bytes).expect_err("store must not skip slot 0"),
            CatalogError::InvalidLocalSlot { pc: 5, slot: 1 }
        );
    }

    #[test]
    fn local_slot_replacement_is_valid_after_initialization() {
        let code = TestOps::new()
            .push_const(1)
            .store_local(0)
            .push_const(1)
            .store_local(0)
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        Catalog::from_bytes(&bytes).expect("replacement is valid");
    }

    #[test]
    fn local_initialization_on_only_one_branch_is_rejected() {
        let code = TestOps::new()
            .push_const(1)
            .jmp_if_false("init")
            .push_const(1)
            .store_local(0)
            .label("init")
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("one branch leaves slot uninitialized");
        assert!(matches!(err, CatalogError::InvalidLocalSlot { .. }));
    }

    #[test]
    fn local_initialization_on_both_branches_is_valid() {
        let code = TestOps::new()
            .push_const(1)
            .jmp_if_false("else")
            .push_const(1)
            .store_local(0)
            .jmp("join")
            .label("else")
            .push_const(1)
            .store_local(0)
            .label("join")
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        Catalog::from_bytes(&bytes).expect("both branches initialize slot");
    }

    #[test]
    fn local_load_before_store_on_backward_path_is_rejected() {
        let code = TestOps::new()
            .label("loop")
            .load_local(0)
            .out_val()
            .push_const(1)
            .store_local(0)
            .jmp("loop")
            .build();
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("backedge cannot initialize prior load");
        assert!(matches!(err, CatalogError::InvalidLocalSlot { .. }));
    }

    #[test]
    fn local_initialization_does_not_cross_message_entries() {
        let first = TestOps::new().push_const(1).store_local(0).halt().build();
        let second_pc = u32::try_from(first.len()).expect("pc");
        let mut code = first;
        code.extend_from_slice(&TestOps::new().load_local(0).out_val().halt().build());
        let bytes = build_catalog(
            &["first", "main", "value"],
            "",
            &[
                MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                },
                MessageEntry {
                    name_str_id: 1,
                    entry_pc: second_pc,
                },
            ],
            &code,
        );
        assert_eq!(
            Catalog::from_bytes(&bytes).expect_err("entries must initialize locals independently"),
            CatalogError::InvalidLocalSlot {
                pc: second_pc,
                slot: 0,
            }
        );
    }

    #[test]
    fn truncated_load_option_arg_operand_fails_decode() {
        let full = [
            Opcode::LoadOptionArg as u8,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            Opcode::Halt as u8,
        ];
        for len in 1..9 {
            let bytes = build_catalog(
                &["main", "arg", "fallback"],
                "",
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                &full[..len],
            );
            let err = Catalog::from_bytes(&bytes).expect_err("must reject truncation");
            assert!(matches!(err, CatalogError::TruncatedInstruction { pc: 0 }));
        }
    }

    #[test]
    fn invalid_load_option_arg_argument_ref_is_rejected() {
        let code = [
            Opcode::LoadOptionArg as u8,
            99,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            Opcode::Halt as u8,
        ];
        let bytes = build_catalog(
            &["main", "fallback"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must reject argument ref");
        assert_eq!(err, CatalogError::InvalidStringRef { pc: 0, id: 99 });
    }

    #[test]
    fn invalid_load_option_arg_fallback_ref_is_rejected() {
        let code = [
            Opcode::LoadOptionArg as u8,
            1,
            0,
            0,
            0,
            99,
            0,
            0,
            0,
            Opcode::Halt as u8,
        ];
        let bytes = build_catalog(
            &["main", "arg"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must reject fallback ref");
        assert_eq!(err, CatalogError::InvalidStringRef { pc: 0, id: 99 });
    }

    #[test]
    fn string_lengths_count_bytes_and_escape_at_255() {
        let short = "é".repeat(127);
        let wide = "x".repeat(255);
        let long = "y".repeat(65_536);
        let strings = ["", short.as_str(), wide.as_str(), long.as_str(), "end"];
        let bytes = build_catalog(&strings, "", &[], &[Opcode::Halt as u8]);
        let start = read_u32(&bytes, chunk_entry_offset(0) + 4).unwrap() as usize;
        assert_eq!(
            &bytes[start..start + 17],
            &[5, 0, 0, 0, 0, 254, 255, 255, 0, 0, 0, 255, 0, 0, 1, 0, 3]
        );
        let catalog = Catalog::from_vec(bytes).unwrap();
        for (id, expected) in (0..).zip(strings) {
            assert_eq!(catalog.string(id).unwrap(), expected);
        }
    }

    #[test]
    fn string_lengths_must_cover_the_exact_text_on_utf8_boundaries() {
        let check = |bytes: &[u8]| decode_strings(bytes, &(0..bytes.len())).unwrap_err();
        for malformed in [
            &[2, 0, 0, 0, 0][..],                      // missing length
            &[1, 0, 0, 0, 255, 0, 1],                  // truncated extended length
            &[2, 0, 0, 0, 255, 255, 255, 255, 255, 1], // length sum overflows
            &[1, 0, 0, 0, 2, b'a'],                    // truncated text
            &[1, 0, 0, 0, 0, b'a'],                    // excess text
        ] {
            assert_eq!(check(malformed), CatalogError::ChunkOutOfBounds);
        }
        // An inversion must not short-circuit boundary checks later in the pool.
        assert_eq!(
            check(&[4, 0, 0, 0, 1, 1, 1, 1, b'z', b'a', 0xc3, 0xa9]),
            CatalogError::InvalidUtf8
        );
        // The complete text is valid but neither half of é is a string.
        assert_eq!(
            check(&[2, 0, 0, 0, 1, 1, 0xc3, 0xa9]),
            CatalogError::InvalidUtf8
        );
    }

    #[test]
    fn invalid_utf8_string_table_is_rejected() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let strings_off =
            read_u32(&bytes, chunk_entry_offset(0) + 4).expect("strings off") as usize;
        let data_off = strings_off + 4 + 1;
        bytes[data_off] = 0xFF;
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::InvalidUtf8));
    }

    #[test]
    fn invalid_utf8_literals_table_is_rejected() {
        let code = [Opcode::Halt as u8];
        let mut bytes = build_catalog(
            &["main"],
            "ok",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let lits_off = read_u32(&bytes, chunk_entry_offset(1) + 4).expect("lits off") as usize;
        bytes[lits_off] = 0xFF;
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::InvalidUtf8));
    }

    #[test]
    fn invalid_message_name_ref_is_rejected() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 99,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidMessageNameRef { index: 0, id: 99 }
        );
    }

    #[test]
    fn unsorted_message_table_is_rejected() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog(
            &["main", "z", "a"],
            "",
            &[
                MessageEntry {
                    name_str_id: 1,
                    entry_pc: 0,
                },
                MessageEntry {
                    name_str_id: 2,
                    entry_pc: 0,
                },
            ],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::InvalidMessageOrder { index: 1 });
    }

    #[test]
    fn unterminated_entry_is_rejected() {
        let code = TestOps::new().out_slice(0, 1).build();
        let bytes = build_catalog(
            &["main"],
            "x",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::UnterminatedEntry { entry_pc: 0 });
    }

    #[test]
    fn stack_underflowing_bytecode_is_rejected() {
        let code = TestOps::new().out_val().halt().build();
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::BadPc { pc: 0 }));
    }

    #[test]
    fn out_arg_bytecode_is_verified() {
        let code = TestOps::new().out_arg(1).halt().build();
        let bytes = build_catalog(
            &["main", "name"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.code(), code.as_slice());
    }

    #[test]
    fn isolated_outputs_require_valid_operands_and_stack() {
        let check = |code: &[u8]| {
            let messages = [MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }];
            let bytes = build_catalog(&["main"], "", &messages, code);
            Catalog::from_bytes(&bytes).expect_err("invalid isolated output")
        };

        let mut arg = TestOps::new().out_arg(99).halt().build();
        arg[0] = Opcode::OutArgIsolated as u8;
        assert_eq!(
            check(&arg),
            CatalogError::InvalidStringRef { pc: 0, id: 99 }
        );

        let mut literal = TestOps::new().out_expr(0, 1).halt().build();
        literal[0] = Opcode::OutExprIsolated as u8;
        assert!(matches!(
            check(&literal),
            CatalogError::InvalidLiteralRef { pc: 0, .. }
        ));

        let empty = [Opcode::OutValIsolated as u8, Opcode::Halt as u8];
        assert_eq!(check(&empty), CatalogError::BadPc { pc: 0 });
    }

    #[test]
    fn invalid_output_string_ref_is_rejected() {
        let code = TestOps::new().out_lit(99).halt().build();
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::InvalidStringRef { pc: 0, id: 99 });
    }

    #[test]
    fn compact_literal_exits_validate_width_text_and_control_flow() {
        let entry = [MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }];
        let check = |code: &[u8]| verify_code(code, &entry, 1, Some("é"), 0);
        let halt = [Opcode::OutSliceHalt as u8, 0, 0, 0, 0, 2];
        assert_eq!(check(&halt), Ok(()));
        let mut jump = [Opcode::OutSliceJump as u8, 0, 0, 0, 0, 2, 0, 0, 0, 0];
        for code in [halt.as_slice(), jump.as_slice()] {
            assert_eq!(
                check(&code[..code.len() - 1]),
                Err(CatalogError::TruncatedInstruction { pc: 0 })
            );
            let mut split = code.to_vec();
            split[5] = 1;
            assert!(matches!(
                check(&split),
                Err(CatalogError::InvalidLiteralRef { .. })
            ));
        }
        jump[6..].copy_from_slice(&(-1_i32).to_le_bytes());
        assert_eq!(
            check(&jump),
            Err(CatalogError::BadJump {
                from_pc: 0,
                to_pc: 9
            })
        );
        let mut open = TestOps::new().select_arg(0).build();
        open.extend_from_slice(&halt);
        assert_eq!(
            check(&open),
            Err(CatalogError::InvalidSelectSequence {
                pc: 5,
                opcode: Opcode::OutSliceHalt
            })
        );
    }

    #[test]
    fn table_payload_is_one_instruction_with_checked_keys_slots_and_slices() {
        let entry = [MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }];
        let check = |code: &[u8]| verify_code(code, &entry, 1, Some("é"), 0);
        let mut code = TestOps::new()
            .load_arg(0)
            .store_local(0)
            .select_arg(0)
            .build();
        let start = code.len();
        let pc = u32::try_from(start).unwrap();
        code.extend_from_slice(&[
            Opcode::CaseTable as u8,
            1,
            1,
            0,
            0,
            0, // local
            0,
            0,
            0,
            0, // primary and secondary key
            0,
            0,
            0,
            2,
            0,
            0,
            0,
            2, // result and fallback
        ]);
        let end = code.len();
        code.extend_from_slice(&[Opcode::SelectEnd as u8, Opcode::Halt as u8]);
        assert_eq!(check(&code), Ok(()));
        assert_eq!(vm::decode(&code, pc).unwrap().next_pc as usize, end);
        for cut in start + 1..end {
            assert_eq!(
                check(&code[..cut]),
                Err(CatalogError::TruncatedInstruction { pc })
            );
        }
        for pos in [6, 8] {
            let mut invalid = code.clone();
            invalid[start + pos] = 1;
            assert_eq!(
                check(&invalid),
                Err(CatalogError::InvalidStringRef { pc, id: 1 })
            );
        }
        for pos in [13, 17] {
            let mut invalid = code.clone();
            invalid[start + pos] = 1;
            assert_eq!(
                check(&invalid),
                Err(CatalogError::InvalidLiteralRef {
                    pc,
                    offset: 0,
                    len: 1
                })
            );
        }
        let mut invalid = code.clone();
        invalid[start + 4] = 1;
        assert_eq!(
            check(&invalid),
            Err(CatalogError::InvalidLocalSlot { pc, slot: 1 })
        );
        assert_eq!(
            check(&code[start..]),
            Err(CatalogError::InvalidSelectSequence {
                pc: 0,
                opcode: Opcode::CaseTable
            })
        );
        code[0] = Opcode::Jmp as u8;
        code[1..5].copy_from_slice(&(pc - 5 + 4).to_le_bytes());
        assert_eq!(
            check(&code),
            Err(CatalogError::BadJump {
                from_pc: 0,
                to_pc: i64::from(pc + 4)
            })
        );
    }

    #[test]
    fn invalid_literal_slice_ref_is_rejected() {
        let code = TestOps::new().out_slice(4, 4).halt().build();
        let bytes = build_catalog(
            &["main"],
            "abc",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidLiteralRef {
                pc: 0,
                offset: 4,
                len: 4
            }
        );
    }

    #[test]
    fn literal_refs_must_land_on_utf8_boundaries() {
        for opcode in [Opcode::OutSlice, Opcode::OutExpr] {
            for (offset, len) in [(2, 1), (1, 1), (2, 0)] {
                let code = match opcode {
                    Opcode::OutSlice => TestOps::new().out_slice(offset, len).halt().build(),
                    Opcode::OutExpr => TestOps::new().out_expr(offset, len).halt().build(),
                    _ => unreachable!(),
                };
                let bytes = build_catalog(
                    &["main"],
                    "aé中",
                    &[MessageEntry {
                        name_str_id: 0,
                        entry_pc: 0,
                    }],
                    &code,
                );
                let err = Catalog::from_bytes(&bytes).expect_err("must reject invalid boundary");
                assert!(matches!(err, CatalogError::InvalidLiteralRef { pc: 0, .. }));
            }

            for (offset, len, expected) in [(1, 2, "é"), (3, 0, "")] {
                let code = match opcode {
                    Opcode::OutSlice => TestOps::new().out_slice(offset, len).halt().build(),
                    Opcode::OutExpr => TestOps::new().out_expr(offset, len).halt().build(),
                    _ => unreachable!(),
                };
                let bytes = build_catalog(
                    &["main"],
                    "aé中",
                    &[MessageEntry {
                        name_str_id: 0,
                        entry_pc: 0,
                    }],
                    &code,
                );
                let catalog = Catalog::from_bytes(&bytes).expect("valid boundary");
                assert_eq!(catalog.literal(offset, len).expect("literal"), expected);
            }
        }
    }

    #[test]
    fn literal_refs_require_a_lits_chunk() {
        let code = TestOps::new().out_slice(0, 0).halt().build();
        let mut bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        bytes[chunk_entry_offset(1)..chunk_entry_offset(1) + 4].copy_from_slice(b"JUNK");
        let err = Catalog::from_bytes(&bytes).expect_err("must reject missing LITS");
        assert!(matches!(
            err,
            CatalogError::InvalidLiteralRef {
                pc: 0,
                offset: 0,
                len: 0
            }
        ));
    }

    #[test]
    fn literal_accessor_checks_lits_bounds_and_utf8_boundaries() {
        let code = [Opcode::Halt as u8];
        let catalog = Catalog::from_bytes(&build_catalog(
            &["main"],
            "aé中",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        ))
        .expect("valid catalog");

        assert_eq!(catalog.literal(1, 2).expect("complete codepoint"), "é");
        assert_eq!(catalog.literal(3, 0).expect("empty slice"), "");
        assert!(matches!(
            catalog.literal(2, 1),
            Err(CatalogError::InvalidUtf8)
        ));
        assert!(matches!(
            catalog.literal(1, 1),
            Err(CatalogError::InvalidUtf8)
        ));
        assert!(matches!(
            catalog.literal(6, 1),
            Err(CatalogError::ChunkOutOfBounds)
        ));
        assert!(matches!(
            catalog.literal(u32::MAX, 1),
            Err(CatalogError::ChunkOutOfBounds)
        ));
    }

    #[test]
    fn select_arg_bytecode_is_verified() {
        let code = TestOps::new()
            .select_arg(1)
            .case_default("end")
            .out_slice(0, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "sel"],
            "x",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.code(), code.as_slice());
    }

    #[test]
    fn case_without_active_selector_is_rejected() {
        let code = TestOps::new().case_str_rel(1, 0).halt().build();
        let bytes = build_catalog(
            &["main", "one"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidSelectSequence {
                pc: 0,
                opcode: Opcode::CaseStr
            }
        );
    }

    #[test]
    fn unterminated_select_is_rejected() {
        let code = TestOps::new()
            .select_arg(1)
            .case_str_rel(1, 0)
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "one"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidSelectSequence {
                pc: 14,
                opcode: Opcode::Halt,
            }
        );
    }

    #[test]
    fn expr_fallback_without_immediate_call_is_rejected() {
        let code = TestOps::new().expr_fallback(1).halt().build();
        let bytes = build_catalog(
            &["main", "{$value}"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(err, CatalogError::InvalidExprFallbackSequence { pc: 5 });
    }

    #[test]
    fn invalid_function_ref_is_rejected() {
        for code in [
            TestOps::new().call_func(9, 0, 0).out_val().halt().build(),
            TestOps::new()
                .push_const(0)
                .project_select(9)
                .halt()
                .build(),
        ] {
            let bytes = build_catalog(
                &["main"],
                "",
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                &code,
            );
            let err = Catalog::from_bytes(&bytes).expect_err("must fail");
            let pc = if code[0] == Opcode::CallFunc as u8 {
                0
            } else {
                5
            };
            assert_eq!(err, CatalogError::InvalidFunctionRef { pc, fn_id: 9 });
        }
    }

    #[test]
    fn call_func_stack_requirements_are_verified() {
        let code = TestOps::new()
            .load_arg(0)
            .call_func(0, 2, 0)
            .out_val()
            .halt()
            .build();
        let bytes = build_catalog_with_funcs(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
            &[FuncEntry {
                name_str_id: 0,
                static_options: vec![],
            }],
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(err, CatalogError::BadPc { pc: 5 }));
    }

    #[test]
    fn func_chunk_round_trip() {
        let code = [Opcode::Halt as u8];
        let funcs = [
            FuncEntry {
                name_str_id: 1,
                static_options: vec![(2, 3)],
            },
            FuncEntry {
                name_str_id: 4,
                static_options: vec![],
            },
        ];
        // strings: 0=main, 1=number, 2=select, 3=plural, 4=integer
        let bytes = build_catalog_with_funcs(
            &["main", "number", "select", "plural", "integer"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
            &funcs,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.func_count(), 2);

        let f0 = catalog.func(0).expect("func 0");
        assert_eq!(f0.name_str_id, 1);
        assert_eq!(f0.static_options, vec![(2, 3)]);

        let f1 = catalog.func(1).expect("func 1");
        assert_eq!(f1.name_str_id, 4);
        assert!(f1.static_options.is_empty());

        assert!(catalog.func(2).is_none());
    }

    #[test]
    fn invalid_function_name_ref_is_rejected() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog_with_funcs(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
            &[FuncEntry {
                name_str_id: 99,
                static_options: vec![],
            }],
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidFunctionNameRef { index: 0, id: 99 }
        );
    }

    #[test]
    fn invalid_function_option_refs_are_rejected() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog_with_funcs(
            &["main", "number"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
            &[FuncEntry {
                name_str_id: 1,
                static_options: vec![(99, 100)],
            }],
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidFunctionOptionKeyRef { index: 0, id: 99 }
        );
    }

    #[test]
    fn invalid_function_option_value_ref_is_rejected() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog_with_funcs(
            &["main", "number", "style"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
            &[FuncEntry {
                name_str_id: 1,
                static_options: vec![(2, 100)],
            }],
        );
        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert_eq!(
            err,
            CatalogError::InvalidFunctionOptionValueRef { index: 0, id: 100 }
        );
    }

    #[test]
    fn catalog_without_func_chunk_has_empty_funcs() {
        let code = [Opcode::Halt as u8];
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.func_count(), 0);
        assert!(catalog.func(0).is_none());
    }

    #[test]
    fn extended_chunk_tables_check_unknown_chunks_for_overlap() {
        // Insert a sixth entry and shift all five existing payloads by one slot.
        let mut bytes = include_bytes!("testdata/catalog-v1.mfcat").to_vec();
        let extra = chunk_entry_offset(5);
        bytes[16..20].copy_from_slice(&6_u32.to_le_bytes());
        bytes.splice(extra..extra, [0; CHUNK_ENTRY_LEN]);
        for i in 0..5 {
            let pos = chunk_entry_offset(i) + 4;
            let offset = read_u32(&bytes, pos).unwrap() + u32::try_from(CHUNK_ENTRY_LEN).unwrap();
            bytes[pos..pos + 4].copy_from_slice(&offset.to_le_bytes());
        }
        let end = u32::try_from(bytes.len()).unwrap();
        bytes[extra..extra + 4].copy_from_slice(b"XTRA");
        bytes[extra + 4..extra + 8].copy_from_slice(&end.to_le_bytes());
        bytes[extra + 8..extra + 12].copy_from_slice(&1_u32.to_le_bytes());
        bytes.push(0);
        let catalog = Catalog::from_bytes(&bytes).unwrap();
        assert!(catalog.message_pc("greeting").is_some());

        let first = read_u32(&bytes, chunk_entry_offset(0) + 4).unwrap();
        bytes[extra + 4..extra + 8].copy_from_slice(&first.to_le_bytes());
        assert_eq!(
            Catalog::from_bytes(&bytes).unwrap_err(),
            CatalogError::ChunkOutOfBounds
        );
    }

    #[test]
    fn mutated_and_garbage_catalog_bytes_do_not_panic() {
        let base = build_catalog(
            &["main", "name"],
            "Hello",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &TestOps::new().out_slice(0, 5).halt().build(),
        );

        let mut seed = 0x4d46_4341_545f_4655_u64;
        for _ in 0..512 {
            let mut candidate = base.clone();
            mutate_bytes(&mut candidate, &mut seed);
            let _ = Catalog::from_bytes(&candidate);
        }

        for len in 0..128 {
            let mut garbage = vec![0_u8; len];
            for byte in &mut garbage {
                *byte = next_u8(&mut seed);
            }
            let _ = Catalog::from_bytes(&garbage);
        }
    }

    /// Three messages share the `HALT` at pc 0. If `HaltsScratch` failed to
    /// reset its visited buffer between messages, `msg_b` and `msg_c`'s DFS
    /// would see pc 0 as already-visited (from `main`) and report `UnterminatedEntry`.
    #[test]
    fn halts_reachable_buffer_is_reset_between_messages() {
        // pc 0:  HALT          (entry: "main")
        // pc 1:  JMP rel=-6    (entry: "msg_b")  next_pc=6,  target=0
        // pc 6:  JMP rel=-11   (entry: "msg_c")  next_pc=11, target=0
        // pc 11: HALT          (trailing sentinel so the code ends in HALT)
        let code = TestOps::new()
            .halt()
            .jmp_rel(-6)
            .jmp_rel(-11)
            .halt()
            .build();

        let bytes = build_catalog(
            &["main", "msg_b", "msg_c"],
            "",
            &[
                MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                },
                MessageEntry {
                    name_str_id: 1,
                    entry_pc: 1,
                },
                MessageEntry {
                    name_str_id: 2,
                    entry_pc: 6,
                },
            ],
            &code,
        );
        let catalog = Catalog::from_bytes(&bytes).expect("all three messages must verify");
        assert_eq!(catalog.message_pc("main"), Some(0));
        assert_eq!(catalog.message_pc("msg_b"), Some(1));
        assert_eq!(catalog.message_pc("msg_c"), Some(6));
    }

    fn mutate_bytes(bytes: &mut Vec<u8>, seed: &mut u64) {
        if bytes.is_empty() {
            return;
        }
        let flips = 1 + usize::from(next_u8(seed) % 8);
        for _ in 0..flips {
            let idx = next_usize(seed) % bytes.len();
            let delta = next_u8(seed).wrapping_add(1);
            bytes[idx] = bytes[idx].wrapping_add(delta);
        }

        match next_u64(seed) % 4 {
            0 => {
                let trim = next_usize(seed) % bytes.len();
                bytes.truncate(bytes.len().saturating_sub(trim));
            }
            1 => {
                let extra = usize::from(next_u8(seed) % 16);
                for _ in 0..extra {
                    bytes.push(next_u8(seed));
                }
            }
            _ => {}
        }
    }

    fn next_u8(seed: &mut u64) -> u8 {
        next_u64(seed).to_le_bytes()[0]
    }

    fn next_usize(seed: &mut u64) -> usize {
        let bytes = next_u64(seed).to_le_bytes();
        let mut out = [0_u8; size_of::<usize>()];
        out.copy_from_slice(&bytes[..size_of::<usize>()]);
        usize::from_le_bytes(out)
    }

    fn next_u64(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn many_acyclic_backward_jumps_are_accepted() {
        const BACKJUMPS: usize = (1 << 16) - 1;
        const JMP_LEN: usize = 5;

        let blocks_len = BACKJUMPS * JMP_LEN;
        let dispatchers_len = BACKJUMPS * JMP_LEN;
        let halt_pc = u32::try_from(blocks_len + dispatchers_len).expect("halt_pc fits in u32");

        let mut code = Vec::with_capacity(blocks_len + dispatchers_len + 1);

        for i in 0..BACKJUMPS {
            code.push(Opcode::Jmp as u8);
            let next_pc = i64::try_from(i * JMP_LEN + JMP_LEN).expect("pc fits in i64");
            let target = if i + 1 == BACKJUMPS {
                i64::from(halt_pc)
            } else {
                i64::try_from(blocks_len + (i + 1) * JMP_LEN).expect("target fits in i64")
            };
            let rel = i32::try_from(target - next_pc).expect("jump offset fits in i32");
            code.extend_from_slice(&rel.to_le_bytes());
        }

        for i in 0..BACKJUMPS {
            code.push(Opcode::Jmp as u8);
            let pc = blocks_len + i * JMP_LEN;
            let next_pc = i64::try_from(pc + JMP_LEN).expect("pc fits in i64");
            let target = i64::try_from(i * JMP_LEN).expect("target fits in i64");
            let rel = i32::try_from(target - next_pc).expect("jump offset fits in i32");
            code.extend_from_slice(&rel.to_le_bytes());
        }

        code.push(Opcode::Halt as u8);

        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: u32::try_from(blocks_len).expect("entry_pc fits in u32"),
            }],
            &code,
        );

        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.code(), code.as_slice());
    }

    #[test]
    fn shared_backward_jump_epilogue_is_accepted() {
        let code = TestOps::new()
            .push_const(1)
            .jmp_if_false("fallthrough")
            .jmp("epilogue")
            .label("halt")
            .halt()
            .label("fallthrough")
            .jmp("epilogue")
            .label("epilogue")
            .jmp("halt")
            .build();

        let bytes = build_catalog(
            &["main", "x"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );

        let catalog = Catalog::from_bytes(&bytes).expect("valid catalog");
        assert_eq!(catalog.code(), code.as_slice());
    }

    #[test]
    fn unconditional_loop_is_rejected() {
        let code = TestOps::new().label("top").jmp("top").build();
        let bytes = build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );

        let err = Catalog::from_bytes(&bytes).expect_err("must fail");
        assert!(matches!(
            err,
            CatalogError::AmbiguouslyTerminatedEntry { entry_pc: 0 }
        ));
    }
}
