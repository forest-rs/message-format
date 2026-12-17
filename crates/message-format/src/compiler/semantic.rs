// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Internal compiler semantic model used between frontend analysis and lowering.
//!
//! For structured input, start with
//! [`Message::builder`](crate::compiler::semantic::Message::builder). These types follow
//! the compiler's internal representation and may change with it. For MF2
//! text in resource files, use [`compiler::ResourceInput`](crate::compiler::ResourceInput).

use alloc::{boxed::Box, string::String, vec::Vec};

/// Parsed catalog message definition.
///
/// Construct with [`Self::builder`] and pass to
/// [`CatalogBuilder::add_message`](crate::compiler::CatalogBuilder::add_message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Stable message id.
    pub id: String,
    /// Parsed template parts.
    pub parts: Vec<Part>,
    /// Original MF2 message body text, when this message came from MF2 source.
    ///
    /// This is retained for nested diagnostic rendering. Structured builders
    /// may leave it unset.
    pub message_source: Option<String>,
    /// Optional container/input provenance for this message.
    pub origin: Option<SourceSpan>,
    /// Optional upstream/original provenance supplied by a resource adapter.
    pub upstream_origin: Option<DetachedSourceSpan>,
}

impl Message {
    /// Start building one structured semantic message.
    ///
    /// Use this for generated messages whose parts are already known.
    /// To parse MF2 text, use
    /// [`CatalogBuilder::add_input`](crate::compiler::CatalogBuilder::add_input).
    #[must_use]
    pub fn builder(id: impl Into<String>) -> MessageBuilder {
        MessageBuilder::new(id)
    }
}

/// Assemble a [`Message`] from structured parts.
///
/// Start with [`Message::builder`] and finish with [`Self::build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageBuilder {
    id: String,
    parts: Vec<Part>,
    message_source: Option<String>,
    origin: Option<SourceSpan>,
    upstream_origin: Option<DetachedSourceSpan>,
}

impl MessageBuilder {
    /// Create a new builder for one message id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            parts: Vec::new(),
            message_source: None,
            origin: None,
            upstream_origin: None,
        }
    }

    /// Attach original MF2 message body text for diagnostic rendering.
    #[must_use]
    pub fn message_source(mut self, source: impl Into<String>) -> Self {
        self.message_source = Some(source.into());
        self
    }

    /// Attach message-level provenance.
    #[must_use]
    pub fn origin(mut self, origin: SourceSpan) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Attach upstream/original provenance supplied by a resource container.
    #[must_use]
    pub fn upstream_origin(mut self, origin: DetachedSourceSpan) -> Self {
        self.upstream_origin = Some(origin);
        self
    }

    /// Push one prebuilt semantic part.
    #[must_use]
    pub fn part(mut self, part: Part) -> Self {
        self.parts.push(part);
        self
    }

    /// Push one text segment.
    #[must_use]
    pub fn text(self, value: impl Into<String>) -> Self {
        self.part(Part::text(value))
    }

    /// Push one literal expression segment.
    #[must_use]
    pub fn literal(self, value: impl Into<String>) -> Self {
        self.part(Part::literal(value))
    }

    /// Push one variable interpolation segment.
    #[must_use]
    pub fn var(self, name: impl Into<String>) -> Self {
        self.part(Part::var(name))
    }

    /// Push one call part.
    #[must_use]
    pub fn call(self, call: CallExpr) -> Self {
        self.part(Part::call(call))
    }

    /// Push one select part.
    #[must_use]
    pub fn select(self, select: SelectExpr) -> Self {
        self.part(Part::select(select))
    }

    /// Push one markup-open part.
    #[must_use]
    pub fn markup_open(
        self,
        name: impl Into<String>,
        options: impl Into<Vec<FunctionOption>>,
    ) -> Self {
        self.part(Part::markup_open(name, options))
    }

    /// Push one markup-close part.
    #[must_use]
    pub fn markup_close(
        self,
        name: impl Into<String>,
        options: impl Into<Vec<FunctionOption>>,
    ) -> Self {
        self.part(Part::markup_close(name, options))
    }

    /// Finish the message.
    #[must_use]
    pub fn build(self) -> Message {
        Message {
            id: self.id,
            parts: self.parts,
            message_source: self.message_source,
            origin: self.origin,
            upstream_origin: self.upstream_origin,
        }
    }
}

