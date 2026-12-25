#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use std::{fs, path::Path};

use rustc_lint::{LateContext, LateLintPass, LintContext};
use syn::{
    Ident, ItemUse, UseTree,
    visit::{self, Visit},
};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub NO_STORAGE_DRIVER_IMPORTS,
    Deny,
    "storage implementations must not depend on drivers"
);
rustc_lint_defs::declare_lint_pass!(NoStorageDriverImports => [NO_STORAGE_DRIVER_IMPORTS]);

const STORAGES_DIR: &str = "crates/anymount/src/storages";

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    store: &mut rustc_lint::LintStore,
) {
    store.register_lints(&[NO_STORAGE_DRIVER_IMPORTS]);
    store.register_late_lint_pass(Box::new(|_| {
        Box::new(NoStorageDriverImports)
    }));
}

impl<'tcx> LateLintPass<'tcx> for NoStorageDriverImports {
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
        let mut issues = Vec::new();
        if let Err(error) =
            scan_dir(root, &root.join(STORAGES_DIR), &mut issues)
        {
            issues.push(format!("could not scan {STORAGES_DIR}: {error}"));
        }
        for issue in issues {
            cx.opt_span_lint(
                NO_STORAGE_DRIVER_IMPORTS,
                Some(rustc_span::DUMMY_SP),
                rustc_errors::DiagDecorator(|diagnostic| {
                    diagnostic.primary_message(issue);
                }),
            );
        }
    }
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    issues: &mut Vec<String>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            scan_dir(root, &path, issues)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let count = fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|source| {
                    count_references(&source).map_err(|error| error.to_string())
                });
            match count {
                Ok(0) => {}
                Ok(count) => issues.push(format!(
                    "{}: {count} reference(s) to `crate::drivers`; storages must not depend on drivers",
                    relative.display()
                )),
                Err(error) => issues.push(format!(
                    "could not inspect {}: {error}",
                    relative.display()
                )),
            }
        }
    }
    Ok(())
}

fn count_references(source: &str) -> syn::Result<usize> {
    let syntax = syn::parse_file(source)?;
    let mut checker = DriverReferences { count: 0 };
    checker.visit_file(&syntax);
    Ok(checker.count)
}

struct DriverReferences {
    count: usize,
}

impl<'ast> Visit<'ast> for DriverReferences {
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.count += usize::from(imports_drivers(&item.tree, false));
        visit::visit_item_use(self, item);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut segments = path.segments.iter();
        if segments
            .next()
            .is_some_and(|segment| segment.ident == "crate")
            && segments
                .next()
                .is_some_and(|segment| is_drivers(&segment.ident))
        {
            self.count += 1;
        }
        visit::visit_path(self, path);
    }
}

fn imports_drivers(tree: &UseTree, at_crate: bool) -> bool {
    match tree {
        UseTree::Group(group) => group
            .items
            .iter()
            .any(|tree| imports_drivers(tree, at_crate)),
        UseTree::Path(path) if !at_crate => {
            path.ident == "crate" && imports_drivers(&path.tree, true)
        }
        UseTree::Path(path) => is_drivers(&path.ident),
        UseTree::Name(name) => at_crate && is_drivers(&name.ident),
        UseTree::Rename(rename) => at_crate && is_drivers(&rename.ident),
        UseTree::Glob(_) => at_crate,
    }
}

fn is_drivers(ident: &Ident) -> bool {
    ident == "drivers" || ident == "r#drivers"
}

#[test]
fn rejects_driver_imports_in_all_use_tree_forms() {
    for source in [
        "use crate::drivers;",
        "use crate::drivers::Adapter;",
        "use crate::{domain::Storage, drivers};",
        "use {other::Thing, {crate::{domain::Storage, {drivers::native::Port}}}};",
        "use crate::drivers as platform;",
        "use crate::{drivers as platform};",
        "pub use crate::drivers::{self as platform, native::Port};",
        "use crate::drivers::*;",
        "use crate::{domain::Storage, drivers::{*}};",
        "use crate::*;",
        "use crate::r#drivers::Adapter;",
    ] {
        assert_eq!(count_references(source).unwrap(), 1, "{source}");
    }
}

#[test]
fn rejects_imports_and_qualified_paths_in_inactive_code() {
    let source = r#"
        #![cfg(any())]
        #[cfg(any())]
        mod inactive {
            fn open() {
                use crate::{drivers::Adapter};
                crate::r#drivers::init();
            }
            type Port = crate::drivers::Port;
        }
    "#;
    assert_eq!(count_references(source).unwrap(), 3);
}

#[test]
fn permits_other_paths_comments_and_strings() {
    let source = r#"
        // use crate::drivers::Adapter;
        /* crate::drivers::init(); */
        const EXAMPLE: &str = "use crate::drivers::Adapter;";
        use ::drivers::Adapter;
        use other_crate::{drivers::*, Adapter};
        use crate::{domain::drivers, storages::*, drivers_config::Settings};
        use self::drivers::Adapter as Local;
        use crate::domain as drivers;
        fn open() { crate::storages::drivers::init(); }
    "#;
    assert_eq!(count_references(source).unwrap(), 0);
}
