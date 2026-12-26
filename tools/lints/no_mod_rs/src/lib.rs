#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use rustc_lint::{LateContext, LateLintPass, LintContext};
use std::fs;
use std::path::{Path, PathBuf};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub NO_MOD_RS,
    Deny,
    "Enforces `mod.rs` placement and export-only test utility indexes"
);

rustc_lint_defs::declare_lint_pass!(NoModRs => [NO_MOD_RS]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[NO_MOD_RS]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(NoModRs)));
}

impl<'tcx> LateLintPass<'tcx> for NoModRs {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        if cx.tcx.crate_name(rustc_hir::def_id::LOCAL_CRATE).as_str()
            != "anymount"
        {
            return;
        }

        let lint_crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let Some(workspace_root) = lint_crate_dir.ancestors().nth(3) else {
            return;
        };
        let mut files = Vec::new();

        for source_dir in ["crates", "tools"] {
            if let Err(error) =
                find_mod_rs_files(&workspace_root.join(source_dir), &mut files)
            {
                emit_issue(
                    cx,
                    format!("could not inspect `{source_dir}`: {error}"),
                );
                return;
            }
        }

        files.sort();
        for file in files {
            let relative_path =
                file.strip_prefix(workspace_root).unwrap_or(&file);
            let display_path = relative_path.display();
            let issue = if let Some(module) = flat_module_name(&file) {
                format!(
                    "module `{module}` must use `{module}/mod.rs`, not `{display_path}`"
                )
            } else if has_ancestor(relative_path, "test_utils") {
                match fs::read_to_string(&file)
                    .and_then(|source| has_only_exports(&source))
                {
                    Ok(true) => continue,
                    Ok(false) => format!(
                        "`{display_path}` may only contain `mod name;` declarations and non-private `use` re-exports; move other items to separate files"
                    ),
                    Err(error) => {
                        format!("could not inspect `{display_path}`: {error}")
                    }
                }
            } else if has_ancestor(relative_path, "mocks") {
                continue;
            } else {
                format!("Rust source file `{display_path}` is named `mod.rs`")
            };
            emit_issue(cx, issue);
        }
    }
}

fn find_mod_rs_files(
    directory: &Path,
    files: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            find_mod_rs_files(&path, files)?;
        } else if file_type.is_file()
            && (path.file_name().is_some_and(|name| name == "mod.rs")
                || flat_module_name(&path).is_some())
        {
            files.push(path);
        }
    }

    Ok(())
}

fn has_ancestor(path: &Path, directory: &str) -> bool {
    path.ancestors().skip(1).any(|ancestor| {
        ancestor.file_name().is_some_and(|name| name == directory)
    })
}

fn has_only_exports(source: &str) -> std::io::Result<bool> {
    let syntax = syn::parse_file(source).map_err(|error| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, error)
    })?;

    Ok(syntax.items.iter().all(|item| match item {
        syn::Item::Mod(module) => module.content.is_none(),
        syn::Item::Use(reexport) => {
            !matches!(reexport.vis, syn::Visibility::Inherited)
        }
        _ => false,
    }))
}

fn flat_module_name(path: &Path) -> Option<&'static str> {
    match path.file_name()?.to_str()? {
        "test_utils.rs" => Some("test_utils"),
        "mocks.rs" => Some("mocks"),
        _ => None,
    }
}

fn emit_issue(cx: &LateContext<'_>, issue: String) {
    cx.opt_span_lint(
        NO_MOD_RS,
        Some(rustc_span::DUMMY_SP),
        rustc_errors::DiagDecorator(|diagnostic| {
            diagnostic.primary_message(issue);
        }),
    );
}

#[test]
fn accepts_module_declarations_and_reexports() {
    let source = r#"
        mod helpers;
        #[cfg(test)]
        pub mod mocks;

        pub use helpers::{fake, Fixture};
    "#;
    assert!(has_only_exports(source).unwrap());
}

#[test]
fn rejects_items_other_than_module_declarations_and_reexports() {
    for source in [
        "fn helper() {}",
        "pub fn helper() {}",
        "#[cfg(unix)] fn helper() {}",
        "impl Fixture {}",
        "struct Fixture;",
        "const VALUE: usize = 0;",
        "mod inline { pub use super::Fixture; }",
        "use helpers::Fixture;",
        "include!(\"helpers.rs\");",
    ] {
        assert!(!has_only_exports(source).unwrap(), "{source}");
    }
}
