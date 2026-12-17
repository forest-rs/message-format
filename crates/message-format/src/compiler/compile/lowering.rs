// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use core::hash::BuildHasher;

use hashbrown::{DefaultHashBuilder, HashMap, hash_map::RawEntryMut};

use crate::runtime::schema;

use crate::compiler::semantic::{
    CallExpr, FunctionOption, FunctionOptionValue, FunctionSpec, Operand, Part, SelectExpr,
    SelectorExpr,
};

use super::frontend::{BuiltinNumericSelectorMode, builtin_numeric_selector_mode};
use super::interning::{FunctionCatalogKey, StringPool, call_fallback};
use super::{CompileError, LiteralDeduplication, LiteralStats, function_dynamic_options};

pub(super) struct LiteralPool {
    mode: LiteralDeduplication,
    bytes: String,
    offsets: HashMap<LiteralSpan, ()>,
    hash_builder: DefaultHashBuilder,
    stats: LiteralStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LiteralSpan {
    off: u32,
    len: u32,
}

impl LiteralPool {
    pub(super) fn new(mode: LiteralDeduplication) -> Self {
        Self {
            mode,
            bytes: String::new(),
            offsets: HashMap::new(),
            hash_builder: DefaultHashBuilder::default(),
            stats: LiteralStats {
                deduplication: mode,
                ..LiteralStats::default()
            },
        }
    }

    pub(super) fn intern(&mut self, value: &str) -> Result<(u32, u32), CompileError> {
        let len =
            u32::try_from(value.len()).map_err(|_| CompileError::size_overflow("literal data"))?;
        self.stats.literal_slices += 1;
        self.stats.input_literal_bytes += value.len();

        if value.is_empty() {
            return Ok((0, len));
        }

        if self.mode == LiteralDeduplication::Disabled {
            return self.append(value, len);
        }

        let hash = hash_str(&self.hash_builder, value);
        match self
            .offsets
            .raw_entry_mut()
            .from_hash(hash, |span| span_matches(self.bytes.as_str(), *span, value))
        {
            RawEntryMut::Occupied(entry) => {
                self.stats.duplicate_literals += 1;
                self.stats.duplicate_literal_bytes += value.len();
                if self.mode == LiteralDeduplication::Enabled {
                    self.stats.saved_literal_bytes += value.len();
                    return Ok((entry.key().off, len));
                }
            }
            RawEntryMut::Vacant(entry) => {
                let (offset, len) = append_literal(&mut self.bytes, &mut self.stats, value, len)?;
                entry.insert_with_hasher(hash, LiteralSpan { off: offset, len }, (), |span| {
                    hash_str(
                        &self.hash_builder,
                        span_text(self.bytes.as_str(), *span)
                            .expect("literal span must reference appended bytes"),
                    )
                });
                self.stats.unique_literals += 1;
                self.stats.unique_literal_bytes += value.len();
                return Ok((offset, len));
            }
        }

        self.append(value, len)
    }

    fn append(&mut self, value: &str, len: u32) -> Result<(u32, u32), CompileError> {
        append_literal(&mut self.bytes, &mut self.stats, value, len)
    }

