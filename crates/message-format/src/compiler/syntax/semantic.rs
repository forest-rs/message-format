// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Semantic checks for parsed syntax scaffolding.

use alloc::{
    borrow::Cow,
    collections::BTreeSet,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::{cmp::Ordering, ops::Range};

use icu_normalizer::ComposingNormalizer;

use crate::common::text::{is_bidi_control, strip_bidi_controls};
use crate::compiler::compile::CompileError;
use crate::compiler::semantic::{FunctionOption, FunctionOptionValue, FunctionSpec};
use crate::compiler::syntax::literal::parse_literal_text;
#[cfg(test)]
use crate::compiler::syntax::parser::parse_document;
use crate::compiler::syntax::span::{SourceContext, byte_to_line_col, quoted_snippet};
use crate::compiler::syntax::{
    ast::{
        DeclarationKind, DeclarationNode, DeclarationPayloadNode, MatchVariantNode, VariantKeyKind,
        VariantKeyNode,
    },
    ident::{
        canonicalize_identifier, is_identifier, is_ignorable_char, strip_boundary_bidi_controls,
    },
};

/// Parsed `.input` declaration payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputDeclaration<'a> {
    pub(crate) expr: SemanticExpression<'a>,
}

/// Parsed `.local` declaration payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalDeclaration<'a> {
    pub(crate) name: String,
    pub(crate) expr: SemanticExpression<'a>,
}

/// Parsed declaration prelude payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclarationPrelude<'a> {
    pub(crate) inputs: Vec<InputDeclaration<'a>>,
    pub(crate) locals: Vec<LocalDeclaration<'a>>,
}

/// Typed semantic expression payload extracted from syntax AST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SemanticExpression<'a> {
    pub(crate) node: crate::compiler::syntax::ast::ExpressionNode<'a>,
}

/// Canonicalized `.input` declaration payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalInputDeclaration<'a> {
    pub(crate) canonical: String,
    pub(crate) source_name: String,
    pub(crate) expr: SemanticExpression<'a>,
}

/// Canonicalized `.local` declaration payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalLocalDeclaration<'a> {
    pub(crate) canonical: String,
    pub(crate) expr: SemanticExpression<'a>,
}

/// Canonicalized declaration prelude payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalDeclarationPrelude<'a> {
    pub(crate) inputs: Vec<CanonicalInputDeclaration<'a>>,
    pub(crate) locals: Vec<CanonicalLocalDeclaration<'a>>,
}

/// Parsed `.match` declaration prelude payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MatchDeclarationPrelude<'a> {
    pub(crate) selectors: Vec<MatchSelectorPrelude>,
    pub(crate) variants: &'a [MatchVariantNode<'a>],
    /// One normalized key per syntax key, addressed by the same row ranges.
    pub(crate) keys: Vec<MatchVariantKeyPrelude<'a>>,
}

/// Parsed and canonicalized `.match` selector payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MatchSelectorPrelude {
    pub(crate) span: Range<usize>,
    pub(crate) canonical: String,
}

/// Parsed `.match` variant key payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MatchVariantKeyPrelude<'a> {
    pub(crate) span: Range<usize>,
    /// NFC literal text, or None for a wildcard.
    pub(crate) literal: Option<Cow<'a, str>>,
}

/// Parse a variable token like `$name` into a validated identifier.
pub(crate) fn parse_prefixed_variable_token(
    value: &str,
    line: usize,
    column: usize,
) -> Result<String, CompileError> {
    let trimmed = value.trim();
    if !trimmed.starts_with('$') {
        return Err(CompileError::invalid_expr_detail(
            line,
            column,
            "variable starting with '$'",
            quoted_snippet(trimmed),
        ));
    }
    let ident = strip_boundary_bidi_controls(trimmed[1..].trim()).ok_or_else(|| {
        CompileError::invalid_var_detail(
            line,
            column.saturating_add(1),
            "valid identifier after '$'",
            quoted_snippet(trimmed),
        )
    })?;
    if !is_identifier(&canonicalize_identifier(&ident)) {
        return Err(CompileError::invalid_var_detail(
            line,
            column.saturating_add(1),
            "valid identifier after '$'",
            quoted_snippet(trimmed),
        ));
    }
    Ok(ident)
}

/// Parse a function annotation and options from AST function node spans.
pub(crate) fn parse_function_spec_node(
    source: &str,
    function: &crate::compiler::syntax::ast::FunctionSpecNode<'_>,
    ctx: SourceContext,
) -> Result<FunctionSpec, CompileError> {
    let (line, column) = ctx.location(source, function.name_span.start);
    let func = function.name.trim();
    if func.is_empty() {
        return Err(CompileError::invalid_expr_detail(
            line,
            column,
            "function name after ':'",
            "end of expression",
        ));
    }
    if !is_function_name(func) {
        return Err(CompileError::invalid_expr_detail(
            line,
            column,
            "function identifier",
            quoted_snippet(func),
        ));
    }
    let option_tokens = function
        .options
        .iter()
        .map(|token| token.trim_matches(is_ignorable_char))
        .collect::<Vec<_>>();
    let options = parse_options_tail(func, option_tokens, line, column)?;
    Ok(FunctionSpec {
        name: func.to_string(),
        options,
        origin: None,
    })
}

