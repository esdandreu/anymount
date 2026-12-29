#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use rustc_lint::{LateContext, LateLintPass, LintContext};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, Lit, Meta, Token};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub MODULE_NAMES,
    Deny,
    "module names and mock exports must follow project conventions"
);

rustc_lint_defs::declare_lint!(
    pub DOMAIN_ENTITY_PER_FILE,
    Deny,
    "each domain source file must define exactly one public trait or non-error struct"
);

rustc_lint_defs::declare_lint_pass!(ModuleNames => [MODULE_NAMES, DOMAIN_ENTITY_PER_FILE]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[MODULE_NAMES, DOMAIN_ENTITY_PER_FILE]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(ModuleNames)));
}

impl<'tcx> LateLintPass<'tcx> for ModuleNames {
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
        for source_dir in ["crates", "tools"] {
            match validate_modules(&workspace_root.join(source_dir)) {
                Ok(issues) => {
                    for (lint, messages) in [
                        (MODULE_NAMES, issues.names),
                        (DOMAIN_ENTITY_PER_FILE, issues.domain_entities),
                    ] {
                        for message in messages {
                            cx.opt_span_lint(
                                lint,
                                Some(rustc_span::DUMMY_SP),
                                rustc_errors::DiagDecorator(|diagnostic| {
                                    diagnostic.primary_message(message);
                                }),
                            );
                        }
                    }
                }
                Err(error) => {
                    cx.opt_span_lint(
                        MODULE_NAMES,
                        Some(rustc_span::DUMMY_SP),
                        rustc_errors::DiagDecorator(|diagnostic| {
                            diagnostic.primary_message(format!(
                                "could not inspect Rust modules in `{source_dir}`: {error}"
                            ));
                        }),
                    );
                }
            }
        }
    }
}

#[derive(Default)]
struct ModuleIssues {
    names: Vec<String>,
    domain_entities: Vec<String>,
}

fn validate_modules(source_dir: &Path) -> std::io::Result<ModuleIssues> {
    let mut files = Vec::new();
    find_rust_files(source_dir, &mut files)?;
    files.sort();

    let domain_dir = source_dir.join("anymount/src/domain");
    let mut issues = ModuleIssues::default();
    for file in files {
        let contents = fs::read_to_string(&file)?;
        let syntax = syn::parse_file(&contents).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, error)
        })?;
        let display_path = file.strip_prefix(source_dir).unwrap_or(&file);
        if file.starts_with(&domain_dir) {
            let count = syntax
                .items
                .iter()
                .filter(|item| match item {
                    syn::Item::Struct(item) => {
                        matches!(item.vis, syn::Visibility::Public(_))
                            && !derives_error(&item.attrs)
                    }
                    syn::Item::Trait(item) => {
                        matches!(item.vis, syn::Visibility::Public(_))
                    }
                    _ => false,
                })
                .count();
            if count != 1 {
                issues.domain_entities.push(format!(
                    "`{}` must define exactly one public trait or non-error struct; found {count}",
                    display_path.display()
                ));
            }
        }

        PlatformModulePaths {
            source: display_path,
            issues: &mut issues.names,
        }
        .visit_file(&syntax);

        let public_items = syntax
            .items
            .iter()
            .filter_map(public_item_name)
            .collect::<Vec<_>>();

        if is_mock_module_file(&file) {
            issues.names.extend(validate_mock_exports(&file, &syntax)?);
        }

        if public_items.is_empty() || is_special_module_file(&file) {
            continue;
        }

        let expected = expected_file_names(&file, &public_items);
        let actual_file_name = file.file_name().unwrap_or_default().to_string_lossy();
        let platform_base = platform_module_base(&actual_file_name);
        if !expected.iter().any(|name| {
            name == &actual_file_name
                || platform_base.is_some_and(|base| name.strip_suffix(".rs") == Some(base))
        }) {
            let exports = public_items.join("`, `");
            let expected = expected.join("` or `");
            issues.names.push(format!(
                "module `{}` exports `{exports}`; rename it to `{expected}`",
                display_path.display()
            ));
        }
    }

    Ok(issues)
}

fn derives_error(attrs: &[syn::Attribute]) -> bool {
    // shortcut: detect derives only; extend if domain errors use manual impls.
    attrs.iter().any(|attr| {
        attr.path().is_ident("derive")
            && attr
                .parse_args_with(
                    Punctuated::<syn::Path, Token![,]>::parse_terminated,
                )
                .is_ok_and(|paths| {
                    paths.iter().any(|path| {
                        path.segments
                            .last()
                            .is_some_and(|segment| segment.ident == "Error")
                    })
                })
    })
}

