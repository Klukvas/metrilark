//! Cargo's actual production roots plus modules and literal include! inputs.

use metrilark_tracing_lint::test_only;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use syn::ext::IdentExt;
use syn::visit::{self, Visit};

type Error = Box<dyn std::error::Error>;

pub(crate) struct Source {
    pub path: PathBuf,
    pub imports: Vec<syn::ItemUse>,
}

fn path_named(path: &syn::Path, name: &str) -> bool {
    path.get_ident().is_some_and(|ident| ident.unraw() == name)
}

fn local_imports(items: &[syn::Item]) -> impl Iterator<Item = syn::ItemUse> + '_ {
    items.iter().filter_map(|item| {
        if let syn::Item::Use(item) = item {
            Some(item.clone())
        } else {
            None
        }
    })
}

#[derive(Default)]
struct Includes {
    imports: Vec<syn::ItemUse>,
    unsupported_context: bool,
    calls: Vec<(syn::LitStr, Vec<syn::ItemUse>)>,
    failure: Option<syn::Error>,
}

impl<'ast> Visit<'ast> for Includes {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs: &[syn::Attribute] = match item {
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            _ => &[],
        };
        if test_only(attrs) {
            return;
        }
        let saved = self.imports.clone();
        let context = self.unsupported_context;
        if let syn::Item::Mod(module) = item
            && let Some((_, items)) = &module.content
        {
            self.unsupported_context = true;
            self.imports.extend(local_imports(items));
        }
        visit::visit_item(self, item);
        self.imports = saved;
        self.unsupported_context = context;
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        for statement in &block.stmts {
            if let syn::Stmt::Item(syn::Item::Mod(module)) = statement
                && !test_only(&module.attrs)
            {
                self.failure = Some(syn::Error::new_spanned(
                    &module.ident,
                    "unsupported-module: block-local modules require explicit source inventory support",
                ));
            }
        }
        let saved = self.imports.clone();
        let context = self.unsupported_context;
        self.unsupported_context = true;
        for statement in &block.stmts {
            if let syn::Stmt::Item(syn::Item::Use(import)) = statement {
                self.imports.push(import.clone());
            }
        }
        visit::visit_block(self, block);
        self.imports = saved;
        self.unsupported_context = context;
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac
            .path
            .segments
            .last()
            .is_some_and(|part| part.ident.unraw() == "include")
        {
            if self.unsupported_context {
                self.failure = Some(syn::Error::new_spanned(
                    &mac.path,
                    "unsupported-include: owner module/block bindings need explicit lexical snapshot support",
                ));
                return;
            }
            match syn::parse2::<syn::LitStr>(mac.tokens.clone()) {
                Ok(path) => self.calls.push((path, self.imports.clone())),
                Err(_) => {
                    self.failure = Some(syn::Error::new_spanned(
                        &mac.path,
                        "unsupported-include: use a static literal Rust source path",
                    ))
                }
            }
        }
    }
}

fn contains_module_path(meta: &syn::Meta) -> syn::Result<bool> {
    if path_named(meta.path(), "path") {
        return Ok(true);
    }
    if let syn::Meta::List(list) = meta
        && path_named(&list.path, "cfg_attr")
    {
        let entries = list.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        )?;
        for entry in entries.iter().skip(1) {
            if contains_module_path(entry)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A plain `#[path = "literal.rs"]` on an out-of-line module. Conditional
/// (`cfg_attr`) or non-literal paths stay refused by the caller.
fn literal_module_path(meta: &syn::Meta) -> Option<String> {
    let syn::Meta::NameValue(pair) = meta else {
        return None;
    };
    if !path_named(&pair.path, "path") {
        return None;
    }
    match &pair.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(path),
            ..
        }) => Some(path.value()),
        _ => None,
    }
}