/// Return the first repeated row in source order and its original occurrence.
/// Compare only normalized keys, never source spans or pattern bodies.
pub(crate) fn first_duplicate_by<T>(
    rows: &[T],
    compare: impl Fn(&T, &T) -> Ordering,
) -> Option<(&T, &T)> {
    // A short scan avoids allocating for typical matches. Bound the
    // quadratic work for generated messages with many variants.
    if rows.len() <= 8 {
        for (i, row) in rows.iter().enumerate() {
            if let Some(first) = rows[..i].iter().find(|prev| compare(prev, row).is_eq()) {
                return Some((first, row));
            }
        }
        return None;
    }

    // Sort indices so equal keys stay in source order without moving rows.
    // Several keys can repeat. Report whichever duplicate occurs first.
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_unstable_by(|&a, &b| compare(&rows[a], &rows[b]).then(a.cmp(&b)));
    order
        .windows(2)
        .filter(|pair| compare(&rows[pair[0]], &rows[pair[1]]).is_eq())
        .min_by_key(|pair| pair[1])
        .map(|pair| (&rows[pair[0]], &rows[pair[1]]))
}

/// Validate that multi-selector variant key tuples are unique.
fn validate_no_duplicate_variant_tuples(
    variants: &[MatchVariantNode<'_>],
    keys: &[MatchVariantKeyPrelude<'_>],
    ctx: SourceContext,
    source: &str,
) -> Result<(), CompileError> {
    if let Some((first, duplicate)) = first_duplicate_by(variants, |a, b| {
        keys[a.keys.clone()]
            .iter()
            .map(|key| &key.literal)
            .cmp(keys[b.keys.clone()].iter().map(|key| &key.literal))
    }) {
        let (line, col) = ctx.location(source, keys[duplicate.keys.start].span.start);
        let (first_line, first_col) = ctx.location(source, keys[first.keys.start].span.start);
        return Err(CompileError::duplicate_variant_detail(
            line,
            col,
            "unique variant key tuple",
            format!("duplicates variant first seen at {first_line}:{first_col}"),
        ));
    }
    Ok(())
}

/// Parse all declaration payloads from the declaration prelude.
#[cfg(test)]
pub(crate) fn parse_declaration_prelude(
    source: &str,
    ctx: SourceContext,
) -> Result<DeclarationPrelude<'_>, CompileError> {
    let doc = parse_document(source);
    parse_declaration_prelude_from_document(source, &doc, ctx)
}

/// Parse declaration payloads from an existing syntax document.
pub(crate) fn parse_declaration_prelude_from_document<'a>(
    source: &'a str,
    doc: &crate::compiler::syntax::ast::SyntaxDocument<'a>,
    ctx: SourceContext,
) -> Result<DeclarationPrelude<'a>, CompileError> {
    let mut inputs = Vec::new();
    let mut locals = Vec::new();
    for declaration in &doc.declarations {
        match declaration.kind {
            DeclarationKind::Input => {
                inputs.push(parse_input_declaration(source, declaration)?);
            }
            DeclarationKind::Local => {
                locals.push(parse_local_declaration(source, declaration, ctx)?);
            }
            DeclarationKind::Match => {}
        }
    }
    Ok(DeclarationPrelude { inputs, locals })
}

/// Validate declaration prelude scoping and ordering constraints.
pub(crate) fn validate_declaration_scope(
    source: &str,
    declarations: &DeclarationPrelude<'_>,
    ctx: SourceContext,
) -> Result<(), CompileError> {
    let mut declared = BTreeSet::new();
    let mut inputs = BTreeSet::new();
    let all_locals = collect_local_names(&declarations.locals);

    for declaration in &declarations.inputs {
        let var = parse_input_declared_var(source, &declaration.expr.node, ctx)?;
        if declared.contains(&var) {
            let (line, col) = ctx.location(source, declaration.expr.node.span.start);
            return Err(CompileError::duplicate_declaration_detail(
                line,
                col,
                "unique declaration",
                format!("${var} already declared"),
            ));
        }
        declared.insert(var.clone());
        inputs.insert(var);
    }

    let mut available = inputs;
    for declaration in &declarations.locals {
        let (line, col) = ctx.location(source, declaration.expr.node.span.start);
        let Some(name) = strip_boundary_bidi_controls(&declaration.name) else {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "valid local variable name",
                quoted_snippet(&declaration.name),
            ));
        };
        let name = canonicalize_identifier(&name);
        if !is_identifier(&name) {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "valid local variable name",
                quoted_snippet(&declaration.name),
            ));
        }
        if declared.contains(&name) {
            return Err(CompileError::duplicate_declaration_detail(
                line,
                col,
                "unique declaration",
                format!("${name} already declared"),
            ));
        }

        for reference in collect_var_refs(&declaration.expr.node) {
            if reference == name {
                return Err(CompileError::duplicate_declaration_detail(
                    line,
                    col,
                    "no self-reference in .local",
                    format!("${name} references itself"),
                ));
            }
            if all_locals.contains(&reference) && !available.contains(&reference) {
                return Err(CompileError::duplicate_declaration_detail(
                    line,
                    col,
                    "declared variable reference",
                    format!("${reference} not yet available"),
                ));
            }
        }

        declared.insert(name.clone());
        available.insert(name);
    }

    Ok(())
}

