// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{format, vec::Vec};

use super::*;
use crate::compiler::semantic::SelectorExpr;
use crate::compiler::syntax::{
    semantic::{MatchDeclarationPrelude, first_duplicate_by},
    span::quoted_snippet,
};

use super::bindings::{DeclarationPlan, PlannedValue};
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
    function_origin: Option<FunctionOriginContext>,
) -> Result<Vec<Part>, CompileError> {
    let mut arms = lower_match_arm_patterns(source, &match_prelude, plan, ctx, function_origin)?;
    let mut selectors = Vec::with_capacity(match_prelude.selectors.len());
    let mut checks = Vec::new();
    for selector in &match_prelude.selectors {
        let (slot, func) = resolve_selector(ctx, &selector.canonical, plan)?;
        if func.name != "string" || !func.options.is_empty() {
            checks.push(Part::CheckSelector(slot));
        }
        selectors.push(SelectorExpr::CheckedLocal {
            slot,
            func: Some(func.clone()),
        });
    }
    validate_match_arms(source, ctx, &selectors, &arms)?;

    let mut match_source = MatchSource {
        text: source,
        ctx,
        id: function_origin.map(|origin| origin.source_id),
    };
    let mut dispatch = build_nested_match_ir(&selectors, &mut arms, 0, &mut match_source)?;
    if checks.is_empty() {
        return Ok(dispatch);
    }
    checks.append(&mut dispatch);
    Ok(checks)
}

fn resolve_selector<'a>(
    ctx: SourceContext,
    selector: &str,
    plan: &'a DeclarationPlan,
) -> Result<(u32, &'a FunctionSpec), CompileError> {
    let missing_annotation = |name: &str| {
        let (line, col) = ctx.position();
        CompileError::missing_selector_annotation_detail(
            line,
            col,
            "selector with function annotation",
            format!("selector ${name} has no function annotation"),
        )
    };
    let (name, entry) = plan
        .resolved(selector)
        .ok_or_else(|| missing_annotation(selector))?;
    let PlannedValue::Function(function) = &entry.value else {
        return Err(missing_annotation(name));
    };
    let Some(slot) = entry.slot else {
        return Err(CompileError::internal("annotated selector without storage"));
    };
    Ok((slot, &function.func))
}

fn validate_match_arms(
    source: &str,
    ctx: SourceContext,
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
) -> Result<(), CompileError> {
    if arms.is_empty() {
        let (line, col) = ctx.position();
        return Err(CompileError::invalid_expr_detail(
            line,
            col,
            "at least one match arm",
            "end of input",
        ));
    }

    let default_count = arms.iter().filter(|arm| arm.is_default()).count();
    if default_count == 0 {
        let (line, col) = ctx.position();
        return Err(CompileError::missing_default_arm_detail(
            line,
            col,
            "default arm '*'",
            "no default arm",
        ));
    }
    if default_count > 1 {
        let (line, _) = ctx.position();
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
    prelude: &'a MatchDeclarationPrelude<'_>,
    plan: &DeclarationPlan,
    mut ctx: SourceContext,
    function_origin: Option<FunctionOriginContext>,
) -> Result<Vec<LoweredMatchArm<'a>>, CompileError> {
    let mut out = Vec::with_capacity(prelude.variants.len());
    for arm in prelude.variants {
        ctx.advance_to(source, arm.pattern.span.start)
            .expect("pattern start");
        let parts =
            lower_pattern_node_to_parts(source, &arm.pattern, ctx, function_origin, Some(plan))?;
        out.push(LoweredMatchArm {
            keys: &prelude.keys[arm.keys.clone()],
            parts,
        });
    }
    Ok(out)
}
