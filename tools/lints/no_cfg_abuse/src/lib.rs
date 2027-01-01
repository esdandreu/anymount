#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

mod platform_gates;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use platform_gates::{PlatformGates, is_platform_cfg};

use rustc_lint::{LateContext, LateLintPass, LintContext};
use syn::parse::Parser;
use syn::visit::{self, Visit};
use syn::{
    Attribute, File, ItemMod, ItemUse, Meta, Token, punctuated::Punctuated,
};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(pub NO_CFG_ABUSE, Deny, "conditional compilation attributes are restricted");
rustc_lint_defs::declare_lint_pass!(NoCfgAbuse => [NO_CFG_ABUSE]);

const DRIVERS_ROOT: &str = "crates/anymount/src/drivers.rs";

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[NO_CFG_ABUSE]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(NoCfgAbuse)));
}

impl<'tcx> LateLintPass<'tcx> for NoCfgAbuse {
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
        let mut sources = BTreeMap::new();
        scan_dir(root, &root.join("crates"), &mut sources, &mut issues);
        match PlatformGates::analyze(root, &sources) {
            Ok(platforms) => {
                for (path, file) in &sources {
                    let count = count_disallowed(path, file, &platforms);
                    if count != 0 {
                        issues.push(format!(
                            "{}: {count} disallowed conditional compilation attribute(s)",
                            path.display()
                        ));
                    }
                }
            }
            Err(error) => issues.push(error),
        }
        for issue in issues {
            cx.opt_span_lint(
                NO_CFG_ABUSE,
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
    sources: &mut BTreeMap<PathBuf, File>,
    issues: &mut Vec<String>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            issues.push(format!("could not read {}: {error}", dir.display()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                issues.push(format!(
                    "could not read directory entry in {}: {error}",
                    dir.display()
                ));
                continue;
            }
        };
        let path = entry.path();
        if path.is_dir() {
            scan_dir(root, &path, sources, issues);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            match fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|source| {
                    syn::parse_file(&source).map_err(|error| error.to_string())
                }) {
                Ok(file) => {
                    sources.insert(relative.to_path_buf(), file);
                }
                Err(error) => issues.push(format!(
                    "could not inspect {}: {error}",
                    relative.display()
                )),
            }
        }
    }
}

fn count_disallowed(
    path: &Path,
    file: &File,
    platforms: &PlatformGates,
) -> usize {
    let path = path.to_string_lossy().replace('\\', "/");
    let mut checker = Checker {
        path: &path,
        platforms,
        count: 0,
    };
    checker.visit_file(file);
    checker.count
}

#[cfg(test)]
fn check_source(path: &Path, source: &str) -> syn::Result<usize> {
    Ok(count_disallowed(
        path,
        &syn::parse_file(source)?,
        &PlatformGates::default(),
    ))
}

struct Checker<'a> {
    path: &'a str,
    platforms: &'a PlatformGates,
    count: usize,
}

impl<'ast> Visit<'ast> for Checker<'_> {
    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        for attr in &item.attrs {
            if is_platform_cfg(attr) && self.platforms.decision(attr).is_none()
            {
                self.count += 1;
            } else {
                self.visit_attribute(attr);
            }
        }
        if let Some((_, items)) = &item.content {
            for item in items {
                self.visit_item(item);
            }
        }
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        if self.path != DRIVERS_ROOT {
            visit::visit_item_use(self, item);
            return;
        }

        for attr in &item.attrs {
            if attr.path().is_ident("cfg") {
                self.count += 1;
            } else {
                self.visit_attribute(attr);
            }
        }
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if !self
            .platforms
            .decision(attr)
            .unwrap_or_else(|| allowed_attribute(self.path, &attr.meta))
        {
            self.count += 1;
        }
        visit::visit_attribute(self, attr);
    }
}

fn allowed_attribute(path: &str, meta: &Meta) -> bool {
    let Meta::List(list) = meta else {
        return !meta.path().is_ident("cfg")
            && !meta.path().is_ident("cfg_attr");
    };
    if list.path.is_ident("cfg") {
        let Ok(predicate) = syn::parse2::<Meta>(list.tokens.clone()) else {
            return false;
        };
        if predicate.path().is_ident("test")
            && matches!(predicate, Meta::Path(_))
        {
            return true;
        }
        return match path {
            "crates/anymount/tests/browser_registry.rs" => is_wasm(&predicate),
            DRIVERS_ROOT => has_value(&predicate, "feature", "fuse"),
            "crates/anymount/src/test_utils/create_sparse_file.rs" => {
                matches!(&predicate, Meta::Path(p) if p.is_ident("windows"))
            }
            "crates/anymount/src/storages/local/file_permissions/preserve.rs" => {
                is_native_file_platform(&predicate)
            }
            "crates/anymount/src/storages/local/file_system_native.rs"
            | "crates/anymount/src/storages/local/write_session_native.rs"
            | "crates/anymount/src/config_repositories/config_dir.rs" => {
                is_unix_or_windows(&predicate)
            }
            _ => false,
        };
    }
    if list.path.is_ident("cfg_attr") {
        let Ok(args) = Punctuated::<Meta, Token![,]>::parse_terminated
            .parse2(list.tokens.clone())
        else {
            return false;
        };
        return matches!(args.first(), Some(Meta::Path(p)) if p.is_ident("test"))
            && args.len() > 1
            && args.iter().skip(1).all(|meta| {
                !meta.path().is_ident("cfg")
                    && !meta.path().is_ident("cfg_attr")
            });
    }
    true
}

