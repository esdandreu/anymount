#![feature(rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_trait_selection;

use rustc_hir::{
    Item, ItemKind, TraitRef,
    def_id::{DefId, LOCAL_CRATE},
    intravisit::{self, Visitor},
};
use rustc_lint::{LateContext, LateLintPass, LintContext};
use rustc_span::sym;
use rustc_trait_selection::traits::supertrait_def_ids;

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub DOMAIN_TRAIT_THREAD_BOUNDS,
    Deny,
    "domain trait contracts must not require Send or Sync",
    report_in_external_macro
);

rustc_lint_defs::declare_lint_pass!(DomainTraitThreadBounds => [DOMAIN_TRAIT_THREAD_BOUNDS]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    lint_store: &mut rustc_lint::LintStore,
) {
    lint_store.register_lints(&[DOMAIN_TRAIT_THREAD_BOUNDS]);
    lint_store.register_late_lint_pass(Box::new(|_| {
        Box::new(DomainTraitThreadBounds)
    }));
}

impl<'tcx> LateLintPass<'tcx> for DomainTraitThreadBounds {
    fn check_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
        check_trait(cx, item);
    }
}

fn check_trait<'tcx>(cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
    let (generics, bounds, items) = match item.kind {
        ItemKind::Trait {
            generics,
            bounds,
            items,
            ..
        } => (generics, bounds, items),
        ItemKind::TraitAlias(_, _, generics, bounds) => {
            (generics, bounds, &[][..])
        }
        _ => return,
    };
    if cx.tcx.crate_name(LOCAL_CRATE).as_str() != "anymount" {
        return;
    }
    let def_id = item.owner_id.to_def_id();
    let path = cx.tcx.def_path(def_id);
    if !path
        .data
        .first()
        .and_then(|part| part.data.get_opt_name())
        .is_some_and(|name| name.as_str() == "domain")
    {
        return;
    }

    // Grandfather only the direct supertraits and signature references on main.
    let (module, trait_name) = match path.data.as_slice() {
        [_, module, item] => {
            (module.data.get_opt_name(), item.data.get_opt_name())
        }
        _ => (None, None),
    };
    let location = (
        module.as_ref().map(|name| name.as_str()),
        trait_name.as_ref().map(|name| name.as_str()),
    );
    let legacy_bounds = matches!(
        location,
        (Some("config"), Some("StorageConfig"))
            | (Some("dir_entry"), Some("DirEntry"))
            | (Some("driver"), Some("DriverConfig"))
            | (Some("storage"), Some("StorageConnector"))
    );
    let mut check = ThreadBounds {
        cx,
        legacy_reference: None,
    };
    for bound in bounds {
        if legacy_bounds
            && bound
                .trait_ref()
                .and_then(TraitRef::trait_def_id)
                .is_some_and(|id| {
                    matches!(
                        cx.tcx.get_diagnostic_name(id),
                        Some(sym::Send | sym::Sync)
                    )
                })
        {
            continue;
        }
        check.visit_param_bound(bound);
    }
    check.visit_generics(generics);
    for &id in items {
        let item = cx.tcx.hir_trait_item(id);
        check.legacy_reference = match (location, item.ident.name.as_str()) {
            ((Some("config"), Some("StorageConfig")), "create_connector")
            | ((Some("driver"), Some("Driver")), "mount") => {
                Some(["domain", "storage", "StorageConnector"])
            }
            (
                (Some("started_authorization"), Some("StartedAuthorization")),
                "wait",
            ) => Some(["domain", "config", "StorageConfig"]),
            _ => None,
        };
        check.visit_trait_item(item);
    }
}

struct ThreadBounds<'a, 'tcx> {
    cx: &'a LateContext<'tcx>,
    legacy_reference: Option<[&'static str; 3]>,
}

impl ThreadBounds<'_, '_> {
    fn is_legacy_reference(&self, id: DefId) -> bool {
        let Some(expected) = self.legacy_reference.filter(|_| id.is_local())
        else {
            return false;
        };
        let path = self.cx.tcx.def_path(id);
        path.data.len() == expected.len()
            && path.data.iter().zip(expected).all(|(part, expected)| {
                part.data
                    .get_opt_name()
                    .is_some_and(|name| name.as_str() == expected)
            })
    }
}

impl<'tcx> Visitor<'tcx> for ThreadBounds<'_, 'tcx> {
    fn visit_trait_ref(&mut self, reference: &'tcx TraitRef<'tcx>) {
        let cx = self.cx;
        if let Some(id) = reference.trait_def_id()
            && !self.is_legacy_reference(id)
            && supertrait_def_ids(cx.tcx, id).any(|id| {
                matches!(
                    cx.tcx.get_diagnostic_name(id),
                    Some(sym::Send | sym::Sync)
                )
            })
        {
            cx.opt_span_lint(
                DOMAIN_TRAIT_THREAD_BOUNDS,
                Some(reference.path.span.source_callsite()),
                rustc_errors::DiagDecorator(|diagnostic| {
                    diagnostic.primary_message(
                        "`Send` and `Sync` bounds belong outside domain traits",
                    );
                }),
            );
        }
        intravisit::walk_trait_ref(self, reference);
    }
}

#[test]
fn ui() {
    dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), "ui")
        .rustc_flags(["--crate-name=anymount", "--edition=2024"])
        .run();
}
