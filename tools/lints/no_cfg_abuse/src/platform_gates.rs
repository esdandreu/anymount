use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, File, Item, Meta, Token, UseTree};

// Model the supported platform families in both normal and test builds.
type Mask = u16;
const WASM: Mask = 1;
const WINDOWS: Mask = 2;
const LINUX: Mask = 4;
const MACOS: Mask = 8;
const UNIX: Mask = LINUX | MACOS | 16;
const NATIVE: Mask = WINDOWS | UNIX;
const PLATFORMS: Mask = WASM | NATIVE;
const TEST: Mask = PLATFORMS << 5;
const ALL: Mask = PLATFORMS | TEST;

fn both(mask: Mask) -> Mask {
    mask | (mask << 5)
}

fn arguments(list: &syn::MetaList) -> Option<Punctuated<Meta, Token![,]>> {
    Punctuated::<Meta, Token![,]>::parse_terminated
        .parse2(list.tokens.clone())
        .ok()
}

pub fn is_platform_cfg(attr: &Attribute) -> bool {
    fn contains_platform(meta: &Meta) -> bool {
        let path = meta.path();
        path.get_ident().is_some_and(|id| {
            matches!(id.to_string().as_str(), "unix" | "windows")
                || id.to_string().starts_with("target_")
        }) || matches!(meta, Meta::List(list) if arguments(list).is_some_and(|args| args.iter().any(contains_platform)))
    }
    attr.path().is_ident("cfg")
        && attr
            .parse_args::<Meta>()
            .is_ok_and(|meta| contains_platform(&meta))
}

fn predicate(meta: &Meta) -> Option<Mask> {
    let mask = match meta {
        Meta::Path(path) if path.is_ident("test") => return Some(TEST),
        Meta::Path(path) if path.is_ident("unix") => UNIX,
        Meta::Path(path) if path.is_ident("windows") => WINDOWS,
        Meta::NameValue(value) => {
            let syn::Expr::Lit(expr) = &value.value else {
                return None;
            };
            let syn::Lit::Str(value_string) = &expr.lit else {
                return None;
            };
            match (
                value.path.get_ident()?.to_string().as_str(),
                value_string.value().as_str(),
            ) {
                ("target_arch", "wasm32")
                | ("target_family", "wasm")
                | ("target_os", "unknown") => WASM,
                ("target_os" | "target_family", "windows") => WINDOWS,
                ("target_os", "linux") => LINUX,
                ("target_os", "macos") => MACOS,
                ("target_family", "unix") => UNIX,
                _ => return None,
            }
        }
        Meta::List(list) => {
            let args = arguments(list)?;
            if list.path.is_ident("not") && args.len() == 1 {
                return Some(ALL ^ predicate(&args[0])?);
            }
            if list.path.is_ident("all") {
                return args
                    .iter()
                    .try_fold(ALL, |mask, arg| Some(mask & predicate(arg)?));
            }
            if list.path.is_ident("any") {
                return args
                    .iter()
                    .try_fold(0, |mask, arg| Some(mask | predicate(arg)?));
            }
            return None;
        }
        _ => return None,
    };
    Some(both(mask))
}

fn gate(attr: &Attribute) -> Option<Mask> {
    attr.path()
        .is_ident("cfg")
        .then(|| attr.parse_args::<Meta>().ok())
        .flatten()
        .and_then(|meta| predicate(&meta))
}

fn active(attrs: &[Attribute]) -> Mask {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("cfg"))
        .fold(ALL, |mask, attr| mask & gate(attr).unwrap_or(0))
}

#[derive(Default)]
pub struct PlatformGates(HashMap<*const Attribute, bool>);