/// `file_directory` is the directory of the declaring source file, set only
/// outside inline module blocks: that is where rustc resolves a `#[path]`
/// module. Inside an inline block the base differs, so it stays refused.
fn modules(
    items: &[syn::Item],
    directory: &Path,
    file_directory: Option<&Path>,
    source_path: &Path,
    sources: &mut Vec<Source>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    for item in items {
        if let syn::Item::Mod(module) = item {
            if test_only(&module.attrs) {
                continue;
            }
            let mut explicit_paths = Vec::new();
            for attr in &module.attrs {
                let span = attr.pound_token.span.start();
                let refuse = |reason: &str| {
                    format!(
                        "{}:{}:{}: unsupported-path: {reason}",
                        source_path.display(),
                        span.line,
                        span.column + 1
                    )
                };
                if path_named(attr.meta.path(), "path") {
                    let supported = module.content.is_none() && file_directory.is_some();
                    match literal_module_path(&attr.meta) {
                        Some(path) if supported => explicit_paths.push(path),
                        _ => return Err(refuse("module path must be a literal on an out-of-line module outside inline blocks").into()),
                    }
                } else if contains_module_path(&attr.meta)
                    .map_err(|_| refuse("unparsed conditional module attribute"))?
                {
                    return Err(
                        refuse("conditional module paths need explicit source support").into(),
                    );
                }
            }
            if let Some((_, items)) = &module.content {
                modules(
                    items,
                    &directory.join(module.ident.unraw().to_string()),
                    None,
                    source_path,
                    sources,
                    active,
                )?;
            } else if let [explicit] = explicit_paths.as_slice() {
                let base = file_directory.ok_or("module path base")?;
                source_file(
                    base.join(explicit),
                    Vec::new(),
                    SourceKind::PathModule,
                    sources,
                    active,
                )?;
            } else if explicit_paths.is_empty() {
                let name = module.ident.unraw().to_string();
                let flat = directory.join(format!("{name}.rs"));
                source_file(
                    if flat.exists() {
                        flat
                    } else {
                        directory.join(name).join("mod.rs")
                    },
                    Vec::new(),
                    SourceKind::Module,
                    sources,
                    active,
                )?;
            } else {
                let span = module.ident.span().start();
                return Err(format!(
                    "{}:{}:{}: unsupported-path: several path attributes on one module",
                    source_path.display(),
                    span.line,
                    span.column + 1
                )
                .into());
            }
        }
    }
    Ok(())
}

fn include_binding_names(tree: &syn::UseTree, prefix: &str, names: &mut Vec<String>) {
    match tree {
        syn::UseTree::Path(path) => {
            include_binding_names(&path.tree, &path.ident.unraw().to_string(), names)
        }
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                include_binding_names(tree, prefix, names);
            }
        }
        syn::UseTree::Name(name) => names.push(if name.ident.unraw() == "self" {
            prefix.to_owned()
        } else {
            name.ident.unraw().to_string()
        }),
        syn::UseTree::Rename(rename) => names.push(rename.rename.unraw().to_string()),
        syn::UseTree::Glob(_) => {}
    }
}

