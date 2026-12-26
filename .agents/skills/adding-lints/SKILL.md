---
name: adding-lints
description: Add or change custom Rust Dylint lints in Anymount.
---

# Adding lints

1. Extend an existing lint when the rule belongs there. For a new lint crate,
   follow a neighboring crate under `tools/lints/` and register it in
   `[workspace.metadata.dylint]` in the root `Cargo.toml`.
2. Use the existing `mise run lint` discovery. Do not edit
   `.mise/tasks/lint.toml`, add a per-lint Mise task, or add a per-lint build
   or test command to a shared task unless explicitly requested.
3. For focused verification, use `mise exec -- cargo test` with the lint
   crate's manifest and pinned nightly. To run just that lint, use
   `mise exec -- cargo dylint --lib <lint-name> --fail-on-no-libraries -p anymount`,
   replacing `<lint-name>` with the lint crate name.