/// Validate that no implicitly-declared variable is later explicitly declared (TR35 S-13).
///
/// A variable is "implicitly declared" when it first appears as a reference in
/// a `.local` expression.  If a subsequent `.input` then explicitly declares
/// the same variable, that is a data-model error.
pub(crate) fn validate_no_implicit_redeclaration(
    source: &str,
    doc: &crate::compiler::syntax::ast::SyntaxDocument<'_>,
    ctx: SourceContext,
) -> Result<(), CompileError> {
    let mut explicitly_declared = BTreeSet::new();
    let mut implicitly_referenced = BTreeSet::new();

    for declaration in &doc.declarations {
        match declaration.kind {
            DeclarationKind::Input => {
                let Some(DeclarationPayloadNode::Input { expr }) = &declaration.payload else {
                    continue;
                };
                let Ok(var) = parse_input_declared_var(source, expr, ctx) else {
                    continue;
                };
                if implicitly_referenced.contains(&var) {
                    let (line, col) = ctx.location(source, declaration.span.start);
                    return Err(CompileError::duplicate_declaration_detail(
                        line,
                        col,
                        "no prior implicit reference",
                        format!(
                            "${var} is implicitly declared by prior use and cannot be re-declared with .input"
                        ),
                    ));
                }
                explicitly_declared.insert(var);
            }
            DeclarationKind::Local => {
                let Some(DeclarationPayloadNode::Local { expr, name, .. }) = &declaration.payload
                else {
                    continue;
                };
                // The local's own name is explicitly declared by this .local, not implicitly.
                let local_name =
                    strip_boundary_bidi_controls(name).map(|n| canonicalize_identifier(&n));

                let refs = collect_var_refs(expr);
                for reference in refs {
                    if local_name.as_ref() != Some(&reference)
                        && !explicitly_declared.contains(&reference)
                    {
                        implicitly_referenced.insert(reference);
                    }
                }
                if let Some(name) = local_name {
                    explicitly_declared.insert(name);
                }
            }
            DeclarationKind::Match => {}
        }
    }
    Ok(())
}

/// Build canonical declaration model after scope validation.
pub(crate) fn canonicalize_declaration_prelude<'a>(
    source: &'a str,
    declarations: DeclarationPrelude<'a>,
    ctx: SourceContext,
) -> Result<CanonicalDeclarationPrelude<'a>, CompileError> {
    let mut inputs = Vec::with_capacity(declarations.inputs.len());
    for declaration in declarations.inputs {
        let source_name = parse_input_declared_source_name(source, &declaration.expr.node, ctx)?;
        let canonical = canonicalize_identifier(&source_name);
        inputs.push(CanonicalInputDeclaration {
            canonical,
            source_name,
            expr: declaration.expr,
        });
    }

    let mut locals = Vec::with_capacity(declarations.locals.len());
    for declaration in declarations.locals {
        let (line, col) = ctx.location(source, declaration.expr.node.span.start);
        let Some(name) = strip_boundary_bidi_controls(&declaration.name) else {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "valid local variable name",
                quoted_snippet(&declaration.name),
            ));
        };
        let canonical = canonicalize_identifier(&name);
        if !is_identifier(&canonical) {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "valid local variable name",
                quoted_snippet(&declaration.name),
            ));
        }
        locals.push(CanonicalLocalDeclaration {
            canonical,
            expr: declaration.expr,
        });
    }

    Ok(CanonicalDeclarationPrelude { inputs, locals })
}

