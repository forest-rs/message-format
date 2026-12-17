# Message Format Error Model

Compile with `message_format::compiler`, load bytes with
`message_format::Catalog` and format messages with `message_format::Formatter`.
Each step has its own error type so callers can distinguish a build problem,
an invalid catalog and a formatting failure.

`Formatter::format` returns the first diagnostic as an error. Use
`format_best_effort` for fallback text or `stream_to` with a diagnostics
sink to keep both. A fatal error takes precedence in all three cases.

Match the errors that require specific handling and preserve the remaining
diagnostics with a catch-all arm. `CompileError`, `CatalogError`, `FormatError`,
`MessageFunctionError` and `UnsupportedOperation` can gain new variants.
Host integrations should do the same for `Trap`, `HostCallError` and
`ImplementationFailure`. Enabling `conformance` adds test-specific failures.

## Compiler (`CompileError`)

`CompileError` is structured for diagnostics:
- Most syntax/lowering variants include `line`, `column`, and optional `expected`/`found`.
- `render_with_source` renders a snippet with caret positioning.
- Capacity/encoding limits are explicit (`TooManyStrings`, `FunctionIdOverflow`).

## Catalog Load (`CatalogError`)

`CatalogError` is for invalid or unsupported byte catalogs:
- Header/version/chunk failures (`BadMagic`, `UnsupportedVersion`, `MissingChunk`).
- Structural bytecode failures (`UnknownOpcode`, `BadJump`, `UnterminatedEntry`).
- UTF-8 and bounds failures (`InvalidUtf8`, `ChunkOutOfBounds`, `BadPc`).

## Runtime Format (`FormatError`)

`FormatError` separates message/input/host/runtime issues:
- Message/arg lookup (`UnknownMessageId`, `MissingArg`).
- A stale cached binding (`IncompatibleFormatter`). Resolve or prepare the
  message again when the winning catalog or its position changes.
- VM/runtime invariants (`StackUnderflow`, `BadPc`, `Trap`).
- Host integration (`UnknownFunction`, `Function`).
- Catalog decode issues wrapped as `Decode(CatalogError)`.

`From<CatalogError> for FormatError` is implemented so decode/verification failures can surface uniformly at format boundaries.

## Glossary

- Catalog: binary payload containing string tables, message table, and bytecode.
- Decode: parsing/verifying catalog bytes before or during execution.
- Trap: runtime condition that aborts current formatting operation.
- Host: function provider used by VM call instructions.
- Diagnostic context: `line`/`column`/`expected`/`found` metadata for compile errors.
