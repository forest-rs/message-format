# Contributing

## Workflow

Start each independent change on a topic branch from the current base.
Group related commits into a pull request that can be reviewed on its own.
Each commit should explain what changed and why, and include the relevant
tests and documentation. Leave routine verification details to CI.

Work can stand on its own without a ticket, ADR or plan file. Keep local
investigations in `.local-dev/` and exclude it through `.git/info/exclude`.
Put durable information where people and agents will look for it.

- Write rustdoc for public contracts. Show how to use the API, recognize
  recoverable errors, retry and verify results. Prefer runnable examples.
- Explain internal invariants next to the code that depends on them.
- Keep existing references accurate when a change affects
  [architecture](docs/architecture-boundaries.md),
  [diagnostics](docs/error-model.md) or
  [runtime semantics](docs/runtime-vm-semantics.md).

Until the first release, update callers and examples alongside API changes.
Skip migration notes during this period.

## Implementation

- Keep core crates small and explicit. Discuss new production dependencies
  and uses of `unsafe` before introducing them.
- Cover behavior changes with deterministic tests.
- Keep benchmark dependencies in `wind_tunnel`. Compare elapsed time and
  allocations on equivalent workloads and report any tradeoffs in the PR.

## Validation

Run the workspace checks before submitting a PR.

```sh
typos
taplo fmt --check
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
cargo check -p message-format --no-default-features
cargo check -p message-format --no-default-features --features compile
```

For MF2 behavior changes, also run the conformance scoreboard with a
checkout of `message-format-wg` alongside this repository.

```sh
cargo run -p message-format-conformance --bin wg_scoreboard
```
