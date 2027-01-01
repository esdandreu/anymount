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
use syn::{
    Attribute, Item, ItemUse, Meta, Token, UseTree, Visibility,
    punctuated::Punctuated,
};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(pub NO_CFG_ABUSE, Deny, "conditional compilation attributes are restricted");
rustc_lint_defs::declare_lint_pass!(NoCfgAbuse => [NO_CFG_ABUSE]);

const DRIVERS_ROOT: &str = "crates/anymount/src/drivers.rs";
const MOCKS_ROOT: &str = "crates/anymount/src/test_utils/mocks/mod.rs";
const BROWSER_HANDLE_MOCK: &str = "fake_browser_directory_handle";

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
        scan_dir(root, &root.join("crates"), &mut issues);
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

fn scan_dir(root: &Path, dir: &Path, issues: &mut Vec<String>) {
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
            scan_dir(root, &path, issues);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            match fs::read_to_string(&path).map_err(|error| error.to_string()).and_then(|source| check_source(relative, &source).map_err(|error| error.to_string())) {
                Ok(count) if count > 0 => issues.push(format!("{}: {count} disallowed conditional compilation attribute(s)", relative.display())),
                Ok(_) => {}
                Err(error) => issues.push(format!("could not inspect {}: {error}", relative.display())),
            }
        }
    }
}

fn check_source(path: &Path, source: &str) -> syn::Result<usize> {
    let mut syntax = syn::parse_file(source)?;
    let path = path.to_string_lossy().replace('\\', "/");
    let selects_platform: Option<fn(&Meta) -> bool> = match path.as_str() {
        "crates/anymount/src/lib.rs"
        | "crates/anymount/src/test_utils/mod.rs"
        | MOCKS_ROOT => Some(is_wasm),
        "crates/anymount/src/storages/local.rs"
        | "crates/anymount/src/storages/onedrive/oauth_runtime.rs" => {
            Some(|meta| is_wasm(meta) || is_not_wasm(meta))
        }
        "crates/anymount/src/config_repositories/config_dir/config_file/open_config_file.rs" => {
            Some(is_unix_or_windows)
        }
        _ => None,
    };
    if let Some(selects_platform) = selects_platform {
        let in_mocks = path == MOCKS_ROOT;
        for item in &mut syntax.items {
            let attrs = match item {
                Item::Mod(module)
                    if module.content.is_none()
                        && (!in_mocks
                            || module.ident == BROWSER_HANDLE_MOCK) =>
                {
                    &mut module.attrs
                }
                Item::Use(import)
                    if !in_mocks || is_browser_handle_export(import) =>
                {
                    &mut import.attrs
                }
                _ => continue,
            };
            attrs.retain(|attr| {
                !attr.path().is_ident("cfg")
                    || !attr.parse_args::<Meta>().as_ref().is_ok_and(selects_platform)
            });
        }
    }

    let mut checker = Checker { path: &path, count: 0 };
    checker.visit_file(&syntax);
    Ok(checker.count)
}

fn is_browser_handle_export(import: &ItemUse) -> bool {
    import.leading_colon.is_none()
        && matches!(import.vis, Visibility::Public(_))
        && matches!(&import.tree, UseTree::Path(path)
            if path.ident == BROWSER_HANDLE_MOCK
                && matches!(path.tree.as_ref(), UseTree::Name(name)
                    if name.ident == "FakeBrowserDirectoryHandle"))
}

struct Checker<'a> {
    path: &'a str,
    count: usize,
}

