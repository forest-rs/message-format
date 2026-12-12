// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{format, vec::Vec};

use super::*;
use crate::compiler::semantic::SelectorExpr;
use crate::compiler::syntax::{
    semantic::{MatchDeclarationPrelude, MatchVariantPrelude, first_duplicate_by},
    span::{byte_to_line_col, quoted_snippet},
};

use super::bindings::DeclarationPlan;
use super::matching::{
    LoweredMatchArm, MatchSource, build_nested_match_ir, builtin_selector_accepts_variant_key,
    builtin_selector_variant_key_expectation,
};
use super::pattern::{FunctionOriginContext, lower_pattern_node_to_parts};

pub(super) fn lower_raw_match_ir(
    source: &str,
    ctx: SourceContext,
    plan: &DeclarationPlan,
    match_prelude: MatchDeclarationPrelude<'_>,
    options: CompileOptions,
    function_origin: Option<FunctionOriginContext>,
) -> Result<Vec<Part>, CompileError> {
    let mut arms = lower_match_arm_patterns(
        source,
        match_prelude.variants,
        plan,
        ctx,
        options,
        function_origin,
    )?;
    let mut selectors = Vec::with_capacity(match_prelude.selectors.len());
    for selector in match_prelude.selectors {
        selectors.push(analyze_selector(source, ctx, &selector.canonical, plan)?);
    }
    validate_match_arms(source, ctx, &selectors, &arms)?;

    let match_source = MatchSource {
        text: source,
        ctx,
        id: function_origin.map(|origin| origin.source_id),
    };
    let candidates = (0..arms.len()).collect::<Vec<_>>();
    let mut checks = Vec::new();
    for selector in &mut selectors {
        let SelectorExpr::Local { slot, func } = selector else {
            continue;
        };
        let slot = *slot;
        let func = func.take();
        if !func
            .as_ref()
            .is_some_and(|func| func.name == "string" && func.options.is_empty())
        {
            checks.push(Part::CheckSelector(slot));
        }
        *selector = SelectorExpr::CheckedLocal { slot, func };
    }
    let mut dispatch =
        build_nested_match_ir(&selectors, &mut arms, 0, &candidates, None, &match_source)?;
    if checks.is_empty() {
        return Ok(dispatch);
    }
    checks.append(&mut dispatch);
    Ok(checks)
}

fn analyze_selector(
    source: &str,
    ctx: SourceContext,
    selector: &str,
    plan: &DeclarationPlan,
) -> Result<SelectorExpr, CompileError> {
    let name = plan.resolved_name(selector);
    let Some(function) = plan.function(selector) else {
        let (line, col) = ctx.location(source, 0);
        return Err(CompileError::missing_selector_annotation_detail(
            line,
            col,
            "selector with function annotation",
            format!("selector ${name} has no function annotation"),
        ));
    };
    let Some(slot) = plan.slot(selector) else {
        return Err(CompileError::internal("annotated selector without storage"));
    };
    Ok(SelectorExpr::Local {
        slot,
        func: Some(function.func.clone()),
    })
}

fn validate_match_arms(
    source: &str,
    ctx: SourceContext,
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
) -> Result<(), CompileError> {
    if arms.is_empty() {
        let (line, col) = ctx.location(source, 0);
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "at least one match arm",
            "end of input",
        ));
    }

    let default_count = arms.iter().filter(|arm| arm.is_default()).count();
    if default_count == 0 {
        let (line, col) = ctx.location(source, 0);
        return Err(CompileError::missing_default_arm_detail(
            line,
            col,
            "default arm '*'",
            "no default arm",
        ));
    }
    if default_count > 1 {
        let (line, _) = ctx.location(source, 0);
        return Err(CompileError::duplicate_variant(line));
    }
    if selectors.len() == 1
        && let Some((first, duplicate)) =
            first_duplicate_by(arms, |a, b| a.keys[0].literal.cmp(&b.keys[0].literal))
    {
        let span = duplicate.keys[0].span.clone();
        let (line, column) = ctx.location(source, span.start);
        let (first_line, first_column) = ctx.location(source, first.keys[0].span.start);
        return Err(CompileError::duplicate_variant_detail(
            line,
            column,
            "unique variant key (NFC-normalized)",
            format!(
                "{} duplicates key first seen at {first_line}:{first_column}",
                quoted_snippet(&source[span]),
            ),
        ));
    }
    validate_builtin_selector_variant_keys(source, ctx, selectors, arms)?;

    Ok(())
}

fn validate_builtin_selector_variant_keys(
    source: &str,
    ctx: SourceContext,
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
) -> Result<(), CompileError> {
    for (selector_index, selector) in selectors.iter().enumerate() {
        let Some(expected) = builtin_selector_variant_key_expectation(selector) else {
            continue;
        };
        for arm in arms {
            let key = &arm.keys[selector_index];
            let Some(literal) = key.literal.as_deref() else {
                continue;
            };
            if builtin_selector_accepts_variant_key(selector, literal) {
                continue;
            }
            let (line, column) = ctx.location(source, key.span.start);
            return Err(CompileError::invalid_variant_key_detail(
                line, column, expected, literal,
            ));
        }
    }
    Ok(())
}

fn lower_match_arm_patterns<'a>(
    source: &str,
    arms: Vec<MatchVariantPrelude<'a>>,
    plan: &DeclarationPlan,
    ctx: SourceContext,
    options: CompileOptions,
    function_origin: Option<FunctionOriginContext>,
) -> Result<Vec<LoweredMatchArm<'a>>, CompileError> {
    let mut out = Vec::with_capacity(arms.len());
    for arm in arms {
        let arm_ctx = match ctx {
            SourceContext::Document => {
                let pattern_byte_start = arm.pattern.span.start;
                let (line, col) = byte_to_line_col(source, pattern_byte_start);
                SourceContext::Line {
                    line,
                    column_offset: col.saturating_sub(1),
                }
            }
            other => other,
        };
        let parts = lower_pattern_node_to_parts(
            source,
            arm.pattern,
            arm_ctx,
            options,
            function_origin,
            Some(plan),
        )?;
        out.push(LoweredMatchArm {
            keys: arm.keys,
            parts,
        });
    }
    Ok(out)
}
