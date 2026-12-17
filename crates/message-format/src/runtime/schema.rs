// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shared executable catalog schema.
//!
//! This module owns the stable bytecode/catalog contract shared between the
//! compiler and runtime:
//!
//! - function and message table entry layouts
//! - opcode assignments
//! - instruction decoding metadata
//!
//! The compiler targets this schema when emitting catalogs. The runtime
//! verifier and VM interpret the same schema when loading and executing them.

#[cfg(test)]
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt;

use crate::runtime::{catalog::read_i32, error::CatalogError};

/// An entry in [`host::Program::messages`](crate::host::Program::messages).
/// Resolve [`Self::name_str_id`] with
/// [`host::Program::string`](crate::host::Program::string) or pass
/// [`Self::entry_pc`] to [`decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageEntry {
    /// Message name string-pool id.
    pub name_str_id: u32,
    /// Entrypoint program counter in `CODE` bytes.
    pub entry_pc: u32,
}

/// Function name and static options from [`host::Program::func`](crate::host::Program::func).
/// Use [`host::Program::string`](crate::host::Program::string) to read each string-pool ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuncEntry {
    /// Function name string-pool id (e.g. `"number"`).
    pub name_str_id: u32,
    /// Static options as (`key_str_id`, `value_str_id`) pairs.
    pub static_options: Vec<(u32, u32)>,
}

/// Operation in [`Decoded::opcode`]. Match it when inspecting catalog bytecode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u8)]
pub enum Opcode {
    /// Stop execution.
    Halt = 0x00,
    /// Relative unconditional jump.
    Jmp = 0x01,
    /// Relative jump when popped value is falsey.
    JmpIfFalse = 0x02,
    /// Push constant from pool.
    PushConst = 0x10,
    /// Load argument by string-pool id.
    LoadArg = 0x11,
    /// Store the top stack value in a message-local slot.
    StoreLocal = 0x12,
    /// Load a cloned value from a message-local slot.
    LoadLocal = 0x13,
    /// Load an argument by string-pool id, falling back to a string-pool id
    /// when the argument is missing.
    LoadOptionArg = 0x14,
    /// Validate a message-local selector value without consuming it.
    CheckSelector = 0x15,
    /// Resolve the popped value through optionless built-in `string` semantics.
    ResolveString = 0x16,
    /// Output pool string by id.
    OutLit = 0x20,
    /// Output literal slice by offset and length.
    OutSlice = 0x21,
    /// Pop and output runtime value.
    OutVal = 0x22,
    /// Output literal expression slice by offset and length (sink: expression event).
    OutExpr = 0x23,
    /// Output one argument directly by string-pool id.
    OutArg = 0x24,
    /// Load one selector argument directly by string-pool id.
    SelectArg = 0x25,
    /// Select using a previously validated message-local value.
    SelectLocal = 0x26,
    /// Select an optionless built-in string argument directly.
    SelectStringArg = 0x27,
    /// Pop and output a value with default bidi isolation.
    OutValIsolated = 0x28,
    /// Output a literal expression slice with default bidi isolation.
    OutExprIsolated = 0x29,
    /// Output an argument directly with default bidi isolation.
    OutArgIsolated = 0x2A,
    /// Emit a literal slice and stop. Operands are a little-endian `u32`
    /// byte offset into LITS and a `u8` byte length.
    OutSliceHalt = 0x2B,
    /// Emit a literal slice and jump. The slice uses the same operands as
    /// [`Self::OutSliceHalt`], followed by a little-endian `i32` displacement
    /// relative to the end of this instruction.
    OutSliceJump = 0x2C,
    /// Begin select dispatch.
    SelectBegin = 0x30,
    /// Case compare against string-pool id.
    CaseStr = 0x31,
    /// Default case jump.
    CaseDefault = 0x32,
    /// End select dispatch.
    SelectEnd = 0x33,
    /// Compare an initialized local with one case key and jump on a miss.
    ///
    /// The operands are a little-endian local slot (`u16`), string ID (`u16`)
    /// and signed displacement (`i32`) from the next instruction. Matching
    /// uses the same rules as [`Self::SelectLocal`] followed by [`Self::CaseStr`].
    /// Leaves the stack and any enclosing selector unchanged.
    JmpIfLocalMiss = 0x34,
    /// Match the active selector and optional string locals, then emit one
    /// literal. The first primary hit chooses a row. A secondary miss or no
    /// primary hit selects the final (fallback) literal.
    ///
    /// The header holds a `u8` secondary column count and a little-endian
    /// `u16` row count. Next come the local slots, primary keys, then
    /// row-major secondary keys (all little-endian `u16`). Each row and the
    /// fallback have a three-byte little-endian literal offset and a one-byte
    /// length. Use [`Decoded::next_pc`] to skip the complete table. Each
    /// key comparison consumes one extra unit of fuel.
    CaseTable = 0x35,
    /// Host function call.
    CallFunc = 0x40,
    /// Set expression fallback string for error recovery.
    ExprFallback = 0x41,
    /// Host function call for selection (zero-allocation fast path).
    CallSelect = 0x42,
    /// Project a prechecked stored value through its selection function.
    ProjectSelect = 0x43,
    /// Markup open tag with name and options.
    MarkupOpen = 0x50,
    /// Markup close tag with name and options.
    MarkupClose = 0x51,
    /// Self-closing markup tag with name and options.
    MarkupStandalone = 0x52,
}

