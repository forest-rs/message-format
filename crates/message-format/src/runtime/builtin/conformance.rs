// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Functions defined by the working group's conformance fixtures.

use super::*;
use crate::common::text::parse_number_literal;
use crate::runtime::ResolvedSelect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TestFn {
    Select,
    Format,
    Function,
}

impl TestFn {
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "test:select" => Some(Self::Select),
            "test:format" => Some(Self::Format),
            "test:function" => Some(Self::Function),
            _ => None,
        }
    }

    pub(super) fn apply(
        self,
        value: &Value<'_>,
        options: &EffectiveOptions<'_>,
        selecting: bool,
    ) -> Result<OwnedValue, FormatError> {
        let catalog = options.catalog;
        match self {
            Self::Function => {
                if options.get(BuiltinOptionKey::Fails).as_deref() == Some("format") {
                    numeric_operand(value, catalog)?;
                    return Err(bad_option());
                }
                return Ok(Value::from(plain_text(catalog, value).into_owned()));
            }
            Self::Format if selecting => {
                return Err(implementation_failure(ImplementationFailure::TestFormat));
            }
            Self::Select
                if selecting
                    && options.get(BuiltinOptionKey::Fails).as_deref() == Some("select") =>
            {
                return Err(implementation_failure(ImplementationFailure::TestSelect));
            }
            Self::Select | Self::Format => {}
        }

        // Preserve an earlier selector's precision unless explicitly overridden.
        let text = match options.get(BuiltinOptionKey::DecimalPlaces) {
            Some(raw) => {
                let number = numeric_operand(value, catalog)?;
                let dp = raw.parse::<usize>().map_err(|_| bad_option())?;
                if dp > 3 {
                    return Err(bad_option());
                }
                format!("{number:.dp$}")
            }
            None => match value {
                Value::ResolvedSelect(previous) => previous.text().to_string(),
                _ => numeric_operand(value, catalog)?.to_string(),
            },
        };
        Ok(Value::ResolvedSelect(Box::new(ResolvedSelect::new(text))))
    }
}

fn numeric_operand(value: &Value<'_>, catalog: &Program) -> Result<f64, FormatError> {
    let value = numeric_source(value);
    match value {
        Value::Int(v) if v.unsigned_abs() <= MAX_EXACT_I64_IN_F64 as u64 => Ok(*v as f64),
        Value::Int(_) => Err(bad_operand()),
        Value::Float(v) => Ok(*v),
        Value::Number(number) => number.text().parse::<f64>().map_err(|_| bad_operand()),
        _ => value_text(catalog, value)
            .and_then(parse_number_literal)
            .ok_or_else(bad_operand),
    }
}