fn reject_include_shadowing(input: &Path, inherited: &[syn::ItemUse]) -> Result<(), Error> {
    let file = syn::parse_file(&std::fs::read_to_string(input)?)?;
    let mut protected = metrilark_tracing_lint::approved_import_names(inherited);
    protected.extend(
        metrilark_tracing_lint::origin::NAMESPACES
            .iter()
            .map(|name| (*name).to_owned()),
    );
    protected.extend(
        metrilark_tracing_lint::origin::BUILTINS
            .iter()
            .map(|name| (*name).to_owned()),
    );
    for item in &file.items {
        let mut names = Vec::new();
        match item {
            syn::Item::Use(item) if !test_only(&item.attrs) => {
                include_binding_names(&item.tree, "", &mut names)
            }
            syn::Item::Mod(item) if !test_only(&item.attrs) => {
                names.push(item.ident.unraw().to_string())
            }
            syn::Item::Struct(item) if !test_only(&item.attrs) => {
                names.push(item.ident.unraw().to_string())
            }
            syn::Item::Enum(item) if !test_only(&item.attrs) => {
                names.push(item.ident.unraw().to_string())
            }
            syn::Item::Type(item) if !test_only(&item.attrs) => {
                names.push(item.ident.unraw().to_string())
            }
            _ => {}
        }
        if let Some(name) = names.iter().find(|name| protected.contains(*name)) {
            return Err(format!(
                "include binding {name} could shadow an approved macro identity/alias"
            )
            .into());
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum SourceKind {
    CargoRoot,
    Module,
    /// Loaded through `#[path]`: rustc treats it like `mod.rs`, so its own
    /// child modules live next to it.
    PathModule,
    Include,
}

fn source_file(
    path: PathBuf,
    imports: Vec<syn::ItemUse>,
    kind: SourceKind,
    sources: &mut Vec<Source>,
    active: &mut BTreeSet<PathBuf>,
) -> Result<(), Error> {
    let path = path.canonicalize()?;
    if !active.insert(path.clone()) {
        return Err(format!("recursive source inclusion: {}", path.display()).into());
    }
    let source = std::fs::read_to_string(&path)?;
    let file = syn::parse_file(&source)?;
    // include! is a fragment in its owner's module, not a Cargo crate root.
    // Rust module-directory ownership for such fragments is unsupported.
    if matches!(kind, SourceKind::Include)
        && let Some(module) = file.items.iter().find_map(|item| match item {
            syn::Item::Mod(module) if !test_only(&module.attrs) => Some(module),
            _ => None,
        })
    {
        let location = module.ident.span().start();
        return Err(format!("{}:{}:{}: unsupported-include: fragment module directories need explicit owner context", path.display(), location.line, location.column + 1).into());
    }
    let parent = path.parent().ok_or("source parent")?;
    let name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or("source stem")?;
    let directory =
        if matches!(kind, SourceKind::CargoRoot | SourceKind::PathModule) || name == "mod" {
            parent.to_path_buf()
        } else {
            parent.join(name)
        };
    modules(
        &file.items,
        &directory,
        Some(parent),
        &path,
        sources,
        active,
    )?;
    let mut includes = Includes {
        imports: imports.clone(),
        // A file with production module declarations can shadow a trusted
        // namespace used by included code. Refuse this unsupported context
        // rather than reconstructing only its imports and losing the shadow.
        unsupported_context: file.items.iter().any(|item| {
            matches!(item,
            syn::Item::Mod(module) if !test_only(&module.attrs))
        }),
        ..Includes::default()
    };
    includes.imports.extend(local_imports(&file.items));
    includes.visit_file(&file);
    if let Some(error) = includes.failure {
        let span = error.span().start();
        return Err(format!(
            "{}:{}:{}: {}",
            path.display(),
            span.line,
            span.column + 1,
            error
        )
        .into());
    }
    for (input, imports) in includes.calls {
        let included = parent.join(input.value());
        let location = input.span().start();
        reject_include_shadowing(&included, &imports).map_err(|error| {
            format!(
                "{}:{}:{}: unsupported-include: {error}",
                path.display(),
                location.line,
                location.column + 1
            )
        })?;
        source_file(included, imports, SourceKind::Include, sources, active)?;
    }
    active.remove(&path);
    sources.push(Source { path, imports });
    Ok(())
}

pub(crate) fn production_sources(root: &Path) -> Result<(Vec<Source>, usize), Error> {
    let output = std::process::Command::new("cargo")
        .args([
            "metadata",
            "--all-features",
            "--locked",
            "--offline",
            "--format-version=1",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    crate::cargo_bindings::validate(&metadata)?;
    let members: BTreeSet<_> = metadata["workspace_members"]
        .as_array()
        .ok_or("metadata workspace members")?
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    let mut roots = BTreeSet::new();
    for package in metadata["packages"].as_array().ok_or("metadata packages")? {
        if !members.contains(package["id"].as_str().ok_or("package id")?) {
            continue;
        }
        for target in package["targets"].as_array().ok_or("package targets")? {
            if target["kind"]
                .as_array()
                .ok_or("target kind")?
                .iter()
                .any(|kind| {
                    matches!(
                        kind.as_str(),
                        Some(
                            "lib"
                                | "bin"
                                | "proc-macro"
                                | "rlib"
                                | "dylib"
                                | "cdylib"
                                | "staticlib"
                        )
                    )
                })
            {
                roots.insert(PathBuf::from(
                    target["src_path"].as_str().ok_or("target source path")?,
                ));
            }
        }
    }
    if roots.is_empty() {
        return Err("no production Cargo roots".into());
    }
    let root_count = roots.len();
    let mut sources = Vec::new();
    let mut active = BTreeSet::new();
    for root in roots {
        source_file(
            root,
            Vec::new(),
            SourceKind::CargoRoot,
            &mut sources,
            &mut active,
        )?;
    }
    Ok((sources, root_count))
}