impl Opcode {
    // Keep opcode conversion and width lookup visible to the checked
    // decoder. The verifier and VM both use this path for every instruction.
    /// Width in bytes of the opcode and its fixed operands.
    ///
    /// For [`Self::CaseTable`] this is just the four-byte header. Use
    /// [`decode`] and [`Decoded::next_pc`] to walk an instruction stream.
    #[must_use]
    #[inline(always)]
    pub fn bytes(self) -> usize {
        match self {
            Self::Halt => 1,
            Self::Jmp => 5,
            Self::JmpIfFalse => 5,
            Self::PushConst => 5,
            Self::LoadArg => 5,
            Self::LoadOptionArg => 9,
            Self::CheckSelector | Self::StoreLocal | Self::LoadLocal | Self::SelectLocal => 5,
            Self::ResolveString => 1,
            Self::OutLit => 5,
            Self::OutSlice => 9,
            Self::OutSliceHalt => 6,
            Self::OutSliceJump => 10,
            Self::OutVal | Self::OutValIsolated => 1,
            Self::OutExpr | Self::OutExprIsolated => 9,
            Self::OutArg | Self::OutArgIsolated => 5,
            Self::SelectArg | Self::SelectStringArg => 5,
            Self::SelectBegin => 1,
            Self::CaseStr | Self::JmpIfLocalMiss => 9,
            Self::CaseTable => 4,
            Self::CaseDefault => 5,
            Self::SelectEnd => 1,
            Self::CallFunc => 5,
            Self::ExprFallback => 5,
            Self::CallSelect => 5,
            Self::ProjectSelect => 3,
            Self::MarkupOpen => 6,
            Self::MarkupClose | Self::MarkupStandalone => 6,
        }
    }
}

impl TryFrom<u8> for Opcode {
    type Error = u8;

    #[inline(always)]
    fn try_from(value: u8) -> Result<Self, u8> {
        match value {
            0x00 => Ok(Self::Halt),
            0x01 => Ok(Self::Jmp),
            0x02 => Ok(Self::JmpIfFalse),
            0x10 => Ok(Self::PushConst),
            0x11 => Ok(Self::LoadArg),
            0x14 => Ok(Self::LoadOptionArg),
            0x15 => Ok(Self::CheckSelector),
            0x16 => Ok(Self::ResolveString),
            0x12 => Ok(Self::StoreLocal),
            0x13 => Ok(Self::LoadLocal),
            0x20 => Ok(Self::OutLit),
            0x21 => Ok(Self::OutSlice),
            0x22 => Ok(Self::OutVal),
            0x23 => Ok(Self::OutExpr),
            0x24 => Ok(Self::OutArg),
            0x25 => Ok(Self::SelectArg),
            0x26 => Ok(Self::SelectLocal),
            0x27 => Ok(Self::SelectStringArg),
            0x28 => Ok(Self::OutValIsolated),
            0x29 => Ok(Self::OutExprIsolated),
            0x2A => Ok(Self::OutArgIsolated),
            0x2B => Ok(Self::OutSliceHalt),
            0x2C => Ok(Self::OutSliceJump),
            0x30 => Ok(Self::SelectBegin),
            0x31 => Ok(Self::CaseStr),
            0x32 => Ok(Self::CaseDefault),
            0x33 => Ok(Self::SelectEnd),
            0x34 => Ok(Self::JmpIfLocalMiss),
            0x35 => Ok(Self::CaseTable),
            0x40 => Ok(Self::CallFunc),
            0x41 => Ok(Self::ExprFallback),
            0x42 => Ok(Self::CallSelect),
            0x43 => Ok(Self::ProjectSelect),
            0x50 => Ok(Self::MarkupOpen),
            0x51 => Ok(Self::MarkupClose),
            0x52 => Ok(Self::MarkupStandalone),
            other => Err(other),
        }
    }
}