/// Parse `.match` declaration prelude payload from an existing syntax document, if present.
pub(crate) fn parse_match_declaration_prelude_from_document<'a>(
    source: &'a str,
    doc: &'a crate::compiler::syntax::ast::SyntaxDocument<'a>,
    ctx: SourceContext,
) -> Result<Option<MatchDeclarationPrelude<'a>>, CompileError> {
    let Some(declaration) = doc
        .declarations
        .iter()
        .find(|declaration| declaration.kind == DeclarationKind::Match)
    else {
        return Ok(None);
    };

    let Some(DeclarationPayloadNode::Match {
        selectors,
        keys,
        variants,
    }) = &declaration.payload
    else {
        return Err(compile_error_from_match_parse_error(
            source,
            ctx,
            declaration,
        ));
    };

    let mut parsed_selectors = Vec::with_capacity(selectors.len());
    for selector in selectors {
        let Some(crate::compiler::syntax::ast::ExpressionPayloadNode::Var(var)) = &selector.payload
        else {
            let (line, column) = ctx.location(source, selector.span.start);
            return Err(CompileError::invalid_var_detail(
                line,
                column,
                "variable selector after '.match'",
                quoted_snippet(source.get(selector.span.clone()).ok_or_else(|| {
                    let (l, _) = ctx.location(source, 0);
                    CompileError::invalid_expr(l)
                })?),
            ));
        };

        let raw_name = var.name;
        let Some(name) = strip_boundary_bidi_controls(raw_name) else {
            let (line, column) = ctx.location(source, selector.span.start);
            return Err(CompileError::invalid_var_detail(
                line,
                column,
                "valid identifier after '$'",
                quoted_snippet(raw_name),
            ));
        };
        let canonical = canonicalize_identifier(&name);
        if !is_identifier(&canonical) {
            let (line, column) = ctx.location(source, selector.span.start);
            return Err(CompileError::invalid_var_detail(
                line,
                column,
                "valid identifier after '$'",
                quoted_snippet(raw_name),
            ));
        }
        parsed_selectors.push(MatchSelectorPrelude {
            span: selector.span.clone(),
            canonical,
        });
    }

    let normalizer = ComposingNormalizer::new_nfc();
    let mut parsed_keys = Vec::with_capacity(keys.len());
    for variant in variants {
        if variant.keys.len() != parsed_selectors.len() {
            let (line, column) = ctx.location(source, variant.pattern.span.start);
            return Err(CompileError::variant_key_mismatch_detail(
                line,
                column,
                "match key for each selector",
                "mismatched key count",
            ));
        }
        for key in &keys[variant.keys.clone()] {
            let literal = if key.kind == VariantKeyKind::Wildcard {
                None
            } else {
                let decoded = decode_variant_key(key, source, ctx)?;
                // TR35 compares NFC keys. Reuse the source slice or decoded
                // buffer when normalization leaves the text unchanged.
                Some(match normalizer.normalize(&decoded) {
                    Cow::Owned(nfc) => Cow::Owned(nfc),
                    Cow::Borrowed(_) => decoded,
                })
            };
            parsed_keys.push(MatchVariantKeyPrelude {
                span: key.span.clone(),
                literal,
            });
        }
    }

    if parsed_selectors.len() > 1 {
        validate_no_duplicate_variant_tuples(variants, &parsed_keys, ctx, source)?;
    }

    Ok(Some(MatchDeclarationPrelude {
        selectors: parsed_selectors,
        variants,
        keys: parsed_keys,
    }))
}

fn decode_variant_key<'a>(
    key: &VariantKeyNode,
    source: &'a str,
    ctx: SourceContext,
) -> Result<Cow<'a, str>, CompileError> {
    let text = &source[key.span.clone()];
    if key.kind == VariantKeyKind::Quoted {
        if !text.contains('\\') {
            return Ok(Cow::Borrowed(text));
        }
        let (line, _) = ctx.location(source, key.span.start);
        return decode_quoted_literal(text, line).map(Cow::Owned);
    }
    let text = text.trim();
    Ok(if text.chars().any(is_bidi_control) {
        Cow::Owned(strip_bidi_controls(text))
    } else {
        Cow::Borrowed(text)
    })
}

fn parse_input_declaration<'a>(
    source: &'a str,
    declaration: &DeclarationNode<'a>,
) -> Result<InputDeclaration<'a>, CompileError> {
    let Some(DeclarationPayloadNode::Input { expr }) = &declaration.payload else {
        return Err(declaration_payload_error(
            source,
            declaration,
            ".input {<expression>}",
        ));
    };
    Ok(InputDeclaration {
        expr: SemanticExpression { node: expr.clone() },
    })
}

fn parse_local_declaration<'a>(
    source: &'a str,
    declaration: &DeclarationNode<'a>,
    ctx: SourceContext,
) -> Result<LocalDeclaration<'a>, CompileError> {
    let Some(DeclarationPayloadNode::Local { name, expr, .. }) = &declaration.payload else {
        return Err(declaration_payload_error(
            source,
            declaration,
            ".local $name = {<expression>}",
        ));
    };
    if name.is_empty() {
        let (line, col) = ctx.location(source, declaration.span.start);
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "variable name after .local",
            "empty name",
        ));
    }
    Ok(LocalDeclaration {
        name: name.to_string(),
        expr: SemanticExpression { node: expr.clone() },
    })
}

fn parse_input_declared_source_name(
    source: &str,
    expr: &crate::compiler::syntax::ast::ExpressionNode<'_>,
    ctx: SourceContext,
) -> Result<String, CompileError> {
    let err = || {
        let (line, col) = ctx.location(source, expr.span.start);
        CompileError::invalid_expr_detail(
            line,
            col,
            "variable in .input expression",
            quoted_snippet(source.get(expr.raw_span.clone()).unwrap_or("")),
        )
    };
    let var = match &expr.payload {
        Some(crate::compiler::syntax::ast::ExpressionPayloadNode::Var(var)) => var,
        Some(crate::compiler::syntax::ast::ExpressionPayloadNode::Call(call)) => {
            match &call.operand {
                crate::compiler::syntax::ast::CallOperandNode::Var(var) => var,
                crate::compiler::syntax::ast::CallOperandNode::Literal { .. } => {
                    return Err(err());
                }
            }
        }
        _ => return Err(err()),
    };
    let raw = var.name;
    let Some(value) = strip_boundary_bidi_controls(raw) else {
        return Err(err());
    };
    if !is_identifier(&canonicalize_identifier(&value)) {
        return Err(err());
    };
    let trimmed = raw.trim();
    let start = trimmed
        .char_indices()
        .find(|(_, ch)| {
            !is_bidi_control(*ch) && !crate::compiler::syntax::charset::is_mf2_whitespace(*ch)
        })
        .map_or(0, |(idx, _)| idx);
    let end = trimmed
        .char_indices()
        .rfind(|(_, ch)| {
            !is_bidi_control(*ch) && !crate::compiler::syntax::charset::is_mf2_whitespace(*ch)
        })
        .map_or(0, |(idx, ch)| idx + ch.len_utf8());
    if end < start {
        return Err(err());
    }
    Ok(trimmed[start..end].to_string())
}