impl PlatformGates {
    pub fn analyze(
        root: &Path,
        sources: &BTreeMap<PathBuf, File>,
    ) -> Result<Self, String> {
        let mut decisions = Self::default();
        for (path, file) in sources {
            let Some(directory) = path.parent() else {
                continue;
            };
            if !matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("lib.rs" | "main.rs")
            ) || !directory.ends_with("src")
            {
                continue;
            }
            let manifest = root
                .join(directory.parent().expect("crate directory"))
                .join("Cargo.toml");
            let contents = fs::read_to_string(&manifest)
                .map_err(|error| format!("{}: {error}", manifest.display()))?;
            let manifest = contents
                .parse::<toml::Table>()
                .map_err(|error| format!("{}: {error}", manifest.display()))?;
            decisions.add(&Graph::new(
                sources,
                cargo_dependencies(&manifest),
                path,
                file,
            ));
        }
        Ok(decisions)
    }

    pub fn decision(&self, attr: &Attribute) -> Option<bool> {
        self.0.get(&(attr as *const Attribute)).copied()
    }

    fn add(&mut self, graph: &Graph<'_>) {
        let available = graph.available();
        let mut contexts = Vec::with_capacity(graph.nodes.len());
        for (node, &required) in graph.nodes.iter().zip(&available) {
            let context = node.parent.map_or(ALL, |parent| contexts[parent]);
            let mut selected_context = context;
            for attr in node.attrs {
                if !is_platform_cfg(attr) {
                    selected_context &= gate(attr).unwrap_or(ALL);
                    continue;
                }
                let allowed = gate(attr).is_some_and(|selected| {
                    let profiles =
                        (if selected & PLATFORMS != 0 {
                            PLATFORMS
                        } else {
                            0
                        }) | (if selected & TEST != 0 { TEST } else { 0 });
                    let scope = node
                        .attrs
                        .iter()
                        .filter(|other| !std::ptr::eq(*other, attr))
                        .filter_map(gate)
                        .fold(context & profiles, |a, b| a & b);
                    let excluded = scope & !selected;
                    excluded != 0
                        && excluded & required == 0
                        && scope & selected & required != 0
                });
                if allowed {
                    selected_context &= gate(attr).unwrap_or(ALL);
                }
                self.0
                    .entry(attr)
                    .and_modify(|previous| *previous &= allowed)
                    .or_insert(allowed);
            }
            contexts.push(selected_context);
        }
    }
}

fn cargo_dependencies(manifest: &toml::Table) -> BTreeMap<String, Mask> {
    fn add(
        deps: &mut BTreeMap<String, Mask>,
        table: &toml::Table,
        platforms: Mask,
    ) {
        for (key, contexts) in
            [("dependencies", ALL), ("dev-dependencies", TEST)]
        {
            if let Some(dependencies) =
                table.get(key).and_then(toml::Value::as_table)
            {
                for name in dependencies.keys() {
                    *deps.entry(name.replace('-', "_")).or_default() |=
                        platforms & contexts;
                }
            }
        }
    }
    let mut deps = BTreeMap::new();
    add(&mut deps, manifest, ALL);
    if let Some(targets) =
        manifest.get("target").and_then(toml::Value::as_table)
    {
        for (target, table) in targets {
            if let Some(table) = table.as_table() {
                let platforms = target
                    .strip_prefix("cfg(")
                    .and_then(|cfg| cfg.strip_suffix(')'))
                    .and_then(|cfg| syn::parse_str::<Meta>(cfg).ok())
                    .and_then(|meta| predicate(&meta));
                add(&mut deps, table, platforms.unwrap_or(ALL));
            }
        }
    }
    deps
}

type Id = usize;
type Name = Vec<String>;

#[derive(Clone, Copy)]
enum Binding {
    Module(Id),
    Import(usize),
    Definition,
}

#[derive(Clone, Copy)]
enum Lookup {
    Module,
    Expr,
    Import,
    External,
}

impl Lookup {
    fn import(absolute: bool) -> Self {
        if absolute {
            Self::External
        } else {
            Self::Import
        }
    }
}

struct Import {
    scope: Id,
    node: Id,
    path: Name,
    absolute: bool,
}

struct Module<'a> {
    parent: Option<Id>,
    items: &'a [Item],
    names: BTreeMap<String, Vec<Binding>>,
    globs: Vec<usize>,
}

