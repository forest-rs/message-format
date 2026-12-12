// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{
    borrow::Cow,
    collections::{BTreeMap, btree_map::Entry},
    format,
    string::String,
    vec::Vec,
};
use core::cmp::Ordering;

use crate::compiler::semantic::{
    CallExpr, FunctionOption, FunctionOptionValue, FunctionSpec, Message, Operand, Part,
    SelectExpr, SelectorExpr,
};

use super::CompileError;

/// Strings borrow from the input messages unless the compiler synthesizes
/// a fallback. Assign IDs in lexical order after collecting the whole catalog.
#[derive(Default)]
pub(super) struct StringPool<'a>(BTreeMap<Cow<'a, str>, u32>);

impl<'a> StringPool<'a> {
    fn insert(&mut self, text: impl Into<Cow<'a, str>>) {
        self.0.insert(text.into(), 0);
    }

    fn assign_ids(&mut self) -> Result<(), CompileError> {
        for (index, id) in self.0.values_mut().enumerate() {
            *id = u32::try_from(index).map_err(|_| CompileError::TooManyStrings)?;
        }
        Ok(())
    }

    pub(super) fn get(&self, text: &str) -> Option<&u32> {
        self.0.get(text)
    }

    pub(super) fn ordered(&self) -> Vec<&str> {
        self.0.keys().map(AsRef::as_ref).collect()
    }
}

/// Identify a catalog function by name and ordered options.
/// Source origins, resolved values and local slots vary between call sites.
#[derive(Clone, Copy)]
pub(super) struct FunctionCatalogKey<'a>(pub(super) &'a FunctionSpec);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum OptionIdentity<'a> {
    Literal(&'a str),
    Variable(&'a str),
}

fn option_identity(option: &FunctionOption) -> (&str, OptionIdentity<'_>) {
    let value = match &option.value {
        FunctionOptionValue::Literal(value) => OptionIdentity::Literal(value),
        FunctionOptionValue::Var(name)
        | FunctionOptionValue::ResolvedVar { name, .. }
        | FunctionOptionValue::LocalVar { name, .. } => OptionIdentity::Variable(name),
    };
    (&option.key, value)
}

impl Ord for FunctionCatalogKey<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.name.cmp(&other.0.name).then_with(|| {
            self.0
                .options
                .iter()
                .map(option_identity)
                .cmp(other.0.options.iter().map(option_identity))
        })
    }
}

impl PartialOrd for FunctionCatalogKey<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for FunctionCatalogKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for FunctionCatalogKey<'_> {}

pub(super) struct CatalogItems<'a> {
    pub(super) strings: StringPool<'a>,
    pub(super) functions: Vec<&'a FunctionSpec>,
    pub(super) function_ids: BTreeMap<FunctionCatalogKey<'a>, u16>,
}

pub(super) fn collect_catalog_items(
    messages: &[Message],
) -> Result<CatalogItems<'_>, CompileError> {
    let mut items = CatalogItems {
        strings: StringPool::default(),
        functions: Vec::new(),
        function_ids: BTreeMap::new(),
    };
    for message in messages {
        items.strings.insert(&message.id);
        items.visit_parts(&message.parts)?;
    }
    items.strings.assign_ids()?;
    Ok(items)
}

impl<'a> CatalogItems<'a> {
    fn visit_parts(&mut self, parts: &'a [Part]) -> Result<(), CompileError> {
        for part in parts {
            match part {
                Part::Text(_) | Part::Local(_) | Part::CheckSelector(_) => {}
                Part::Literal(value) | Part::Var(value) => {
                    self.strings.insert(value);
                }
                Part::Bind {
                    fallback, value, ..
                } => {
                    self.strings.insert(fallback);
                    self.visit_parts(core::slice::from_ref(value))?;
                }
                Part::Call(call) => self.visit_call(call)?,
                Part::Select(SelectExpr {
                    selector,
                    arms,
                    default,
                }) => {
                    self.visit_selector(selector)?;
                    for arm in arms {
                        self.strings.insert(&arm.key);
                        self.visit_parts(&arm.parts)?;
                    }
                    if let Some(default) = default {
                        self.visit_parts(default)?;
                    }
                }
                Part::MarkupOpen { name, options }
                | Part::MarkupClose { name, options }
                | Part::MarkupStandalone { name, options } => {
                    self.strings.insert(name);
                    self.visit_options(options);
                }
            }
        }
        Ok(())
    }

