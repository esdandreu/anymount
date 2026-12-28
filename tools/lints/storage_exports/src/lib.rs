#![feature(never_type, rustc_private)]
#![warn(unused_extern_crates)]

extern crate rustc_errors;
extern crate rustc_hir;
extern crate rustc_infer;
extern crate rustc_lint;
extern crate rustc_lint_defs;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_trait_selection;

use rustc_hir::{
    Item, ItemKind,
    def::{CtorOf, DefKind, Res},
    def_id::{CRATE_DEF_ID, DefId, LOCAL_CRATE, LocalDefId},
};
use rustc_infer::infer::TyCtxtInferExt;
use rustc_lint::{LateContext, LateLintPass, LintContext};
use rustc_middle::ty::{ParamEnv, TyCtxt, TypingEnv};
use rustc_span::FileName;
use rustc_trait_selection::traits::{ObligationCause, ObligationCtxt};
use std::collections::BTreeSet;

dylint_linting::dylint_library!();

rustc_lint_defs::declare_lint!(
    pub STORAGE_EXPORTS,
    Deny,
    "the storages module may only export types implementing domain::Storage",
    report_in_external_macro
);
rustc_lint_defs::declare_lint!(
    pub STORAGE_DOMAIN_STRUCTS,
    Deny,
    "provider files may only define structs implementing a storage domain trait"
);
rustc_lint_defs::declare_lint_pass!(StorageExports => [STORAGE_EXPORTS, STORAGE_DOMAIN_STRUCTS]);

#[unsafe(no_mangle)]
pub fn register_lints(
    _sess: &rustc_session::Session,
    store: &mut rustc_lint::LintStore,
) {
    store.register_lints(&[STORAGE_EXPORTS, STORAGE_DOMAIN_STRUCTS]);
    store.register_late_lint_pass(Box::new(|_| Box::new(StorageExports)));
}

impl<'tcx> LateLintPass<'tcx> for StorageExports {
    fn check_crate(&mut self, cx: &LateContext<'tcx>) {
        let tcx = cx.tcx;
        if tcx.crate_name(LOCAL_CRATE).as_str() != "anymount" {
            return;
        }
        let Some(storages) =
            named_def(tcx, CRATE_DEF_ID, "storages", DefKind::Mod)
                .and_then(DefId::as_local)
        else {
            return;
        };
        let storage = named_def(tcx, CRATE_DEF_ID, "domain", DefKind::Mod)
            .and_then(DefId::as_local)
            .and_then(|domain| {
                named_def(tcx, domain, "Storage", DefKind::Trait)
            });

        let mut rejected = BTreeSet::new();
        for child in tcx.module_children_local(storages) {
            if !child.vis.is_public()
                || storage.is_some_and(|storage| {
                    implements_trait(tcx, storages, child.res, storage)
                })
            {
                continue;
            }
            let name = child.ident.name;
            let span = child
                .reexport_chain
                .first()
                .and_then(|import| import.id())
                .map_or(child.ident.span, |id| tcx.def_span(id));
            rejected.insert((span, name));
        }
        for (span, name) in rejected {
            cx.opt_span_lint(
                STORAGE_EXPORTS,
                Some(span),
                rustc_errors::DiagDecorator(|diagnostic| {
                    diagnostic.primary_message(format!(
                        "`storages` cannot export `{name}`: only types implementing `domain::Storage` may be exported"
                    ));
                }),
            );
        }
    }

    fn check_item(&mut self, cx: &LateContext<'tcx>, item: &'tcx Item<'tcx>) {
        let ident = match item.kind {
            ItemKind::Struct(ident, ..)
            | ItemKind::Enum(ident, ..)
            | ItemKind::Union(ident, ..)
            | ItemKind::TyAlias(ident, ..) => ident,
            _ => return,
        };
        let tcx = cx.tcx;
        if tcx.crate_name(LOCAL_CRATE).as_str() != "anymount"
            || item.span.from_expansion()
        {
            return;
        }
        let FileName::Real(path) =
            tcx.sess.source_map().span_to_filename(item.span)
        else {
            return;
        };
        let Some(path) = path.local_path() else {
            return;
        };
        if !path.extension().is_some_and(|ext| ext == "rs")
            || !path.parent().is_some_and(|parent| {
                parent.ends_with("crates/anymount/src/storages")
            })
        {
            return;
        }

        if matches!(item.kind, ItemKind::Struct(..)) {
            let Some(domain) =
                named_def(tcx, CRATE_DEF_ID, "domain", DefKind::Mod)
                    .and_then(DefId::as_local)
            else {
                return;
            };
            let definition = item.owner_id.def_id;
            let resolved = Res::Def(DefKind::Struct, definition.to_def_id());
            let accepted =
                ["Storage", "StorageConnector", "DirEntry", "StorageConfig"]
                    .into_iter()
                    .filter_map(|name| {
                        named_def(tcx, domain, name, DefKind::Trait)
                    })
                    .any(|trait_id| {
                        implements_trait(tcx, definition, resolved, trait_id)
                    });
            if accepted {
                return;
            }
        }

        cx.opt_span_lint(
            STORAGE_DOMAIN_STRUCTS,
            Some(ident.span),
            rustc_errors::DiagDecorator(|diagnostic| {
                diagnostic.primary_message(format!(
                    "`{}` must be a struct implementing `Storage`, `StorageConnector`, `DirEntry`, or `StorageConfig` in a provider file",
                    ident.name,
                ));
                diagnostic.help("move helper types into a provider submodule");
            }),
        );
    }
}

fn named_def(
    tcx: TyCtxt<'_>,
    module: LocalDefId,
    name: &str,
    kind: DefKind,
) -> Option<DefId> {
    tcx.module_children_local(module)
        .iter()
        .find_map(|child| match child.res {
            Res::Def(found, id)
                if found == kind && child.ident.name.as_str() == name =>
            {
                Some(id)
            }
            _ => None,
        })
}

fn implements_trait(
    tcx: TyCtxt<'_>,
    scope: LocalDefId,
    item: Res<!>,
    trait_id: DefId,
) -> bool {
    let (definition, alias) = match item {
        Res::Def(DefKind::Struct | DefKind::Enum | DefKind::Union, id) => {
            (id, false)
        }
        Res::Def(DefKind::Ctor(CtorOf::Struct, _), id) => {
            (tcx.parent(id), false)
        }
        Res::Def(DefKind::TyAlias, id) => (id, true),
        _ => return false,
    };
    let env = TypingEnv::non_body_analysis(tcx, definition);
    // Rust does not enforce type alias bounds at use sites.
    let param_env = if alias {
        ParamEnv::empty()
    } else {
        env.param_env
    };
    let infcx = tcx.infer_ctxt().build(env.typing_mode());
    let obligations = ObligationCtxt::new(&infcx);
    let ty = tcx
        .type_of(definition)
        .instantiate_identity()
        .skip_norm_wip();
    obligations.register_bound(
        ObligationCause::dummy(),
        param_env,
        ty,
        trait_id,
    );
    !obligations
        .evaluate_obligations_error_on_ambiguity()
        .has_errors()
        && obligations
            .resolve_regions(scope, param_env, [ty])
            .is_empty()
}

#[test]
fn ui() {
    dylint_testing::ui::Test::src_base(env!("CARGO_PKG_NAME"), "ui")
        .rustc_flags(["--crate-name=anymount", "--edition=2024"])
        .run();
}