fn parse_input_declared_var(
    source: &str,
    expr: &crate::compiler::syntax::ast::ExpressionNode<'_>,
    ctx: SourceContext,
) -> Result<String, CompileError> {
    let source_name = parse_input_declared_source_name(source, expr, ctx)?;
    let canonical = canonicalize_identifier(&source_name);
    if !is_identifier(&canonical) {
        let (line, col) = ctx.location(source, expr.span.start);
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "valid identifier",
            quoted_snippet(source.get(expr.raw_span.clone()).unwrap_or("")),
        ));
    }
    Ok(canonical)
}

fn collect_local_names(locals: &[LocalDeclaration<'_>]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for declaration in locals {
        let Some(name) = strip_boundary_bidi_controls(&declaration.name) else {
            continue;
        };
        let canonical = canonicalize_identifier(&name);
        if is_identifier(&canonical) {
            names.insert(canonical);
        }
    }
    names
}

pub(crate) fn collect_var_refs(
    expr: &crate::compiler::syntax::ast::ExpressionNode<'_>,
) -> Vec<String> {
    let mut refs = Vec::new();
    collect_var_refs_from_node(expr, &mut refs);
    refs
}

fn collect_var_refs_from_node(
    expr: &crate::compiler::syntax::ast::ExpressionNode<'_>,
    out: &mut Vec<String>,
) {
    let Some(payload) = &expr.payload else {
        return;
    };
    match payload {
        crate::compiler::syntax::ast::ExpressionPayloadNode::Var(var) => {
            collect_var_ref(var.name, out);
        }
        crate::compiler::syntax::ast::ExpressionPayloadNode::Call(call) => {
            if let crate::compiler::syntax::ast::CallOperandNode::Var(var) = &call.operand {
                collect_var_ref(var.name, out);
            }
            collect_var_refs_from_function_options(&call.function.options, out);
        }
        crate::compiler::syntax::ast::ExpressionPayloadNode::Literal(literal) => {
            if let Some(function) = &literal.function {
                collect_var_refs_from_function_options(&function.options, out);
            }
        }
        crate::compiler::syntax::ast::ExpressionPayloadNode::Markup(_) => {}
    }
}

fn collect_var_ref(raw: &str, out: &mut Vec<String>) {
    let Some(value) = strip_boundary_bidi_controls(raw) else {
        return;
    };
    let canonical = canonicalize_identifier(&value);
    if is_identifier(&canonical) {
        out.push(canonical);
    }
}

fn collect_var_refs_from_function_options(options: &[&str], out: &mut Vec<String>) {
    for token in options.iter().map(|it| it.trim()) {
        let Some((_, value)) = token.split_once('=') else {
            continue;
        };
        let Some(var) = value.strip_prefix('$') else {
            continue;
        };
        let Some(value) = strip_boundary_bidi_controls(var.trim()) else {
            continue;
        };
        let canonical = canonicalize_identifier(&value);
        if is_identifier(&canonical) {
            out.push(canonical);
        }
    }
}

/// ABNF `escaped-char` in quoted literals: `backslash ( backslash / "{" / "|" / "}" )`
fn decode_quoted_literal(value: &str, line: usize) -> Result<String, CompileError> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(next) = chars.next() else {
                return Err(CompileError::invalid_expr(line));
            };
            if !matches!(next, '\\' | '{' | '|' | '}') {
                return Err(CompileError::invalid_expr(line));
            }
            out.push(next);
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn parse_options_tail(
    _func: &str,
    tokens: Vec<&str>,
    line: usize,
    column: usize,
) -> Result<Vec<FunctionOption>, CompileError> {
    let mut filtered = Vec::new();
    let mut seen_keys = BTreeSet::new();
    for token in &tokens {
        if token.starts_with('@') {
            continue;
        }
        let Some((key, value)) = token.split_once('=') else {
            return Err(CompileError::invalid_expr_detail(
                line,
                column,
                "option token 'key=value' or attribute '@name'",
                quoted_snippet(token),
            ));
        };
        let key = key.trim_matches(is_ignorable_char);
        let value = value.trim_matches(is_ignorable_char);
        if key.is_empty() || value.is_empty() {
            return Err(CompileError::invalid_expr_detail(
                line,
                column,
                "option token 'key=value'",
                quoted_snippet(token),
            ));
        }
        if !seen_keys.insert(key) {
            return Err(CompileError::duplicate_option_name_detail(
                line,
                column,
                "unique option names",
                format!("duplicate option {}", quoted_snippet(key)),
            ));
        }
        filtered.push(make_function_option(key, value, line, column)?);
    }
    Ok(filtered)
}