impl fmt::Display for Opcode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?} (0x{:02x})", *self as u8)
    }
}

/// One instruction from [`decode`] on [`host::Program::code`](crate::host::Program::code).
/// Use [`Self::next_pc`] to read the next instruction in byte order.
#[derive(Debug, Clone, Copy)]
pub struct Decoded {
    /// Opcode.
    pub opcode: Opcode,
    /// Program counter of this instruction.
    pub pc: u32,
    /// Program counter of next linear instruction.
    pub next_pc: u32,
    rel32: Option<i32>,
}

impl Decoded {
    /// Return jump target absolute pc, if this instruction carries a relative jump operand.
    #[must_use]
    pub fn jump_target(self) -> Option<i64> {
        self.rel32
            .map(|rel| i64::from(self.next_pc) + i64::from(rel))
    }

    /// Control-flow category for this opcode.
    #[must_use]
    pub fn flow_kind(self) -> FlowKind {
        match self.opcode {
            Opcode::Halt | Opcode::OutSliceHalt => FlowKind::Stop,
            Opcode::Jmp | Opcode::CaseDefault | Opcode::OutSliceJump => FlowKind::JumpOnly,
            Opcode::JmpIfFalse | Opcode::CaseStr | Opcode::JmpIfLocalMiss => FlowKind::Conditional,
            _ => FlowKind::Linear,
        }
    }
}

/// The result of [`Decoded::flow_kind`] for tracing possible execution paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowKind {
    /// Execution stops.
    Stop,
    /// Only linear fallthrough.
    Linear,
    /// Only jumps to target.
    JumpOnly,
    /// Both fallthrough and jump edge.
    Conditional,
}

/// Decode one instruction according to the shared executable schema.
#[inline(always)]
pub fn decode(code: &[u8], pc: u32) -> Result<Decoded, CatalogError> {
    let (pc_usize, opcode, next_pc) = decode_opcode_and_next_pc(code, pc)?;

    let rel32 = match opcode {
        Opcode::Jmp | Opcode::JmpIfFalse | Opcode::CaseDefault => {
            Some(read_i32(code, pc_usize + 1)?)
        }
        Opcode::CaseStr | Opcode::JmpIfLocalMiss => Some(read_i32(code, pc_usize + 5)?),
        Opcode::OutSliceJump => Some(read_i32(code, pc_usize + 6)?),
        _ => None,
    };

    Ok(Decoded {
        opcode,
        pc,
        next_pc,
        rel32,
    })
}

#[inline(always)]
pub(crate) fn decode_opcode_and_next_pc(
    code: &[u8],
    pc: u32,
) -> Result<(usize, Opcode, u32), CatalogError> {
    let pc_usize = usize::try_from(pc).map_err(|_| CatalogError::TruncatedInstruction { pc })?;
    let raw = *code
        .get(pc_usize)
        .ok_or(CatalogError::TruncatedInstruction { pc })?;
    let opcode =
        Opcode::try_from(raw).map_err(|opcode| CatalogError::UnknownOpcode { pc, opcode })?;
    let len = if opcode == Opcode::CaseTable {
        let &[_, columns, lo, hi] = code[pc_usize..]
            .first_chunk()
            .ok_or(CatalogError::TruncatedInstruction { pc })?;
        // At most 256 columns and 65,535 rows, including on 32-bit targets.
        CaseTable::size(columns, u16::from_le_bytes([lo, hi]))
    } else {
        opcode.bytes()
    };
    let len_u32 = u32::try_from(len).map_err(|_| CatalogError::TruncatedInstruction { pc })?;
    let next_pc = pc
        .checked_add(len_u32)
        .ok_or(CatalogError::TruncatedInstruction { pc })?;
    if !usize::try_from(next_pc).is_ok_and(|next| next <= code.len()) {
        return Err(CatalogError::TruncatedInstruction { pc });
    }
    Ok((pc_usize, opcode, next_pc))
}