    pub(super) fn into_parts(self) -> (String, LiteralStats) {
        (self.bytes, self.stats)
    }
}

fn span_matches(bytes: &str, span: LiteralSpan, value: &str) -> bool {
    span_text(bytes, span) == Some(value)
}

fn span_text(bytes: &str, span: LiteralSpan) -> Option<&str> {
    let start = span.off as usize;
    let len = span.len as usize;
    let end = start.checked_add(len)?;
    bytes.get(start..end)
}

fn append_literal(
    bytes: &mut String,
    stats: &mut LiteralStats,
    value: &str,
    len: u32,
) -> Result<(u32, u32), CompileError> {
    let offset =
        u32::try_from(bytes.len()).map_err(|_| CompileError::size_overflow("literal data"))?;
    bytes.push_str(value);
    stats.emitted_literal_bytes += value.len();
    Ok((offset, len))
}

fn hash_str(builder: &DefaultHashBuilder, value: &str) -> u64 {
    builder.hash_one(value)
}

pub(super) fn lower_message(
    parts: &[Part],
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
    isolate: bool,
) -> Result<(), CompileError> {
    let mut state = LoweringState {
        isolate,
        ..LoweringState::default()
    };
    lower_parts_inner(parts, string_map, func_map, literals, code, &mut state)?;
    state.emit_exit_opcode(code, schema::Opcode::Halt, schema::Opcode::OutSliceHalt);
    Ok(())
}

#[derive(Default)]
struct LoweringState {
    default_depth: Option<usize>,
    default_jumps: Vec<usize>,
    end_jumps: Vec<usize>,
    depth: usize,
    isolate: bool,
    short_slice_end: Option<usize>,
}

impl LoweringState {
    // The next arm determines whether the previous body needs a jump.
    // Fuse only its last instruction, before any successor has been emitted.
    fn emit_exit_opcode(
        &mut self,
        code: &mut Vec<u8>,
        plain: schema::Opcode,
        fused: schema::Opcode,
    ) {
        if self.short_slice_end.take() == Some(code.len()) {
            let start = code.len() - schema::Opcode::OutSlice.bytes();
            code[start] = fused as u8;
            // Keep the low byte of the little-endian length.
            code.truncate(start + schema::Opcode::OutSliceHalt.bytes());
        } else {
            code.push(plain as u8);
        }
    }
}

fn lower_parts_inner(
    parts: &[Part],
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
    state: &mut LoweringState,
) -> Result<(), CompileError> {
    let output = if state.isolate {
        schema::Opcode::OutValIsolated
    } else {
        schema::Opcode::OutVal
    };
    for part in parts {
        match part {
            Part::CheckSelector(slot) => {
                code.push(schema::Opcode::CheckSelector as u8);
                code.extend_from_slice(&slot.to_le_bytes());
            }
            Part::Text(value) => {
                let (off, len) = literals.intern(value)?;
                code.push(schema::Opcode::OutSlice as u8);
                code.extend_from_slice(&off.to_le_bytes());
                code.extend_from_slice(&len.to_le_bytes());
                state.short_slice_end = u8::try_from(len).ok().map(|_| code.len());
            }
            Part::Literal(value) => {
                let (off, len) = literals.intern(value)?;
                code.push(if state.isolate {
                    schema::Opcode::OutExprIsolated
                } else {
                    schema::Opcode::OutExpr
                } as u8);
                code.extend_from_slice(&off.to_le_bytes());
                code.extend_from_slice(&len.to_le_bytes());
            }
            Part::Var(name) => {
                let str_id = *string_map
                    .get(name)
                    .ok_or_else(|| CompileError::internal("missing interned variable"))?;
                code.push(if state.isolate {
                    schema::Opcode::OutArgIsolated
                } else {
                    schema::Opcode::OutArg
                } as u8);
                code.extend_from_slice(&str_id.to_le_bytes());
            }
            Part::Local(slot) => {
                code.push(schema::Opcode::LoadLocal as u8);
                code.extend_from_slice(&slot.to_le_bytes());
                code.push(output as u8);
            }
            Part::Call(call) => {
                emit_call(call, string_map, func_map, code)?;
                code.push(output as u8);
            }
            Part::MarkupOpen { name, options }
            | Part::MarkupClose { name, options }
            | Part::MarkupStandalone { name, options } => {
                emit_markup_options(options, string_map, code)?;
                let name_str_id = *string_map
                    .get(name)
                    .ok_or_else(|| CompileError::internal("missing interned markup name"))?;
                let opcode = match part {
                    Part::MarkupOpen { .. } => schema::Opcode::MarkupOpen,
                    Part::MarkupClose { .. } => schema::Opcode::MarkupClose,
                    Part::MarkupStandalone { .. } => schema::Opcode::MarkupStandalone,
                    _ => unreachable!("combined markup arm only matches markup"),
                };
                code.push(opcode as u8);
                code.extend_from_slice(&name_str_id.to_le_bytes());
                code.push(
                    u8::try_from(options.len())
                        .map_err(|_| CompileError::size_overflow("option count"))?,
                );
            }
            Part::Select(select) => {
                lower_select(select, string_map, func_map, literals, code, state)?;
            }
            Part::Bind {
                slot,
                fallback,
                value,
            } => {
                emit_value_part(value, string_map, func_map, literals, code)?;
                let fallback_id = *string_map
                    .get(fallback)
                    .ok_or_else(|| CompileError::internal("missing declaration fallback"))?;
                code.push(schema::Opcode::ExprFallback as u8);
                code.extend_from_slice(&fallback_id.to_le_bytes());
                code.push(schema::Opcode::StoreLocal as u8);
                code.extend_from_slice(&slot.to_le_bytes());
            }
        }
    }

    Ok(())
}

fn emit_value_part(
    part: &Part,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    match part {
        Part::Literal(value) => {
            let value_id = *string_map
                .get(value)
                .ok_or_else(|| CompileError::internal("missing interned declaration literal"))?;
            code.push(schema::Opcode::PushConst as u8);
            code.extend_from_slice(&value_id.to_le_bytes());
        }
        Part::Var(name) => {
            let value_id = *string_map
                .get(name)
                .ok_or_else(|| CompileError::internal("missing interned declaration variable"))?;
            code.push(schema::Opcode::LoadArg as u8);
            code.extend_from_slice(&value_id.to_le_bytes());
        }
        Part::Local(slot) => {
            code.push(schema::Opcode::LoadLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
        }
        Part::Call(call) => emit_call(call, string_map, func_map, code)?,
        Part::Bind { .. }
        | Part::CheckSelector(_)
        | Part::Text(_)
        | Part::Select(_)
        | Part::MarkupOpen { .. }
        | Part::MarkupClose { .. }
        | Part::MarkupStandalone { .. } => {
            return Err(CompileError::internal("non-scalar declaration expression"));
        }
    }
    let _ = literals;
    Ok(())
}

fn emit_markup_options(
    options: &[FunctionOption],
    string_map: &StringPool<'_>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    for option in options {
        let key_str_id = *string_map
            .get(&option.key)
            .ok_or_else(|| CompileError::internal("missing interned string"))?;
        code.push(schema::Opcode::PushConst as u8);
        code.extend_from_slice(&key_str_id.to_le_bytes());
        match &option.value {
            FunctionOptionValue::Literal(value) => {
                let value_str_id = *string_map
                    .get(value)
                    .ok_or_else(|| CompileError::internal("missing interned string"))?;
                code.push(schema::Opcode::PushConst as u8);
                code.extend_from_slice(&value_str_id.to_le_bytes());
            }
            FunctionOptionValue::Var(var) => {
                let var_str_id = *string_map
                    .get(var)
                    .ok_or_else(|| CompileError::internal("missing interned variable"))?;
                code.push(schema::Opcode::LoadArg as u8);
                code.extend_from_slice(&var_str_id.to_le_bytes());
            }
            FunctionOptionValue::ResolvedVar { value, .. } => {
                let value_str_id = *string_map
                    .get(value)
                    .ok_or_else(|| CompileError::internal("missing interned string"))?;
                code.push(schema::Opcode::PushConst as u8);
                code.extend_from_slice(&value_str_id.to_le_bytes());
            }
            FunctionOptionValue::LocalVar { slot, .. } => {
                code.push(schema::Opcode::LoadLocal as u8);
                code.extend_from_slice(&slot.to_le_bytes());
            }
        }
    }
    Ok(())
}

// A checked, optionless string local already has the value that SelectLocal
// would compare. Wider operands and other selector functions keep the general
// sequence, including any required projection or validation.
fn single_string_case<'a>(
    select: &'a SelectExpr,
    strings: &StringPool<'_>,
) -> Option<(u16, u16, &'a [Part])> {
    let (None, [arm]) = (&select.default, select.arms.as_slice()) else {
        return None;
    };
    let slot = string_local(&select.selector)?;
    let key = u16::try_from(*strings.get(&arm.key)?).ok()?;
    Some((slot, key, &arm.parts))
}