struct Node<'a> {
    attrs: &'a [Attribute],
    parent: Option<Id>,
    leaf: Mask,
    module: Option<Module<'a>>,
    edges: Vec<Edge>,
}

struct Edge {
    active: Mask,
    alternatives: Vec<Route>,
}

struct Route {
    mask: Mask,
    nodes: Vec<Id>,
}

impl Route {
    fn node(id: Id) -> Self {
        Self {
            mask: ALL,
            nodes: vec![id],
        }
    }

    fn has(self, id: Id) -> Self {
        let mut route = self;
        route.nodes.push(id);
        route
    }
}

struct Graph<'a> {
    nodes: Vec<Node<'a>>,
    imports: Vec<Import>,
    externs: BTreeMap<String, Mask>,
}

impl<'a> Graph<'a> {
    fn new(
        sources: &'a BTreeMap<PathBuf, File>,
        externs: BTreeMap<String, Mask>,
        path: &Path,
        file: &'a File,
    ) -> Self {
        let mut graph = Self {
            nodes: Vec::new(),
            imports: Vec::new(),
            externs,
        };
        let directory = path.parent().expect("module directory");
        graph.add_module(
            sources,
            path,
            directory,
            None,
            &[],
            &file.items,
            platform_leaf(path),
        );
        for index in 0..graph.imports.len() {
            let import = &graph.imports[index];
            let edge = graph.edge(
                import.scope,
                &import.path,
                Lookup::import(import.absolute),
                ALL,
                &[index],
            );
            graph.nodes[import.node].edges.extend(edge);
        }
        for scope in 0..graph.nodes.len() {
            let Some(module) = &graph.nodes[scope].module else {
                continue;
            };
            let mut finder = References {
                graph: &graph,
                scope,
                active: ALL,
                edges: Vec::new(),
            };
            for item in module.items {
                if !matches!(item, Item::Mod(_) | Item::Use(_)) {
                    finder.visit_item(item);
                }
            }
            let edges = finder.edges;
            graph.nodes[scope].edges.extend(edges);
        }
        graph
    }

    fn add_node(
        &mut self,
        attrs: &'a [Attribute],
        parent: Option<Id>,
        leaf: Mask,
        module: Option<Module<'a>>,
    ) -> Id {
        let id = self.nodes.len();
        self.nodes.push(Node {
            attrs,
            parent,
            leaf,
            module,
            edges: Vec::new(),
        });
        id
    }

    fn require(&mut self, parent: Id, child: Id) {
        let active = active(self.nodes[child].attrs);
        self.nodes[parent].edges.push(Edge {
            active,
            alternatives: vec![Route::node(child)],
        });
    }

    fn add_module(
        &mut self,
        sources: &'a BTreeMap<PathBuf, File>,
        file: &Path,
        directory: &Path,
        parent: Option<Id>,
        attrs: &'a [Attribute],
        items: &'a [Item],
        leaf: Mask,
    ) -> Id {
        let scope = self.add_node(
            attrs,
            parent,
            leaf,
            Some(Module {
                parent,
                items,
                names: BTreeMap::new(),
                globs: Vec::new(),
            }),
        );
        for item in items {
            match item {
                Item::Mod(declaration) => {
                    let name = declaration.ident.to_string();
                    let (child_file, child_dir, child_items, leaf) =
                        if let Some((_, items)) = &declaration.content {
                            (
                                file.to_path_buf(),
                                directory.join(&name),
                                items.as_slice(),
                                ALL,
                            )
                        } else {
                            let (child, dir) = module_file(
                                sources,
                                file,
                                directory,
                                &name,
                                &declaration.attrs,
                            );
                            let items = sources
                                .get(&child)
                                .map_or([].as_slice(), |file| {
                                    file.items.as_slice()
                                });
                            let leaf = platform_leaf(&child);
                            (child, dir, items, leaf)
                        };
                    let child = self.add_module(
                        sources,
                        &child_file,
                        &child_dir,
                        Some(scope),
                        &declaration.attrs,
                        child_items,
                        leaf,
                    );
                    self.module_mut(scope)
                        .names
                        .entry(name)
                        .or_default()
                        .push(Binding::Module(child));
                    self.require(scope, child);
                }
                Item::Use(item) => {
                    let node =
                        self.add_node(&item.attrs, Some(scope), ALL, None);
                    use_paths(
                        &item.tree,
                        &mut Vec::new(),
                        &mut |path, name| {
                            let i = self.imports.len();
                            self.imports.push(Import {
                                scope,
                                node,
                                path: path.to_vec(),
                                absolute: item.leading_colon.is_some(),
                            });
                            let module = self.module_mut(scope);
                            if let Some(name) = name {
                                module
                                    .names
                                    .entry(name)
                                    .or_default()
                                    .push(Binding::Import(i));
                            } else {
                                module.globs.push(i);
                            }
                        },
                    );
                    self.require(scope, node);
                }
                _ => {
                    if let Some(name) = definition_name(item) {
                        self.module_mut(scope)
                            .names
                            .entry(name.to_string())
                            .or_default()
                            .push(Binding::Definition);
                    }
                }
            }
        }
        scope
    }