/// Columns borrowed from one complete, width-checked `CaseTable` instruction.
pub(crate) struct CaseTable<'a> {
    pub(crate) slots: &'a [[u8; 2]],
    pub(crate) primary: &'a [[u8; 2]],
    pub(crate) secondary: &'a [[u8; 2]],
    pub(crate) literals: &'a [[u8; 4]],
}

impl<'a> CaseTable<'a> {
    pub(crate) fn size(columns: u8, rows: u16) -> usize {
        let columns = usize::from(columns);
        // One slot per secondary column, then all keys and a fallback slice.
        Opcode::CaseTable.bytes() + 2 * columns + (6 + 2 * columns) * usize::from(rows) + 4
    }

    #[inline]
    pub(crate) fn from_instruction(bytes: &'a [u8]) -> Self {
        let columns = usize::from(bytes[1]);
        let rows = usize::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        let body = &bytes[Opcode::CaseTable.bytes()..];
        let (ids, literals) = body.split_at(body.len() - 4 * (rows + 1));
        let (slots, keys) = ids.as_chunks::<2>().0.split_at(columns);
        let (primary, secondary) = keys.split_at(rows);
        Self {
            slots,
            primary,
            secondary,
            literals: literals.as_chunks().0,
        }
    }

    pub(crate) fn literal([lo, mid, hi, len]: [u8; 4]) -> (u32, u32) {
        (u32::from_le_bytes([lo, mid, hi, 0]), u32::from(len))
    }
}

/// Fluent bytecode builder for tests.
///
/// Eliminates manual byte arithmetic — especially for jump offsets — by
/// supporting symbolic labels that are resolved in `build()`.
#[cfg(test)]
pub(crate) struct TestOps {
    code: Vec<u8>,
    labels: BTreeMap<&'static str, usize>,
    /// (label name, patch offset of rel32, `next_pc` after the instruction)
    fixups: Vec<(&'static str, usize, usize)>,
}

#[cfg(test)]
#[allow(
    unreachable_pub,
    dead_code,
    reason = "pub methods are the builder API surface used in tests"
)]
impl TestOps {
    pub fn new() -> Self {
        Self {
            code: Vec::new(),
            labels: BTreeMap::new(),
            fixups: Vec::new(),
        }
    }

    // -- 1-byte instructions --------------------------------------------------

    pub fn halt(mut self) -> Self {
        self.code.push(Opcode::Halt as u8);
        self
    }

    pub fn select_begin(mut self) -> Self {
        self.code.push(Opcode::SelectBegin as u8);
        self
    }

    pub fn select_end(mut self) -> Self {
        self.code.push(Opcode::SelectEnd as u8);
        self
    }

    pub fn out_val(mut self) -> Self {
        self.code.push(Opcode::OutVal as u8);
        self
    }

    // -- 5-byte: opcode + u32 -------------------------------------------------

