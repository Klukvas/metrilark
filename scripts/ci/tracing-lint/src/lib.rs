//! Source policy for tracing event macros, not a claim about arbitrary macro expansion.

use proc_macro2::{Span, TokenStream, TokenTree};
use std::collections::BTreeSet;
mod bindings;
pub mod origin;
use bindings::Bindings;
use origin::Origin;
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::visit::{self, Visit};
use syn::{Expr, Ident, LitStr, Token, UseTree};

#[derive(Debug, Clone)]
pub struct Finding {
    pub rule: &'static str,
    pub line: usize,
    pub column: usize,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub messages: BTreeSet<String>,
    pub macros: usize,
}

struct Grammar {
    messages: Vec<LitStr>,
    expressions: Vec<Expr>,
}

fn path_named(path: &syn::Path, name: &str) -> bool {
    path.get_ident().is_some_and(|ident| ident.unraw() == name)
}

fn message(expr: &Expr, implicit_format: bool) -> syn::Result<LitStr> {
    if let Expr::Lit(lit) = expr
        && let syn::Lit::Str(text) = &lit.lit
    {
        let value = text.value();
        let value = if implicit_format {
            let mut decoded = String::new();
            let mut chars = value.chars();
            while let Some(ch) = chars.next() {
                if (ch == '{' || ch == '}') && chars.next() != Some(ch) {
                    return Err(syn::Error::new_spanned(
                        expr,
                        "message interpolation is forbidden",
                    ));
                }
                decoded.push(ch);
            }
            decoded
        } else {
            value
        };
        if value.chars().count() <= 200 {
            return Ok(LitStr::new(&value, text.span()));
        }
    }
    Err(syn::Error::new_spanned(
        expr,
        "message must be a static literal, <=200 Unicode characters, without interpolation",
    ))
}

struct Protected {
    found: bool,
}
impl<'ast> Visit<'ast> for Protected {
    fn visit_expr_macro(&mut self, _: &'ast syn::ExprMacro) {
        self.found = true;
    }
}

fn fields(
    input: ParseStream<'_>,
    messages: &mut Vec<LitStr>,
    expressions: &mut Vec<Expr>,
) -> syn::Result<()> {
    while !input.is_empty() {
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
            continue;
        }
        let implicit = if input.peek(LitStr) {
            let fork = input.fork();
            fork.parse::<LitStr>()?;
            !fork.peek(Token![=])
        } else {
            false
        };
        if implicit {
            let expression: Expr = input.parse()?;
            messages.push(message(&expression, true)?);
            expressions.push(expression);
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
            if !input.is_empty() {
                return Err(input.error("message interpolation arguments are forbidden"));
            }
            break;
        }
        if input.peek(syn::token::Brace) {
            let group;
            syn::braced!(group in input);
            fields(&group, messages, expressions)?;
            if input.peek(Token![,]) {
                input.parse::<Token![,]>()?;
            }
            continue;
        }
        let mut formatted = false;
        if input.peek(Token![%]) {
            input.parse::<Token![%]>()?;
            formatted = true;
        }
        if input.peek(Token![?]) {
            input.parse::<Token![?]>()?;
            formatted = true;
        }
        let key = if input.peek(LitStr) {
            input.parse::<LitStr>()?.value()
        } else {
            let mut key = Ident::parse_any(input)?.unraw().to_string();
            while input.peek(Token![.]) {
                input.parse::<Token![.]>()?;
                key.push('.');
                key.push_str(&Ident::parse_any(input)?.unraw().to_string());
            }
            key
        };
        if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            if input.peek(Token![%]) {
                input.parse::<Token![%]>()?;
                formatted = true;
            }
            if input.peek(Token![?]) {
                input.parse::<Token![?]>()?;
                formatted = true;
            }
            let expression: Expr = input.parse()?;
            if key == "message" {
                if formatted {
                    return Err(syn::Error::new_spanned(
                        expression,
                        "message formatting is forbidden",
                    ));
                }
                messages.push(message(&expression, false)?);
            } else if ["error", "reason"].contains(&key.as_str()) {
                let mut check = Protected { found: false };
                check.visit_expr(&expression);
                if check.found {
                    return Err(syn::Error::new_spanned(
                        expression,
                        "formatting/unsupported macro in error or reason is forbidden",
                    ));
                }
            }
            expressions.push(expression);
        } else if key == "message" {
            return Err(input.error("message shorthand is not a static literal"));
        }
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        } else if !input.is_empty() {
            return Err(input.error("unsupported tracing field grammar"));
        }
    }
    Ok(())
}

