## Forest Engineering Tenets

These tenets govern all forest-rs projects. They are non-negotiable.

1. **We Build to Endure.** Systems that are difficult to outgrow, difficult to entangle, easy to reason about, easy to measure. Optimize for structural strength, not short-term applause.
2. **Modularity Is Power.** Every subsystem: narrow responsibility, minimal dependency surface, replaceable internals, stable API. Monoliths are a last resort.
3. **Incrementalism Everywhere.** Full rebuilds are failure modes. Deltas over rewrites. Patches over full uploads. Caches over recomputation. Budgeted work over spikes.
4. **Introspection Is Non-Optional.** If we cannot measure it, we cannot improve it. Every system exposes: time (CPU + GPU), memory (live + fragmentation), work units, bandwidth. Diagnostics are architecture.
5. **Explicit Over Implicit.** No hidden state. No invisible scheduling. No accidental lifetime behavior. No magical performance characteristics. Predictability is a feature.
6. **Long-Term > Short-Term.** Clean structure over clever shortcuts. Extensibility over demo velocity. Architectural leverage over temporary wins.
7. **Replaceability Is a Constraint.** Major subsystems tolerate different backends, techniques, allocators, platforms. If something cannot be replaced, it must be small and contained.
8. **Calm Interfaces.** Internal complexity may be aggressive. Public APIs must be calm: boring, obvious, stable, intentional.
9. **No Sacred Subsystems.** Refactor without attachment. Remove complexity when possible. Evolve forward.

## North Star

- Keep core crates small, predictable, and long-lived.
- Prefer simple, explicit designs over clever ones.
- Avoid dependency creep; keep compile times and surface area under control.
- Optimize for long-term architecture over short-term compatibility; it’s OK to break callers to get the right core shape.

## Branches, commits and pull requests

- Start each independent change on a topic branch from the current base. Group related commits into a reviewable PR. Keep unrelated work on separate branches.
- Each commit should stand alone. Include the implementation, its tests and any relevant rustdoc. Explain what changed and why. Leave routine verification details to CI.
- Do not create tickets, ADRs, plan files or work logs unless specifically requested. Existing historical records can stay as they are.
- Keep local investigations and benchmark results under `.local-dev/`. Ensure `.local-dev/` appears in `.git/info/exclude` and verify with `git check-ignore -v .local-dev/`. Leave the shared `.gitignore` alone.
- When useful, delegate independent work to lower-cost agents. Give each a narrow scope and review the combined result.

## Public contracts and ergonomics

- Write rustdoc for people and agents using the library without access to implementation details. Cover public types, functions, and relevant fields and variants. Link the canonical entry points.
- Document defaults, units, ownership, reuse, fallback, partial output and error recovery wherever they affect callers. Prefer runnable examples that inspect typed results over prose describing success.
- Keep implementation invariants and their rationale next to the code. Update existing reference docs if a change would make them incorrect.
- The project has no published builds yet. Improve the API directly and update callers and examples in the same change. Skip migration notes until a release establishes a compatibility baseline.
- Check consumer-facing changes with `$coral`. From public documentation and types alone, try the normal workflow and a failure or partial result. Verify that a caller can identify the problem, recover and confirm the result.

## Core constraints

- Use `#![no_std]` whenever practical. Use `alloc` and `hashbrown` for collections and keep `std` behind the explicit `std` feature.
- Ask before adding a production dependency or introducing `unsafe`. Never rely on undefined behavior.
- Keep deterministic unit tests next to the code. Add regression coverage when behavior changes.
- Keep standalone examples, benchmarks and their dependencies in separate top-level workspace crates. Use `wind_tunnel` for performance work.
- Simplify without regressing performance or allocation behavior. Compare representative workloads before and after, verify equivalent results, and measure allocations separately from elapsed time. Report regressions and uncertainty.

## Working styles

When a task clearly matches a role, invoke the corresponding skill. Treat a leading persona name such as `Alder:` as an explicit invocation.

- `$alder` owns architecture, boundaries and invariants, including ownership decisions that arise during integration.
- `$cedar` covers API ergonomics, naming, rustdoc and examples.
- `$coral` checks discovery, diagnostics, recovery and verification from a consumer's perspective.
- `$marten` reproduces bugs and adds regression tests.
- `$stoat` establishes benchmarks and measures performance and memory.
- `$wren` helps with clear explanations.
- `$badger` checks CI, feature combinations and workspace hygiene.
- `$otter` handles adapters and integration.
- `$lynx` reviews correctness and safety. Resolve must-fix findings before polishing.
- `$shepherd` identifies decisions requiring human input.

## Validation

Run the workspace checks before submitting a PR. For MF2 behavior changes, also run the WG scoreboard against a local `message-format-wg` checkout. State which checks ran and any remaining limitations in the handoff.

```sh
typos
taplo fmt --check
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
cargo check -p message-format --no-default-features
cargo check -p message-format --no-default-features --features compile
cargo run -p message-format-conformance --bin wg_scoreboard
```