fn string_local(selector: &SelectorExpr) -> Option<u16> {
    let SelectorExpr::CheckedLocal {
        slot,
        func: Some(func),
    } = selector
    else {
        return None;
    };
    if func.name != "string" || !func.options.is_empty() {
        return None;
    }
    u16::try_from(*slot).ok()
}

// The wildcard path fixes the secondary slots. Each primary key must
// lead through the same slots, with one string key per slot and no
// intermediate fallback. A repeated prefix or partial wildcard therefore
// keeps the ordinary nested dispatch.
fn table_keys<'a>(
    select: &'a SelectExpr,
    strings: &StringPool<'_>,
    literal_bytes: usize,
    code: &mut Vec<u8>,
) -> Option<&'a str> {
    let rows = u16::try_from(select.arms.len()).ok()?;
    if rows < 2 {
        return None;
    }
    let mut parts = select.default.as_deref()?;
    let start = code.len();
    code.extend_from_slice(&[schema::Opcode::CaseTable as u8, 0]);
    code.extend_from_slice(&rows.to_le_bytes());
    let slots = code.len();
    let mut columns = 0_u8;
    while let [Part::Select(child)] = parts {
        if !child.arms.is_empty() {
            return None;
        }
        let slot = string_local(&child.selector)?;
        code.extend_from_slice(&slot.to_le_bytes());
        columns = columns.checked_add(1)?;
        parts = child.default.as_deref()?;
    }
    let [Part::Text(default)] = parts else {
        return None;
    };
    u8::try_from(default.len()).ok()?;
    code[start + 1] = columns;
    let keys = code.len();
    code.resize(keys + 2 * select.arms.len(), 0);
    let mut end = literal_bytes.checked_add(default.len())?;
    for (row, arm) in select.arms.iter().enumerate() {
        let key = u16::try_from(*strings.get(&arm.key)?).ok()?;
        let pos = keys + row * 2;
        code[pos..pos + 2].copy_from_slice(&key.to_le_bytes());
        let mut parts = arm.parts.as_slice();
        for pos in (slots..keys).step_by(2) {
            let [Part::Select(child)] = parts else {
                return None;
            };
            let (slot, key, rest) = single_string_case(child, strings)?;
            if code[pos..pos + 2] != slot.to_le_bytes() {
                return None;
            }
            code.extend_from_slice(&key.to_le_bytes());
            parts = rest;
        }
        let [Part::Text(text)] = parts else {
            return None;
        };
        u8::try_from(text.len()).ok()?;
        end = end.checked_add(text.len())?;
    }
    // Bound offsets before interning anything, even without deduplication.
    (end < 1 << 24).then_some(default)
}

