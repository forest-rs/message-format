// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{borrow::ToOwned, vec, vec::Vec};
use core::ops::Range;

use super::*;
use crate::common::text::parse_number_literal;
use crate::compiler::semantic::{SelectorExpr, SourceSpan};
use crate::compiler::syntax::semantic::MatchVariantKeyPrelude;

pub(super) struct LoweredMatchArm<'a> {
    pub(super) keys: Vec<MatchVariantKeyPrelude<'a>>,
    pub(super) parts: Vec<Part>,
}

impl LoweredMatchArm<'_> {
    pub(super) fn is_default(&self) -> bool {
        self.keys.iter().all(|key| key.literal.is_none())
    }
}

pub(super) struct MatchSource<'a> {
    pub(super) text: &'a str,
    pub(super) ctx: SourceContext,
    pub(super) id: Option<SourceId>,
}

impl MatchSource<'_> {
    fn invalid_expr(&self) -> CompileError {
        CompileError::invalid_expr(self.ctx.location(self.text, 0).0)
    }

    // Only keys emitted into the owned IR need a string and source origin.
    fn select_arm(&self, key: &str, span: &Range<usize>, parts: Vec<Part>) -> SelectArm {
        let origin = self.id.map(|source_id| {
            let (line, column) = self.ctx.location(self.text, span.start);
            SourceSpan {
                source_id,
                byte_start: span.start,
                byte_end: span.end,
                line: Some(line),
                column: Some(column),
            }
        });
        SelectArm {
            key: key.to_owned(),
            parts,
            origin,
        }
    }
}

pub(super) fn build_nested_match_ir(
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
    level: usize,
    candidates: &[usize],
    fallback: Option<&[Part]>,
    source: &MatchSource<'_>,
) -> Result<Vec<Part>, CompileError> {
    if candidates.is_empty() {
        return fallback
            .map(|parts| parts.to_vec())
            .ok_or_else(|| source.invalid_expr());
    }

    if level >= selectors.len() {
        return Ok(
            arms[*candidates.first().ok_or_else(|| source.invalid_expr())?]
                .parts
                .clone(),
        );
    }

    if let Some(plan) = numeric_selector_lowering_plan(&selectors[level]) {
        return build_numeric_match_ir(selectors, arms, level, candidates, fallback, source, &plan);
    }

    if level + 1 == selectors.len() {
        return build_leaf_match_ir(selectors, arms, level, candidates, fallback, source);
    }

    let mut seen = BTreeSet::new();
    let mut exact_keys = Vec::new();
    for idx in candidates {
        let key = &arms[*idx].keys[level];
        if let Some(literal) = key.literal.as_deref()
            && seen.insert(literal)
        {
            exact_keys.push((literal, &key.span));
        }
    }

    let default_candidates = match_candidates(arms, candidates, level, None);
    let default = if default_candidates.is_empty() {
        fallback
            .map(|parts| parts.to_vec())
            .ok_or_else(|| source.invalid_expr())?
    } else {
        build_nested_match_ir(
            selectors,
            arms,
            level + 1,
            &default_candidates,
            fallback,
            source,
        )?
    };

    if exact_keys.is_empty() {
        // A selector is still evaluated when every arm is a default arm. Its
        // function may report a diagnostic even though dispatch cannot change
        // the selected pattern.
        return Ok(vec![Part::Select(SelectExpr {
            selector: selectors[level].clone(),
            arms: Vec::new(),
            default,
        })]);
    }

    let mut lowered_arms = Vec::with_capacity(exact_keys.len());
    for (key, span) in exact_keys {
        let branch = match_candidates(arms, candidates, level, Some(key));
        let parts =
            build_nested_match_ir(selectors, arms, level + 1, &branch, Some(&default), source)?;
        lowered_arms.push(source.select_arm(key, span, parts));
    }

    Ok(vec![Part::Select(SelectExpr {
        selector: selectors[level].clone(),
        arms: lowered_arms,
        default,
    })])
}

