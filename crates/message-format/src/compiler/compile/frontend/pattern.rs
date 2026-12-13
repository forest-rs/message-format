// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{format, string::String, string::ToString, vec::Vec};

use crate::common::text::parse_number_literal;
use crate::compiler::syntax::{
    ast::{
        ExpressionDiagnosticHint, ExpressionNode, ExpressionPayloadNode, FunctionSpecNode,
        MarkupKind, OptionNode, OptionValue, PatternNode, PatternSegmentNode, VarExpressionNode,
    },
    ident::canonicalize_identifier,
    semantic::{self, CanonicalDeclarationPrelude},
    span::quoted_snippet,
};

use super::bindings::{DeclarationPlan, PlannedValue, ResolvedReference, ordered_declarations};
use super::*;

pub(super) fn lower_pattern_node_to_parts(
    source: &str,
    pattern: &PatternNode<'_>,
    mut ctx: SourceContext,
    source_id: SourceId,
    plan: Option<&DeclarationPlan>,
) -> Result<Vec<Part>, CompileError> {
    if pattern.span.start > pattern.span.end || pattern.span.end > source.len() {
        let (line, _) = ctx.position();
        return Err(CompileError::invalid_expr(line));
    }
    let pattern_source = &source[pattern.span.clone()];
    if pattern_source.trim() == "." {
        let (line, col) = ctx.position();
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "pattern content",
            "\".\"",
        ));
    }
    let (line, _) = ctx.position();
    validate_balanced_braces(pattern_source, line)?;

    let mut parts = Vec::with_capacity(pattern.segments.len());
    for segment in &pattern.segments {
        match segment {
            PatternSegmentNode::Text { value, .. } => {
                let text = decode_text_fragment(value, line)?;
                if !text.is_empty() {
                    parts.push(Part::Text(text));
                }
            }
            PatternSegmentNode::Expression(expr) => {
                // Expressions are in source order. Start each lookup here so
                // operands and annotations never rescan the pattern prefix.
                ctx.advance_to(source, expr.span.start)
                    .expect("expression start");
                let part = lower_expression(source, expr, ctx, source_id, plan)?;
                parts.push(part);
            }
        }
    }

    Ok(parts)
}

pub(super) fn lower_declaration_prelude(
    declarations: &CanonicalDeclarationPrelude<'_>,
    plan: &DeclarationPlan,
) -> Result<Vec<Part>, CompileError> {
    let ordered = ordered_declarations(declarations);
    let mut parts = Vec::with_capacity(ordered.len());
    for (_, name, _) in ordered {
        let Some((slot, value)) = plan.declaration(name) else {
            continue;
        };
        let fallback = format!("{{${name}}}");
        let value = materialize_planned_value(value, name, plan, &fallback)?;
        parts.push(Part::Bind {
            slot,
            fallback,
            value: Box::new(value),
        });
    }
    Ok(parts)
}

pub(super) fn lower_expression(
    source: &str,
    expr: &ExpressionNode<'_>,
    ctx: SourceContext,
    source_id: SourceId,
    plan: Option<&DeclarationPlan>,
) -> Result<Part, CompileError> {
    let payload = expr.payload.as_ref().map_err(|hint| {
        let (line, column) = ctx.location(source, expr.span.start);
        let (expected, found) = match hint {
            ExpressionDiagnosticHint::FunctionNameRequiredAfterColon => {
                ("function name after ':'", "end of expression")
            }
            ExpressionDiagnosticHint::NonSelectPayloadUnavailable => {
                ("typed expression payload", "missing expression payload")
            }
        };
        CompileError::invalid_expr_detail(line, column, expected, found)
    })?;
    let (line, _) = ctx.position();
    let (func, operand) = match payload {
        ExpressionPayloadNode::Var(var) => {
            let name = variable_name(var, source, ctx)?;
            return Ok(match plan {
                Some(plan) => part_from_reference(plan.resolve_reference(name, None), plan),
                None => Part::Var(name.to_string()),
            });
        }
        ExpressionPayloadNode::Markup(markup) => {
            let options = lower_markup_options(source, &markup.options, ctx)?;
            let name = canonicalize_identifier(markup.identifier);
            return Ok(match markup.kind {
                MarkupKind::Open => Part::MarkupOpen { name, options },
                MarkupKind::Close => Part::MarkupClose { name, options },
                MarkupKind::SelfClose => Part::MarkupStandalone { name, options },
            });
        }
        ExpressionPayloadNode::Call(call) => {
            let func = lower_function(source, &call.function, ctx, source_id)?;
            let name = variable_name(&call.operand, source, ctx)?;
            (func, Operand::Var(name.to_string()))
        }
        ExpressionPayloadNode::Literal(literal) => {
            let raw = literal.value.trim();
            let Some(function) = &literal.function else {
                return Ok(Part::Literal(parse_literal_text(raw, line)?));
            };
            let func = lower_function(source, function, ctx, source_id)?;
            let value = if raw.is_empty() {
                String::new()
            } else {
                parse_literal_text(raw, line)?
            };
            (
                func,
                Operand::Literal {
                    value,
                    kind: literal_kind(literal.value),
                },
            )
        }
    };
    let mut call = CallExpr {
        func,
        operand,
        fallback: None,
    };
    if let Some(plan) = plan {
        resolve_call(&mut call, plan, None);
    }
    Ok(Part::Call(call))
}

