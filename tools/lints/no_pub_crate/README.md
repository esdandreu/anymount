# no_pub_crate

Forbids `pub(crate)` and `pub(in crate...)` visibility. Keep items private or
make them public through the module structure that needs access.

## Why is this bad?

Crate-root visibility restrictions tie access to a module path. Private modules
can limit access without imposing that restriction on individual items.

## Example

```rust
pub(crate) fn hidden() {}

mod drivers {
    pub(in crate::drivers) mod adapter {}
}
```

This triggers `no_pub_crate`.

```rust
fn private() {}
```