    fn visit_selector(&mut self, selector: &'a SelectorExpr) -> Result<(), CompileError> {
        match selector {
            SelectorExpr::Var(name) | SelectorExpr::Literal(name) => {
                self.strings.insert(name);
            }
            SelectorExpr::Call { operand, func } => {
                self.visit_operand(operand)?;
                self.visit_function(func)?;
            }
            SelectorExpr::Local { .. } | SelectorExpr::CheckedLocal { .. } => {}
        }
        Ok(())
    }

    fn visit_call(&mut self, call: &'a CallExpr) -> Result<(), CompileError> {
        self.visit_operand(&call.operand)?;
        self.visit_function(&call.func)?;
        self.strings.insert(call_fallback(call));
        Ok(())
    }

    fn visit_operand(&mut self, operand: &'a Operand) -> Result<(), CompileError> {
        match operand {
            Operand::Var(value) | Operand::Literal { value, .. } => {
                self.strings.insert(value);
            }
            Operand::Local(_) => {}
            Operand::Call(call) => self.visit_call(call)?,
        }
        Ok(())
    }

    fn visit_function(&mut self, func: &'a FunctionSpec) -> Result<(), CompileError> {
        self.strings.insert(&func.name);
        self.visit_options(&func.options);
        for option in &func.options {
            if let FunctionOptionValue::Var(var) = &option.value {
                self.strings.insert(format!("{{${var}}}"));
            }
        }
        if !is_optionless_string(func) {
            self.register_function(func)?;
        }
        Ok(())
    }

    fn visit_options(&mut self, options: &'a [FunctionOption]) {
        for option in options {
            self.strings.insert(&option.key);
            match &option.value {
                FunctionOptionValue::Literal(value) | FunctionOptionValue::Var(value) => {
                    self.strings.insert(value);
                }
                FunctionOptionValue::ResolvedVar { name, value } => {
                    self.strings.insert(name);
                    self.strings.insert(value);
                }
                FunctionOptionValue::LocalVar { name, .. } => {
                    self.strings.insert(name);
                }
            }
        }
    }

    fn register_function(&mut self, func: &'a FunctionSpec) -> Result<(), CompileError> {
        if let Entry::Vacant(entry) = self.function_ids.entry(FunctionCatalogKey(func)) {
            let id = u16::try_from(self.functions.len())
                .map_err(|_| CompileError::FunctionIdOverflow)?;
            entry.insert(id);
            self.functions.push(func);
        }
        Ok(())
    }
}

fn is_optionless_string(func: &FunctionSpec) -> bool {
    func.name == "string" && func.options.is_empty()
}

/// Interning and emission must use exactly the same fallback spelling.
pub(super) fn call_fallback(call: &CallExpr) -> Cow<'_, str> {
    if let Some(text) = &call.fallback {
        return Cow::Borrowed(text);
    }
    Cow::Owned(match &call.operand {
        Operand::Var(var) => format!("{{${var}}}"),
        Operand::Local(slot) => format!("{{<local:{slot}>}}"),
        Operand::Literal { value, .. } if value.is_empty() => format!("{{:{}}}", call.func.name),
        Operand::Literal { value, .. } => format!("{{|{}|}}", escape_fallback_literal(value)),
        Operand::Call(inner) => return call_fallback(inner),
    })
}

fn escape_fallback_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('|', "\\|")
}

pub(super) fn function_dynamic_options(
    func: &FunctionSpec,
) -> Vec<(&str, &str, Option<u32>, Option<&str>)> {
    let mut out = Vec::new();
    for option in &func.options {
        match &option.value {
            FunctionOptionValue::Var(var) => {
                out.push((option.key.as_str(), var.as_str(), None, None));
            }
            FunctionOptionValue::ResolvedVar { name, value } => {
                out.push((
                    option.key.as_str(),
                    name.as_str(),
                    None,
                    Some(value.as_str()),
                ));
            }
            FunctionOptionValue::LocalVar { name, slot } => {
                out.push((option.key.as_str(), name.as_str(), Some(*slot), None));
            }
            FunctionOptionValue::Literal(_) => {}
        }
    }
    out
}
