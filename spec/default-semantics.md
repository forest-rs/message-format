# Default semantics

The compiler requires a catch-all variant for a match. A missing catch-all
produces `CompileError::MissingDefaultArm`.

During formatting, the runtime reports a missing argument as
`FormatError::MissingArg` and an unknown function as
`FormatError::UnknownFunction`. A recoverable expression error can produce
fallback text and a successful return. A fatal execution error stops the
operation and may leave partial output.

Application string methods return the first diagnostic as an error and
discard partial output. A fatal error takes precedence. Methods ending in
`_best_effort` keep fallback text and discard recoverable diagnostics.
All string methods flatten markup.

Use `Formatter::format_to` with a diagnostics sink to distinguish
clean output from recovered output. The method's rustdoc includes a retry
example.
