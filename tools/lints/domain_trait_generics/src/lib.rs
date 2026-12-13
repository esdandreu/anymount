#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;

use rustc_hir::{GenericParamKind, Item, ItemKind, def_id::LOCAL_CRATE};
use rustc_lint::{LateContext, LateLintPass, LintContext};

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub DOMAIN_TRAIT_GENERICS,
    Deny,
    "public domain traits must not have type or const parameters"
);

rustc_lint_defs::declare_lint_pass!(DomainTraitGenerics => [DOMAIN_TRAIT_GENERICS]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[DOMAIN_TRAIT_GENERICS]);
    lint_store
        .register_late_lint_pass(Box::new(|_| Box::new(DomainTraitGenerics)));
}

impl<'tcx> LateLintPass<'tcx> for DomainTraitGenerics {
    fn check_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
        let generics = match item.kind {
            ItemKind::Trait { generics, .. }
            | ItemKind::TraitAlias(_, _, generics, _) => generics,
            _ => return,
        };
        let def_id = item.owner_id.to_def_id();
        if cx.tcx.crate_name(LOCAL_CRATE).as_str() != "anymount"
            || !cx.tcx.visibility(def_id).is_public()
            || !cx
                .tcx
                .def_path(def_id)
                .data
                .first()
                .and_then(|part| part.data.get_opt_name())
                .is_some_and(|name| name.as_str() == "domain")
        {
            return;
        }
        for param in generics.params {
            if matches!(
                param.kind,
                GenericParamKind::Type { .. } | GenericParamKind::Const { .. }
            ) {
                cx.opt_span_lint(
                    DOMAIN_TRAIT_GENERICS,
                    Some(param.span),
                    rustc_errors::DiagDecorator(|diagnostic| {
                        diagnostic.primary_message("public domain traits must not have type or const parameters");
                    }),
                );
            }
        }
    }
}

#[test]
fn ui() {
    dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), "ui")
        .rustc_flags(["--crate-name=anymount", "--edition=2024"])
        .run();
}