fn platform_module_base(path: &str) -> Option<&str> {
    [
        "_unix.rs",
        "_windows.rs",
        "_linux.rs",
        "_macos.rs",
        "_browser.rs",
        "_native.rs",
    ]
    .into_iter()
    .find_map(|suffix| path.strip_suffix(suffix))
}

struct PlatformModulePaths<'a> {
    source: &'a Path,
    issues: &'a mut Vec<String>,
}

impl<'ast> Visit<'ast> for PlatformModulePaths<'_> {
    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        for attr in &module.attrs {
            if let Some(target) = platform_path(&attr.meta) {
                self.issues.push(format!(
                    "{}: module `{}` uses `#[path]` for platform file `{target}`; declare the module by filename and import it directly",
                    self.source.display(),
                    module.ident,
                ));
            }
        }
        visit::visit_item_mod(self, module);
    }
}

fn platform_path(meta: &Meta) -> Option<String> {
    match meta {
        Meta::NameValue(path) if path.path.is_ident("path") => {
            let Expr::Lit(expr) = &path.value else {
                return None;
            };
            let Lit::Str(value) = &expr.lit else {
                return None;
            };
            let target = value.value();
            platform_module_base(&target)?;
            Some(target)
        }
        Meta::List(list) if list.path.is_ident("cfg_attr") => {
            Punctuated::<Meta, Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .ok()?
                .iter()
                .skip(1)
                .find_map(platform_path)
        }
        _ => None,
    }
}

fn expected_file_names(file: &Path, public_items: &[String]) -> Vec<String> {
    let parent_names = file
        .parent()
        .and_then(Path::file_name)
        .map(|name| to_snake_case(&name.to_string_lossy()))
        .map(|name| {
            let mut names = BTreeSet::from([name.clone()]);
            if let Some(singular) = singular_module_name(&name) {
                names.insert(singular);
            }
            names
        })
        .unwrap_or_default();
    let mut expected = BTreeSet::new();

    for item in public_items {
        let item_name = to_snake_case(item);
        expected.insert(format!("{item_name}.rs"));
        let item_parts = item_name.split('_').collect::<Vec<_>>();
        for prefix_end in 2..item_parts.len() {
            expected.insert(format!("{}.rs", item_parts[..prefix_end].concat()));
        }
        for parent_name in &parent_names {
            let prefix = format!("{parent_name}_");
            if let Some(name) = item_name.strip_prefix(&prefix) {
                expected.insert(format!("{name}.rs"));
            }
            let item_parts = item_name.split('_').collect::<Vec<_>>();
            for prefix_end in 1..item_parts.len() {
                let item_parent = item_parts[..prefix_end].concat();
                if &item_parent == parent_name {
                    let name = item_parts[prefix_end..].join("_");
                    expected.insert(format!("{name}.rs"));
                    expected.insert(format!("{parent_name}_{name}.rs"));
                }
            }
            let suffix = format!("_{parent_name}");
            if let Some(name) = item_name.strip_suffix(&suffix) {
                expected.insert(format!("{name}.rs"));
            }
        }
    }

    expected.into_iter().collect()
}

fn singular_module_name(name: &str) -> Option<String> {
    if let Some(stem) = name.strip_suffix("ies") {
        Some(format!("{stem}y"))
    } else {
        name.strip_suffix('s').map(str::to_owned)
    }
}

fn validate_mock_exports(
    file: &Path,
    syntax: &syn::File,
) -> std::io::Result<Vec<String>> {
    let mut issues = Vec::new();
    let mut modules = BTreeSet::new();
    let mut reexports = BTreeSet::new();

    for item in &syntax.items {
        match item {
            syn::Item::Mod(module) => {
                modules.insert(module.ident.to_string());
                if !matches!(&module.vis, syn::Visibility::Inherited) {
                    issues.push(format!(
                        "mock module `{}` must be private; re-export its public items with `pub use module::Item`",
                        module.ident
                    ));
                }
            }
            syn::Item::Use(item_use)
                if matches!(&item_use.vis, syn::Visibility::Public(_)) =>
            {
                collect_reexports(&item_use.tree, &mut Vec::new(), &mut reexports);
            }
            _ => {}
        }
    }

    let parent = file.parent().unwrap_or_else(|| Path::new("."));
    for module in modules {
        let child_file = parent.join(format!("{module}.rs"));
        if !child_file.is_file() {
            continue;
        }

        let contents = fs::read_to_string(&child_file)?;
        let child_syntax = syn::parse_file(&contents).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, error)
        })?;
        for item in &child_syntax.items {
            let Some(name) = public_item_name(item) else {
                continue;
            };
            if !reexports.contains(&(module.clone(), name.clone())) {
                issues.push(format!(
                    "mock module `{module}` exports public item `{name}` without `pub use {module}::{name}`"
                ));
            }
        }
    }

    Ok(issues)
}