    fn module(&self, scope: Id) -> &Module<'a> {
        self.nodes[scope].module.as_ref().expect("module scope")
    }

    fn module_mut(&mut self, scope: Id) -> &mut Module<'a> {
        self.nodes[scope].module.as_mut().expect("module scope")
    }

    fn edge(
        &self,
        scope: Id,
        path: &[String],
        lookup: Lookup,
        active: Mask,
        visited: &[usize],
    ) -> Option<Edge> {
        if active == 0 {
            return None;
        }
        let alternatives =
            self.resolve(scope, path, lookup, &mut visited.to_vec());
        (!alternatives.is_empty()).then_some(Edge {
            active,
            alternatives,
        })
    }

    fn resolve(
        &self,
        scope: Id,
        path: &[String],
        lookup: Lookup,
        seen: &mut Vec<usize>,
    ) -> Vec<Route> {
        let Some((first, rest)) = path.split_first() else {
            return vec![Route::node(scope)];
        };
        if matches!(lookup, Lookup::External) {
            return self.external(path).into_iter().collect();
        }
        match first.as_str() {
            "crate" => return self.resolve(0, rest, Lookup::Module, seen),
            "self" => return self.resolve(scope, rest, Lookup::Module, seen),
            "super" => {
                return self
                    .module(scope)
                    .parent
                    .map_or_else(Vec::new, |parent| {
                        self.resolve(parent, rest, Lookup::Module, seen)
                    });
            }
            _ => {}
        }
        let module = self.module(scope);
        if let Some(bindings) = module.names.get(first) {
            let mut routes = Vec::new();
            for binding in bindings {
                match *binding {
                    Binding::Module(id) => {
                        routes.extend(
                            self.resolve(id, rest, Lookup::Module, seen)
                                .into_iter()
                                .map(|route| route.has(id)),
                        );
                    }
                    Binding::Definition => routes.push(Route::node(scope)),
                    Binding::Import(i) => {
                        let import = &self.imports[i];
                        if !seen.contains(&i) {
                            if rest.is_empty() {
                                routes.push(Route::node(import.node));
                            } else {
                                routes.extend(self.follow(i, rest, seen));
                            }
                        }
                    }
                }
            }
            if !routes.is_empty() {
                return routes;
            }
        }
        if (matches!(lookup, Lookup::Import)
            || matches!(lookup, Lookup::Expr) && !rest.is_empty())
            && let Some(route) = self.external(path)
        {
            return vec![route];
        }
        // A glob is a source of bindings, not evidence that every name resolves there.
        let mut routes = Vec::new();
        for &i in &module.globs {
            let import = &self.imports[i];
            if let Some(target) = self.glob_module(import.scope, &import.path)
                && self.module(target).names.contains_key(first)
            {
                routes.extend(self.follow(i, path, seen));
            }
        }
        routes
    }

    fn glob_module(&self, scope: Id, path: &[String]) -> Option<Id> {
        let Some((first, rest)) = path.split_first() else {
            return Some(scope);
        };
        match first.as_str() {
            "crate" => self.glob_module(0, rest),
            "self" => self.glob_module(scope, rest),
            "super" => self.glob_module(self.module(scope).parent?, rest),
            _ => match self.module(scope).names.get(first)?.as_slice() {
                [Binding::Module(id)] => self.glob_module(*id, rest),
                _ => None,
            },
        }
    }

    fn follow(
        &self,
        i: usize,
        rest: &[String],
        seen: &mut Vec<usize>,
    ) -> Vec<Route> {
        if seen.contains(&i) {
            return Vec::new();
        }
        let import = &self.imports[i];
        seen.push(i);
        let path = [import.path.as_slice(), rest].concat();
        let routes = self.resolve(
            import.scope,
            &path,
            Lookup::import(import.absolute),
            seen,
        );
        seen.pop();
        routes
            .into_iter()
            .map(|route| route.has(import.node))
            .collect()
    }

    fn external(&self, path: &[String]) -> Option<Route> {
        let first = path.first()?;
        let mask = match path.get(1..3) {
            Some([os, family]) if first == "std" && os == "os" => {
                match family.as_str() {
                    "unix" | "fd" => both(UNIX),
                    "windows" => both(WINDOWS),
                    "linux" => both(LINUX),
                    "macos" => both(MACOS),
                    _ => return None,
                }
            }
            _ => *self.externs.get(first)?,
        };
        Some(Route {
            mask,
            nodes: Vec::new(),
        })
    }

    fn available(&self) -> Vec<Mask> {
        // Start portable, then intersect requirements. Unseeded cycles stay portable.
        let mut available: Vec<_> =
            self.nodes.iter().map(|node| node.leaf).collect();
        loop {
            let mut changed = false;
            for (id, node) in self.nodes.iter().enumerate() {
                let mut next = available[id];
                for edge in &node.edges {
                    let reachable =
                        edge.alternatives.iter().fold(0, |union, route| {
                            union
                                | route
                                    .nodes
                                    .iter()
                                    .fold(route.mask, |mask, &id| {
                                        mask & available[id]
                                    })
                        });
                    next &= !edge.active | reachable;
                }
                changed |= next != available[id];
                available[id] = next;
            }
            if !changed {
                return available;
            }
        }
    }
}