fn emit_table_literals(
    select: &SelectExpr,
    default: &str,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    let mut intern = |text: &str| {
        let (offset, len) = literals.intern(text)?;
        Ok::<_, CompileError>((offset | (len << 24)).to_le_bytes())
    };
    let fallback = intern(default)?;
    // Share adjacent bodies and the default even in append-only literal pools.
    let mut previous = (default, fallback);
    for arm in &select.arms {
        let mut parts = arm.parts.as_slice();
        while let [Part::Select(child)] = parts {
            parts = &child.arms[0].parts;
        }
        let [Part::Text(text)] = parts else {
            unreachable!("checked by table_keys")
        };
        if text == default {
            code.extend_from_slice(&fallback);
        } else {
            if text != previous.0 {
                previous = (text, intern(text)?);
            }
            code.extend_from_slice(&previous.1);
        }
    }
    code.extend_from_slice(&fallback);
    Ok(())
}

fn lower_select(
    select: &SelectExpr,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
    state: &mut LoweringState,
) -> Result<(), CompileError> {
    // Branch to the enclosing default only when no selector needs unwinding.
    if state.default_depth == Some(state.depth)
        && let Some((slot, key, parts)) = single_string_case(select, string_map)
    {
        code.push(schema::Opcode::JmpIfLocalMiss as u8);
        code.extend_from_slice(&slot.to_le_bytes());
        code.extend_from_slice(&key.to_le_bytes());
        state.default_jumps.push(code.len());
        code.extend_from_slice(&0_i32.to_le_bytes());
        return lower_parts_inner(parts, string_map, func_map, literals, code, state);
    }

    emit_selector_start(select, string_map, func_map, code)?;

    let start = code.len();
    if let Some(default) = table_keys(select, string_map, literals.bytes.len(), code) {
        emit_table_literals(select, default, literals, code)?;
        code.push(schema::Opcode::SelectEnd as u8);
        return Ok(());
    }
    code.truncate(start);

    let mut case_end = code.len();
    for arm in &select.arms {
        let key_str_id = *string_map
            .get(&arm.key)
            .ok_or_else(|| CompileError::internal("missing interned string"))?;
        code.push(schema::Opcode::CaseStr as u8);
        code.extend_from_slice(&key_str_id.to_le_bytes());
        code.extend_from_slice(&0_i32.to_le_bytes());
    }

    // A leaf can fall through to its default, then fall through from the
    // final arm to SelectEnd. Keep a parent's default after its children
    // so inherited misses always jump forward.
    let has_children = select
        .arms
        .iter()
        .any(|arm| arm.parts.iter().any(|part| matches!(part, Part::Select(_))));
    state.depth += 1;
    let first_exit = state.end_jumps.len();
    let first_default = state.default_jumps.len();
    let default_start = current_pc(code)?;
    let deferred = if has_children {
        code.push(schema::Opcode::CaseDefault as u8);
        let offset = code.len();
        code.extend_from_slice(&0_i32.to_le_bytes());
        Some((offset, state.default_depth.replace(state.depth)))
    } else {
        lower_default(select, string_map, func_map, literals, code, state)?;
        None
    };

    // An inherited miss already jumps out of the current selector.
    let mut previous = if has_children {
        None
    } else {
        select.default.as_ref().map(|parts| (parts, default_start))
    };
    for arm in &select.arms {
        case_end += schema::Opcode::CaseStr.bytes();
        let case_offset = case_end - size_of::<i32>();
        if select.default.as_ref() == Some(&arm.parts)
            && !arm.parts.iter().any(|part| matches!(part, Part::Select(_)))
        {
            if has_children {
                state.default_jumps.push(case_offset);
            } else {
                patch_rel32(code, case_offset, default_start)?;
            }
            continue;
        }
        if let Some((parts, start)) = previous {
            // Siblings use the same selector and inherited fallback. Their
            // cases can point to the same body without changing key order.
            if parts == &arm.parts {
                patch_rel32(code, case_offset, start)?;
                continue;
            }
            emit_exit(code, state);
        }
        let start = current_pc(code)?;
        patch_rel32(code, case_offset, start)?;
        lower_parts_inner(&arm.parts, string_map, func_map, literals, code, state)?;
        previous = Some((&arm.parts, start));
    }

    if let Some((offset, outer_default)) = deferred {
        if previous.is_some() {
            emit_exit(code, state);
        }
        state.default_depth = outer_default;
        let start = current_pc(code)?;
        patch_rel32(code, offset, start)?;
        for rel_pos in state.default_jumps.drain(first_default..) {
            patch_rel32(code, rel_pos, start)?;
        }
        lower_default(select, string_map, func_map, literals, code, state)?;
    }

    state.depth -= 1;
    let end = current_pc(code)?;
    code.push(schema::Opcode::SelectEnd as u8);
    for rel_pos in state.end_jumps.drain(first_exit..) {
        patch_rel32(code, rel_pos, end)?;
    }
    Ok(())
}

