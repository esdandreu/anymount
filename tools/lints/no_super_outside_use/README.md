# no_super_outside_use

Requires paths beginning with `super::` to be imported through a `use`
statement. The same library provides `no_domain_outside_use`, which requires
`use crate::domain::...` instead of inline `crate::domain::...` paths.
