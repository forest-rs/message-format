// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Stable JSON-facing observations for differential testing.

use std::collections::BTreeMap;

use message_format::{
    Locale,
    compiler::{CompileError, CompileOptions, compile},
    runtime::{
        Catalog, FormatDirection, FormatError, FormatOption, FormatSink, FormattedValue,
        FormattedValueKind, Formatter, MarkupKind, MessageFunctionError, Value,
    },
};
use serde::{Deserialize, Serialize};

/// One implementation-independent formatting input.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DifferentialCase {
    /// Stable identifier reported with a disagreement.
    pub id: String,
    /// MF2 source text.
    pub src: String,
    /// Formatting locale.
    #[serde(default = "default_locale")]
    pub locale: String,
    /// Bidi isolation strategy, either `default` or `none`.
    #[serde(default = "default_bidi_isolation")]
    pub bidi_isolation: String,
    /// Scalar external parameters.
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
}

/// Normalized result from one implementation.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DifferentialObservation {
    /// Stable identifier copied from the input case.
    pub id: String,
    /// Processing stage reached by the implementation.
    pub phase: DifferentialPhase,
    /// Rendered output for a successfully initialized formatter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Normalized diagnostic types.
    pub errors: Vec<String>,
    /// Structured output parts, when formatting ran.
    pub parts: Vec<serde_json::Value>,
}

/// Stage at which an observation completed.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DifferentialPhase {
    /// Source compilation was rejected.
    Compile,
    /// Input parameters could not be represented by this harness.
    Input,
    /// Message formatting ran.
    Format,
    /// Catalog or formatter initialization failed unexpectedly.
    Internal,
}

/// Observe one case using the Rust compiler and built-in runtime host.
#[must_use]
pub fn observe(case: &DifferentialCase) -> DifferentialObservation {
    let options = CompileOptions {
        default_bidi_isolation: case.bidi_isolation == "default",
        ..CompileOptions::default()
    };
    let bytes = match compile(&case.src, options) {
        Ok(bytes) => bytes,
        Err(error) => {
            return observation(
                case,
                DifferentialPhase::Compile,
                None,
                vec![map_compile_error(&error).to_string()],
                Vec::new(),
            );
        }
    };
    let catalog = match Catalog::from_bytes(&bytes) {
        Ok(catalog) => catalog,
        Err(error) => return internal_observation(case, format!("catalog:{error:?}")),
    };
    let locale = match case.locale.parse::<Locale>() {
        Ok(locale) => locale,
        Err(error) => return internal_observation(case, format!("locale:{error:?}")),
    };
    let host = match message_format::runtime::BuiltinHost::for_conformance(&locale) {
        Ok(host) => host,
        Err(error) => return internal_observation(case, format!("host:{error:?}")),
    };
    let mut formatter = match Formatter::new(&catalog, host) {
        Ok(formatter) => formatter,
        Err(error) => return internal_observation(case, format!("formatter:{error:?}")),
    };
    let args = match differential_args(&catalog, &case.params) {
        Ok(args) => args,
        Err(error) => {
            return observation(
                case,
                DifferentialPhase::Input,
                None,
                vec![error],
                Vec::new(),
            );
        }
    };
    let message = match formatter.resolve("main") {
        Ok(message) => message,
        Err(error) => {
            return observation(
                case,
                DifferentialPhase::Format,
                None,
                map_format_errors(&error)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
                Vec::new(),
            );
        }
    };
    let mut sink = PartsSink::default();
    let mut errors = Vec::new();
    if let Err(error) = formatter.format_to(message, &args, &mut sink, Some(&mut errors)) {
        errors.push(error);
    }
    observation(
        case,
        DifferentialPhase::Format,
        Some(sink.output),
        errors
            .iter()
            .flat_map(map_format_errors)
            .map(str::to_string)
            .collect(),
        sink.parts,
    )
}

fn default_locale() -> String {
    "en-US".to_string()
}

fn default_bidi_isolation() -> String {
    "none".to_string()
}

fn observation(
    case: &DifferentialCase,
    phase: DifferentialPhase,
    output: Option<String>,
    errors: Vec<String>,
    parts: Vec<serde_json::Value>,
) -> DifferentialObservation {
    DifferentialObservation {
        id: case.id.clone(),
        phase,
        output,
        errors,
        parts,
    }
}

fn internal_observation(case: &DifferentialCase, error: String) -> DifferentialObservation {
    observation(
        case,
        DifferentialPhase::Internal,
        None,
        vec![error],
        Vec::new(),
    )
}