    pub fn push_const(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::PushConst as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    pub fn load_arg(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::LoadArg as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    /// Store the top stack value in a message-local slot.
    pub fn store_local(mut self, slot: u32) -> Self {
        self.code.push(Opcode::StoreLocal as u8);
        self.code.extend_from_slice(&slot.to_le_bytes());
        self
    }

    /// Load a message-local slot onto the stack.
    pub fn load_local(mut self, slot: u32) -> Self {
        self.code.push(Opcode::LoadLocal as u8);
        self.code.extend_from_slice(&slot.to_le_bytes());
        self
    }

    /// Validate a message-local selector value without consuming it.
    pub fn check_selector(mut self, slot: u32) -> Self {
        self.code.push(Opcode::CheckSelector as u8);
        self.code.extend_from_slice(&slot.to_le_bytes());
        self
    }

    pub fn out_lit(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::OutLit as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    pub fn out_arg(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::OutArg as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    pub fn select_arg(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::SelectArg as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    /// Select using a previously validated message-local value.
    pub fn select_local(mut self, slot: u32) -> Self {
        self.code.push(Opcode::SelectLocal as u8);
        self.code.extend_from_slice(&slot.to_le_bytes());
        self
    }

    pub fn expr_fallback(mut self, str_id: u32) -> Self {
        self.code.push(Opcode::ExprFallback as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self
    }

    // -- 9-byte: opcode + u32 + u32 -------------------------------------------

    pub fn out_slice(mut self, offset: u32, len: u32) -> Self {
        self.code.push(Opcode::OutSlice as u8);
        self.code.extend_from_slice(&offset.to_le_bytes());
        self.code.extend_from_slice(&len.to_le_bytes());
        self
    }

    pub fn out_expr(mut self, offset: u32, len: u32) -> Self {
        self.code.push(Opcode::OutExpr as u8);
        self.code.extend_from_slice(&offset.to_le_bytes());
        self.code.extend_from_slice(&len.to_le_bytes());
        self
    }

    // -- label-based jumps (rel32 resolved in build) --------------------------

    pub fn jmp(mut self, label: &'static str) -> Self {
        self.code.push(Opcode::Jmp as u8);
        let patch = self.code.len();
        self.code.extend_from_slice(&0_i32.to_le_bytes());
        let next_pc = self.code.len();
        self.fixups.push((label, patch, next_pc));
        self
    }

    pub fn jmp_if_false(mut self, label: &'static str) -> Self {
        self.code.push(Opcode::JmpIfFalse as u8);
        let patch = self.code.len();
        self.code.extend_from_slice(&0_i32.to_le_bytes());
        let next_pc = self.code.len();
        self.fixups.push((label, patch, next_pc));
        self
    }

    pub fn case_str(mut self, str_id: u32, label: &'static str) -> Self {
        self.code.push(Opcode::CaseStr as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        let patch = self.code.len();
        self.code.extend_from_slice(&0_i32.to_le_bytes());
        let next_pc = self.code.len();
        self.fixups.push((label, patch, next_pc));
        self
    }

    pub fn case_default(mut self, label: &'static str) -> Self {
        self.code.push(Opcode::CaseDefault as u8);
        let patch = self.code.len();
        self.code.extend_from_slice(&0_i32.to_le_bytes());
        let next_pc = self.code.len();
        self.fixups.push((label, patch, next_pc));
        self
    }

    // -- raw-offset jumps (no label resolution) -------------------------------

    pub fn jmp_rel(mut self, rel: i32) -> Self {
        self.code.push(Opcode::Jmp as u8);
        self.code.extend_from_slice(&rel.to_le_bytes());
        self
    }

    pub fn jmp_if_false_rel(mut self, rel: i32) -> Self {
        self.code.push(Opcode::JmpIfFalse as u8);
        self.code.extend_from_slice(&rel.to_le_bytes());
        self
    }

    pub fn jmp_if_local_miss_rel(mut self, slot: u16, key: u16, rel: i32) -> Self {
        self.code.push(Opcode::JmpIfLocalMiss as u8);
        self.code.extend_from_slice(&slot.to_le_bytes());
        self.code.extend_from_slice(&key.to_le_bytes());
        self.code.extend_from_slice(&rel.to_le_bytes());
        self
    }

    pub fn case_str_rel(mut self, str_id: u32, rel: i32) -> Self {
        self.code.push(Opcode::CaseStr as u8);
        self.code.extend_from_slice(&str_id.to_le_bytes());
        self.code.extend_from_slice(&rel.to_le_bytes());
        self
    }

    pub fn case_default_rel(mut self, rel: i32) -> Self {
        self.code.push(Opcode::CaseDefault as u8);
        self.code.extend_from_slice(&rel.to_le_bytes());
        self
    }

    // -- function calls: opcode + u16(fn_id) + u8(arg_count) + u8(optc) ------

    pub fn call_func(mut self, fn_id: u16, arg_count: u8, optc: u8) -> Self {
        self.code.push(Opcode::CallFunc as u8);
        self.code.extend_from_slice(&fn_id.to_le_bytes());
        self.code.push(arg_count);
        self.code.push(optc);
        self
    }

    pub fn call_select(mut self, fn_id: u16, arg_count: u8, optc: u8) -> Self {
        self.code.push(Opcode::CallSelect as u8);
        self.code.extend_from_slice(&fn_id.to_le_bytes());
        self.code.push(arg_count);
        self.code.push(optc);
        self
    }

    pub fn project_select(mut self, fn_id: u16) -> Self {
        self.code.push(Opcode::ProjectSelect as u8);
        self.code.extend_from_slice(&fn_id.to_le_bytes());
        self
    }

    // -- markup: opcode + u32(name_id) + u8(optc) ----------------------------

    pub fn markup_open(mut self, name_id: u32, optc: u8) -> Self {
        self.code.push(Opcode::MarkupOpen as u8);
        self.code.extend_from_slice(&name_id.to_le_bytes());
        self.code.push(optc);
        self
    }

    pub fn markup_close(mut self, name_id: u32, optc: u8) -> Self {
        self.code.push(Opcode::MarkupClose as u8);
        self.code.extend_from_slice(&name_id.to_le_bytes());
        self.code.push(optc);
        self
    }

    // -- pseudo-instructions --------------------------------------------------

    /// Zero-width label marker at the current byte offset.
    pub fn label(mut self, name: &'static str) -> Self {
        let offset = self.code.len();
        if self.labels.insert(name, offset).is_some() {
            panic!("duplicate label: {name}");
        }
        self
    }

    /// Append raw bytes (escape hatch for unusual encodings).
    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.code.extend_from_slice(bytes);
        self
    }

    /// Consume the builder and return the bytecode, resolving all label fixups.
    ///
    /// # Panics
    ///
    /// Panics if any label referenced by a jump was never defined.
    pub fn build(mut self) -> Vec<u8> {
        for (label, patch, next_pc) in &self.fixups {
            let target = self
                .labels
                .get(label)
                .unwrap_or_else(|| panic!("unresolved label: {label}"));
            let target_i = isize::try_from(*target).expect("target overflows isize");
            let next_i = isize::try_from(*next_pc).expect("next_pc overflows isize");
            let rel = i32::try_from(target_i - next_i).expect("jump offset overflows i32");
            self.code[*patch..*patch + 4].copy_from_slice(&rel.to_le_bytes());
        }
        self.code
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn simple_bytecode_matches_expected_bytes() {
        let code = TestOps::new().out_arg(1).halt().build();
        assert_eq!(
            code,
            vec![Opcode::OutArg as u8, 1, 0, 0, 0, Opcode::Halt as u8]
        );
    }

    #[test]
    fn forward_label_resolution() {
        let code = TestOps::new()
            .jmp("end")
            .out_arg(1)
            .label("end")
            .halt()
            .build();
        // JMP next_pc=5, target=10 → rel=5
        assert_eq!(
            code,
            vec![
                Opcode::Jmp as u8,
                5,
                0,
                0,
                0,
                Opcode::OutArg as u8,
                1,
                0,
                0,
                0,
                Opcode::Halt as u8,
            ]
        );
    }

    #[test]
    fn backward_label_resolution() {
        let code = TestOps::new()
            .label("top")
            .load_arg(1)
            .jmp_if_false("top")
            .halt()
            .build();
        // JMP_IF_FALSE next_pc=10, target=0 → rel=-10
        let rel = (-10_i32).to_le_bytes();
        assert_eq!(
            code,
            vec![
                Opcode::LoadArg as u8,
                1,
                0,
                0,
                0,
                Opcode::JmpIfFalse as u8,
                rel[0],
                rel[1],
                rel[2],
                rel[3],
                Opcode::Halt as u8,
            ]
        );
    }

    #[test]
    #[should_panic(expected = "duplicate label")]
    fn duplicate_label_panics() {
        TestOps::new().label("x").label("x").build();
    }

    #[test]
    #[should_panic(expected = "unresolved label")]
    fn unresolved_label_panics() {
        TestOps::new().jmp("missing").build();
    }

    #[test]
    fn select_dispatch_matches_handwritten_bytes() {
        // Reproduce the canonical select pattern from vm.rs tests.
        let handwritten: Vec<u8> = vec![
            Opcode::SelectArg as u8,
            1,
            0,
            0,
            0,
            Opcode::CaseStr as u8,
            2,
            0,
            0,
            0,
            5,
            0,
            0,
            0,
            Opcode::CaseDefault as u8,
            14,
            0,
            0,
            0,
            Opcode::OutSlice as u8,
            0,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            Opcode::Jmp as u8,
            9,
            0,
            0,
            0,
            Opcode::OutSlice as u8,
            1,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            Opcode::SelectEnd as u8,
            Opcode::Halt as u8,
        ];
        let built = TestOps::new()
            .select_arg(1)
            .case_str(2, "hit")
            .case_default("default")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("default")
            .out_slice(1, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        assert_eq!(built, handwritten);
    }
}