fn variable_name<'a>(
    var: &VarExpressionNode<'a>,
    source: &str,
    ctx: SourceContext,
) -> Result<&'a str, CompileError> {
    let (line, column) = ctx.location(source, var.name_span.start.saturating_sub(1));
    semantic::variable_name(var.name, line, column)
}

fn materialize_planned_value(
    value: &PlannedValue,
    name: &str,
    plan: &DeclarationPlan,
    fallback: &str,
) -> Result<Part, CompileError> {
    match value {
        PlannedValue::Function(function) => {
            let mut function = function.clone();
            function.fallback = Some(fallback.to_string());
            resolve_call(&mut function, plan, Some(name));
            Ok(Part::Call(function))
        }
        PlannedValue::Alias { evaluation, .. } => Ok(part_from_reference(
            plan.resolve_reference(evaluation, Some(name)),
            plan,
        )),
        PlannedValue::Argument(_) | PlannedValue::Literal(_) | PlannedValue::Unresolved => {
            Err(CompileError::internal("unstored planned declaration"))
        }
    }
}

fn resolve_call(call: &mut CallExpr, plan: &DeclarationPlan, excluded: Option<&str>) {
    if let Operand::Var(var) = &call.operand {
        let reference = plan.resolve_reference(var, excluded);
        if call.fallback.is_none()
            && let Some(name) = reference.fallback_name()
        {
            call.fallback = Some(format!("{{${name}}}"));
        }
        call.operand = operand_from_reference(reference, plan);
    }
    resolve_call_options(call, plan);
}

fn part_from_reference(reference: ResolvedReference<'_>, plan: &DeclarationPlan) -> Part {
    match reference {
        ResolvedReference::Argument(name) => Part::Var(name),
        ResolvedReference::Local { slot, .. } => Part::Local(slot),
        ResolvedReference::Literal { literal, .. } => Part::Literal(literal.value.clone()),
        ResolvedReference::Function { name, function } => {
            let mut function = function.clone();
            function.fallback = Some(format!("{{${name}}}"));
            resolve_call(&mut function, plan, Some(name));
            Part::Call(function)
        }
    }
}

fn operand_from_reference(reference: ResolvedReference<'_>, plan: &DeclarationPlan) -> Operand {
    match reference {
        ResolvedReference::Argument(name) => Operand::Var(name),
        ResolvedReference::Local { slot, .. } => Operand::Local(slot),
        ResolvedReference::Literal { literal, .. } => Operand::Literal {
            value: literal.value.clone(),
            kind: literal.kind,
        },
        ResolvedReference::Function { name, function } => {
            let mut function = function.clone();
            resolve_call(&mut function, plan, Some(name));
            function.fallback = None;
            Operand::Call(Box::new(function))
        }
    }
}

fn resolve_call_options(call: &mut CallExpr, plan: &DeclarationPlan) {
    for option in &mut call.func.options {
        let FunctionOptionValue::Var(var) = &mut option.value else {
            continue;
        };
        let Some((_, entry)) = plan.resolved(var) else {
            continue;
        };
        option.value = if let PlannedValue::Literal(literal) = &entry.value {
            FunctionOptionValue::ResolvedVar {
                name: core::mem::take(var),
                value: literal.value.clone(),
            }
        } else if let Some(slot) = entry.slot {
            FunctionOptionValue::LocalVar {
                name: core::mem::take(var),
                slot,
            }
        } else {
            continue;
        };
    }
}

// Classify the source token before decoding so |42| stays a string.
pub(super) fn literal_kind(raw: &str) -> OperandLiteralKind {
    if parse_number_literal(raw).is_some() {
        OperandLiteralKind::Number
    } else {
        OperandLiteralKind::String
    }
}

fn lower_markup_options(
    source: &str,
    options: &[OptionNode<'_>],
    ctx: SourceContext,
) -> Result<Vec<FunctionOption>, CompileError> {
    let mut lowered = Vec::with_capacity(options.len());
    let mut seen_keys = BTreeSet::new();
    for opt in options {
        let (line, column) = ctx.location(source, opt.span.start);
        if !seen_keys.insert(opt.name) {
            return Err(CompileError::duplicate_option_name_detail(
                line,
                column,
                "unique option names",
                format!("duplicate option {}", quoted_snippet(opt.name)),
            ));
        }
        lowered.push(FunctionOption {
            key: opt.name.to_string(),
            value: match &opt.value {
                OptionValue::Literal(lit) => {
                    FunctionOptionValue::Literal(parse_literal_text(lit, line)?)
                }
                OptionValue::Variable(var) => {
                    FunctionOptionValue::Var(canonicalize_identifier(var))
                }
            },
        });
    }
    Ok(lowered)
}

fn lower_function(
    source: &str,
    function: &FunctionSpecNode<'_>,
    ctx: SourceContext,
    source_id: SourceId,
) -> Result<FunctionSpec, CompileError> {
    let mut spec = semantic::parse_function_spec_node(source, function, ctx)?;
    let start = function.name_span.start.saturating_sub(1);
    let end = match function.options.last() {
        Some(Ok(option)) => option.span.end,
        _ => function.name_span.end,
    };
    let (line, column) = ctx.location(source, start);
    spec.origin = Some(SourceSpan {
        source_id,
        byte_start: start,
        byte_end: end,
        line: Some(line),
        column: Some(column),
    });
    Ok(spec)
}