fn current_pc(code: &[u8]) -> Result<u32, CompileError> {
    u32::try_from(code.len()).map_err(|_| CompileError::size_overflow("bytecode program counter"))
}

fn emit_exit(code: &mut Vec<u8>, state: &mut LoweringState) {
    state.emit_exit_opcode(code, schema::Opcode::Jmp, schema::Opcode::OutSliceJump);
    state.end_jumps.push(code.len());
    code.extend_from_slice(&0_i32.to_le_bytes());
}

fn lower_default(
    select: &SelectExpr,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    literals: &mut LiteralPool,
    code: &mut Vec<u8>,
    state: &mut LoweringState,
) -> Result<(), CompileError> {
    if let Some(default) = &select.default {
        return lower_parts_inner(default, string_map, func_map, literals, code, state);
    }
    let depth = state.default_depth.ok_or_else(|| {
        CompileError::missing_default_arm_detail(
            1,
            1,
            "an explicit default arm",
            "no enclosing default to inherit",
        )
    })?;
    for _ in depth..state.depth {
        code.push(schema::Opcode::SelectEnd as u8);
    }
    code.push(schema::Opcode::Jmp as u8);
    state.default_jumps.push(code.len());
    code.extend_from_slice(&0_i32.to_le_bytes());
    Ok(())
}