fn build_numeric_match_ir(
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
    level: usize,
    candidates: &[usize],
    fallback: Option<&[Part]>,
    source: &MatchSource<'_>,
    plan: &NumericSelectorLoweringPlan,
) -> Result<Vec<Part>, CompileError> {
    let default_candidates = match_candidates(arms, candidates, level, None);
    let default = if default_candidates.is_empty() {
        fallback
            .map(|parts| parts.to_vec())
            .ok_or_else(|| source.invalid_expr())?
    } else {
        build_nested_match_ir(
            selectors,
            arms,
            level + 1,
            &default_candidates,
            fallback,
            source,
        )?
    };

    let mut seen = BTreeSet::new();
    let mut exact_keys = Vec::new();
    let mut keyword_keys = Vec::new();
    for idx in candidates {
        let key = &arms[*idx].keys[level];
        let Some(literal) = key.literal.as_deref() else {
            continue;
        };
        if !seen.insert(literal) {
            continue;
        }
        if parse_number_literal(literal).is_some() {
            exact_keys.push((literal, &key.span));
        } else {
            keyword_keys.push((literal, &key.span));
        }
    }

    if exact_keys.is_empty() && keyword_keys.is_empty() {
        // Keep selector evaluation observable for a catch-all match. In
        // particular, an invalid selector must still produce BadSelector.
        return Ok(vec![Part::Select(SelectExpr {
            selector: selectors[level].clone(),
            arms: Vec::new(),
            default,
        })]);
    }

    let keyword_fallback = if keyword_keys.is_empty() {
        default.clone()
    } else {
        let mut keyword_arms = Vec::with_capacity(keyword_keys.len());
        for (key, span) in keyword_keys {
            let branch = match_candidates(arms, candidates, level, Some(key));
            let parts =
                build_nested_match_ir(selectors, arms, level + 1, &branch, Some(&default), source)?;
            keyword_arms.push(source.select_arm(key, span, parts));
        }
        vec![Part::Select(SelectExpr {
            selector: plan.keyword_selector.clone(),
            arms: keyword_arms,
            default: default.clone(),
        })]
    };

    if exact_keys.is_empty() {
        return Ok(keyword_fallback);
    }

    let mut exact_arms = Vec::with_capacity(exact_keys.len());
    for (key, span) in exact_keys {
        let branch = match_candidates(arms, candidates, level, Some(key));
        let parts = build_nested_match_ir(
            selectors,
            arms,
            level + 1,
            &branch,
            Some(&keyword_fallback),
            source,
        )?;
        exact_arms.push(source.select_arm(key, span, parts));
    }

    Ok(vec![Part::Select(SelectExpr {
        selector: plan.exact_selector.clone(),
        arms: exact_arms,
        default: keyword_fallback,
    })])
}