fn differential_args<'a>(
    catalog: &Catalog,
    params: &'a BTreeMap<String, serde_json::Value>,
) -> Result<Vec<(u32, Value<'a>)>, String> {
    params
        .iter()
        .filter_map(|(name, value)| {
            let value = match value {
                serde_json::Value::String(value) => Value::from(value.as_str()),
                serde_json::Value::Bool(value) => Value::Bool(*value),
                serde_json::Value::Null => Value::Null,
                serde_json::Value::Number(value) => value.as_i64().map_or_else(
                    || Value::Float(value.as_f64().unwrap_or_default()),
                    Value::Int,
                ),
                serde_json::Value::Object(value)
                    if value
                        .get("$datetime")
                        .is_some_and(serde_json::Value::is_string) =>
                {
                    Value::from(value["$datetime"].as_str().unwrap_or_default())
                }
                serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                    return Some(Err(format!("unsupported-parameter:{name}")));
                }
            };
            catalog.string_id(name).map(|id| Ok((id, value)))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct PartsSink {
    pub(crate) output: String,
    pub(crate) parts: Vec<serde_json::Value>,
}

impl FormatSink for PartsSink {
    fn wants_structured_output(&self) -> bool {
        true
    }

    fn literal(&mut self, value: &str) {
        self.output.push_str(value);
        self.parts
            .push(serde_json::json!({ "type": "text", "value": value }));
    }

    fn expression(&mut self, value: &str) {
        self.output.push_str(value);
        self.parts
            .push(serde_json::json!({ "type": "string", "value": value }));
    }

    fn markup_open(&mut self, name: &str, options: &[FormatOption<'_>]) {
        self.markup(MarkupKind::Open, name, None, options);
    }

    fn markup_close(&mut self, name: &str, options: &[FormatOption<'_>]) {
        self.markup(MarkupKind::Close, name, None, options);
    }

    fn formatted_value(&mut self, value: &FormattedValue<'_>) {
        self.output.push_str(&value.value);
        let mut part = serde_json::Map::new();
        part.insert(
            "type".to_string(),
            serde_json::Value::String(
                match value.kind {
                    FormattedValueKind::String => "string",
                    FormattedValueKind::Number => "number",
                    FormattedValueKind::DateTime => "datetime",
                }
                .to_string(),
            ),
        );
        if value.kind == FormattedValueKind::String {
            part.insert(
                "value".to_string(),
                serde_json::Value::String(value.value.to_string()),
            );
        }
        if let Some(locale) = &value.locale {
            part.insert(
                "locale".to_string(),
                serde_json::Value::String(locale.to_string()),
            );
        }
        if let Some(id) = value.id {
            part.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        if let Some(direction) = value.direction {
            let direction = match direction {
                FormatDirection::LeftToRight => "ltr",
                FormatDirection::RightToLeft => "rtl",
            };
            part.insert(
                "dir".to_string(),
                serde_json::Value::String(direction.to_string()),
            );
        }
        if !value.fields.is_empty() {
            part.insert(
                "parts".to_string(),
                serde_json::Value::Array(
                    value
                        .fields
                        .iter()
                        .map(
                            |field| serde_json::json!({ "type": field.kind.as_str(), "value": field.value }),
                        )
                        .collect(),
                ),
            );
        }
        self.parts.push(serde_json::Value::Object(part));
    }

    fn bidi_isolation(&mut self, value: &str) {
        self.output.push_str(value);
        self.parts
            .push(serde_json::json!({ "type": "bidiIsolation", "value": value }));
    }

    fn fallback(&mut self, source: &str, rendered: &str) {
        self.output.push_str(rendered);
        self.parts
            .push(serde_json::json!({ "type": "fallback", "source": source }));
    }

    fn markup(
        &mut self,
        kind: MarkupKind,
        name: &str,
        id: Option<&str>,
        options: &[FormatOption<'_>],
    ) {
        let mut part = serde_json::Map::new();
        part.insert(
            "type".to_string(),
            serde_json::Value::String("markup".to_string()),
        );
        let kind = match kind {
            MarkupKind::Open => "open",
            MarkupKind::Close => "close",
            MarkupKind::Standalone => "standalone",
        };
        part.insert(
            "kind".to_string(),
            serde_json::Value::String(kind.to_string()),
        );
        part.insert(
            "name".to_string(),
            serde_json::Value::String(name.to_string()),
        );
        if let Some(id) = id {
            part.insert("id".to_string(), serde_json::Value::String(id.to_string()));
        }
        if !options.is_empty() {
            let options = options
                .iter()
                .filter(|option| option.key != "u:id")
                .map(|option| {
                    (
                        option.key.to_string(),
                        serde_json::Value::String(option.value.to_string()),
                    )
                })
                .collect();
            part.insert("options".to_string(), serde_json::Value::Object(options));
        }
        self.parts.push(serde_json::Value::Object(part));
    }
}

pub(crate) fn map_compile_error(error: &CompileError) -> &'static str {
    match error {
        CompileError::InvalidLine { .. }
        | CompileError::EmptyMessageId { .. }
        | CompileError::InvalidExpr { .. }
        | CompileError::InvalidVar { .. } => "syntax-error",
        CompileError::MissingDefaultArm { .. } => "missing-fallback-variant",
        CompileError::DuplicateDeclaration { .. } | CompileError::DuplicateMessageId { .. } => {
            "duplicate-declaration"
        }
        CompileError::DuplicateVariant { .. } => "duplicate-variant",
        CompileError::DuplicateOptionName { .. } => "duplicate-option-name",
        CompileError::UnknownFunction { .. } | CompileError::UnsupportedFunctionUsage { .. } => {
            "unknown-function"
        }
        CompileError::UnknownFunctionOption { .. }
        | CompileError::InvalidFunctionOptionValue { .. }
        | CompileError::InvalidBuiltinOptionValue { .. }
        | CompileError::MissingFunctionOption { .. } => "bad-option",
        CompileError::InvalidFunctionOperand { .. } => "bad-operand",
        CompileError::InvalidVariantKey { .. } => "bad-variant-key",
        CompileError::MissingSelectorAnnotation { .. } => "missing-selector-annotation",
        CompileError::VariantKeyMismatch { .. } => "variant-key-mismatch",
        CompileError::IoError { .. }
        | CompileError::FunctionIdOverflow
        | CompileError::TooManyStrings
        | CompileError::SizeOverflow { .. }
        | CompileError::ResourceInputError { .. }
        | CompileError::InternalError { .. } => "data-model-error",
    }
}

pub(crate) fn map_format_errors(error: &FormatError) -> Vec<&'static str> {
    let mut mapped = Vec::new();
    map_format_error_chain(error, &mut mapped);
    mapped
}

fn map_format_error_chain(error: &FormatError, mapped: &mut Vec<&'static str>) {
    match error {
        FormatError::UnknownFunction { .. } => mapped.push("unknown-function"),
        FormatError::MissingArg(_) => mapped.push("unresolved-variable"),
        FormatError::UnknownMessageId(_)
        | FormatError::StackUnderflow
        | FormatError::BadPc { .. }
        | FormatError::Decode(_)
        | FormatError::Trap(_) => mapped.push("data-model-error"),
        FormatError::Function(MessageFunctionError::BadOption) => mapped.push("bad-option"),
        FormatError::Function(MessageFunctionError::BadOperand) => mapped.push("bad-operand"),
        FormatError::Function(MessageFunctionError::UnsupportedOperation(_)) => {
            mapped.push("unsupported-operation");
        }
        FormatError::Function(MessageFunctionError::Implementation(_)) => {
            mapped.push("message-function-error");
        }
        FormatError::BadSelector { source } => {
            mapped.push("bad-selector");
            if let Some(source) = source {
                map_format_error_chain(source, mapped);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observes_formatted_output_and_parts() {
        let case = DifferentialCase {
            id: "basic".to_string(),
            src: "Hello {$name}".to_string(),
            locale: default_locale(),
            bidi_isolation: default_bidi_isolation(),
            params: BTreeMap::from([(
                "name".to_string(),
                serde_json::Value::String("world".to_string()),
            )]),
        };

        let observed = observe(&case);

        assert_eq!(observed.phase, DifferentialPhase::Format);
        assert_eq!(observed.output.as_deref(), Some("Hello world"));
        assert!(observed.errors.is_empty());
        assert_eq!(observed.parts.len(), 2);
    }

    #[test]
    fn string_parts_keep_the_formatting_locale_across_expression_forms() {
        let result = observe(&DifferentialCase {
            id: "string-parts".into(),
            src: ".local $v = {|123|} {{{$x}{$v}{|123|}{$x :string}}}".into(),
            locale: "fr-CA".into(),
            bidi_isolation: "none".into(),
            params: BTreeMap::from([("x".into(), serde_json::json!("123"))]),
        });
        assert!(result.errors.is_empty());
        assert_eq!(result.output.as_deref(), Some("123123123123"));
        assert_eq!(result.parts.len(), 4);
        for part in result.parts {
            assert_eq!(
                part,
                serde_json::json!({"type": "string", "value": "123", "locale": "fr-CA"})
            );
        }
    }

    #[test]
    fn bare_numbers_keep_their_fields_through_interpolation_and_local_reuse() {
        for n in [serde_json::json!(-12345), serde_json::json!(12345.5)] {
            let result = observe(&DifferentialCase {
                id: "numeric-parts".into(),
                src: ".local $v = {$n} {{{$n}{$v}{$n :number}}}".into(),
                locale: "fr-FR".into(),
                bidi_isolation: "none".into(),
                params: BTreeMap::from([("n".into(), n)]),
            });
            assert!(result.errors.is_empty());
            let [direct, local, annotated] = result.parts.as_slice() else {
                panic!("expected three number parts, got {:?}", result.parts);
            };
            assert_eq!(direct, annotated);
            assert_eq!(local, annotated);
            assert_eq!(direct["type"], "number");
            assert_eq!(direct["locale"], "fr-FR");
            assert_eq!(direct["dir"], "ltr");
            let fields = direct["parts"].as_array().unwrap();
            assert!(fields.iter().any(|field| field["type"] == "group"));
            let text: String = fields
                .iter()
                .map(|f| f["value"].as_str().unwrap())
                .collect();
            assert_eq!(result.output.unwrap(), text.repeat(3));
        }
    }

    #[test]
    fn part_ids_follow_their_source_across_reuse_and_overrides() {
        fn ids(result: &DifferentialObservation) -> Vec<&str> {
            result
                .parts
                .iter()
                .map(|part| part["id"].as_str().expect("part ID"))
                .collect()
        }
        let mut case = DifferentialCase {
            id: "part-ids".into(),
            src: ".local $s = {world :string u:id=root} .local $t = {$s :string u:id=$id} \
                  {{{$s}{$t}{$t :string}{$s :string u:id=leaf}{$s}}}"
                .into(),
            locale: default_locale(),
            bidi_isolation: "none".into(),
            params: BTreeMap::from([("id".into(), serde_json::json!("child"))]),
        };
        let result = observe(&case);
        assert!(result.errors.is_empty());
        assert_eq!(ids(&result), ["root", "child", "child", "leaf", "root"]);

        case.params.clear();
        let result = observe(&case);
        assert_eq!(result.errors, ["unresolved-variable", "bad-option"]);
        assert_eq!(ids(&result), ["root", "root", "root", "leaf", "root"]);

        case.src = ".local $a = {a :string u:id=$x} .local $b = {b :string u:id=$y} \
                    {{{$a}{$a}{$b}{$a}{$b}}}"
            .into();
        case.params.insert("x".into(), serde_json::json!(12345));
        case.params.insert("y".into(), serde_json::json!(1.25));
        let result = observe(&case);
        assert!(result.errors.is_empty());
        assert_eq!(ids(&result), ["12345", "12345", "1.25", "12345", "1.25"]);
    }

    #[test]
    fn string_direction_inherits_unless_overridden() {
        for (option, direction, opening, error) in [
            ("u:dir=inherit", "rtl", "\u{2067}", None),
            ("u:dir=$dir", "rtl", "\u{2067}", None),
            ("u:dir=ltr", "ltr", "\u{2066}", None),
            ("u:dir=$bad", "rtl", "\u{2067}", Some("bad-option")),
            ("", "rtl", "\u{2067}", None),
        ] {
            let case = DifferentialCase {
                id: "string-direction".into(),
                src: ".local $s = {world :string u:dir=rtl} {{{$s :string u:id=greeting OPTION}}}"
                    .replace("OPTION", option),
                locale: default_locale(),
                bidi_isolation: "default".into(),
                params: BTreeMap::from([
                    ("dir".into(), serde_json::json!("inherit")),
                    ("bad".into(), serde_json::json!("up")),
                ]),
            };
            let result = observe(&case);
            assert_eq!(
                result.errors,
                error.into_iter().collect::<Vec<_>>(),
                "{option}"
            );
            assert_eq!(
                result.output,
                Some(format!("{opening}world\u{2069}")),
                "{option}"
            );
            assert_eq!(result.parts.len(), 3);
            assert_eq!(result.parts[1]["dir"], direction);
            assert_eq!(result.parts[1]["id"], "greeting");
            assert_eq!(result.parts[1]["value"], "world");
        }
    }

    #[test]
    fn formatted_direction_preserves_fields_and_overrides_locale() {
        for (expr, locale, dir, opening) in [
            ("1234 :number", "en-US", "rtl", "\u{2067}"),
            ("|2026-11-04| :date", "ar", "ltr", "\u{2066}"),
            ("1234 :currency currency=USD", "en-US", "auto", "\u{2068}"),
        ] {
            let mut case = DifferentialCase {
                id: "formatted-direction".into(),
                src: format!("{{{expr} u:id=item}}"),
                locale: locale.into(),
                bidi_isolation: "default".into(),
                params: BTreeMap::from([("dir".into(), serde_json::json!(dir))]),
            };
            let plain = observe(&case);
            assert!(plain.errors.is_empty());
            let mut unwrapped = case.clone();
            unwrapped.bidi_isolation = "none".into();
            let unwrapped = observe(&unwrapped);
            let mut expected = unwrapped.parts[0].clone();
            assert!(expected["parts"].is_array());
            if dir == "auto" {
                expected.as_object_mut().unwrap().remove("dir");
            } else {
                expected["dir"] = dir.into();
            }
            case.src = format!("{{{expr} u:id=item u:dir=$dir}}");
            let result = observe(&case);
            assert!(result.errors.is_empty());
            assert_eq!(
                result.output.unwrap(),
                format!("{opening}{}\u{2069}", unwrapped.output.unwrap())
            );
            assert_eq!(result.parts.len(), 3);
            assert_eq!(result.parts[1], expected);

            case.params.insert("dir".into(), serde_json::json!("up"));
            let invalid = observe(&case);
            assert_eq!(invalid.errors, ["bad-option"]);
            assert_eq!(invalid.parts, plain.parts);
        }
    }

    #[test]
    fn rtl_locale_isolates_direct_and_stored_values_once() {
        for expr in [
            "1234 :number",
            "1234 :currency currency=USD",
            "|2026-11-04| :date",
        ] {
            let mut case = DifferentialCase {
                id: "rtl".into(),
                src: format!("{{{expr}}}"),
                locale: "ar".into(),
                bidi_isolation: "none".into(),
                params: BTreeMap::new(),
            };
            let plain = observe(&case);
            assert!(plain.errors.is_empty());
            case.bidi_isolation = "default".into();
            let direct = observe(&case);
            assert_eq!(
                direct.output,
                Some(format!("\u{2067}{}\u{2069}", plain.output.unwrap()))
            );
            assert_eq!(direct.parts.len(), 3);
            assert_eq!(direct.parts[1], plain.parts[0]);
            case.src = format!(".local $v = {{{expr}}} {{{{{{$v}}}}}}");
            let stored = observe(&case);
            assert_eq!(stored.output, direct.output);
            assert_eq!(stored.parts, direct.parts);
        }
    }

    #[test]
    fn isolation_surrounds_the_same_parts_and_diagnostics() {
        // Bare arguments still use first-strong isolation even when the
        // formatter supplies a direction on the resulting numeric part.
        for (src, expect_isolation) in [
            ("Total {$x}", true),
            (".input {$x :number} {{Total {$x}}}", false),
            (".local $d = {|2024-02-20| :date} {{Day {$d}}}", false),
            ("Hello {$missing}", true),
            ("Hello {|world|}", true),
            ("Hello {world :string u:dir=inherit}", true),
        ] {
            let mut case = DifferentialCase {
                id: "isolation".to_string(),
                src: src.to_string(),
                locale: default_locale(),
                bidi_isolation: "none".to_string(),
                params: if src.contains("$x") {
                    BTreeMap::from([("x".to_string(), serde_json::json!(12345))])
                } else {
                    BTreeMap::new()
                },
            };
            let plain = observe(&case);
            case.bidi_isolation = "default".to_string();
            let isolated = observe(&case);
            assert_eq!(plain.phase, DifferentialPhase::Format, "{src}");
            assert_eq!(plain.parts.len(), 2, "{src}");
            assert_eq!(isolated.errors, plain.errors, "{src}");
            if !expect_isolation {
                assert_eq!(plain.parts[1]["dir"], "ltr");
                assert_eq!(isolated.parts, plain.parts, "{src}");
                continue;
            }
            assert_eq!(
                isolated.parts,
                [
                    plain.parts[0].clone(),
                    serde_json::json!({"type": "bidiIsolation", "value": "\u{2068}"}),
                    plain.parts[1].clone(),
                    serde_json::json!({"type": "bidiIsolation", "value": "\u{2069}"}),
                ],
                "{src}"
            );
        }
    }

    #[test]
    fn observes_compile_rejection() {
        let case = DifferentialCase {
            id: "invalid".to_string(),
            src: "{".to_string(),
            locale: default_locale(),
            bidi_isolation: default_bidi_isolation(),
            params: BTreeMap::new(),
        };

        let observed = observe(&case);

        assert_eq!(observed.phase, DifferentialPhase::Compile);
        assert_eq!(observed.errors, ["syntax-error"]);
    }
}
