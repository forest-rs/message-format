// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::vec::Vec;

use super::*;
use crate::compiler::syntax::{
    ast::SyntaxDocument,
    ident::is_ignorable_char,
    parser, semantic,
    span::{SourceContext, quoted_snippet},
};

use super::bindings::{DeclarationPlan, build_declaration_plan};
use super::pattern::{lower_declaration_prelude, lower_pattern_node_to_parts};
use super::raw_match::lower_raw_match_ir;

pub(in crate::compiler::compile) fn parse_message_parts(
    source: &str,
    source_id: SourceId,
) -> Result<Vec<Part>, CompileError> {
    let ctx = SourceContext::START;
    let doc = parser::parse_document(source);
    parser::validate_known_declaration_heads(source, &doc, ctx)?;
    if doc.declarations.is_empty() {
        return lower_pattern_body(source, ctx, &doc, source_id, None);
    }

    let declarations = semantic::parse_declaration_prelude_from_document(source, &doc, ctx)?;
    semantic::validate_declaration_scope(source, &declarations, ctx)?;
    semantic::validate_no_implicit_redeclaration(source, &doc, ctx)?;
    let declarations = semantic::canonicalize_declaration_prelude(source, declarations, ctx)?;
    let plan = build_declaration_plan(source, &declarations, &doc, ctx, source_id)?;
    let mut body = if let Some(match_prelude) =
        semantic::parse_match_declaration_prelude_from_document(source, &doc, ctx)?
    {
        lower_raw_match_ir(source, ctx, &plan, match_prelude, source_id)?
    } else {
        lower_pattern_body(source, ctx, &doc, source_id, Some(&plan))?
    };
    let mut parts = lower_declaration_prelude(&declarations, &plan)?;
    if parts.is_empty() {
        return Ok(body);
    }
    parts.append(&mut body);
    Ok(parts)
}

fn lower_pattern_body(
    source: &str,
    mut ctx: SourceContext,
    doc: &SyntaxDocument<'_>,
    source_id: SourceId,
    plan: Option<&DeclarationPlan>,
) -> Result<Vec<Part>, CompileError> {
    if !doc.quoted {
        let body = &source[doc.body.span.clone()];
        let (line, col) = ctx.position();
        if body.contains("{{") {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "quoted pattern body wrapped by '{{' and '}}'",
                quoted_snippet(body.trim_matches(is_ignorable_char)),
            ));
        }
        if plan.is_some() {
            return Err(CompileError::invalid_expr_detail(
                line,
                col,
                "message body '{{...}}' after declarations",
                "end of input",
            ));
        }
    }

    ctx.advance_to(source, doc.body.span.start)
        .expect("pattern start");
    lower_pattern_node_to_parts(source, &doc.body, ctx, source_id, plan)
}