impl Parse for Grammar {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut expressions = Vec::new();
        // Prefixes accepted by both level-specific and event! macros.
        loop {
            let fork = input.fork();
            let Ok(ident) = Ident::parse_any(&fork) else {
                break;
            };
            if !["target", "parent", "name"].contains(&ident.unraw().to_string().as_str())
                || !fork.peek(Token![:])
                || fork.peek(Token![::])
            {
                break;
            }
            Ident::parse_any(input)?;
            input.parse::<Token![:]>()?;
            expressions.push(input.parse::<Expr>()?);
            input.parse::<Token![,]>()?;
        }
        // event!'s level is wrapped in a private parser prefix by check_macro.
        if input.peek(Token![@]) {
            input.parse::<Token![@]>()?;
            expressions.push(input.parse::<Expr>()?);
            input.parse::<Token![,]>()?;
        }
        let mut messages = Vec::new();
        fields(input, &mut messages, &mut expressions)?;
        Ok(Self {
            messages,
            expressions,
        })
    }
}

/// Only an explicit built-in cfg(test) exclusion proves code is test-only.
/// Attribute macros named `test` can be ordinary production instrumentation.
pub fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        path_named(attr.path(), "cfg")
            && attr
                .parse_args::<Ident>()
                .is_ok_and(|ident| ident.unraw() == "test")
    })
}

struct Checker {
    bindings: Bindings,
    report: Report,
    macro_context: bool,
}

impl Checker {
    fn finding(&mut self, rule: &'static str, span: Span, detail: impl Into<String>) {
        let location = span.start();
        self.report.findings.push(Finding {
            rule,
            line: location.line,
            column: location.column + 1,
            detail: detail.into(),
        });
    }

