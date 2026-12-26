//! Extract the Rust syntax used by the layer checks, including cfg-disabled code.

use proc_macro2::{TokenStream, TokenTree};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io,
};
use syn::{
    Attribute, Expr, ExprLit, ItemMod, ItemUse, Lit, Macro, Meta, Path, UseTree,
    ext::IdentExt,
    visit::{self, Visit},
};

type Segments = Vec<String>;

#[derive(Default)]
struct Facts {
    imports: Vec<(Segments, String)>,
    paths: BTreeSet<Segments>,
    includes: Vec<String>,
    modules: Vec<(String, Option<String>)>,
}

#[derive(Default)]
struct Syntax {
    scopes: BTreeMap<Segments, Facts>,
    scope: Segments,
    blocks: usize,
}

impl Syntax {
    fn facts(&mut self) -> &mut Facts {
        self.scopes.entry(self.scope.clone()).or_default()
    }

    fn import(&mut self, mut path: Segments, tree: &UseTree) {
        let alias = match tree {
            UseTree::Path(item) => {
                path.push(item.ident.unraw().to_string());
                return self.import(path, &item.tree);
            }
            UseTree::Group(group) => {
                for item in &group.items {
                    self.import(path.clone(), item);
                }
                return;
            }
            UseTree::Glob(_) => "*".to_owned(),
            UseTree::Name(name) => {
                if name.ident != "self" {
                    path.push(name.ident.unraw().to_string());
                }
                path.last().cloned().unwrap_or_default()
            }
            UseTree::Rename(name) => {
                if name.ident != "self" {
                    path.push(name.ident.unraw().to_string());
                }
                name.rename.unraw().to_string()
            }
        };
        self.facts().imports.push((path, alias));
    }

    // Macros can accept non-Rust grammars (e.g. matches!, json! and macro_rules!).
    // Inspect their delimited token trees without treating literal text as Rust code.
    fn macro_tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<_> = tokens.into_iter().collect();
        let mut remaining = tokens.as_slice();
        while let Some((token, rest)) = remaining.split_first() {
            remaining = rest;
            match token {
                TokenTree::Group(group) => self.macro_tokens(group.stream()),
                TokenTree::Ident(ident) => {
                    let mut path = vec![ident.unraw().to_string()];
                    while let [
                        TokenTree::Punct(first),
                        TokenTree::Punct(second),
                        TokenTree::Ident(next),
                        rest @ ..,
                    ] = remaining
                        && first.as_char() == ':'
                        && second.as_char() == ':'
                    {
                        path.push(next.unraw().to_string());
                        remaining = rest;
                    }
                    if let [TokenTree::Punct(bang), TokenTree::Group(group), rest @ ..] = remaining
                        && bang.as_char() == '!'
                    {
                        self.macro_body(&path[path.len() - 1], group.stream());
                        remaining = rest;
                    }
                    self.facts().paths.insert(path);
                }
                _ => {}
            }
        }
    }

    fn macro_body(&mut self, name: &str, tokens: TokenStream) {
        if matches!(name, "include" | "include_str" | "include_bytes") {
            let mut path = String::new();
            collect_strings(tokens.clone(), &mut path);
            self.facts().includes.push(path);
        }
        self.macro_tokens(tokens);
    }
}

fn collect_strings(tokens: TokenStream, path: &mut String) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => collect_strings(group.stream(), path),
            TokenTree::Literal(_) => {
                if let Ok(value) = syn::parse2::<syn::LitStr>(TokenStream::from(token)) {
                    path.push_str(&value.value());
                }
            }
            _ => {}
        }
    }
}

fn module_file(attribute: &Attribute) -> Option<String> {
    let Meta::NameValue(meta) = &attribute.meta else {
        return None;
    };
    if !meta.path.is_ident("path") {
        return None;
    }
    match &meta.value {
        Expr::Lit(ExprLit {
            lit: Lit::Str(file),
            ..
        }) => Some(file.value()),
        _ => None,
    }
}

impl<'ast> Visit<'ast> for Syntax {
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        self.import(Vec::new(), &item.tree);
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if let Some((_, items)) = &item.content {
            self.scope.push(item.ident.unraw().to_string());
            for nested in items {
                self.visit_item(nested);
            }
            self.scope.pop();
        } else {
            self.facts().modules.push((
                item.ident.unraw().to_string(),
                item.attrs.iter().find_map(module_file),
            ));
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.blocks += 1;
        self.scope.push(format!("@{}", self.blocks));
        visit::visit_block(self, block);
        self.scope.pop();
    }

    fn visit_path(&mut self, path: &'ast Path) {
        let parts = path
            .segments
            .iter()
            .map(|segment| segment.ident.unraw().to_string())
            .collect();
        self.facts().paths.insert(parts);
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        self.visit_path(&mac.path);
        if let Some(name) = mac.path.segments.last() {
            self.macro_body(&name.ident.unraw().to_string(), mac.tokens.clone());
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let sources: BTreeMap<String, String> = serde_json::from_reader(io::stdin().lock())?;
    let mut output = BTreeMap::new();
    for (file, source) in sources {
        let tree = syn::parse_file(&source).map_err(|error| format!("{file}: {error}"))?;
        let mut syntax = Syntax::default();
        syntax.visit_file(&tree);
        let scopes: Vec<Value> = syntax
            .scopes
            .into_iter()
            .map(|(scope, facts)| {
                json!({
                    "scope": scope, "paths": facts.paths, "imports": facts.imports,
                    "includes": facts.includes, "modules": facts.modules
                })
            })
            .collect();
        output.insert(file, scopes);
    }
    serde_json::to_writer(io::stdout().lock(), &output)?;
    Ok(())
}