fn definition_name(item: &Item) -> Option<&syn::Ident> {
    match item {
        Item::Const(item) => Some(&item.ident),
        Item::Enum(item) => Some(&item.ident),
        Item::Fn(item) => Some(&item.sig.ident),
        Item::Macro(item) => item.ident.as_ref(),
        Item::Static(item) => Some(&item.ident),
        Item::Struct(item) => Some(&item.ident),
        Item::Trait(item) => Some(&item.ident),
        Item::TraitAlias(item) => Some(&item.ident),
        Item::Type(item) => Some(&item.ident),
        Item::Union(item) => Some(&item.ident),
        _ => None,
    }
}

fn platform_leaf(file: &Path) -> Mask {
    match file.to_str().map(|file| file.replace('\\', "/")).as_deref() {
        // Threads, Linux's xattr ABI, and the native runtime's Send futures.
        Some(
            "crates/anymount/src/drivers/adapters/blocking_storage.rs"
            | "crates/anymount/src/storages/onedrive/test_utils/fake_oauth_runtime.rs",
        ) => both(NATIVE),
        Some(
            "crates/anymount/src/storages/local/file_permissions/preserve_linux.rs",
        ) => both(LINUX),
        _ => ALL,
    }
}

fn module_file(
    sources: &BTreeMap<PathBuf, File>,
    file: &Path,
    directory: &Path,
    name: &str,
    attrs: &[Attribute],
) -> (PathBuf, PathBuf) {
    if let Some(relative) = attrs.iter().find_map(|attr| {
        if !attr.path().is_ident("path") {
            return None;
        }
        let Meta::NameValue(value) = &attr.meta else {
            return None;
        };
        let syn::Expr::Lit(expr) = &value.value else {
            return None;
        };
        match &expr.lit {
            syn::Lit::Str(path) => Some(path.value()),
            _ => None,
        }
    }) {
        let path = file.parent().expect("module file directory").join(relative);
        let directory = path
            .parent()
            .expect("explicit module directory")
            .to_path_buf();
        return (path, directory);
    }
    let nested = directory.join(name);
    let flat = nested.with_extension("rs");
    (
        if sources.contains_key(&flat) {
            flat
        } else {
            nested.join("mod.rs")
        },
        nested,
    )
}