    fn imports(&mut self, prefix: String, tree: &UseTree, conditional: bool) {
        match tree {
            UseTree::Path(path) => self.imports(
                format!("{prefix}{}::", path.ident.unraw()),
                &path.tree,
                conditional,
            ),
            UseTree::Group(group) => {
                for item in &group.items {
                    self.imports(prefix.clone(), item, conditional);
                }
            }
            UseTree::Name(name) => {
                if name.ident.unraw() == "self" {
                    let target = prefix.trim_end_matches("::");
                    if let Some(alias) = target.rsplit("::").next() {
                        self.bindings
                            .import(alias.to_owned(), target.to_owned(), conditional);
                    }
                } else {
                    self.bindings.import(
                        name.ident.unraw().to_string(),
                        format!("{prefix}{}", name.ident.unraw()),
                        conditional,
                    );
                }
            }
            UseTree::Rename(rename) => {
                let full = if rename.ident.unraw() == "self" {
                    prefix.trim_end_matches("::").to_owned()
                } else {
                    format!("{prefix}{}", rename.ident.unraw())
                };
                self.bindings
                    .import(rename.rename.unraw().to_string(), full, conditional);
            }
            UseTree::Glob(glob) => self.finding(
                "unsupported-import",
                glob.star_token.span,
                "production glob imports need explicit named imports for source auditing",
            ),
        }
    }
    fn use_item(&mut self, item: &syn::ItemUse) {
        if test_only(&item.attrs) {
            return;
        }
        let conditional = item.attrs.iter().any(|attr| {
            attr.path().get_ident().is_some_and(|ident| {
                ["cfg", "cfg_attr"].contains(&ident.unraw().to_string().as_str())
            })
        });
        self.imports(
            if item.leading_colon.is_some() {
                "::".to_owned()
            } else {
                String::new()
            },
            &item.tree,
            conditional,
        );
    }
    fn collect_items(&mut self, items: &[syn::Item]) {
        for item in items {
            match item {
                syn::Item::Use(item) => self.use_item(item),
                syn::Item::Mod(item) if !test_only(&item.attrs) => {
                    self.bindings.module(item.ident.unraw().to_string())
                }
                _ => {}
            }
        }
    }
    fn inspect(&mut self, names: Vec<String>, absolute: bool, tokens: TokenStream, span: Span) {
        let path = match self.bindings.resolve(&names, absolute) {
            Ok(path) => path,
            Err(rule) => {
                self.finding(rule, span, "ambiguous, shadowed or cyclic macro binding");
                return;
            }
        };
        if ["self::", "super::", "crate::"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
        {
            self.finding(
                "unsupported-import",
                span,
                "local/re-exported macro bindings need explicit audited origins",
            );
            return;
        }
        match origin::classify(&path) {
            Origin::Event(kind) => self.check_event(kind, tokens, span),
            Origin::Include => {
                if self.macro_context
                    || names.last().is_none_or(|name| name != "include")
                    || syn::parse2::<LitStr>(tokens).is_err()
                {
                    self.finding("unsupported-include", span, "nested, aliased or dynamic include! needs explicit source inventory support");
                }
            }
            kind => {
                if kind == Origin::Unknown {
                    self.finding(
                        "unsupported-macro-origin",
                        span,
                        format!("unapproved macro origin: {path}"),
                    );
                }
                if path == "macro_rules" {
                    return;
                }
                let context = self.macro_context;
                self.macro_context = true;
                let found = self.nested(tokens);
                self.macro_context = context;
                if kind == Origin::Unknown && found > 0 {
                    self.finding(
                        "unsupported-wrapper",
                        span,
                        "wrapper containing tracing events needs explicit lint support",
                    );
                }
            }
        }
    }
    fn check_event(&mut self, kind: &str, tokens: TokenStream, span: Span) {
        self.report.macros += 1;
        let tokens = if kind == "event" {
            // Keep target/parent prefixes, insert @ before the level expression.
            let items: Vec<_> = tokens.into_iter().collect();
            let mut index = 0;
            while index + 1 < items.len()
                && matches!(&items[index], TokenTree::Ident(name) if ["target", "parent", "name"].contains(&name.unraw().to_string().as_str()))
                && matches!(&items[index + 1], TokenTree::Punct(p) if p.as_char() == ':')
            {
                index += 2;
                while index < items.len()
                    && !matches!(&items[index], TokenTree::Punct(p) if p.as_char() == ',')
                {
                    index += 1;
                }
                index += 1;
            }
            let mut output: TokenStream = items[..index.min(items.len())].iter().cloned().collect();
            output.extend("@".parse::<TokenStream>().expect("fixed punctuation"));
            output.extend(items[index.min(items.len())..].iter().cloned());
            output
        } else {
            tokens
        };
        match syn::parse2::<Grammar>(tokens) {
            Ok(grammar) => {
                for literal in grammar.messages {
                    self.report.messages.insert(literal.value());
                }
                let context = self.macro_context;
                self.macro_context = true;
                for expression in grammar.expressions {
                    self.visit_expr(&expression);
                }
                self.macro_context = context;
            }
            Err(error) => self.finding("tracing-message", span, error.to_string()),
        }
    }

    /// Inspect nested token groups (e.g. tokio::select!), without pretending
    /// to expand arbitrary wrappers. Unsupported wrappers containing tracing
    /// events are rejected explicitly.
    fn nested(&mut self, tokens: TokenStream) -> usize {
        let before = self.report.macros;
        let items: Vec<_> = tokens.into_iter().collect();
        let mut i = 0;
        while i < items.len() {
            let absolute = i + 2 < items.len()
                && matches!(&items[i], TokenTree::Punct(p) if p.as_char() == ':')
                && matches!(&items[i+1], TokenTree::Punct(p) if p.as_char() == ':');
            let begin = i + if absolute { 2 } else { 0 };
            if let Some(TokenTree::Ident(first)) = items.get(begin) {
                let mut names = vec![first.unraw().to_string()];
                let mut end = begin + 1;
                while end + 2 < items.len()
                    && matches!(&items[end], TokenTree::Punct(p) if p.as_char() == ':')
                    && matches!(&items[end+1], TokenTree::Punct(p) if p.as_char() == ':')
                {
                    if let TokenTree::Ident(name) = &items[end + 2] {
                        names.push(name.unraw().to_string());
                        end += 3;
                    } else {
                        break;
                    }
                }
                if end + 1 < items.len()
                    && matches!(&items[end], TokenTree::Punct(p) if p.as_char() == '!')
                    && let TokenTree::Group(group) = &items[end + 1]
                {
                    self.inspect(names, absolute, group.stream(), first.span());
                    i = end + 2;
                    continue;
                }
            }
            if let TokenTree::Group(group) = &items[i] {
                let block = if group.delimiter() == proc_macro2::Delimiter::Brace {
                    syn::parse2::<syn::Block>(TokenStream::from(TokenTree::Group(group.clone())))
                        .ok()
                } else {
                    None
                };
                if let Some(block) = block {
                    self.visit_block(&block);
                } else {
                    self.nested(group.stream());
                }
            }
            i += 1;
        }
        self.report.macros - before
    }
}

impl<'ast> Visit<'ast> for Checker {
    fn visit_file(&mut self, file: &'ast syn::File) {
        self.collect_items(&file.items);
        visit::visit_file(self, file);
    }
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs: &[syn::Attribute] = match item {
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            syn::Item::Use(item) => &item.attrs,
            syn::Item::ExternCrate(item) => &item.attrs,
            syn::Item::Macro(item) => &item.attrs,
            _ => &[],
        };
        if test_only(attrs) {
            return;
        }
        if let syn::Item::ExternCrate(item) = item {
            self.finding(
                "unsupported-import",
                item.extern_token.span,
                "extern crate/macro_use requires explicit use paths",
            );
            return;
        }
        let saved = self.bindings.clone();
        if let syn::Item::Mod(item) = item
            && let Some((_, items)) = &item.content
        {
            self.bindings = Bindings::default();
            self.collect_items(items);
        }
        visit::visit_item(self, item);
        self.bindings = saved;
    }
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let saved = self.bindings.clone();
        self.bindings = self.bindings.child_block();
        for stmt in &block.stmts {
            if let syn::Stmt::Item(item) = stmt {
                if let syn::Item::Mod(module) = item
                    && !test_only(&module.attrs)
                {
                    self.finding(
                        "unsupported-module",
                        module.ident.span(),
                        "block-local modules need explicit source inventory support",
                    );
                }
                self.collect_items(std::slice::from_ref(item));
            }
        }
        visit::visit_block(self, block);
        self.bindings = saved;
    }
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let names = mac
            .path
            .segments
            .iter()
            .map(|part| part.ident.unraw().to_string())
            .collect();
        self.inspect(
            names,
            mac.path.leading_colon.is_some(),
            mac.tokens.clone(),
            mac.path.segments.first().expect("macro path").ident.span(),
        );
    }
}