fn collect_reexports(
    tree: &syn::UseTree,
    path: &mut Vec<String>,
    reexports: &mut BTreeSet<(String, String)>,
) {
    match tree {
        syn::UseTree::Path(tree_path) => {
            path.push(tree_path.ident.to_string());
            collect_reexports(&tree_path.tree, path, reexports);
            path.pop();
        }
        syn::UseTree::Name(tree_name) if path.len() == 1 => {
            reexports.insert((path[0].clone(), tree_name.ident.to_string()));
        }
        syn::UseTree::Rename(tree_rename) if path.len() == 1 => {
            reexports.insert((path[0].clone(), tree_rename.ident.to_string()));
        }
        syn::UseTree::Group(tree_group) => {
            for item in &tree_group.items {
                collect_reexports(item, path, reexports);
            }
        }
        _ => {}
    }
}

fn find_rust_files(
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
            find_rust_files(&path, files)?;
        } else if file_type.is_file()
            && path.extension().is_some_and(|extension| extension == "rs")
        {
            files.push(path);
        }
    }

    Ok(())
}

fn is_special_module_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        ["build.rs", "lib.rs", "main.rs", "mod.rs"]
            .iter()
            .any(|special_name| name == *special_name)
    }) || path.file_stem().is_some_and(|stem| {
        stem == "utils" || stem.to_string_lossy().ends_with("_utils")
    })
}

fn is_mock_module_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == "mod.rs")
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "mocks")
}

fn public_item_name(item: &syn::Item) -> Option<String> {
    let (visibility, name) = match item {
        syn::Item::Struct(item) => (&item.vis, &item.ident),
        syn::Item::Enum(item) => (&item.vis, &item.ident),
        syn::Item::Union(item) => (&item.vis, &item.ident),
        syn::Item::Type(item) => (&item.vis, &item.ident),
        syn::Item::Trait(item) => (&item.vis, &item.ident),
        syn::Item::TraitAlias(item) => (&item.vis, &item.ident),
        syn::Item::Fn(item) => (&item.vis, &item.sig.ident),
        syn::Item::Const(item) => (&item.vis, &item.ident),
        syn::Item::Static(item) => (&item.vis, &item.ident),
        _ => return None,
    };

    matches!(visibility, syn::Visibility::Public(_)).then(|| name.to_string())
}

fn to_snake_case(name: &str) -> String {
    let name = if name.contains("OAuth") {
        std::borrow::Cow::Owned(name.replace("OAuth", "Oauth"))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    let characters = name.chars().collect::<Vec<_>>();
    let mut snake_case = String::new();

    for (index, character) in characters.iter().copied().enumerate() {
        if character.is_uppercase() {
            let previous_is_lowercase = index > 0
                && (characters[index - 1].is_lowercase()
                    || characters[index - 1].is_ascii_digit());
            let acronym_ends = index > 0
                && characters[index - 1].is_uppercase()
                && characters
                    .get(index + 1)
                    .is_some_and(|next| next.is_lowercase());

            if previous_is_lowercase || acronym_ends {
                snake_case.push('_');
            }
            snake_case.extend(character.to_lowercase());
        } else {
            snake_case.push(character);
        }
    }

    snake_case
}

#[test]
fn requires_one_public_domain_entity_and_allows_colocated_errors() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let source_dir = temp_dir.path();
    let domain_dir: PathBuf =
        ["anymount", "src", "domain"].into_iter().collect();
    fs::create_dir_all(source_dir.join(&domain_dir).join("nested"))
        .expect("nested domain directory");

    for (file, source) in [
        ("domain.rs", "mod sample; pub use sample::Sample;"),
        ("outside.rs", "pub struct Outside; pub struct Other;"),
        (
            "domain/sample.rs",
            "pub struct Sample; struct Private; #[derive(Debug, thiserror::Error)] pub struct InvalidSample;",
        ),
        (
            "domain/feature.rs",
            "pub trait Feature {} #[derive(Debug, Error)] pub struct FeatureError;",
        ),
        (
            "domain/nested/failure.rs",
            "#[derive(Debug, thiserror::Error)] pub struct Failure;",
        ),
        (
            "domain/nested/missing.rs",
            "struct Private; pub(crate) struct Restricted; pub enum Other {} pub use crate::Sample;",
        ),
        (
            "domain/nested/pair.rs",
            "pub struct Pair; pub trait Extra {}",
        ),
    ] {
        fs::write(source_dir.join("anymount/src").join(file), source)
            .expect("write module");
    }

    let issues = validate_modules(source_dir).expect("validate modules");
    assert_eq!(
        issues.domain_entities,
        [
            format!(
                "`{}` must define exactly one public trait or non-error struct; found 0",
                domain_dir.join("nested").join("failure.rs").display()
            ),
            format!(
                "`{}` must define exactly one public trait or non-error struct; found 0",
                domain_dir.join("nested").join("missing.rs").display()
            ),
            format!(
                "`{}` must define exactly one public trait or non-error struct; found 2",
                domain_dir.join("nested").join("pair.rs").display()
            ),
        ]
    );
}

