#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use std::{collections::BTreeSet, fs, path::Path};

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
rustc_lint_defs::declare_lint!(
    pub NO_DRIVER_STORAGE_NAMES,
    Deny,
    "drivers and adapters must not name concrete storages"
);
rustc_lint_defs::declare_lint_pass!(
    NoStorageDriverImports => [NO_STORAGE_DRIVER_IMPORTS, NO_DRIVER_STORAGE_NAMES]
);

const SOURCE_DIR: &str = "crates/anymount/src";

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    store: &mut rustc_lint::LintStore,
) {
    store.register_lints(&[NO_STORAGE_DRIVER_IMPORTS, NO_DRIVER_STORAGE_NAMES]);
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
        let source = root.join(SOURCE_DIR);
        let names = match fs::read_to_string(source.join("storages.rs"))
            .and_then(|exports| {
                storage_names(&exports).map_err(std::io::Error::other)
            }) {
            Ok(names) => Some(names),
            Err(error) => {
                issues.push((
                    NO_DRIVER_STORAGE_NAMES,
                    format!(
                        "could not discover concrete storage names: {error}"
                    ),
                ));
                None
            }
        };
        for (layer, dependency, names) in [
            ("storages", "drivers", None),
            ("drivers", "storages", names.as_ref()),
        ] {
            let path = source.join(layer);
            for path in [&path, &path.with_extension("rs")] {
                if let Err(error) =
                    scan_path(root, path, layer, dependency, names, &mut issues)
                {
                    issues.push((
                        NO_STORAGE_DRIVER_IMPORTS,
                        format!("could not scan {}: {error}", path.display()),
                    ));
                }
            }
        }
        issues.sort_unstable_by(|(_, a), (_, b)| a.cmp(b));
        for (lint, issue) in issues {
            cx.opt_span_lint(
                lint,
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
    names: Option<&BTreeSet<String>>,
    issues: &mut Vec<(&'static rustc_lint_defs::Lint, String)>,
) -> std::io::Result<()> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            scan_path(root, &entry?.path(), layer, dependency, names, issues)?;
        }
        return Ok(());
    }

    let is_rust = path.extension().is_some_and(|ext| ext == "rs");
    let is_driver_doc =
        names.is_some() && path.extension().is_some_and(|ext| ext == "md");
    if !is_rust && !is_driver_doc {
        return Ok(());
    }

    let relative = path.strip_prefix(root).unwrap_or(path).display();
    let source = fs::read_to_string(path)?;
    if is_rust {
        match count_references(&source, dependency) {
            Ok(0) => {}
            Ok(count) => issues.push((NO_STORAGE_DRIVER_IMPORTS, format!(
                "{relative}: {count} reference(s) to `{dependency}`; {layer} must not depend on {dependency}"
            ))),
            Err(error) => issues.push((NO_STORAGE_DRIVER_IMPORTS, format!("could not inspect {relative}: {error}"))),
        }
    }
    if let Some(names) = names {
        let mut normalized = String::new();
        for (index, line) in source.lines().enumerate() {
            if let Some(name) = storage_mention(line, names, &mut normalized) {
                issues.push((NO_DRIVER_STORAGE_NAMES, format!(
                    "{relative}:{}: drivers and adapters must not name concrete storages (`{name}`)",
                    index + 1
                )));
            }
        }
    }
    Ok(())
}

fn storage_names(exports: &str) -> syn::Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for item in syn::parse_file(exports)?.items {
        if let syn::Item::Use(item) = item
            && matches!(item.vis, syn::Visibility::Public(_))
        {
            add_export_names(&item.tree, &mut names);
        }
    }
    Ok(names)
}

fn add_export_names(tree: &UseTree, names: &mut BTreeSet<String>) {
    match tree {
        UseTree::Path(path) => add_export_names(&path.tree, names),
        UseTree::Group(group) => {
            for tree in &group.items {
                add_export_names(tree, names);
            }
        }
        UseTree::Name(name) => add_name(&name.ident, names),
        UseTree::Rename(rename) => {
            add_name(&rename.ident, names);
            add_name(&rename.rename, names);
        }
        UseTree::Glob(_) => {}
    }
}

fn add_name(ident: &Ident, names: &mut BTreeSet<String>) {
    let name = ident.unraw().to_string();
    names.insert(normalized_name(&name).collect());
    // Unlike the quoted kind, bare "local" also describes ordinary paths.
    if let Some(provider) = name.strip_suffix("Storage")
        && !matches!(provider, "" | "Local")
    {
        names.insert(normalized_name(provider).collect());
    }
}

fn normalized_name(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars()
        .filter(|&ch| ch != '_')
        .map(|ch| ch.to_ascii_lowercase())
}

fn storage_mention<'a>(
    line: &'a str,
    names: &BTreeSet<String>,
    normalized: &mut String,
) -> Option<&'a str> {
    if names.contains("localstorage")
        && (line.contains("\"local\"") || line.contains("`local`"))
    {
        return Some("local");
    }
    line.split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .find(|word| {
            normalized.clear();
            normalized.extend(normalized_name(word));
            names.iter().any(|name| normalized.contains(name))
        })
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
fn detects_concrete_storage_names_in_driver_source_and_docs() {
    let names = storage_names(
        r#"
        #[cfg(not(target_arch = "wasm32"))]
        pub use local::LocalStorage;
        pub use onedrive::{OneDriveStorage, other::Archive as BackupStorage};
        use private::UnrelatedStorage;
        "#,
    )
    .expect("storage exports");
    let mut normalized = String::new();
    for (line, mention) in [
        ("use crate::LocalStorage as Source;", "LocalStorage"),
        ("let local_storage = connect();", "local_storage"),
        (r#"{"type":"local"}"#, "local"),
        ("Use the `local` kind.", "local"),
        (r#"const PROVIDER: &str = "onedrive";"#, "onedrive"),
        (
            "#[wasm_bindgen(js_name = createOneDriveFolderPicker)]",
            "createOneDriveFolderPicker",
        ),
        (
            "// Set one_drive_client_id before sign-in.",
            "one_drive_client_id",
        ),
        ("Use `BackupStorage` for this path.", "BackupStorage"),
        ("use other::Archive;", "Archive"),
    ] {
        assert_eq!(
            storage_mention(line, &names, &mut normalized),
            Some(mention),
            "{line}",
        );
    }
    for line in [
        "use crate::domain::{Storage, StorageConfig, ConnectorContext};",
        "let local = worker();",
        "Use a local path.",
        "let config = UnrelatedStorage;",
    ] {
        assert_eq!(
            storage_mention(line, &names, &mut normalized),
            None,
            "{line}"
        );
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