pub fn check_source(source: &str) -> Result<Report, syn::Error> {
    check_source_with_imports(source, &[])
}

/// Static include! inputs inherit their actual lexical imports.
pub fn check_source_with_imports(
    source: &str,
    imports: &[syn::ItemUse],
) -> Result<Report, syn::Error> {
    let file = syn::parse_file(source)?;
    let mut checker = Checker {
        bindings: Bindings::default(),
        report: Report::default(),
        macro_context: false,
    };
    for import in imports {
        if !test_only(&import.attrs) {
            checker.use_item(import);
        }
    }
    checker.visit_file(&file);
    Ok(checker.report)
}

pub fn catalog(source: &str) -> Result<BTreeSet<String>, syn::Error> {
    let file = syn::parse_file(source)?;
    for item in file.items {
        if let syn::Item::Const(item) = item
            && item.ident.unraw() == "MESSAGES"
            && let Expr::Reference(reference) = *item.expr
            && let Expr::Array(array) = *reference.expr
        {
            return array
                .elems
                .iter()
                .map(|expr| message(expr, false).map(|text| text.value()))
                .collect();
        }
    }
    Err(syn::Error::new(
        Span::call_site(),
        "missing MESSAGES literal array",
    ))
}

/// Existing approved lexical aliases must not be silently shadowed by an
/// include! input whose bindings are not propagated back to its owner.
pub fn approved_import_names(imports: &[syn::ItemUse]) -> BTreeSet<String> {
    let mut checker = Checker {
        bindings: Bindings::default(),
        report: Report::default(),
        macro_context: false,
    };
    for import in imports {
        checker.use_item(import);
    }
    checker.bindings.approved_names()
}