fn has_value(meta: &Meta, key: &str, expected: &str) -> bool {
    matches!(meta, Meta::NameValue(value) if value.path.is_ident(key) && matches!(&value.value, syn::Expr::Lit(expr) if matches!(&expr.lit, syn::Lit::Str(s) if s.value() == expected)))
}

fn is_wasm(meta: &Meta) -> bool {
    has_value(meta, "target_arch", "wasm32")
}

fn is_native_file_platform(meta: &Meta) -> bool {
    match meta {
        Meta::Path(_) => is_unix_or_windows(meta),
        Meta::List(list)
            if list.path.is_ident("any") || list.path.is_ident("not") =>
        {
            Punctuated::<Meta, Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .is_ok_and(|args| {
                    !args.is_empty() && args.iter().all(is_native_file_platform)
                })
        }
        _ => has_value(meta, "target_os", "linux")
            || has_value(meta, "target_os", "macos"),
    }
}

fn is_unix_or_windows(meta: &Meta) -> bool {
    matches!(meta, Meta::Path(path) if path.is_ident("unix") || path.is_ident("windows"))
}

#[test]
fn native_write_permissions_allow_only_filesystem_platform_selection() {
    let source = r#"
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))] fn unsupported() {}
        #[cfg(not(windows))] fn unix_publish() {}
        #[cfg(any(windows, feature = "fuse"))] fn unrelated() {}
    "#;
    let path = Path::new(
        "crates/anymount/src/storages/local/file_permissions/preserve.rs",
    );
    assert_eq!(check_source(path, source).unwrap(), 1);
    assert_eq!(
        check_source(Path::new("crates/anymount/src/storages/local/file_system_native.rs"), source).unwrap(),
        3
    );
}

#[test]
fn rejects_cfg_even_in_inactive_code() {
    let source = "#[cfg(not(target_arch = \"wasm32\"))] mod native; #[cfg(unix)] fn f() {}";
    assert_eq!(
        check_source(Path::new("crates/anymount/src/read_dir.rs"), source).unwrap(),
        2
    );
}

#[test]
fn sparse_file_fixture_allows_only_windows_setup() {
    let path = Path::new("crates/anymount/src/test_utils/create_sparse_file.rs");
    assert_eq!(
        check_source(path, "fn f() { #[cfg(windows)] {} }").unwrap(),
        0
    );
    assert_eq!(
        check_source(path, "fn f() { #[cfg(unix)] {} }").unwrap(),
        1
    );
}

#[test]
fn driver_root_allows_fuse_selection_but_not_conditional_imports() {
    let path = Path::new(DRIVERS_ROOT);
    assert_eq!(
        check_source(
            path,
            r#"
                #[cfg(feature = "fuse")] mod fuse;
                use crate::Root;
                pub use crate::adapters;
            "#,
        )
        .unwrap(),
        0
    );
    for import in [
        r#"#[cfg(target_arch = "wasm32")] pub use adapters::JsStorage;"#,
        r#"#[cfg(target_os = "windows")] use windows::WindowsDriver;"#,
        r#"#[cfg(feature = "fuse")] use fuse::FuseDriver;"#,
        r#"#[cfg(test)] use crate::test_utils;"#,
        r#"#[cfg_attr(test, cfg(target_arch = "wasm32"))] use browser::JsStorage;"#,
    ] {
        assert_eq!(check_source(path, import).unwrap(), 1, "{import}");
    }
}

#[test]
fn accepts_only_explicit_exceptions() {
    assert_eq!(
        check_source(
            Path::new("crates/anymount/src/drivers/init_driver.rs"),
            "#[cfg(target_arch = \"wasm32\")] type Local = (); #[cfg(not(target_arch = \"wasm32\"))] type Shared = (); #[cfg(unix)] type Wrong = ();"
        )
        .unwrap(),
        3
    );
    assert_eq!(check_source(Path::new("crates/anymount/src/read_dir.rs"), "#[cfg(test)] mod tests {} #[cfg_attr(test, mockall::automock)] trait T {}").unwrap(), 0);
    assert_eq!(
        check_source(
            Path::new("crates/anymount/src/drivers.rs"),
            r#"
                #[cfg(target_os = "windows")] mod windows;
                #[cfg(feature = "fuse")] mod fuse;
                #[cfg(any(target_os = "windows", feature = "fuse"))] mod adapters;
                #[cfg(feature = "other")] mod other_feature;
                #[cfg(unix)] mod other;
            "#,
        )
        .unwrap(),
        4
    );
    assert_eq!(
        check_source(
            Path::new("other.rs"),
            "#[cfg(feature = \"fuse\")] mod fuse;"
        )
        .unwrap(),
        1
    );
    assert_eq!(
        check_source(
            Path::new("crates/anymount/src/storages/local/file_system_native.rs"),
            "fn f() { #[cfg(unix)] {} #[cfg(windows)] {} }"
        )
        .unwrap(),
        0
    );
    let platforms = r#"
        #[cfg(unix)] fn unix() {}
        #[cfg(windows)] fn windows() {}
        #[cfg(target_arch = "wasm32")] fn wasm() {}
    "#;
    assert_eq!(
        check_source(
            Path::new("crates/anymount/src/config_repositories/config_dir.rs"),
            platforms,
        )
        .unwrap(),
        1
    );
    for path in [
        "crates/anymount/src/config_repositories/config_dir/config_file.rs",
        "crates/anymount/src/config_repositories/config_dir/config_file/patch.rs",
    ] {
        assert_eq!(check_source(Path::new(path), platforms).unwrap(), 3);
    }
    assert_eq!(
        check_source(
            Path::new("other.rs"),
            "#[cfg_attr(test, cfg(unix))] fn f() {} #[cfg(not(test))] fn g() {}"
        )
        .unwrap(),
        2
    );
}
