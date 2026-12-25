#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use std::fs;
use std::path::Path;

use rustc_lint::{LateContext, LateLintPass, LintContext};
use syn::parse::Parser;
use syn::visit::{self, Visit};
use syn::{Attribute, Meta, Token, punctuated::Punctuated};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(pub NO_TESTS_IN_DRIVER_MODULE, Deny, "driver module files must not contain tests");
rustc_lint_defs::declare_lint!(pub UNIT_TESTS_INLINE, Deny, "unit tests must be in the same file as their implementation");
rustc_lint_defs::declare_lint_pass!(UnitTests => [NO_TESTS_IN_DRIVER_MODULE, UNIT_TESTS_INLINE]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[NO_TESTS_IN_DRIVER_MODULE, UNIT_TESTS_INLINE]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(UnitTests)));
}

impl<'tcx> LateLintPass<'tcx> for UnitTests {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        if cx.tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE).as_str()
            != "anymount"
        {
            return;
        }
        let Some(root) =
            Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)
        else {
            return;
        };
        for source in ["crates", "tools"] {
            if let Err(issue) = scan_dir(cx, root, &root.join(source)) {
                emit_issue(cx, UNIT_TESTS_INLINE, issue);
            }
        }
    }
}

fn scan_dir(
    cx: &LateContext<'_>,
    root: &Path,
    dir: &Path,
) -> Result<(), String> {
    let read_error =
        |error| format!("could not read {}: {error}", dir.display());
    let in_drivers = dir.strip_prefix(root).is_ok_and(|relative| {
        relative == Path::new("crates/anymount/src/drivers")
    });
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let file_type = entry.file_type().map_err(read_error)?;
        let path = entry.path();
        if file_type.is_dir() {
            if entry.file_name() != "target" {
                scan_dir(cx, root, &path)?;
            }
        } else if file_type.is_file()
            && path.extension().is_some_and(|ext| ext == "rs")
        {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            inspect_file(
                cx,
                relative,
                &path,
                in_drivers && path.with_extension("").is_dir(),
            )?;
        }
    }
    Ok(())
}

fn inspect_file(
    cx: &LateContext<'_>,
    relative: &Path,
    path: &Path,
    driver_module: bool,
) -> Result<(), String> {
    let display = relative.display();
    if is_test_file(relative) {
        emit_issue(
            cx,
            UNIT_TESTS_INLINE,
            format!(
                "{display}: standalone test files are forbidden; move unit tests into the implementation file"
            ),
        );
        return Ok(());
    }
    let source = fs::read_to_string(path)
        .map_err(|error| format!("could not read {display}: {error}"))?;
    let tests = check_source(&source)
        .map_err(|error| format!("could not inspect {display}: {error}"))?;
    if tests.external {
        emit_issue(
            cx,
            UNIT_TESTS_INLINE,
            format!(
                "{display}: declare test modules inline in the implementation file"
            ),
        );
    }
    if driver_module && tests.contains_tests {
        emit_issue(
            cx,
            NO_TESTS_IN_DRIVER_MODULE,
            format!("{display}: driver module files must not contain tests"),
        );
    }
    Ok(())
}

fn emit_issue(
    cx: &LateContext<'_>,
    lint: &'static rustc_lint_defs::Lint,
    issue: String,
) {
    cx.opt_span_lint(
        lint,
        Some(rustc_span::DUMMY_SP),
        rustc_errors::DiagDecorator(|diagnostic| {
            diagnostic.primary_message(issue);
        }),
    );
}

fn is_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            matches!(name, "test.rs" | "tests.rs")
                || name.ends_with("_test.rs")
                || name.ends_with("_tests.rs")
        })
}

fn check_source(source: &str) -> syn::Result<TestChecker> {
    let syntax = syn::parse_file(source)?;
    let mut checker = TestChecker::default();
    checker.visit_file(&syntax);
    Ok(checker)
}

#[derive(Default)]
struct TestChecker {
    contains_tests: bool,
    external: bool,
    in_test_module: bool,
}

impl<'ast> Visit<'ast> for TestChecker {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let named_test_module = item.ident == "test" || item.ident == "tests";
        self.contains_tests |= named_test_module;
        let was_in_test_module = self.in_test_module;
        self.in_test_module |=
            named_test_module || item.attrs.iter().any(is_test_cfg);
        if item.content.is_none()
            && self.in_test_module
            && (was_in_test_module || item.ident != "test_utils")
        {
            self.external = true;
        }
        visit::visit_item_mod(self, item);
        self.in_test_module = was_in_test_module;
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if attr.path().segments.last().is_some_and(|segment| {
            segment.ident == "test" || segment.ident == "wasm_bindgen_test"
        }) || is_test_cfg(attr)
        {
            self.contains_tests = true;
        }
        visit::visit_attribute(self, attr);
    }
}

fn is_test_cfg(attr: &Attribute) -> bool {
    attr.path().is_ident("cfg")
        && attr
            .parse_args::<Meta>()
            .is_ok_and(|meta| has_test_predicate(&meta))
}

fn has_test_predicate(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if !list.path.is_ident("not") => {
            Punctuated::<Meta, Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .is_ok_and(|items| items.iter().any(has_test_predicate))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{check_source, is_test_file};
    use std::path::Path;

    #[test]
    fn forbids_standalone_test_filenames() {
        for name in ["test.rs", "tests.rs", "read_test.rs", "read_tests.rs"] {
            assert!(
                is_test_file(&Path::new("src/nested").join(name)),
                "{name}"
            );
        }
        for name in ["test_utils.rs", "contest.rs", "read_tests.toml"] {
            assert!(!is_test_file(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn detects_tests_in_driver_module_files() {
        for source in [
            "#[cfg(test)] mod checks {}",
            "mod tests;",
            "#[test] fn example() {}",
            "#[wasm_bindgen_test] fn example() {}",
            "#[cfg(all(test, unix))] fn example() {}",
            "#[tokio::test] async fn example() {}",
        ] {
            assert!(check_source(source).unwrap().contains_tests, "{source}");
        }
        for source in [
            "mod implementation; pub use implementation::Driver;",
            "#[cfg(unix)] mod native;",
            "fn testing() {}",
        ] {
            assert!(!check_source(source).unwrap().contains_tests, "{source}");
        }
    }

    #[test]
    fn rejects_external_test_modules_even_with_custom_paths_or_names() {
        for source in [
            "mod test;",
            "mod tests;",
            r#"#[cfg(all(test, unix))] #[path = "cases.rs"] mod cases;"#,
            "#[cfg(test)] mod checks { mod nested; }",
        ] {
            assert!(check_source(source).unwrap().external, "{source}");
        }
        for source in [
            "fn run() {} #[cfg(test)] mod tests { #[test] fn example() {} }",
            "#[cfg(test)] mod test_utils;",
            "#[cfg(not(test))] mod production;",
        ] {
            assert!(!check_source(source).unwrap().external, "{source}");
        }
    }
}

