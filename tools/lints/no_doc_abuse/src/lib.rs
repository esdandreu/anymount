#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lexer;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;

use std::fs;
use std::path::Path;

use rustc_lexer::{FrontmatterAllowed, TokenKind};
use rustc_lint::{LateContext, LateLintPass, LintContext};
use syn::parse::Parser;
use syn::visit::Visit;
use syn::{
    Attribute, Expr, Item, Lit, Meta, Token, UseTree, Visibility,
    punctuated::Punctuated,
};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub NO_DOC_ABUSE,
    Deny,
    "file headers, file documentation, and #[doc(inline)] are restricted"
);
rustc_lint_defs::declare_lint_pass!(NoDocAbuse => [NO_DOC_ABUSE]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[NO_DOC_ABUSE]);
    lint_store.register_late_lint_pass(Box::new(|_| Box::new(NoDocAbuse)));
}

impl LateLintPass<'_> for NoDocAbuse {
    fn check_crate(&mut self, cx: &LateContext<'_>) {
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
        if let Err(error) = scan_dir(cx, root, &root.join("crates")) {
            emit_issue(cx, error);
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
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let path = entry.path();
        if entry.file_type().map_err(read_error)?.is_dir() {
            scan_dir(cx, root, &path)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let display = relative.display();
            let source = fs::read_to_string(&path).map_err(|error| {
                format!("could not read {display}: {error}")
            })?;
            let syntax = syn::parse_file(&source).map_err(|error| {
                format!("could not inspect {display}: {error}")
            })?;
            if has_prohibited_file_comments(relative, &source, &syntax) {
                emit_issue(
                    cx,
                    format!(
                        "{display}: remove new file headers, file docs or #[doc(inline)]"
                    ),
                );
            }
        }
    }
    Ok(())
}

fn emit_issue(cx: &LateContext<'_>, message: String) {
    cx.opt_span_lint(
        NO_DOC_ABUSE,
        Some(rustc_span::DUMMY_SP),
        rustc_errors::DiagDecorator(|diagnostic| {
            diagnostic.primary_message(message);
        }),
    );
}

fn has_prohibited_file_comments(
    path: &Path,
    source: &str,
    file: &syn::File,
) -> bool {
    if has_header(source) {
        return true;
    }
    let allowed_doc = grandfathered_doc(path, file);
    if file.attrs.iter().any(|attr| {
        !allowed_doc.is_some_and(|allowed| std::ptr::eq(attr, allowed))
            && prohibited(&attr.meta, true)
    }) {
        return true;
    }

    let mut checker = Checker {
        allowed_inline: grandfathered_inline(path, file),
        violation: false,
    };
    checker.visit_file(file);
    checker.violation
}

fn has_header(source: &str) -> bool {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let source =
        &source[rustc_lexer::strip_shebang(source).unwrap_or_default()..];
    for token in rustc_lexer::tokenize(source, FrontmatterAllowed::No) {
        match token.kind {
            TokenKind::Whitespace => {}
            TokenKind::LineComment { doc_style: None }
            | TokenKind::BlockComment {
                doc_style: None, ..
            } => return true,
            TokenKind::LineComment { .. } | TokenKind::BlockComment { .. } => {}
            _ => break,
        }
    }
    false
}

fn grandfathered_doc<'a>(
    path: &Path,
    file: &'a syn::File,
) -> Option<&'a Attribute> {
    let text = [
        ("crates/anymount-tui/src/lib.rs", " Provides the anymount terminal user interface."),
        ("crates/anymount-tui/src/tui.rs", " Configures and runs the terminal user interface."),
        ("crates/anymount/src/domain/started_authorization.rs", " Defines storage authorization flows and errors."),
        ("crates/anymount/src/domain/storage/path.rs", " Defines validated storage-relative paths."),
        ("crates/anymount/src/drivers/browser/browser_driver.rs", " Implements the browser workspace driver using user-authorized directory handles."),
        ("crates/anymount/src/storages/onedrive.rs", " Implements OneDrive storage and authorization."),
    ].into_iter().find_map(|(file, text)| (path == Path::new(file)).then_some(text))?;

    file.attrs.iter().find(|attr| {
        matches!(&attr.meta, Meta::NameValue(meta)
            if meta.path.is_ident("doc")
                && matches!(&meta.value, Expr::Lit(expr)
                    if matches!(&expr.lit, Lit::Str(value) if value.value() == text)))
    })
}

