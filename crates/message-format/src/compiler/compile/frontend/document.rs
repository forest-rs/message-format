// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::vec::Vec;

use super::*;
use crate::compiler::syntax::{ast::SyntaxDocument, parser, semantic, span::SourceContext};

use super::bindings::{DeclarationPlan, build_declaration_plan};
use super::pattern::{
    FunctionOriginContext, lower_declaration_prelude, lower_pattern_node_to_parts,
};
use super::raw_match::lower_raw_match_ir;

struct AnalyzedSingleMessage<'a> {
    declarations: semantic::CanonicalDeclarationPrelude<'a>,
    plan: DeclarationPlan,
    doc: SyntaxDocument<'a>,
}

pub(in crate::compiler::compile) fn parse_message_parts(
    source: &str,
    source_id: SourceId,
) -> Result<Vec<Part>, CompileError> {
    let ctx = SourceContext::START;
    let analyzed = analyze_single_message(source, ctx, source_id)?;
    let mut body = if let Some(match_prelude) =
        semantic::parse_match_declaration_prelude_from_document(source, &analyzed.doc, ctx)?
    {
        lower_raw_match_ir(
            source,
            ctx,
            &analyzed.plan,
            match_prelude,
            Some(FunctionOriginContext {
                source_id,
                base_byte: 0,
            }),
        )?
    } else {
        lower_pattern_body(source, ctx, &analyzed, source_id)?
    };
    let mut parts = lower_declaration_prelude(&analyzed.declarations, &analyzed.plan)?;
    if parts.is_empty() {
        parts = body;
    } else {
        parts.append(&mut body);
    }
    Ok(parts)
}

fn analyze_single_message(
    source: &str,
    ctx: SourceContext,
    source_id: SourceId,
) -> Result<AnalyzedSingleMessage<'_>, CompileError> {
    let doc = parser::parse_document(source);
    parser::validate_known_declaration_heads(source, &doc, ctx)?;
    let declarations = semantic::parse_declaration_prelude_from_document(source, &doc, ctx)?;
    semantic::validate_declaration_scope(source, &declarations, ctx)?;
    semantic::validate_no_implicit_redeclaration(source, &doc, ctx)?;
    let declarations = semantic::canonicalize_declaration_prelude(source, declarations, ctx)?;
    let plan = build_declaration_plan(
        source,
        &declarations,
        &doc,
        ctx,
        Some(FunctionOriginContext {
            source_id,
            base_byte: 0,
        }),
    )?;
    Ok(AnalyzedSingleMessage {
        declarations,
        plan,
        doc,
    })
}

fn lower_pattern_body(
    source: &str,
    ctx: SourceContext,
    analyzed: &AnalyzedSingleMessage<'_>,
    source_id: SourceId,
) -> Result<Vec<Part>, CompileError> {
    let doc = &analyzed.doc;
    let body = match doc.declarations.last() {
        Some(last) => {
            let start = doc
                .body
                .as_ref()
                .map_or(last.span.end, |body| body.span.start);
            &source[start..]
        }
        None => source,
    };
    let (line, _) = ctx.position();
    ensure_well_formed_quoted_pattern_body(body, line)?;

    let quoted_pattern = extract_quoted_pattern(body);
    let has_declarations =
        !analyzed.declarations.inputs.is_empty() || !analyzed.declarations.locals.is_empty();
    if has_declarations && quoted_pattern.is_none() {
        let (line, col) = ctx.position();
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "message body '{{...}}' after declarations",
            "end of input",
        ));
    }

    let pattern = quoted_pattern.unwrap_or(body);
    let base_byte = pattern.as_ptr() as usize - source.as_ptr() as usize;
    let mut pattern_ctx = ctx;
    pattern_ctx
        .advance_to(source, base_byte)
        .expect("pattern start");
    let pattern_node = parser::parse_pattern(pattern);
    lower_pattern_node_to_parts(
        pattern,
        &pattern_node,
        pattern_ctx.for_subslice(),
        Some(FunctionOriginContext {
            source_id,
            base_byte,
        }),
        has_declarations.then_some(&analyzed.plan),
    )
}