/// Text, an interpolation, a function call, a selection or markup in [`Message::parts`].
///
/// Add to a message with [`MessageBuilder::part`] or a variant with [`SelectExprBuilder::arm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Literal text bytes copied to literal blob.
    Text(String),
    /// Literal expression value, e.g. `{foo}` or `{|foo|}`.
    Literal(String),
    /// Variable interpolation from caller args.
    Var(String),
    /// Previously evaluated declaration value.
    Local(u32),
    /// Function call on one operand.
    Call(CallExpr),
    /// Select expression with case arms and an explicit or inherited default.
    Select(SelectExpr),
    /// Validate one local selector before generated match dispatch.
    CheckSelector(u32),
    /// Evaluate and store one declaration value in a local slot.
    Bind {
        /// Dense declaration slot.
        slot: u32,
        /// Source expression used when declaration evaluation fails.
        fallback: String,
        /// Declaration expression.
        value: Box<Self>,
    },
    /// Markup open tag, e.g. `{#bold}` or `{#link href=$url}`.
    MarkupOpen {
        /// Tag name.
        name: String,
        /// Markup options (key-value pairs).
        options: Vec<FunctionOption>,
    },
    /// Markup close tag, e.g. `{/bold}`.
    MarkupClose {
        /// Tag name.
        name: String,
        /// Markup options (key-value pairs).
        options: Vec<FunctionOption>,
    },
    /// Self-closing markup tag, e.g. `{#break/}`.
    MarkupStandalone {
        /// Tag name.
        name: String,
        /// Markup options (key-value pairs).
        options: Vec<FunctionOption>,
    },
}

impl Part {
    /// Construct one text part.
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text(value.into())
    }

    /// Construct one literal-expression part.
    #[must_use]
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal(value.into())
    }

    /// Construct one variable interpolation part.
    #[must_use]
    pub fn var(name: impl Into<String>) -> Self {
        Self::Var(name.into())
    }

    /// Construct one function-call part.
    #[must_use]
    pub fn call(call: CallExpr) -> Self {
        Self::Call(call)
    }

    /// Construct one select part.
    #[must_use]
    pub fn select(select: SelectExpr) -> Self {
        Self::Select(select)
    }

    /// Construct one markup-open part.
    #[must_use]
    pub fn markup_open(name: impl Into<String>, options: impl Into<Vec<FunctionOption>>) -> Self {
        Self::MarkupOpen {
            name: name.into(),
            options: options.into(),
        }
    }

    /// Construct one markup-close part.
    #[must_use]
    pub fn markup_close(name: impl Into<String>, options: impl Into<Vec<FunctionOption>>) -> Self {
        Self::MarkupClose {
            name: name.into(),
            options: options.into(),
        }
    }

    /// Construct one standalone markup part.
    #[must_use]
    pub fn markup_standalone(
        name: impl Into<String>,
        options: impl Into<Vec<FunctionOption>>,
    ) -> Self {
        Self::MarkupStandalone {
            name: name.into(),
            options: options.into(),
        }
    }
}

/// Selector expression used by `.match` lowering.
///
/// Pass to [`SelectExpr::builder`] to choose among variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorExpr {
    /// Variable selector.
    Var(String),
    /// Previously evaluated declaration value.
    Local {
        /// Dense declaration slot.
        slot: u32,
        /// Original selector annotation for compile-time validation.
        func: Option<FunctionSpec>,
    },
    /// Previously evaluated local selector whose validity was checked once
    /// before generated dispatch.
    CheckedLocal {
        /// Dense declaration slot.
        slot: u32,
        /// Original selector annotation for variant validation.
        func: Option<FunctionSpec>,
    },
    /// Function call selector.
    Call {
        /// Selector operand.
        operand: Operand,
        /// Function specification.
        func: FunctionSpec,
    },
    /// Literal selector expression.
    Literal(String),
}

impl SelectorExpr {
    /// Construct one variable selector.
    #[must_use]
    pub fn var(name: impl Into<String>) -> Self {
        Self::Var(name.into())
    }

    /// Construct one literal selector.
    #[must_use]
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal(value.into())
    }

    /// Construct one function-call selector.
    #[must_use]
    pub fn call(operand: Operand, func: FunctionSpec) -> Self {
        Self::Call { operand, func }
    }
}