fn use_paths(
    tree: &UseTree,
    prefix: &mut Name,
    emit: &mut impl FnMut(&[String], Option<String>),
) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            use_paths(&path.tree, prefix, emit);
            prefix.pop();
        }
        UseTree::Group(group) => {
            for tree in &group.items {
                use_paths(tree, prefix, emit);
            }
        }
        UseTree::Name(name) => {
            let name = name.ident.to_string();
            if name == "self" {
                emit(prefix, prefix.last().cloned());
            } else {
                prefix.push(name.clone());
                emit(prefix, Some(name));
                prefix.pop();
            }
        }
        UseTree::Rename(rename) => {
            let is_self = rename.ident == "self";
            if !is_self {
                prefix.push(rename.ident.to_string());
            }
            emit(prefix, Some(rename.rename.to_string()));
            if !is_self {
                prefix.pop();
            }
        }
        UseTree::Glob(_) => emit(prefix, None),
    }
}

struct References<'a, 'graph> {
    graph: &'graph Graph<'a>,
    scope: Id,
    active: Mask,
    edges: Vec<Edge>,
}

macro_rules! cfg_scope {
    ($($visit:ident($ty:ty)),* $(,)?) => {$ (
        fn $visit(&mut self, node: &'ast $ty) {
            let active = self.active;
            visit::$visit(self, node);
            self.active = active;
        }
    )*};
}