fn make_function_option(
    key: &str,
    raw_value: &str,
    line: usize,
    column: usize,
) -> Result<FunctionOption, CompileError> {
    let value = if let Some(var_tail) = raw_value.strip_prefix('$') {
        let mut prefixed = String::from("$");
        prefixed.push_str(var_tail);
        let var = parse_prefixed_variable_token(&prefixed, line, column)?;
        FunctionOptionValue::Var(canonicalize_identifier(&var))
    } else {
        FunctionOptionValue::Literal(parse_literal_text(raw_value, line)?)
    };
    Ok(FunctionOption {
        key: key.to_string(),
        value,
    })
}

fn is_function_name(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    value.split(':').all(|segment| {
        let mut chars = segment.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !first.is_ascii_alphabetic() {
            return false;
        }
        chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    })
}

fn compile_error_from_match_parse_error(
    source: &str,
    ctx: SourceContext,
    decl: &DeclarationNode<'_>,
) -> CompileError {
    use crate::compiler::syntax::ast::MatchParseError as E;
    let err = decl
        .match_error
        .as_ref()
        .expect("match declaration without payload must carry a match_error");
    match err {
        E::MissingWhitespaceAfterMatch { after_match } => {
            let found = source[*after_match..]
                .chars()
                .next()
                .map(|c| format!("{c:?}"))
                .unwrap_or_else(|| "end of input".into());
            let (line, column) = ctx.location(source, *after_match);
            CompileError::invalid_expr_detail(line, column, "whitespace after '.match'", found)
        }
        E::MissingSelector { pos } => {
            let (line, column) = ctx.location(source, *pos);
            CompileError::invalid_expr_detail(
                line,
                column,
                "at least one selector variable",
                "none",
            )
        }
        E::MissingWhitespaceAfterSelector { pos } => {
            let (line, column) = ctx.location(source, *pos);
            CompileError::invalid_expr_detail(line, column, "whitespace before variant key", "none")
        }
        E::MalformedKey { span } => {
            let found = if span.is_empty() {
                source
                    .get(span.start..)
                    .and_then(|s| s.chars().next())
                    .map(|c| format!("{c:?}"))
                    .unwrap_or_else(|| "end of input".to_string())
            } else {
                let text = source.get(span.clone()).unwrap_or("").trim();
                if text.is_empty() {
                    "end of input".to_string()
                } else {
                    quoted_snippet(text)
                }
            };
            let (line, column) = ctx.location(source, span.start);
            CompileError::invalid_variant_key_detail(line, column, "'*' or a key literal", found)
        }
        E::MissingVariantPattern {
            last_key_span,
            expected_at,
        } => {
            let key = source.get(last_key_span.clone()).unwrap_or("").trim();
            let tail = source[*expected_at..].trim_start();
            let found = if tail.is_empty() {
                format!("key {key:?}, end of input")
            } else {
                format!("key {key:?}, found {}", quoted_snippet(tail))
            };
            let (line, column) = ctx.location(source, *expected_at);
            CompileError::invalid_expr_detail(
                line,
                column,
                "quoted pattern '{{...}}' after match key",
                found,
            )
        }
        E::UnterminatedVariantPattern {
            last_key_span,
            pattern_start,
        } => {
            let key = source.get(last_key_span.clone()).unwrap_or("").trim();
            let tail = source.get(*pattern_start..).unwrap_or("");
            let found = format!("key {key:?}, unclosed pattern {}", quoted_snippet(tail));
            let (line, column) = ctx.location(source, *pattern_start);
            CompileError::invalid_expr_detail(
                line,
                column,
                "closing '}}' for variant pattern",
                found,
            )
        }
        E::NoVariants { pos } => {
            let (line, column) = ctx.location(source, *pos);
            CompileError::invalid_expr_detail(line, column, "at least one variant", "none")
        }
    }
}

