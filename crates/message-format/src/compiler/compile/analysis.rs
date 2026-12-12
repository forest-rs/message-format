// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{collections::BTreeMap, vec::Vec};

use crate::compiler::semantic::{
    CallExpr, FunctionOption, FunctionOptionValue, Operand, Part, SelectExpr, SelectorExpr,
};

/// How declaration results are consumed after eager evaluation.
#[derive(Clone, Copy, Default)]
pub(super) struct DeclarationUse(u8);

impl DeclarationUse {
    pub(super) fn formats(self) -> bool {
        self.0 & Self::format().0 != 0
    }

    pub(super) fn selects(self) -> bool {
        self.0 & Self::select().0 != 0
    }

    fn merge(&mut self, other: Self) -> bool {
        let previous = *self;
        self.0 |= other.0;
        self.0 != previous.0
    }
}

/// How declaration results are used, including uses propagated through aliases.
#[derive(Default)]
pub(super) struct DeclarationUses {
    slots: BTreeMap<u32, DeclarationUse>,
}

impl DeclarationUses {
    pub(super) fn analyze(parts: &[Part]) -> Self {
        let mut analysis = Self::default();
        let mut aliases = Vec::new();
        visit_references(parts, &mut |reference| match reference {
            Reference::Local(slot, usage) => {
                analysis.mark(slot, usage);
            }
            Reference::Alias(target, source) => aliases.push((target, source)),
            Reference::Argument(_) => {}
        });

        while aliases.iter().fold(false, |changed, &(target, source)| {
            let use_kind = analysis.use_of(target);
            analysis.mark(source, use_kind) | changed
        }) {}

        analysis
    }

    pub(super) fn use_of(&self, slot: u32) -> DeclarationUse {
        self.slots.get(&slot).copied().unwrap_or_default()
    }

    fn mark(&mut self, slot: u32, use_kind: DeclarationUse) -> bool {
        self.slots.entry(slot).or_default().merge(use_kind)
    }
}

impl DeclarationUse {
    const fn format() -> Self {
        Self(1)
    }

    const fn select() -> Self {
        Self(2)
    }
}

// Caller arguments and local slots occur in the same expression positions.
// Keep one traversal so a new operand cannot be missed by either analysis.
enum Reference<'a> {
    Argument(&'a str),
    Local(u32, DeclarationUse),
    Alias(u32, u32),
}

pub(super) fn collect_arguments<'a>(parts: &'a [Part], names: &mut Vec<&'a str>) {
    names.clear();
    visit_references(parts, &mut |reference| {
        if let Reference::Argument(name) = reference {
            names.push(name);
        }
    });
    names.sort_unstable();
    names.dedup();
}

fn visit_references<'a>(parts: &'a [Part], visit: &mut impl FnMut(Reference<'a>)) {
    for part in parts {
        match part {
            Part::Var(name) => visit(Reference::Argument(name)),
            Part::Local(slot) => visit(Reference::Local(*slot, DeclarationUse::format())),
            Part::CheckSelector(slot) => visit(Reference::Local(*slot, DeclarationUse::select())),
            Part::Call(call) => visit_call(call, visit),
            Part::Bind { slot, value, .. } => {
                if let Part::Local(source) = value.as_ref() {
                    visit(Reference::Alias(*slot, *source));
                } else {
                    visit_references(core::slice::from_ref(value), visit);
                }
            }
            Part::Select(SelectExpr {
                selector,
                arms,
                default,
            }) => {
                match selector {
                    SelectorExpr::Local { slot, .. } | SelectorExpr::CheckedLocal { slot, .. } => {
                        visit(Reference::Local(*slot, DeclarationUse::select()));
                    }
                    SelectorExpr::Call { operand, func } => {
                        visit_operand(operand, visit);
                        visit_options(&func.options, visit);
                    }
                    SelectorExpr::Var(name) => visit(Reference::Argument(name)),
                    SelectorExpr::Literal(_) => {}
                }
                for arm in arms {
                    visit_references(&arm.parts, visit);
                }
                if let Some(default) = default {
                    visit_references(default, visit);
                }
            }
            Part::MarkupOpen { options, .. }
            | Part::MarkupClose { options, .. }
            | Part::MarkupStandalone { options, .. } => visit_options(options, visit),
            Part::Text(_) | Part::Literal(_) => {}
        }
    }
}

fn visit_call<'a>(call: &'a CallExpr, visit: &mut impl FnMut(Reference<'a>)) {
    visit_operand(&call.operand, visit);
    visit_options(&call.func.options, visit);
}

fn visit_operand<'a>(operand: &'a Operand, visit: &mut impl FnMut(Reference<'a>)) {
    match operand {
        Operand::Local(slot) => visit(Reference::Local(*slot, DeclarationUse::format())),
        Operand::Call(call) => visit_call(call, visit),
        Operand::Var(name) => visit(Reference::Argument(name)),
        Operand::Literal { .. } => {}
    }
}

fn visit_options<'a>(options: &'a [FunctionOption], visit: &mut impl FnMut(Reference<'a>)) {
    for option in options {
        match &option.value {
            FunctionOptionValue::LocalVar { slot, .. } => {
                visit(Reference::Local(*slot, DeclarationUse::format()));
            }
            FunctionOptionValue::Var(name) => visit(Reference::Argument(name)),
            FunctionOptionValue::Literal(_) | FunctionOptionValue::ResolvedVar { .. } => {}
        }
    }
}