impl<'ast> Visit<'ast> for Checker<'_> {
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
        if !allowed_attribute(self.path, &attr.meta) {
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
            "crates/anymount/src/lib.rs"
            | "crates/anymount/src/config_repositories.rs" => {
                is_not_wasm(&predicate)
            }
            "crates/anymount/tests/browser_registry.rs" => is_wasm(&predicate),
            "crates/anymount/src/storages/onedrive.rs"
            | "crates/anymount/src/storages/onedrive/one_drive_folder_picker.rs"
            | "crates/anymount/src/storages/onedrive/one_drive_storage.rs"
            | "crates/anymount/src/storages/onedrive/one_drive_connector.rs"
            | "crates/anymount/src/storages/onedrive/one_drive_connector/device_authorization.rs"
            | "crates/anymount/src/storages/onedrive/one_drive_connector/redirect_authorization.rs" =>
            {
                let Meta::List(list) = &predicate else {
                    return false;
                };
                list.path.is_ident("all")
                    && Punctuated::<Meta, Token![,]>::parse_terminated
                        .parse2(list.tokens.clone())
                        .is_ok_and(|args| {
                            args.len() == 2
                                && matches!(&args[0], Meta::Path(p) if p.is_ident("test"))
                                && is_not_wasm(&args[1])
                        })
            }
            DRIVERS_ROOT => {
                has_value(&predicate, "target_os", "windows")
                    || has_value(&predicate, "feature", "fuse")
                    || is_wasm(&predicate)
            }
            "crates/anymount/src/drivers/adapters.rs" => {
                if is_wasm(&predicate) || is_not_wasm(&predicate) {
                    return true;
                }
                let Meta::List(list) = &predicate else {
                    return false;
                };
                list.path.is_ident("any")
                    && Punctuated::<Meta, Token![,]>::parse_terminated
                        .parse2(list.tokens.clone())
                        .is_ok_and(|args| {
                            args.len() == 2
                                && args.iter().any(|meta| {
                                    has_value(meta, "target_os", "windows")
                                })
                                && args.iter().any(|meta| {
                                    has_value(meta, "feature", "fuse")
                                })
                        })
            }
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

fn is_not_wasm(meta: &Meta) -> bool {
    matches!(meta, Meta::List(list) if list.path.is_ident("not") && syn::parse2::<Meta>(list.tokens.clone()).is_ok_and(|inner| is_wasm(&inner)))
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
fn local_storage_can_select_wasm_or_native_modules() {
    let source = r#"
        #[cfg(target_arch = "wasm32")] mod browser;
        #[cfg(not(target_arch = "wasm32"))] mod native;
        #[cfg(unix)] mod unix;
    "#;
    let path = Path::new("crates/anymount/src/storages/local.rs");
    assert_eq!(check_source(path, source).unwrap(), 1);
}

#[test]
fn shared_mocks_allow_wasm_gates_only_for_the_browser_directory_handle() {
    let path = Path::new(MOCKS_ROOT);
    let allowed = r#"
        #[cfg(target_arch = "wasm32")] mod fake_browser_directory_handle;
        #[cfg(target_arch = "wasm32")]
        pub use fake_browser_directory_handle::FakeBrowserDirectoryHandle;
    "#;
    assert_eq!(check_source(path, allowed).unwrap(), 0);

    for item in [
        "mod fake_redirect_connector;",
        "pub use fake_redirect_connector::FakeRedirectConnector;",
        "mod fake_browser_directory_handle {}",
        "pub use fake_browser_directory_handle::{FakeBrowserDirectoryHandle, Other};",
        "pub use other::FakeBrowserDirectoryHandle;",
    ] {
        let source = format!(r#"#[cfg(target_arch = "wasm32")] {item}"#);
        assert_eq!(check_source(path, &source).unwrap(), 1, "{item}");
    }
    for source in [
        r#"#[cfg(not(target_arch = "wasm32"))] mod fake_browser_directory_handle;"#,
        r#"mod nested { #[cfg(target_arch = "wasm32")] mod fake_browser_directory_handle; }"#,
    ] {
        assert_eq!(check_source(path, source).unwrap(), 1, "{source}");
    }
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
fn allows_platform_selection_in_oauth_runtime_and_native_provider_tests() {
    let runtime =
        Path::new("crates/anymount/src/storages/onedrive/oauth_runtime.rs");
    let providers = [
        "crates/anymount/src/storages/onedrive.rs",
        "crates/anymount/src/storages/onedrive/one_drive_folder_picker.rs",
    ];
    let source = r#"
        #[cfg(target_arch = "wasm32")] mod browser;
        #[cfg(not(target_arch = "wasm32"))] mod native;
        #[cfg(all(test, not(target_arch = "wasm32")))] mod tests {}
    "#;
    assert_eq!(check_source(runtime, source).unwrap(), 1);
    for provider in providers {
        assert_eq!(check_source(Path::new(provider), source).unwrap(), 2);
    }
}

#[test]
fn shared_platform_selection_requires_top_level_modules_or_imports() {
    for (path, platform) in [
        ("crates/anymount/src/lib.rs", r#"target_arch = "wasm32""#),
        (
            "crates/anymount/src/test_utils/mod.rs",
            r#"target_arch = "wasm32""#,
        ),
        (
            "crates/anymount/src/storages/local.rs",
            r#"target_arch = "wasm32""#,
        ),
        (
            "crates/anymount/src/storages/onedrive/oauth_runtime.rs",
            r#"target_arch = "wasm32""#,
        ),
        (
            "crates/anymount/src/config_repositories/config_dir/config_file/open_config_file.rs",
            "unix",
        ),
    ] {
        let source = format!(
            r#"
                #![cfg({platform})]
                #[cfg({platform})] mod platform;
                #[cfg({platform})] use platform::FileSystem;
                #[cfg({platform})] pub use platform::Config;
                #[cfg({platform})] fn select() {{}}
                #[cfg({platform})] mod inline {{}}
                mod nested {{ #[cfg({platform})] use super::FileSystem; }}
                fn read() {{ #[cfg({platform})] {{}} }}
            "#
        );
        assert_eq!(check_source(Path::new(path), &source).unwrap(), 5, "{path}");
    }
}

#[test]
fn driver_root_allows_platform_modules_but_not_conditional_imports() {
    let path = Path::new(DRIVERS_ROOT);
    assert_eq!(
        check_source(
            path,
            r#"
                #[cfg(target_arch = "wasm32")] pub mod browser;
                #[cfg(target_os = "windows")] mod windows;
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
        3
    );
    let adapters = Path::new("crates/anymount/src/drivers/adapters.rs");
    assert_eq!(
        check_source(
            adapters,
            r#"
                #[cfg(any(target_os = "windows", feature = "fuse"))] mod blocking_storage;
                #[cfg(not(target_arch = "wasm32"))] mod local;
                #[cfg(target_arch = "wasm32")] mod js_storage;
                #[cfg(target_arch = "wasm32")] pub use js_storage::JsStorage;
            "#,
        )
        .unwrap(),
        0
    );
    assert_eq!(
        check_source(
            adapters,
            r#"
                #[cfg(any(target_os = "windows", feature = "other"))] mod wrong_union;
                #[cfg(target_arch = "arm")] mod wrong_target;
            "#,
        )
        .unwrap(),
        2
    );
    assert_eq!(check_source(Path::new("other.rs"), "#[cfg(feature = \"fuse\")] mod fuse;").unwrap(), 1);
    assert_eq!(check_source(Path::new("crates/anymount/src/drivers.rs"), "#[cfg(target_arch = \"wasm32\")] mod browser; #[cfg(all(unix, feature = \"fuse\"))] mod fuse; #[cfg(target_arch = \"arm\")] mod other;").unwrap(), 2);
    assert_eq!(check_source(Path::new("crates/anymount/src/storages.rs"), "#[cfg(not(target_arch = \"wasm32\"))] mod local; #[cfg(not(target_arch = \"arm\"))] mod other;").unwrap(), 2);
    assert_eq!(check_source(Path::new("crates/anymount/src/config_repositories.rs"), "#[cfg(not(target_arch = \"wasm32\"))] mod config_dir; #[cfg(unix)] mod other;").unwrap(), 1);
    assert_eq!(check_source(Path::new("crates/anymount/tests/browser_registry.rs"), "#![cfg(target_arch = \"wasm32\")] #[cfg(unix)] fn other() {}").unwrap(), 1);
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
            Path::new("crates/anymount/src/config_repositories/config_dir/config_file/open_config_file.rs"),
            "#[cfg(unix)] mod unix; #[cfg(windows)] mod windows;",
        )
        .unwrap(),
        0
    );
    assert_eq!(
        check_source(
            Path::new("other.rs"),
            "#[cfg_attr(test, cfg(unix))] fn f() {} #[cfg(not(test))] fn g() {}"
        )
        .unwrap(),
        2
    );
}