/// Operand used by call and selector expressions.
///
/// Pass a variable or literal to [`CallExpr::new`] or [`SelectorExpr::call`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    /// Variable operand.
    Var(String),
    /// Previously evaluated declaration value.
    Local(u32),
    /// Literal operand.
    Literal {
        /// Decoded literal text.
        value: String,
        /// Source-level literal classification.
        kind: OperandLiteralKind,
    },
    /// Nested function call operand produced by declaration lowering.
    ///
    /// Keeping the call structured lets runtime hosts receive the resolved
    /// value and options of an earlier declaration call before applying the
    /// outer annotation.
    Call(Box<CallExpr>),
}

/// Literal classification for function/select operands.
///
/// Read with [`Operand::literal_kind`] to distinguish text from numeric literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperandLiteralKind {
    /// A quoted/string-like literal operand.
    String,
    /// A numeric literal operand.
    Number,
}

impl Operand {
    /// Construct one variable operand.
    #[must_use]
    pub fn var(name: impl Into<String>) -> Self {
        Self::Var(name.into())
    }

    /// Construct one literal operand.
    #[must_use]
    pub fn literal(value: impl Into<String>) -> Self {
        Self::Literal {
            value: value.into(),
            kind: OperandLiteralKind::String,
        }
    }

    /// Construct one numeric literal operand.
    #[must_use]
    pub fn number_literal(value: impl Into<String>) -> Self {
        Self::Literal {
            value: value.into(),
            kind: OperandLiteralKind::Number,
        }
    }

    /// Returns the operand text when this is a literal.
    #[must_use]
    pub fn literal_value(&self) -> Option<&str> {
        match self {
            Self::Literal { value, .. } => Some(value.as_str()),
            Self::Var(_) | Self::Local(_) | Self::Call(_) => None,
        }
    }

    /// Returns the literal classification when this is a literal.
    #[must_use]
    pub fn literal_kind(&self) -> Option<OperandLiteralKind> {
        match self {
            Self::Literal { kind, .. } => Some(*kind),
            Self::Var(_) | Self::Local(_) | Self::Call(_) => None,
        }
    }
}

/// Function call expression in the semantic model.
///
/// Combine an [`Operand`] and [`FunctionSpec`] with [`Self::new`] and pass to [`MessageBuilder::call`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallExpr {
    /// Call operand.
    pub operand: Operand,
    /// Function specification.
    pub func: FunctionSpec,
    /// Explicit fallback string for error recovery (set when inlining locals).
    pub fallback: Option<String>,
}

impl CallExpr {
    /// Construct one call expression with no explicit fallback.
    #[must_use]
    pub fn new(operand: Operand, func: FunctionSpec) -> Self {
        Self {
            operand,
            func,
            fallback: None,
        }
    }

    /// Attach an explicit fallback string for error recovery.
    #[must_use]
    pub fn fallback(mut self, fallback: impl Into<String>) -> Self {
        self.fallback = Some(fallback.into());
        self
    }
}

/// Select expression in the semantic model.
///
/// Construct with [`Self::builder`] and insert with [`MessageBuilder::select`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectExpr {
    /// Selector expression.
    pub selector: SelectorExpr,
    /// Non-default case arms.
    pub arms: Vec<SelectArm>,
    /// Parts to render when no arm matches. An empty vector is a successful
    /// match that emits nothing. With `None`, a miss retries the nearest
    /// enclosing select's default instead. A select inside a default arm
    /// cannot retry that same arm. Compilation fails if no default is in scope.
    pub default: Option<Vec<Part>>,
}

impl SelectExpr {
    /// Start building one select expression.
    #[must_use]
    pub fn builder(selector: SelectorExpr) -> SelectExprBuilder {
        SelectExprBuilder::new(selector)
    }
}

/// Builder for one semantic [`SelectExpr`].
///
/// Start with [`SelectExpr::builder`], add variants with [`Self::arm`] and finish with [`Self::build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectExprBuilder {
    selector: SelectorExpr,
    arms: Vec<SelectArm>,
    default: Option<Vec<Part>>,
}

impl SelectExprBuilder {
    /// Create a new builder for one selector expression.
    #[must_use]
    pub fn new(selector: SelectorExpr) -> Self {
        Self {
            selector,
            arms: Vec::new(),
            default: Some(Vec::new()),
        }
    }

    /// Add one non-default match arm.
    #[must_use]
    pub fn arm(mut self, key: impl Into<String>, parts: impl Into<Vec<Part>>) -> Self {
        self.arms.push(SelectArm::new(key, parts));
        self
    }