fn build_leaf_match_ir(
    selectors: &[SelectorExpr],
    arms: &[LoweredMatchArm<'_>],
    level: usize,
    candidates: &[usize],
    fallback: Option<&[Part]>,
    source: &MatchSource<'_>,
) -> Result<Vec<Part>, CompileError> {
    // Each recursion step fixes one exact key or wildcard. Candidates at
    // a leaf thus share a prefix, and validation has already rejected
    // duplicate tuples. The remaining keys are unique in source order.
    let default = candidates
        .iter()
        .copied()
        .find(|&idx| arms[idx].keys[level].literal.is_none());
    let mut lowered_arms = Vec::with_capacity(candidates.len() - usize::from(default.is_some()));
    for &idx in candidates {
        let arm = &arms[idx];
        let key = &arm.keys[level];
        if let Some(literal) = key.literal.as_deref() {
            lowered_arms.push(source.select_arm(literal, &key.span, arm.parts.clone()));
        }
    }
    let default = default
        .map(|idx| arms[idx].parts.as_slice())
        .or(fallback)
        .ok_or_else(|| source.invalid_expr())?
        .to_vec();

    Ok(vec![Part::Select(SelectExpr {
        selector: selectors[level].clone(),
        arms: lowered_arms,
        default,
    })])
}

fn match_candidates(
    arms: &[LoweredMatchArm<'_>],
    candidates: &[usize],
    level: usize,
    key: Option<&str>,
) -> Vec<usize> {
    candidates
        .iter()
        .copied()
        .filter(|&idx| arms[idx].keys[level].literal.as_deref() == key)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinNumericSelectorMode {
    Exact,
    Plural,
    Ordinal,
    Dynamic,
}

pub(crate) fn builtin_numeric_selector_mode(
    selector: &SelectorExpr,
) -> Option<BuiltinNumericSelectorMode> {
    match selector {
        SelectorExpr::Call { func, .. } => builtin_numeric_selector_mode_for_func(func),
        SelectorExpr::Local {
            func: Some(func), ..
        }
        | SelectorExpr::CheckedLocal {
            func: Some(func), ..
        } => builtin_numeric_selector_mode_for_func(func),
        SelectorExpr::Var(_)
        | SelectorExpr::Local { func: None, .. }
        | SelectorExpr::CheckedLocal { func: None, .. }
        | SelectorExpr::Literal(_) => None,
    }
}

pub(super) fn builtin_selector_variant_key_expectation(
    selector: &SelectorExpr,
) -> Option<&'static str> {
    match builtin_numeric_selector_mode(selector) {
        Some(BuiltinNumericSelectorMode::Exact) => Some("MF2 number literal"),
        Some(
            BuiltinNumericSelectorMode::Plural
            | BuiltinNumericSelectorMode::Ordinal
            | BuiltinNumericSelectorMode::Dynamic,
        ) => Some("CLDR plural category or MF2 number literal"),
        None => None,
    }
}

pub(super) fn builtin_selector_accepts_variant_key(selector: &SelectorExpr, key: &str) -> bool {
    match builtin_numeric_selector_mode(selector) {
        Some(BuiltinNumericSelectorMode::Exact) => parse_number_literal(key).is_some(),
        Some(
            BuiltinNumericSelectorMode::Plural
            | BuiltinNumericSelectorMode::Ordinal
            | BuiltinNumericSelectorMode::Dynamic,
        ) => is_cldr_plural_category(key) || parse_number_literal(key).is_some(),
        None => true,
    }
}

fn builtin_numeric_selector_mode_for_func(
    func: &FunctionSpec,
) -> Option<BuiltinNumericSelectorMode> {
    if matches!(func.name.as_str(), "offset" | "percent") {
        return Some(BuiltinNumericSelectorMode::Plural);
    }
    if !matches!(func.name.as_str(), "number" | "integer") {
        return None;
    }

    let mut has_select_option = false;
    let mut select_literal = None;
    for option in &func.options {
        if option.key != "select" {
            continue;
        }
        has_select_option = true;
        match &option.value {
            FunctionOptionValue::Literal(value) => select_literal = Some(value.as_str()),
            FunctionOptionValue::Var(_)
            | FunctionOptionValue::ResolvedVar { .. }
            | FunctionOptionValue::LocalVar { .. } => {
                return Some(BuiltinNumericSelectorMode::Dynamic);
            }
        }
    }

    match select_literal {
        Some("exact") => Some(BuiltinNumericSelectorMode::Exact),
        Some("plural") => Some(BuiltinNumericSelectorMode::Plural),
        Some("ordinal") => Some(BuiltinNumericSelectorMode::Ordinal),
        None if !has_select_option => Some(BuiltinNumericSelectorMode::Plural),
        Some(_) => Some(BuiltinNumericSelectorMode::Dynamic),
        None => unreachable!("select option without literal or variable payload"),
    }
}

fn is_cldr_plural_category(key: &str) -> bool {
    matches!(key, "zero" | "one" | "two" | "few" | "many" | "other")
}

#[derive(Clone)]
struct NumericSelectorLoweringPlan {
    exact_selector: SelectorExpr,
    keyword_selector: SelectorExpr,
}

fn numeric_selector_lowering_plan(selector: &SelectorExpr) -> Option<NumericSelectorLoweringPlan> {
    match selector {
        SelectorExpr::Call { operand, func }
            if matches!(func.name.as_str(), "number" | "integer" | "percent") =>
        {
            match builtin_numeric_selector_mode_for_func(func)? {
                BuiltinNumericSelectorMode::Exact => None,
                BuiltinNumericSelectorMode::Plural => Some(NumericSelectorLoweringPlan {
                    exact_selector: clone_numeric_selector_with_select(
                        operand.clone(),
                        func,
                        "exact",
                    ),
                    keyword_selector: clone_numeric_selector_with_select(
                        operand.clone(),
                        func,
                        "plural",
                    ),
                }),
                BuiltinNumericSelectorMode::Ordinal => Some(NumericSelectorLoweringPlan {
                    exact_selector: clone_numeric_selector_with_select(
                        operand.clone(),
                        func,
                        "exact",
                    ),
                    keyword_selector: clone_numeric_selector_with_select(
                        operand.clone(),
                        func,
                        "ordinal",
                    ),
                }),
                // A variable (or otherwise unknown) select mode must remain part of
                // the runtime selector call. Synthesizing `select=exact` here would
                // bypass an invalid dynamic option and could select an exact arm even
                // though the original selector is required to report BadSelector.
                BuiltinNumericSelectorMode::Dynamic => None,
            }
        }
        SelectorExpr::Call { .. } => None,
        SelectorExpr::Local {
            slot,
            func: Some(func),
        } => match builtin_numeric_selector_mode_for_func(func)? {
            BuiltinNumericSelectorMode::Plural => Some(NumericSelectorLoweringPlan {
                exact_selector: selector.clone(),
                keyword_selector: clone_numeric_selector_with_select(
                    Operand::Local(*slot),
                    func,
                    "plural",
                ),
            }),
            BuiltinNumericSelectorMode::Ordinal => Some(NumericSelectorLoweringPlan {
                exact_selector: selector.clone(),
                keyword_selector: clone_numeric_selector_with_select(
                    Operand::Local(*slot),
                    func,
                    "ordinal",
                ),
            }),
            BuiltinNumericSelectorMode::Exact | BuiltinNumericSelectorMode::Dynamic => None,
        },
        SelectorExpr::CheckedLocal {
            func: Some(func), ..
        } => match builtin_numeric_selector_mode_for_func(func)? {
            BuiltinNumericSelectorMode::Plural | BuiltinNumericSelectorMode::Ordinal => {
                Some(NumericSelectorLoweringPlan {
                    exact_selector: selector.clone(),
                    // Project the already-resolved local through the selector
                    // entry point only when category matching is needed. The
                    // built-in host reads the retained numeric value and does
                    // not reapply the declaration function.
                    keyword_selector: selector.clone(),
                })
            }
            BuiltinNumericSelectorMode::Exact | BuiltinNumericSelectorMode::Dynamic => None,
        },
        SelectorExpr::Var(_)
        | SelectorExpr::Local { func: None, .. }
        | SelectorExpr::CheckedLocal { func: None, .. }
        | SelectorExpr::Literal(_) => None,
    }
}

fn clone_numeric_selector_with_select(
    operand: Operand,
    func: &FunctionSpec,
    select_value: &str,
) -> SelectorExpr {
    let mut func = func.clone();
    let mut replaced = false;
    for option in &mut func.options {
        if option.key == "select" {
            option.value = FunctionOptionValue::Literal(select_value.to_owned());
            replaced = true;
            break;
        }
    }
    if !replaced {
        func.options
            .push(FunctionOption::literal("select", select_value));
    }
    SelectorExpr::Call { operand, func }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    #[test]
    fn unchecked_numeric_local_keeps_a_real_keyword_selector_call() {
        let selector = SelectorExpr::Local {
            slot: 7,
            func: Some(FunctionSpec::new("number")),
        };
        let plan = numeric_selector_lowering_plan(&selector).expect("numeric lowering plan");

        assert_eq!(plan.exact_selector, selector);
        assert!(matches!(
            plan.keyword_selector,
            SelectorExpr::Call {
                operand: Operand::Local(7),
                func
            } if func.options.iter().any(|option| {
                option.key == "select"
                    && option.value == FunctionOptionValue::Literal(String::from("plural"))
            })
        ));
    }
}