fn declaration_payload_error(
    source: &str,
    declaration: &DeclarationNode<'_>,
    expected: &'static str,
) -> CompileError {
    let (line, column) = byte_to_line_col(source, declaration.span.start);
    let found = source
        .get(declaration.span.clone())
        .map_or_else(|| String::from("end of input"), quoted_snippet);
    CompileError::invalid_expr_detail(line, column, expected, found)
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::{
        first_duplicate_by, parse_declaration_prelude, parse_document, parse_function_spec_node,
        parse_match_declaration_prelude_from_document, parse_prefixed_variable_token,
    };
    use crate::compiler::syntax::ast::ExpressionPayloadNode;
    use crate::compiler::syntax::span::SourceContext;

    fn line_ctx(line: usize) -> SourceContext {
        SourceContext::Line {
            line,
            column_offset: 0,
        }
    }

    #[test]
    fn parses_input_declarations() {
        let src = ".input {$x :number} .input {$y}";
        let inputs = parse_declaration_prelude(src, line_ctx(1))
            .expect("parsed")
            .inputs;
        assert_eq!(inputs.len(), 2);
        assert_eq!(&src[inputs[0].expr.node.span.clone()], "$x :number");
        assert_eq!(&src[inputs[1].expr.node.span.clone()], "$y");
        assert!(matches!(
            inputs[0].expr.node.payload,
            Some(ExpressionPayloadNode::Call(_))
        ));
        assert!(matches!(
            inputs[1].expr.node.payload,
            Some(ExpressionPayloadNode::Var(_))
        ));
    }

    #[test]
    fn parses_local_declarations() {
        let src = ".local $x = {1} .local $y = {$x :number}";
        let locals = parse_declaration_prelude(src, line_ctx(1))
            .expect("parsed")
            .locals;
        assert_eq!(locals.len(), 2);
        assert_eq!(locals[0].name, "x");
        assert_eq!(&src[locals[0].expr.node.span.clone()], "1");
        assert_eq!(locals[1].name, "y");
        assert_eq!(&src[locals[1].expr.node.span.clone()], "$x :number");
    }

    #[test]
    fn parses_declaration_prelude_once() {
        let src = ".input {$x :number} .local $y = {$x}";
        let prelude = parse_declaration_prelude(src, line_ctx(1)).expect("parsed");
        assert_eq!(prelude.inputs.len(), 1);
        assert_eq!(&src[prelude.inputs[0].expr.node.span.clone()], "$x :number");
        assert_eq!(prelude.locals.len(), 1);
        assert_eq!(prelude.locals[0].name, "y");
        assert_eq!(&src[prelude.locals[0].expr.node.span.clone()], "$x");
    }

    #[test]
    fn rejects_local_missing_name() {
        let src = ".local $ = {1}";
        let err = parse_declaration_prelude(src, line_ctx(1)).expect_err("must fail");
        assert!(matches!(
            err,
            crate::compiler::compile::CompileError::InvalidExpr { .. }
        ));
    }

    #[test]
    fn malformed_input_declaration_reports_expected_and_found() {
        let src = ".input oops";
        let err = parse_declaration_prelude(src, line_ctx(1)).expect_err("must fail");
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                expected,
                found,
                line,
                column,
            } => {
                assert_eq!(line, 1);
                assert_eq!(column, 1);
                assert_eq!(expected, Some(".input {<expression>}"));
                assert!(found.as_deref().is_some_and(|f| f.contains(".input")));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn malformed_local_declaration_reports_expected_and_found() {
        let src = ".local $name = nope";
        let err = parse_declaration_prelude(src, line_ctx(1)).expect_err("must fail");
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                expected,
                found,
                line,
                column,
            } => {
                assert_eq!(line, 1);
                assert_eq!(column, 1);
                assert_eq!(expected, Some(".local $name = {<expression>}"));
                assert!(found.as_deref().is_some_and(|f| f.contains(".local")));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    fn match_error(src: &str) -> crate::compiler::compile::CompileError {
        parse_match_declaration_prelude_from_document(src, &parse_document(src), line_ctx(1))
            .expect_err("must fail")
    }

    #[test]
    fn parses_match_declaration_prelude() {
        let src = ".match $n one {{One}} * {{Other}}";
        let doc = parse_document(src);
        let payload = parse_match_declaration_prelude_from_document(src, &doc, line_ctx(1))
            .expect("parsed")
            .expect("present");
        assert_eq!(payload.selectors.len(), 1);
        assert_eq!(&src[payload.selectors[0].span.clone()], "n");
        assert_eq!(payload.selectors[0].canonical, "n");
        assert_eq!(payload.variants.len(), 2);
        assert_eq!(&src[payload.variants[0].pattern.span.clone()], "One");
        assert_eq!(&src[payload.variants[1].pattern.span.clone()], "Other");
    }

    #[test]
    fn variant_rows_keep_their_own_keys_and_patterns() {
        let src = ".match $a $b |*| * {{one}} * e\u{301} {{two}} * * {{three}}";
        let doc = parse_document(src);
        let parsed = parse_match_declaration_prelude_from_document(src, &doc, line_ctx(1))
            .unwrap()
            .unwrap();
        let rows = parsed
            .variants
            .iter()
            .map(|row| {
                let keys = &parsed.keys[row.keys.clone()];
                (
                    keys[0].literal.as_deref(),
                    keys[1].literal.as_deref(),
                    &src[row.pattern.span.clone()],
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                (Some("*"), None, "one"),
                (None, Some("é"), "two"),
                (None, None, "three"),
            ]
        );
    }

    #[test]
    fn normalized_keys_borrow_unchanged_source_text() {
        let src = ".match $x plain {{a}} |café| {{b}} e\u{301} {{c}} |a\\|b| {{d}} * {{e}}";
        let doc = parse_document(src);
        let payload = parse_match_declaration_prelude_from_document(src, &doc, line_ctx(1))
            .expect("parsed")
            .expect("present");
        let keys = &payload.keys;
        assert!(matches!(
            keys[0].literal,
            Some(super::Cow::Borrowed("plain"))
        ));
        assert!(matches!(
            keys[1].literal,
            Some(super::Cow::Borrowed("café"))
        ));
        assert_eq!(keys[2].literal.as_deref(), Some("é"));
        assert_eq!(keys[3].literal.as_deref(), Some("a|b"));
        assert_eq!(keys[4].literal, None);
    }

    #[test]
    fn malformed_match_head_reports_whitespace_diagnostic() {
        let src = ".match\u{16A0} $x * {{ok}}";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                line,
                column,
                expected,
                found,
            } => {
                assert_eq!(line, 1);
                assert_eq!(column, 7);
                assert_eq!(expected, Some("whitespace after '.match'"));
                assert!(found.as_deref().is_some_and(|f| f.contains('ᚠ')));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn dangling_match_key_reports_missing_pattern() {
        let src = ".match $n one {{One}} * {{Other}} .bogus";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                expected, found, ..
            } => {
                assert_eq!(expected, Some("quoted pattern '{{...}}' after match key"));
                assert!(found.as_deref().is_some_and(|f| f.contains(".bogus")));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn unterminated_variant_pattern_reports_unclosed_diagnostic() {
        let src = ".match $n one {{unterminated";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                expected, found, ..
            } => {
                assert_eq!(expected, Some("closing '}}' for variant pattern"));
                let found = found.expect("found");
                assert!(found.contains("one"), "expected key text in {found:?}");
                assert!(
                    found.contains("unclosed pattern"),
                    "expected unclosed pattern label in {found:?}"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_missing_selector_reports_selector_diagnostic() {
        let src = ".match one {{One}} * {{Other}}";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr { expected, .. } => {
                assert_eq!(expected, Some("at least one selector variable"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_bidi_only_after_head_reports_missing_selector() {
        let src = ".match\u{200E}$x";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr { expected, .. } => {
                assert_eq!(expected, Some("at least one selector variable"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_missing_whitespace_after_selector() {
        let src = ".match $n";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr { expected, .. } => {
                assert_eq!(expected, Some("whitespace before variant key"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_with_no_variants_reports_variant_diagnostic() {
        let src = ".match $n \n";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidExpr { expected, .. } => {
                assert_eq!(expected, Some("at least one variant"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_malformed_key_reports_key_diagnostic_consuming() {
        let src = ".match $n |unterminated";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidVariantKey {
                expected, found, ..
            } => {
                assert_eq!(expected, Some("'*' or a key literal"));
                assert!(
                    found
                        .as_deref()
                        .is_some_and(|f| f.contains("|unterminated")),
                    "expected malformed key snippet in found"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn match_malformed_key_reports_key_diagnostic_non_consuming() {
        let src = ".match $n {";
        let err = match_error(src);
        match err {
            crate::compiler::compile::CompileError::InvalidVariantKey {
                expected, found, ..
            } => {
                assert_eq!(expected, Some("'*' or a key literal"));
                assert!(
                    found.as_deref().is_some_and(|f| f.contains('{')),
                    "expected '{{' in found"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn duplicate_detection_preserves_source_order_across_sizes() {
        // "a" sorts before "z" but repeats later. The third "z" must
        // not displace the first two occurrences either.
        let keys = ["z", "a", "z", "a", "z", "f", "g", "h", "i", "j"];
        for len in [4, 8, 9, 10] {
            let rows: Vec<_> = keys[..len].iter().enumerate().collect();
            let pair = first_duplicate_by(&rows, |a, b| a.1.cmp(b.1));
            assert_eq!(pair, Some((&rows[0], &rows[2])));
        }
    }

    #[test]
    fn rejects_duplicate_normalized_variant_keys() {
        let src = ".match $x $y Ḍ̇ * {{one}} Ḍ̇ * {{two}} * * {{other}}";
        let err = match_error(src);
        assert!(matches!(
            err,
            crate::compiler::compile::CompileError::DuplicateVariant { .. }
        ));
    }

    #[test]
    fn parse_prefixed_variable_token_rejects_invalid_identifier() {
        let err = parse_prefixed_variable_token("$-bad", 1, 1).expect_err("must fail");
        match err {
            crate::compiler::compile::CompileError::InvalidVar {
                line,
                column,
                expected,
                found,
            } => {
                assert_eq!(line, 1);
                assert_eq!(column, 2);
                assert_eq!(expected, Some("valid identifier after '$'"));
                assert!(
                    found
                        .as_deref()
                        .is_some_and(|value| value.contains("$-bad"))
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn parse_function_spec_node_reports_missing_equals_for_known_function() {
        let source = "number minimumFractionDigits";
        let option_spans = core::iter::once(7..source.len()).collect();
        let function = crate::compiler::syntax::ast::FunctionSpecNode {
            name: "number",
            name_span: 0..6,
            options: vec!["minimumFractionDigits"],
            option_spans,
            structured_options: Vec::new(),
            attributes: Vec::new(),
        };
        let err = parse_function_spec_node(source, &function, line_ctx(1)).expect_err("must fail");
        match err {
            crate::compiler::compile::CompileError::InvalidExpr {
                expected, found, ..
            } => {
                assert_eq!(
                    expected,
                    Some("option token 'key=value' or attribute '@name'")
                );
                assert!(
                    found
                        .as_deref()
                        .is_some_and(|value| value.contains("minimumFractionDigits"))
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