fn grandfathered_inline<'a>(
    path: &Path,
    file: &'a syn::File,
) -> Option<&'a Attribute> {
    if path != Path::new("crates/anymount/src/domain/storage.rs") {
        return None;
    }
    file.items.iter().find_map(|item| {
        let Item::Use(item) = item else { return None };
        let UseTree::Path(module) = &item.tree else { return None };
        let UseTree::Group(items) = module.tree.as_ref() else { return None };
        if !matches!(item.vis, Visibility::Public(_)) || item.leading_colon.is_some()
            || module.ident != "write_file_session" || items.items.len() != 2
            || !items.items.iter().zip(["WriteFileError", "WriteFileSession"])
                .all(|(item, name)| matches!(item, UseTree::Name(item) if item.ident == name))
        {
            return None;
        }
        item.attrs.iter().find(|attr| {
            matches!(&attr.meta, Meta::List(list) if list.path.is_ident("doc")
                && matches!(list.parse_args::<Meta>(), Ok(Meta::Path(path)) if path.is_ident("inline")))
        })
    })
}

struct Checker<'a> {
    allowed_inline: Option<&'a Attribute>,
    violation: bool,
}

impl<'ast> Visit<'ast> for Checker<'_> {
    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if !self.violation
            && !self
                .allowed_inline
                .is_some_and(|allowed| std::ptr::eq(attr, allowed))
        {
            self.violation = prohibited(&attr.meta, false);
        }
    }
}

fn prohibited(meta: &Meta, inner: bool) -> bool {
    if meta.path().is_ident("doc")
        && inner
        && matches!(meta, Meta::NameValue(_))
    {
        return true;
    }
    let Meta::List(list) = meta else { return false };
    if !list.path.is_ident("doc") && !list.path.is_ident("cfg_attr") {
        return false;
    }
    let Ok(items) = Punctuated::<Meta, Token![,]>::parse_terminated
        .parse2(list.tokens.clone())
    else {
        return false;
    };
    if list.path.is_ident("doc") {
        items.iter().any(
            |item| matches!(item, Meta::Path(path) if path.is_ident("inline")),
        )
    } else {
        items.iter().skip(1).any(|attr| prohibited(attr, inner))
    }
}

#[cfg(test)]
fn rejects(path: &str, source: &str) -> bool {
    has_prohibited_file_comments(
        Path::new(path),
        source,
        &syn::parse_file(source).unwrap(),
    )
}

#[test]
fn rejects_headers_and_conditional_module_docs() {
    for source in [
        "\n  // file header\nfn f() {}",
        "\u{feff}#!/usr/bin/env rust-script\n/* file header */\nfn f() {}",
        "#![no_std]\n//! module docs\nfn f() {}",
        "/*! module docs */ fn f() {}",
        "#![cfg_attr(any(), doc = \"module docs\")] fn f() {}",
    ] {
        assert!(rejects("new.rs", source), "{source}");
    }
}

#[test]
fn leaves_item_docs_and_comment_like_text_alone() {
    assert!(!rejects(
        "new.rs",
        "/// Item docs\nfn f() { /* rationale */ let _ = r#\"//! #[doc(inline)]\"#; }"
    ));
}

#[test]
fn accepts_only_the_existing_module_doc() {
    let path = "crates/anymount-tui/src/lib.rs";
    let existing = "//! Provides the anymount terminal user interface.\n";
    assert!(!rejects(path, existing));
    assert!(rejects("new.rs", existing));
    assert!(rejects(path, &existing.repeat(2)));
    assert!(rejects(path, "//! Altered module docs"));
}

#[test]
fn accepts_only_the_existing_inlined_reexport() {
    let path = "crates/anymount/src/domain/storage.rs";
    let existing = "#[doc(inline)] pub use write_file_session::{WriteFileError, WriteFileSession};";
    assert!(!rejects(path, existing));
    assert!(rejects("new.rs", existing));
    assert!(rejects(path, &existing.repeat(2)));
    assert!(rejects(path, "#[doc(inline)] pub use other::Type;"));
    assert!(rejects(
        path,
        "#[cfg_attr(any(), cfg_attr(all(), doc(inline)))] pub use other::Type;"
    ));
}