fn emit_selector_start(
    select: &SelectExpr,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    let selector = &select.selector;
    match selector {
        SelectorExpr::Local { slot, .. } => {
            code.push(schema::Opcode::LoadLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
            code.push(schema::Opcode::SelectBegin as u8);
            Ok(())
        }
        SelectorExpr::CheckedLocal {
            slot,
            func: Some(func),
        } if is_stored_numeric_keyword_projection(select) => {
            emit_local_projection(*slot, func, func_map, code)
        }
        SelectorExpr::CheckedLocal {
            slot,
            func: Some(func),
        } if builtin_numeric_selector_mode(&select.selector).is_none()
            && !(func.name == "string" && func.options.is_empty()) =>
        {
            emit_local_projection(*slot, func, func_map, code)
        }
        SelectorExpr::CheckedLocal { slot, .. } => {
            code.push(schema::Opcode::SelectLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
            Ok(())
        }
        SelectorExpr::Var(name) => {
            let str_id = *string_map
                .get(name)
                .ok_or_else(|| CompileError::internal("missing interned variable"))?;
            code.push(schema::Opcode::SelectArg as u8);
            code.extend_from_slice(&str_id.to_le_bytes());
            Ok(())
        }
        SelectorExpr::Call {
            operand: Operand::Var(name),
            func,
        } if func.name == "string" && func.options.is_empty() => {
            let str_id = *string_map
                .get(name)
                .ok_or_else(|| CompileError::internal("missing interned variable"))?;
            code.push(schema::Opcode::SelectStringArg as u8);
            code.extend_from_slice(&str_id.to_le_bytes());
            Ok(())
        }
        _ => {
            lower_selector(selector, string_map, func_map, code)?;
            code.push(schema::Opcode::SelectBegin as u8);
            Ok(())
        }
    }
}

fn emit_local_projection(
    slot: u32,
    func: &FunctionSpec,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    let fn_id = *func_map
        .get(&FunctionCatalogKey(func))
        .ok_or_else(|| CompileError::internal("missing stored selector function entry"))?;
    code.push(schema::Opcode::LoadLocal as u8);
    code.extend_from_slice(&slot.to_le_bytes());
    code.push(schema::Opcode::ProjectSelect as u8);
    code.extend_from_slice(&fn_id.to_le_bytes());
    code.push(schema::Opcode::SelectBegin as u8);
    Ok(())
}

fn lower_selector(
    selector: &SelectorExpr,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    match selector {
        SelectorExpr::Local { slot, .. } => {
            code.push(schema::Opcode::LoadLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
            Ok(())
        }
        SelectorExpr::CheckedLocal { .. } => Err(CompileError::internal(
            "checked local selector requires selector-start lowering",
        )),
        SelectorExpr::Var(name) => {
            emit_operand(&Operand::Var(name.clone()), string_map, func_map, code)?;
            Ok(())
        }
        SelectorExpr::Call { operand, func } => {
            if func.name == "string" && func.options.is_empty() {
                emit_operand(operand, string_map, func_map, code)?;
                code.push(schema::Opcode::ResolveString as u8);
                return Ok(());
            }
            let func_key = FunctionCatalogKey(func);
            let fn_id = *func_map
                .get(&func_key)
                .ok_or_else(|| CompileError::internal("missing function entry"))?;
            let dynamic_options = function_dynamic_options(func);
            emit_operand(operand, string_map, func_map, code)?;
            for (key, value, local, resolved) in dynamic_options.iter().copied() {
                let key_str_id = *string_map
                    .get(key)
                    .ok_or_else(|| CompileError::internal("missing interned string"))?;
                code.push(schema::Opcode::PushConst as u8);
                code.extend_from_slice(&key_str_id.to_le_bytes());
                if let Some(slot) = local {
                    code.push(schema::Opcode::LoadLocal as u8);
                    code.extend_from_slice(&slot.to_le_bytes());
                } else {
                    let value_str_id = *string_map
                        .get(resolved.unwrap_or(value))
                        .ok_or_else(|| CompileError::internal("missing interned variable"))?;
                    if resolved.is_some() {
                        code.push(schema::Opcode::PushConst as u8);
                        code.extend_from_slice(&value_str_id.to_le_bytes());
                    } else {
                        code.push(schema::Opcode::LoadOptionArg as u8);
                        code.extend_from_slice(&value_str_id.to_le_bytes());
                        let fallback = format!("{{${value}}}");
                        let fallback_id = *string_map.get(&fallback).ok_or_else(|| {
                            CompileError::internal("missing interned option fallback")
                        })?;
                        code.extend_from_slice(&fallback_id.to_le_bytes());
                    }
                }
            }
            // No ExprFallback for selectors — errors abort.
            code.push(schema::Opcode::CallSelect as u8);
            code.extend_from_slice(&fn_id.to_le_bytes());
            code.push(1);
            code.push(
                u8::try_from(dynamic_options.len())
                    .map_err(|_| CompileError::size_overflow("option count"))?,
            );
            Ok(())
        }
        SelectorExpr::Literal(value) => {
            code.push(schema::Opcode::PushConst as u8);
            let value_str_id = *string_map
                .get(value)
                .ok_or_else(|| CompileError::internal("missing interned string"))?;
            code.extend_from_slice(&value_str_id.to_le_bytes());
            Ok(())
        }
    }
}

fn is_stored_numeric_keyword_projection(select: &SelectExpr) -> bool {
    !select.arms.is_empty()
        && matches!(
            builtin_numeric_selector_mode(&select.selector),
            Some(BuiltinNumericSelectorMode::Plural | BuiltinNumericSelectorMode::Ordinal)
        )
        && select
            .arms
            .iter()
            .all(|arm| crate::common::text::parse_number_literal(&arm.key).is_none())
}

fn emit_operand(
    operand: &Operand,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    match operand {
        Operand::Var(var) => {
            let var_str_id = *string_map
                .get(var)
                .ok_or_else(|| CompileError::internal("missing interned variable"))?;
            code.push(schema::Opcode::LoadArg as u8);
            code.extend_from_slice(&var_str_id.to_le_bytes());
        }
        Operand::Local(slot) => {
            code.push(schema::Opcode::LoadLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
        }
        Operand::Literal { value, .. } => {
            let value_str_id = *string_map
                .get(value)
                .ok_or_else(|| CompileError::internal("missing interned string"))?;
            code.push(schema::Opcode::PushConst as u8);
            code.extend_from_slice(&value_str_id.to_le_bytes());
        }
        Operand::Call(call) => emit_call(call, string_map, func_map, code)?,
    }
    Ok(())
}

fn emit_call(
    call: &CallExpr,
    string_map: &StringPool<'_>,
    func_map: &BTreeMap<FunctionCatalogKey<'_>, u16>,
    code: &mut Vec<u8>,
) -> Result<(), CompileError> {
    if call.func.name == "string" && call.func.options.is_empty() {
        emit_operand(&call.operand, string_map, func_map, code)?;
        let fallback_id = *string_map
            .get(call_fallback(call).as_ref())
            .ok_or_else(|| CompileError::internal("missing string fallback"))?;
        code.push(schema::Opcode::ExprFallback as u8);
        code.extend_from_slice(&fallback_id.to_le_bytes());
        code.push(schema::Opcode::ResolveString as u8);
        return Ok(());
    }
    let func_key = FunctionCatalogKey(&call.func);
    let fn_id = *func_map
        .get(&func_key)
        .ok_or_else(|| CompileError::internal("missing function entry"))?;
    let dynamic_options = function_dynamic_options(&call.func);
    emit_operand(&call.operand, string_map, func_map, code)?;
    for (key, value, local, resolved) in dynamic_options.iter().copied() {
        let key_str_id = *string_map
            .get(key)
            .ok_or_else(|| CompileError::internal("missing interned string"))?;
        code.push(schema::Opcode::PushConst as u8);
        code.extend_from_slice(&key_str_id.to_le_bytes());
        if let Some(slot) = local {
            code.push(schema::Opcode::LoadLocal as u8);
            code.extend_from_slice(&slot.to_le_bytes());
        } else {
            let value_str_id = *string_map
                .get(resolved.unwrap_or(value))
                .ok_or_else(|| CompileError::internal("missing interned variable"))?;
            if resolved.is_some() {
                code.push(schema::Opcode::PushConst as u8);
                code.extend_from_slice(&value_str_id.to_le_bytes());
            } else {
                code.push(schema::Opcode::LoadOptionArg as u8);
                code.extend_from_slice(&value_str_id.to_le_bytes());
                let fallback = format!("{{${value}}}");
                let fallback_id = *string_map
                    .get(&fallback)
                    .ok_or_else(|| CompileError::internal("missing interned option fallback"))?;
                code.extend_from_slice(&fallback_id.to_le_bytes());
            }
        }
    }
    // Fallback is needed for the outer expression; nested calls still leave
    // their resolved value on the stack and use the same VM fallback path.
    let fb_str_id = *string_map
        .get(call_fallback(call).as_ref())
        .ok_or_else(|| CompileError::internal("missing interned string"))?;
    code.push(schema::Opcode::ExprFallback as u8);
    code.extend_from_slice(&fb_str_id.to_le_bytes());
    code.push(schema::Opcode::CallFunc as u8);
    code.extend_from_slice(&fn_id.to_le_bytes());
    code.push(1);
    code.push(
        u8::try_from(dynamic_options.len())
            .map_err(|_| CompileError::size_overflow("option count"))?,
    );
    Ok(())
}

fn patch_rel32(code: &mut [u8], rel_pos: usize, target_pc: u32) -> Result<(), CompileError> {
    let after = rel_pos + 4;
    let target = i64::from(target_pc);
    let after_i64 =
        i64::try_from(after).map_err(|_| CompileError::size_overflow("jump patch offset"))?;
    let rel = target - after_i64;
    if rel < i64::from(i32::MIN) || rel > i64::from(i32::MAX) {
        return Err(CompileError::size_overflow("jump offset"));
    }
    let rel_i32 = i32::try_from(rel).map_err(|_| CompileError::size_overflow("jump offset"))?;
    code[rel_pos..rel_pos + 4].copy_from_slice(&rel_i32.to_le_bytes());
    Ok(())
}

#[cfg(all(test, feature = "icu"))]
mod tests {
    use super::*;
    use crate::compiler::compile_str;
    use crate::runtime::{BuiltinHost, Executor as Formatter, Program as Catalog, Value};

    fn opcode_count(catalog: &Catalog) -> usize {
        let mut pc = 0;
        let mut count = 0;
        while pc < catalog.code().len() {
            pc += schema::Opcode::try_from(catalog.code()[pc])
                .expect("valid opcode")
                .bytes();
            count += 1;
        }
        count
    }

    fn numeric_match(exacts: usize, keywords: usize) -> Catalog {
        let mut source = String::from(".input {$a :number}\n.input {$b :number}\n.match $a $b\n");
        for n in 0..exacts {
            source.push_str(&format!("{n} {n} {{{{exact{n}}}}}\n"));
        }
        for key in ["one", "two", "few"].into_iter().take(keywords) {
            source.push_str(&format!("{key} {key} {{{{{key}}}}}\n"));
        }
        source.push_str("* * {{fallback}}");
        let bytes = compile_str(&source).expect("compiled");
        Catalog::from_bytes(&bytes).expect("shared defaults verify")
    }

    fn format_numbers(catalog: &Catalog, args: &[(&str, i64)]) -> String {
        let locale = "ru".parse().expect("locale");
        let host = BuiltinHost::new(&locale).expect("host");
        let mut formatter = Formatter::new(catalog, host).expect("formatter");
        let handle = formatter.resolve("main").expect("handle");
        let args = args
            .iter()
            .map(|(name, value)| {
                (
                    catalog.string_id(name).expect("argument id"),
                    Value::Int(*value),
                )
            })
            .collect::<Vec<_>>();
        let mut output = String::new();
        let mut errors = Vec::new();
        formatter
            .format_to(handle, &args, &mut output, Some(&mut errors))
            .expect("formatted");
        assert!(errors.is_empty(), "{errors:?}");
        output
    }

    #[test]
    fn shared_defaults_keep_two_selector_bytecode_linear() {
        for keywords in [1, 3] {
            let counts = [3, 6, 12].map(|exacts| opcode_count(&numeric_match(exacts, keywords)));
            // Previously 134/246 instructions for just three exact keys.
            assert!(counts[0] <= 100, "{keywords} keyword arms: {counts:?}");
            assert!(counts[1] - counts[0] <= 36, "{counts:?}");
            assert!(counts[2] - counts[1] <= 72, "{counts:?}");
            let catalog = numeric_match(3, keywords);
            assert_eq!(format_numbers(&catalog, &[("a", 1), ("b", 1)]), "exact1");
            // The second selector rejects the exact branch; retry the first
            // selector's plural category instead of going straight to '*'.
            assert_eq!(format_numbers(&catalog, &[("a", 1), ("b", 21)]), "one");
            assert_eq!(format_numbers(&catalog, &[("a", 1), ("b", 2)]), "fallback");
            if keywords == 3 {
                assert_eq!(format_numbers(&catalog, &[("a", 2), ("b", 22)]), "few");
            }
        }
    }

    #[test]
    fn shared_defaults_unwind_three_selector_levels() {
        let source = ".input {$a :number}\n.input {$b :number}\n.input {$c :number}\n.match $a $b $c\n1 1 0 {{exact}}\none one one {{category}}\n* * * {{fallback}}";
        let bytes = compile_str(source).expect("compiled");
        let catalog = Catalog::from_bytes(&bytes).expect("shared defaults verify");
        assert_eq!(
            format_numbers(&catalog, &[("a", 1), ("b", 1), ("c", 0)]),
            "exact"
        );
        assert_eq!(
            format_numbers(&catalog, &[("a", 1), ("b", 21), ("c", 31)]),
            "category"
        );
        assert_eq!(
            format_numbers(&catalog, &[("a", 1), ("b", 21), ("c", 2)]),
            "fallback"
        );
    }
}
