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
    ext::IdentExt,
    visit::{self, Visit},
};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub NO_STORAGE_DRIVER_IMPORTS,
    Deny,
    "storages and drivers must not depend on each other"
);
rustc_lint_defs::declare_lint_pass!(NoStorageDriverImports => [NO_STORAGE_DRIVER_IMPORTS]);

const SOURCE_DIR: &str = "crates/anymount/src";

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
        for (layer, dependency) in
            [("storages", "drivers"), ("drivers", "storages")]
        {
            let path = root.join(SOURCE_DIR).join(layer);
            for path in [&path, &path.with_extension("rs")] {
                if let Err(error) =
                    scan_path(root, path, layer, dependency, &mut issues)
                {
                    issues.push(format!(
                        "could not scan {}: {error}",
                        path.display()
                    ));
                }
            }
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

fn scan_path(
    root: &Path,
    path: &Path,
    layer: &str,
    dependency: &str,
    issues: &mut Vec<String>,
) -> std::io::Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            scan_path(root, &entry?.path(), layer, dependency, issues)?;
        }
    } else if path.extension().is_some_and(|extension| extension == "rs") {
        let relative = path.strip_prefix(root).unwrap_or(path).display();
        let source = fs::read_to_string(path)?;
        match count_references(&source, dependency) {
            Ok(0) => {}
            Ok(count) => issues.push(format!(
                "{relative}: {count} reference(s) to `{dependency}`; {layer} must not depend on {dependency}"
            )),
            Err(error) => issues.push(format!("could not inspect {relative}: {error}")),
        }
    }
    Ok(())
}

fn count_references(source: &str, dependency: &str) -> syn::Result<usize> {
    let syntax = syn::parse_file(source)?;
    let mut checker = LayerReferences {
        dependency,
        count: 0,
    };
    checker.visit_file(&syntax);
    Ok(checker.count)
}

struct LayerReferences<'a> {
    dependency: &'a str,
    count: usize,
}

impl<'ast> Visit<'ast> for LayerReferences<'_> {
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.count +=
            usize::from(imports_layer(&item.tree, self.dependency, None));
        visit::visit_item_use(self, item);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let mut segments = path.segments.iter();
        let target = match segments.next() {
            Some(root) if root.ident == "crate" => segments.next(),
            Some(root) if root.ident == "super" => {
                segments.find(|segment| segment.ident != "super")
            }
            _ => None,
        };
        if target
            .is_some_and(|segment| segment.ident.unraw() == self.dependency)
        {
            self.count += 1;
        }
        visit::visit_path(self, path);
    }
}

fn imports_layer(tree: &UseTree, layer: &str, root: Option<&Ident>) -> bool {
    match tree {
        UseTree::Group(group) => group
            .items
            .iter()
            .any(|tree| imports_layer(tree, layer, root)),
        UseTree::Path(path) if root.is_none() => {
            (path.ident == "crate" || path.ident == "super")
                && imports_layer(&path.tree, layer, Some(&path.ident))
        }
        UseTree::Path(path)
            if path.ident == "super"
                && root.is_some_and(|root| root == "super") =>
        {
            imports_layer(&path.tree, layer, root)
        }
        UseTree::Path(path) => path.ident.unraw() == layer,
        UseTree::Name(name) => root.is_some() && name.ident.unraw() == layer,
        UseTree::Rename(rename) => {
            root.is_some() && rename.ident.unraw() == layer
        }
        UseTree::Glob(_) => root.is_some_and(|root| root == "crate"),
    }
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
        "use super::super::{drivers::Adapter, Storage};",
    ] {
        assert_eq!(count_references(source, "drivers").unwrap(), 1, "{source}");
        let source = source.replace("drivers", "storages");
        assert_eq!(
            count_references(&source, "storages").unwrap(),
            1,
            "{source}"
        );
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
            type Storage = super::super::r#storages::LocalStorage;
        }
    "#;
    assert_eq!(count_references(source, "drivers").unwrap(), 3);
    assert_eq!(count_references(source, "storages").unwrap(), 1);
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
        use super::*;
        fn open() { crate::storages::drivers::init(); }
    "#;
    assert_eq!(count_references(source, "drivers").unwrap(), 0);
    let source = source
        .replace("storages", "other")
        .replace("drivers", "storages");
    assert_eq!(count_references(&source, "storages").unwrap(), 0);
}