    /// Set the default arm parts. The builder starts with an empty default
    /// that emits nothing.
    #[must_use]
    pub fn default(mut self, parts: impl Into<Vec<Part>>) -> Self {
        self.default = Some(parts.into());
        self
    }

    /// On a miss, try the enclosing select's default. Use this in a nested
    /// case arm when modeling a match with more than one selector. A miss
    /// skips the rest of that case. An explicit [empty default](Self::default)
    /// instead continues with the next part.
    ///
    /// ```
    /// use message_format::compiler::semantic::{Part, SelectExpr, SelectorExpr};
    ///
    /// let size = SelectExpr::builder(SelectorExpr::var("size"))
    ///     .arm("large", vec![Part::text("Large tea")])
    ///     .inherit_default()
    ///     .build();
    /// let drink = SelectExpr::builder(SelectorExpr::var("drink"))
    ///     .arm("tea", vec![Part::Select(size)])
    ///     .default(vec![Part::text("Choose a drink")])
    ///     .build();
    /// ```
    #[must_use]
    pub fn inherit_default(mut self) -> Self {
        self.default = None;
        self
    }

    /// Finish the select expression.
    #[must_use]
    pub fn build(self) -> SelectExpr {
        SelectExpr {
            selector: self.selector,
            arms: self.arms,
            default: self.default,
        }
    }
}

/// Function name + options carried by call parts.
///
/// Use [`Self::new`] to name the function in [`CallExpr::new`] or [`SelectorExpr::call`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSpec {
    /// Function identifier.
    pub name: String,
    /// Parsed options (static + dynamic).
    pub options: Vec<FunctionOption>,
    /// Optional provenance for this function annotation or generated function.
    pub origin: Option<SourceSpan>,
}

impl FunctionSpec {
    /// Construct one function specification with no options or provenance.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            options: Vec::new(),
            origin: None,
        }
    }

    /// Push one prebuilt option.
    #[must_use]
    pub fn option(mut self, option: FunctionOption) -> Self {
        self.options.push(option);
        self
    }

    /// Push one literal-valued option.
    #[must_use]
    pub fn option_literal(self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.option(FunctionOption::literal(key, value))
    }

    /// Push one variable-valued option.
    #[must_use]
    pub fn option_var(self, key: impl Into<String>, name: impl Into<String>) -> Self {
        self.option(FunctionOption::var(key, name))
    }

    /// Attach function-level provenance.
    #[must_use]
    pub fn origin(mut self, origin: SourceSpan) -> Self {
        self.origin = Some(origin);
        self
    }
}

/// One function option token.
///
/// Use [`Self::literal`] or [`Self::var`] to supply an option to [`FunctionSpec::option`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionOption {
    /// Option key.
    pub key: String,
    /// Option value.
    pub value: FunctionOptionValue,
}

impl FunctionOption {
    /// Construct one literal-valued option.
    #[must_use]
    pub fn literal(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: FunctionOptionValue::Literal(value.into()),
        }
    }

    /// Construct one variable-valued option.
    #[must_use]
    pub fn var(key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: FunctionOptionValue::Var(name.into()),
        }
    }
}

/// Option value kind.
///
/// Match [`FunctionOption::value`] to distinguish a literal from a variable reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionOptionValue {
    /// Static literal value.
    Literal(String),
    /// Dynamic variable option value.
    Var(String),
    /// Dynamic variable option value with a compile-time-resolved payload.
    ///
    /// The variable name remains part of the semantic value so the option is
    /// still lowered and validated as dynamic. The resolved payload lets the
    /// compiler preserve a local declaration's value without requiring that
    /// declaration to be exposed as a message input.
    ResolvedVar {
        /// Original dynamic variable name.
        name: String,
        /// Value resolved from the declaration during compilation.
        value: String,
    },
    /// Dynamic variable option value loaded from a declaration slot.
    LocalVar {
        /// Original dynamic variable name.
        name: String,
        /// Dense declaration slot.
        slot: u32,
    },
}

/// One select case arm.
///
/// Inspect [`SelectExpr::arms`] or add a variant with [`SelectExprBuilder::arm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectArm {
    /// Case match key.
    pub key: String,
    /// Lowered arm parts.
    pub parts: Vec<Part>,
    /// Optional provenance for the authored variant key.
    pub origin: Option<SourceSpan>,
}