impl<'ast> Visit<'ast> for References<'_, '_> {
    cfg_scope!(
        visit_item(Item),
        visit_expr(syn::Expr),
        visit_type(syn::Type),
        visit_local(syn::Local),
        visit_stmt_macro(syn::StmtMacro),
        visit_pat(syn::Pat),
        visit_impl_item(syn::ImplItem),
        visit_trait_item(syn::TraitItem),
        visit_foreign_item(syn::ForeignItem),
        visit_field(syn::Field),
        visit_variant(syn::Variant),
        visit_arm(syn::Arm),
        visit_field_value(syn::FieldValue)
    );

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if attr.path().is_ident("cfg") {
            self.active &= gate(attr).unwrap_or(0);
        } else {
            self.visit_path(attr.path());
        }
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let active = self.active & active(&item.attrs);
        use_paths(&item.tree, &mut Vec::new(), &mut |path, _| {
            self.edges.extend(self.graph.edge(
                self.scope,
                path,
                Lookup::import(item.leading_colon.is_some()),
                active,
                &[],
            ));
        });
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        let name: Name = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        self.edges.extend(self.graph.edge(
            self.scope,
            &name,
            if path.leading_colon.is_some() {
                Lookup::External
            } else {
                Lookup::Expr
            },
            self.active,
            &[],
        ));
        visit::visit_path(self, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decisions(source: &str) -> Vec<bool> {
        let path = PathBuf::from("src/lib.rs");
        let files =
            BTreeMap::from([(path.clone(), syn::parse_file(source).unwrap())]);
        let dependencies = cargo_dependencies(
            &r#"
            [dependencies]
            portable = "1"
            [target.'cfg(target_arch = "wasm32")'.dependencies]
            browser-api = "1"
            [target.'cfg(not(target_arch = "wasm32"))'.dependencies]
            native-api = "1"
            [target.'cfg(not(target_arch = "wasm32"))'.dev-dependencies]
            native-tests = "1"
        "#
            .parse()
            .unwrap(),
        );
        let graph = Graph::new(&files, dependencies, &path, &files[&path]);
        let mut decisions = PlatformGates::default();
        decisions.add(&graph);
        graph
            .nodes
            .iter()
            .flat_map(|node| node.attrs)
            .filter_map(|attr| decisions.decision(attr))
            .collect()
    }

    #[test]
    fn propagates_through_reexports_and_module_aliases() {
        let source = r#"
            #[cfg(target_arch = "wasm32")]
            mod leaf {
                pub use browser_api::Handle;
                fn uses_local_name(native_api: &[u8]) -> usize { native_api.len() }
            }
            mod facade {
                #[cfg(target_arch = "wasm32")]
                pub use crate::leaf::Handle as PortableName;
            }
            use crate::facade as api;
            #[cfg(target_arch = "wasm32")]
            mod upstream {
                use crate::api::PortableName;
                mod wrapper {
                    fn use_handle(_: super::PortableName) {}
                }
            }
        "#;
        assert_eq!(decisions(source), [true, true, true]);
    }

    #[test]
    fn does_not_inherit_the_restrictions_of_gated_children_or_calls() {
        let source = r#"
            #[cfg(target_arch = "wasm32")]
            mod leaf { pub use browser_api::Handle; }
            #[cfg(target_arch = "wasm32")]
            mod shared {
                #[cfg(target_arch = "wasm32")]
                use crate::leaf::Handle;

                fn call() {
                    #[cfg(target_arch = "wasm32")]
                    { crate::leaf::Handle::open(); }
                    #[cfg(feature = "browser")]
                    { crate::leaf::Handle::open(); }
                }
            }
        "#;
        assert_eq!(decisions(source), [true, false, true]);
    }

    #[test]
    fn rejects_guards_narrower_than_the_dependency_and_unresolved_references() {
        let source = r#"
            #[cfg(target_os = "linux")]
            mod narrow { use std::os::unix::fs::PermissionsExt; }
            #[cfg(target_arch = "wasm32")]
            mod unresolved { use crate::absent::Type; }
            #[cfg(target_arch = "wasm32")]
            mod portable { use portable::Storage; }
        "#;
        assert_eq!(decisions(source), [false, false, false]);
    }

    #[test]
    fn unseeded_cycles_do_not_prove_a_requirement() {
        let source = r#"
            #[cfg(target_arch = "wasm32")]
            mod left { use crate::right::Right; pub struct Left; }
            #[cfg(target_arch = "wasm32")]
            mod right { use crate::left::Left; pub struct Right; }
        "#;
        assert_eq!(decisions(source), [false, false]);
    }

    #[test]
    fn seeded_cycles_and_test_dependencies_propagate() {
        let source = r#"
            #[cfg(all(test, not(target_arch = "wasm32")))]
            mod left {
                use native_tests::Runtime;
                use crate::right::Right;
                pub struct Left;
            }
            #[cfg(all(test, not(target_arch = "wasm32")))]
            mod right { use crate::left::Left; pub struct Right; }
        "#;
        assert_eq!(decisions(source), [true, true]);
    }

    #[test]
    fn alternative_backends_can_make_a_shared_module_portable() {
        let source = r#"
            #[cfg(target_arch = "wasm32")]
            mod browser { use browser_api::Handle; pub struct Backend; }
            #[cfg(not(target_arch = "wasm32"))]
            mod native { use native_api::Runtime; pub struct Backend; }
            #[cfg(test)]
            mod shared {
                #[cfg(target_arch = "wasm32")]
                use crate::browser::Backend;
                #[cfg(not(target_arch = "wasm32"))]
                use crate::native::Backend;
                fn run(_: Backend) {}
            }
        "#;
        assert_eq!(decisions(source), [true, true, true, true]);
    }
}