#[cfg(test)]
fn validate_module_names(source_dir: &Path) -> std::io::Result<Vec<String>> {
    Ok(validate_modules(source_dir)?.names)
}

#[test]
fn reports_module_name_that_does_not_match_public_item() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let module_dir = temp_dir.path().join("domain");
    fs::create_dir_all(&module_dir).expect("module directory");
    fs::write(module_dir.join("driver.rs"), "pub struct MockDriver;")
    .expect("write module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    let path = Path::new("domain").join("driver.rs");
    assert_eq!(
        issues,
        [format!(
            "module `{}` exports `MockDriver`; rename it to `mock_driver.rs`",
            path.display()
        )]
    );
}

#[test]
fn accepts_module_name_that_matches_public_type() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let module_dir = temp_dir.path().join("domain");
    fs::create_dir_all(&module_dir).expect("module directory");
    fs::write(
        module_dir.join("mock_storage_config.rs"),
        "pub struct MockStorageConfig;",
    )
    .expect("write module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn accepts_parent_module_as_prefix_or_singular_suffix() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let storage_dir = temp_dir.path().join("storage");
    let commands_dir = temp_dir.path().join("commands");
    let storages_dir = temp_dir.path().join("storages");
    fs::create_dir_all(&storage_dir).expect("storage directory");
    fs::create_dir_all(&commands_dir).expect("commands directory");
    fs::create_dir_all(&storages_dir).expect("storages directory");
    fs::write(storage_dir.join("path.rs"), "pub struct StoragePath;")
        .expect("write path module");
    fs::write(commands_dir.join("auth.rs"), "pub struct AuthCommand;")
        .expect("write auth module");
    fs::write(storages_dir.join("local.rs"), "pub struct LocalStorage;")
        .expect("write local storage module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn accepts_parent_module_prefix_with_compound_capitalization() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let onedrive_dir = temp_dir.path().join("storages/onedrive");
    fs::create_dir_all(&onedrive_dir).expect("OneDrive directory");
    fs::write(
        onedrive_dir.join("authorization.rs"),
        "pub struct OneDriveAuthorization;",
    )
    .expect("write authorization module");
    fs::write(
        onedrive_dir.join("onedrive_config.rs"),
        "pub struct OneDriveConfig;",
    )
    .expect("write config module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn accepts_compound_capitalization_in_filename_for_public_type() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let storages_dir = temp_dir.path().join("storages");
    fs::create_dir_all(&storages_dir).expect("storages directory");
    fs::write(
        storages_dir.join("onedrive.rs"),
        "pub struct OneDriveStorage;",
    )
    .expect("write OneDrive module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn accepts_full_type_name_when_parent_prefix_is_present() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let module_dir = temp_dir.path().join("storage");
    fs::create_dir_all(&module_dir).expect("module directory");
    fs::write(
        module_dir.join("storage_path.rs"),
        "pub struct StoragePath;",
    )
    .expect("write storage path module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn rejects_filename_when_parent_is_not_a_type_name_prefix() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let module_dir = temp_dir.path().join("storage");
    fs::create_dir_all(&module_dir).expect("module directory");
    fs::write(module_dir.join("path.rs"), "pub struct StorageCache;")
        .expect("write path module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    let path = Path::new("storage").join("path.rs");
    assert_eq!(issues.len(), 1);
    assert!(issues[0].contains(path.to_string_lossy().as_ref()));
}

#[test]
fn accepts_module_name_that_matches_public_function() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    fs::write(
        temp_dir.path().join("read_file.rs"),
        "pub fn read_file() {}",
    )
    .expect("write module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn rejects_platform_path_overrides_even_in_nested_or_inactive_modules() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    fs::write(
        temp_dir.path().join("selector.rs"),
        r#"
            #[cfg(target_arch = "wasm32")]
            #[path = "fs/file_system_browser.rs"]
            mod browser;

            mod nested {
                #[path = "write_session_native.rs"]
                mod write_session;
            }

            #[cfg_attr(unix, cfg_attr(test, path = "preserve_linux.rs"))]
            mod permissions;

            #[path = "fixture.rs"]
            mod helper;

            #[cfg(windows)]
            mod file_system_windows;
            #[cfg(windows)]
            use file_system_windows::FileSystem;
        "#,
    )
    .expect("write selector");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert_eq!(issues.len(), 3, "{issues:?}");
    for target in [
        "fs/file_system_browser.rs",
        "write_session_native.rs",
        "preserve_linux.rs",
    ] {
        assert!(issues.iter().any(|issue| issue.contains(target)));
    }
}

#[test]
fn platform_suffix_still_requires_a_matching_export() {
    for platform in ["unix", "windows", "linux", "macos", "browser", "native"] {
        let temp_dir = tempfile::tempdir().expect("temporary directory");
        let matching = format!("open_config_file_{platform}.rs");
        let unrelated = format!("unrelated_{platform}.rs");
        for name in [&matching, &unrelated] {
            fs::write(temp_dir.path().join(name), "pub fn open_config_file() {}")
                .expect("write module");
        }

        let issues = validate_module_names(temp_dir.path())
            .expect("validate module names");

        assert_eq!(issues.len(), 1, "{platform}: {issues:?}");
        assert!(issues[0].contains(&unrelated));
    }
}

#[test]
fn accepts_utils_module_names_for_public_items() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let windows_dir = temp_dir.path().join("drivers/windows");
    fs::create_dir_all(&windows_dir).expect("Windows driver directory");
    fs::write(
        windows_dir.join("placeholder_utils.rs"),
        "pub fn open_file_handle() {}",
    )
    .expect("write placeholder utils module");
    fs::write(temp_dir.path().join("utils.rs"), "pub struct Support;")
        .expect("write utils module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn requires_private_mock_modules_and_public_item_reexports() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let mocks_dir = temp_dir.path().join("test_utils/mocks");
    fs::create_dir_all(&mocks_dir).expect("mocks directory");
    fs::write(mocks_dir.join("mod.rs"), "pub mod sample;")
        .expect("write mocks module");
    fs::write(mocks_dir.join("sample.rs"), "pub struct Sample;")
        .expect("write sample module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.iter().any(|issue| issue.contains(
        "mock module `sample` must be private"
    )));
    assert!(issues.iter().any(|issue| issue.contains(
        "without `pub use sample::Sample`"
    )));
}

#[test]
fn accepts_private_mock_modules_with_explicit_reexports() {
    let temp_dir = tempfile::tempdir().expect("temporary directory");
    let mocks_dir = temp_dir.path().join("test_utils/mocks");
    fs::create_dir_all(&mocks_dir).expect("mocks directory");
    fs::write(
        mocks_dir.join("mod.rs"),
        "mod sample;\npub use sample::Sample;",
    )
    .expect("write mocks module");
    fs::write(mocks_dir.join("sample.rs"), "pub struct Sample;")
        .expect("write sample module");

    let issues = validate_module_names(temp_dir.path())
        .expect("validate module names");

    assert!(issues.is_empty());
}

#[test]
fn converts_acronyms_to_snake_case() {
    assert_eq!(to_snake_case("HTTPStorage"), "http_storage");
    assert_eq!(to_snake_case("MockStorageConfig"), "mock_storage_config");
    assert_eq!(to_snake_case("OAuthRuntime"), "oauth_runtime");
    assert_eq!(to_snake_case("FakeOAuthRuntime"), "fake_oauth_runtime");
}