impl SelectArm {
    /// Construct one select arm.
    #[must_use]
    pub fn new(key: impl Into<String>, parts: impl Into<Vec<Part>>) -> Self {
        Self {
            key: key.into(),
            parts: parts.into(),
            origin: None,
        }
    }

    /// Attach variant-key provenance.
    #[must_use]
    pub fn origin(mut self, origin: SourceSpan) -> Self {
        self.origin = Some(origin);
        self
    }
}

/// Stable source-table id for compiler provenance.
///
/// Use the ID from
/// [`CatalogBuilder::register_source`](crate::compiler::CatalogBuilder::register_source) in
/// [`SourceSpan::source_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(pub u32);

/// Logical kind of source material contributing to a compiled catalog.
///
/// Pass to [`ResourceInput::new`](crate::compiler::ResourceInput::new) to label the
/// source in diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// `MessageFormat` source text.
    MessageFormat,
    /// Generated source not tied to a language-specific input file.
    Generated,
    /// Rust or macro-generated source.
    Rust,
    /// XLIFF interchange content.
    Xliff,
    /// Another structured source or project-specific source kind.
    Other(String),
}

/// One registered source in a compiler source table.
///
/// Find the entry in [`SourceMap::sources`](crate::compiler::SourceMap::sources) matching
/// [`SourceSpan::source_id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    /// Stable source id used by spans.
    pub id: SourceId,
    /// Human-facing display name or logical path.
    pub name: String,
    /// Logical source kind.
    pub kind: SourceKind,
}

/// Optional source provenance for one semantic message.
///
/// Attach with [`MessageBuilder::origin`] or read from
/// [`MessageSource::origin`](crate::compiler::MessageSource::origin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    /// Source-table entry containing this span.
    pub source_id: SourceId,
    /// Start byte offset in the source.
    pub byte_start: usize,
    /// End byte offset in the source.
    pub byte_end: usize,
    /// Optional 1-based line number.
    pub line: Option<usize>,
    /// Optional 1-based column number.
    pub column: Option<usize>,
}

/// Optional upstream/original provenance not tied to the compiler source table.
///
/// Use [`MessageBuilder::upstream_origin`] when generated text comes from an external file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachedSourceSpan {
    /// Human-facing source label or path.
    pub name: String,
    /// Logical source kind.
    pub kind: SourceKind,
    /// Optional start byte offset in the upstream source.
    pub byte_start: Option<usize>,
    /// Optional end byte offset in the upstream source.
    pub byte_end: Option<usize>,
    /// Optional 1-based line number.
    pub line: Option<usize>,
    /// Optional 1-based column number.
    pub column: Option<usize>,
}

#[cfg(test)]
mod tests {
    use alloc::{string::String, vec};

    use super::*;

    #[test]
    fn message_builder_constructs_structured_message() {
        let message = Message::builder("main")
            .text("Hello ")
            .var("name")
            .text("!")
            .build();

        assert_eq!(
            message,
            Message {
                id: String::from("main"),
                parts: vec![
                    Part::Text(String::from("Hello ")),
                    Part::Var(String::from("name")),
                    Part::Text(String::from("!")),
                ],
                message_source: None,
                origin: None,
                upstream_origin: None,
            }
        );
    }

    #[test]
    fn message_builder_attaches_upstream_origin() {
        let message = Message::builder("main")
            .upstream_origin(DetachedSourceSpan {
                name: String::from("src/app.rs"),
                kind: SourceKind::Rust,
                byte_start: Some(10),
                byte_end: Some(20),
                line: Some(3),
                column: Some(7),
            })
            .build();

        assert_eq!(
            message.upstream_origin,
            Some(DetachedSourceSpan {
                name: String::from("src/app.rs"),
                kind: SourceKind::Rust,
                byte_start: Some(10),
                byte_end: Some(20),
                line: Some(3),
                column: Some(7),
            })
        );
    }

    #[test]
    fn select_expr_builder_constructs_select() {
        let select = SelectExpr::builder(SelectorExpr::var("kind"))
            .arm("formal", vec![Part::text("Good evening")])
            .default(vec![Part::text("Hi")])
            .build();

        assert_eq!(
            select,
            SelectExpr {
                selector: SelectorExpr::Var(String::from("kind")),
                arms: vec![SelectArm {
                    key: String::from("formal"),
                    parts: vec![Part::Text(String::from("Good evening"))],
                    origin: None,
                }],
                default: Some(vec![Part::Text(String::from("Hi"))]),
            }
        );
    }
}
