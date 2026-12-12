// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{borrow::ToOwned, vec, vec::Vec};
use core::{mem, ops::Range};

use super::*;
use crate::common::text::parse_number_literal;
use crate::compiler::semantic::{SelectorExpr, SourceSpan};
use crate::compiler::syntax::semantic::MatchVariantKeyPrelude;

pub(super) struct LoweredMatchArm<'a> {
    pub(super) keys: &'a [MatchVariantKeyPrelude<'a>],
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
        CompileError::invalid_expr(self.ctx.position().0)
    }

    // Only keys emitted into the owned IR need a string and source origin.
    fn select_arm(&mut self, key: &str, span: &Range<usize>, parts: Vec<Part>) -> SelectArm {
        let origin = self.id.map(|source_id| {
            let (line, column) = self
                .ctx
                .advance_to(self.text, span.start)
                .expect("key start");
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

// Each row belongs to one branch at each level, so a leaf can move its
// pattern into the IR. Only inherited fallbacks are shared across branches.
pub(super) fn build_nested_match_ir(
    selectors: &[SelectorExpr],
    arms: &mut [LoweredMatchArm<'_>],
    level: usize,
    fallback: Option<&[Part]>,
    source: &mut MatchSource<'_>,
) -> Result<Vec<Part>, CompileError> {
    let selector = selectors.get(level).ok_or_else(|| source.invalid_expr())?;
    let numeric = numeric_selector_lowering_plan(selector);
    let leaf = level + 1 == selectors.len();

    // A leaf's keys are already unique. Group only prefixes, retaining
    // the first occurrence of each literal for its spelling and origin.
    let mut exact = Vec::new();
    let mut keywords = Vec::new();
    let mut exact_groups = Vec::new();
    let mut keyword_groups = Vec::new();
    let mut default = None;
    let is_keyword = |literal: &str| numeric.is_some() && parse_number_literal(literal).is_none();
    let same_key = |a: &LoweredMatchArm<'_>, b: &LoweredMatchArm<'_>| {
        a.keys[level].literal == b.keys[level].literal
    };
    if leaf {
        if numeric.is_none() {
            let count = arms
                .iter()
                .filter(|row| row.keys[level].literal.is_some())
                .count();
            exact.reserve_exact(count);
        }
        for row in arms.iter_mut() {
            let key = &row.keys[level];
            let parts = mem::take(&mut row.parts);
            if let Some(literal) = key.literal.as_deref() {
                let arm = source.select_arm(literal, &key.span, parts);
                if is_keyword(literal) {
                    keywords.push(arm);
                } else {
                    exact.push(arm);
                }
            } else {
                default = Some(parts);
            }
        }
    } else {
        // Group equal prefixes in place, keeping source order within each
        // group. Each recursive call receives only its own rows.
        arms.sort_unstable_by_key(|row| {
            let key = &row.keys[level];
            (&key.literal, key.span.start)
        });
        // Only the first row index of each group needs to survive until
        // its fallback has been built. The rows themselves stay contiguous.
        let mut start = 0;
        for group in arms.chunk_by_mut(same_key) {
            match group[0].keys[level].literal.as_deref() {
                None => {
                    default = Some(build_nested_match_ir(
                        selectors,
                        group,
                        level + 1,
                        fallback,
                        source,
                    )?);
                }
                Some(key) if is_keyword(key) => keyword_groups.push(start),
                Some(_) => exact_groups.push(start),
            }
            start += group.len();
        }
    }

    let mut default = default
        .or_else(|| fallback.map(<[Part]>::to_vec))
        .ok_or_else(|| source.invalid_expr())?;
    let mut lower_children = |children: &mut Vec<SelectArm>,
                              mut starts: Vec<usize>,
                              fallback: &[Part]|
     -> Result<(), CompileError> {
        // Dispatch order follows the first occurrence of each prefix.
        starts.sort_unstable_by_key(|&start| arms[start].keys[level].span.start);
        children.reserve_exact(starts.len());
        for start in starts {
            let key = &arms[start].keys[level];
            let group = arms[start..]
                .chunk_by_mut(same_key)
                .next()
                .expect("recorded group start");
            let mut child = source.select_arm(
                key.literal.as_deref().expect("literal prefix"),
                &key.span,
                Vec::new(),
            );
            child.parts =
                build_nested_match_ir(selectors, group, level + 1, Some(fallback), source)?;
            children.push(child);
        }
        Ok(())
    };

    // Numeric dispatch tries exact values before plural categories. Build
    // the category fallback first so every exact branch can inherit it.
    let dispatch = if let Some(plan) = numeric {
        lower_children(&mut keywords, keyword_groups, &default)?;
        let has_exact = !exact.is_empty() || !exact_groups.is_empty();
        if !keywords.is_empty() {
            default = vec![Part::Select(SelectExpr {
                selector: plan.keyword_selector,
                arms: keywords,
                default,
            })];
            if !has_exact {
                return Ok(default);
            }
        }
        if has_exact {
            plan.exact_selector
        } else {
            // A catch-all-only selector still executes and can report BadSelector.
            selector.clone()
        }
    } else {
        selector.clone()
    };
    lower_children(&mut exact, exact_groups, &default)?;
    Ok(vec![Part::Select(SelectExpr {
        selector: dispatch,
        arms: exact,
        default,
    })])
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
