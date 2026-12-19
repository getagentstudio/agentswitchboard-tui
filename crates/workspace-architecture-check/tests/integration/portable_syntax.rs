//! Syntactic policy only. Expand use trees and track path bindings locally.
//! Macro bodies also need a token walk because syn leaves them opaque.
use proc_macro2::{TokenStream, TokenTree};
use std::collections::{BTreeMap, BTreeSet};
use syn::{
    Attribute, Expr, ItemImpl, ItemUse, Pat, Type, UseTree,
    visit::{self, Visit},
};
fn path_text(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}
fn imports(tree: &UseTree, prefix: &str, names: &mut BTreeMap<String, String>) {
    match tree {
        UseTree::Path(p) => imports(&p.tree, &format!("{prefix}{}::", p.ident), names),
        UseTree::Group(g) => {
            for child in &g.items {
                imports(child, prefix, names)
            }
        }
        UseTree::Name(n) => {
            names.insert(n.ident.to_string(), format!("{prefix}{}", n.ident));
        }
        UseTree::Rename(r) => {
            names.insert(r.rename.to_string(), format!("{prefix}{}", r.ident));
        }
        UseTree::Glob(_) => {
            names.insert(format!("{prefix}*"), format!("{prefix}*"));
        }
    }
}
fn forbidden(path: &str) -> bool {
    let mut parts = path.split("::");
    let root = parts.next().unwrap_or_default();
    let second = parts.next().unwrap_or_default();
    let third = parts.next().unwrap_or_default();
    matches!(
        (root, second),
        ("std", "env" | "fs" | "os" | "process" | "thread" | "*")
            | (
                "tokio",
                "fs" | "net" | "signal" | "time" | "process" | "runtime" | "spawn" | "*"
            )
    ) || (root == "tokio"
        && second == "task"
        && matches!(third, "spawn" | "spawn_blocking" | "spawn_local" | "*"))
        || root == "std"
            && second == "net"
            && matches!(
                third,
                "TcpStream" | "TcpListener" | "UdpSocket" | "ToSocketAddrs" | "*"
            )
        || root == "std" && second == "io" && matches!(third, "stdout" | "stderr" | "stdin" | "*")
        || path.split("::").any(|id| {
            matches!(
                id,
                "SystemTime"
                    | "TcpStream"
                    | "TcpListener"
                    | "UdpSocket"
                    | "ToSocketAddrs"
                    | "stdout"
                    | "stderr"
                    | "stdin"
                    | "getrandom"
                    | "sleep"
                    | "now_v7"
                    | "new_v4"
                    | "unsafe"
            )
        })
        || (second == "now" && root == "Instant")
        || path.ends_with("::Instant::now")
        || path.ends_with("CorrelationId::mint")
}
fn filesystem_query(id: &str) -> bool {
    matches!(
        id,
        "exists"
            | "try_exists"
            | "metadata"
            | "symlink_metadata"
            | "read_dir"
            | "canonicalize"
            | "is_file"
            | "is_dir"
            | "is_symlink"
    )
}
fn is_platform(stream: TokenStream) -> bool {
    stream.into_iter().any(|token| match token {
        TokenTree::Group(g) => is_platform(g.stream()),
        TokenTree::Ident(i) => matches!(
            i.to_string().as_str(),
            "target_os"
                | "target_family"
                | "target_vendor"
                | "target_env"
                | "target_arch"
                | "unix"
                | "macos"
                | "ios"
                | "linux"
                | "windows"
        ),
        _ => false,
    })
}
fn staged(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr|{
attr.path().is_ident("cfg")&&attr.parse_args::<syn::MetaNameValue>().is_ok_and(|m|{
m.path.is_ident("feature")&&matches!(m.value,Expr::Lit(syn::ExprLit{lit:syn::Lit::Str(s),..}) if s.value()=="staged-authority")
})})
}
#[derive(Default)]
struct Policy {
    external: bool,
    aliases: BTreeMap<String, String>,
    path_bindings: BTreeSet<String>,
    violations: BTreeSet<String>,
}
impl Policy {
    fn resolve(&self, path: &str) -> String {
        let (head, tail) = path.split_once("::").unwrap_or((path, ""));
        match self.aliases.get(head) {
            Some(full) if !tail.is_empty() => format!("{full}::{tail}"),
            Some(full) => full.clone(),
            None => path.to_owned(),
        }
    }
    fn check_path(&mut self, raw: &str) {
        let path = self.resolve(raw).replace("r#", "");
        let mut bits = path.rsplit("::");
        let last = bits.next().unwrap_or_default();
        let owner = bits.next().unwrap_or_default();
        if forbidden(&path)
            || forbidden(raw)
            || matches!(owner, "Path" | "PathBuf") && filesystem_query(last)
        {
            self.violations.insert(path);
        }
    }
    fn path_type(&self, ty: &Type) -> bool {
        match ty {
            Type::Reference(r) => self.path_type(&r.elem),
            Type::Path(p) => matches!(
                self.resolve(&path_text(&p.path)).rsplit("::").next(),
                Some("Path" | "PathBuf")
            ),
            _ => false,
        }
    }
    fn path_expr(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Path(p) => {
                let name = path_text(&p.path);
                self.path_bindings.contains(&name)
                    || self
                        .resolve(&name)
                        .split("::")
                        .any(|s| matches!(s, "Path" | "PathBuf"))
            }
            Expr::Field(f) => {
                matches!(&f.member,syn::Member::Named(n) if self.path_bindings.contains(&n.to_string()))
            }
            Expr::Call(c) => self.path_expr(&c.func),
            Expr::Reference(r) => self.path_expr(&r.expr),
            Expr::Paren(p) => self.path_expr(&p.expr),
            Expr::MethodCall(c) => {
                matches!(c.method.to_string().as_str(), "as_path" | "to_path_buf")
                    || self.path_expr(&c.receiver)
            }
            _ => false,
        }
    }
    fn macro_tokens(&mut self, stream: TokenStream) {
        let tokens: Vec<_> = stream.into_iter().collect();
        let mut path = String::new();
        for (index, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Ident(id) => {
                    let name = id.to_string();
                    if !path.ends_with("::") {
                        path.clear()
                    }
                    path.push_str(&name);
                    self.check_path(&path);
                    if matches!(tokens.get(index+1),Some(TokenTree::Punct(p)) if p.as_char()=='!') {
                        self.check_macro(&name);
                        if name == "cfg"
                            && let Some(TokenTree::Group(g)) = tokens.get(index + 2)
                            && is_platform(g.stream())
                        {
                            self.violations.insert("cfg!".into());
                        }
                    }
                }
                TokenTree::Punct(p) if p.as_char() == ':' => path.push(':'),
                TokenTree::Group(g) => {
                    self.macro_tokens(g.stream());
                    path.clear()
                }
                _ => path.clear(),
            }
        }
    }
    fn check_macro(&mut self, name: &str) {
        if matches!(
            name,
            "include"
                | "include_str"
                | "include_bytes"
                | "print"
                | "println"
                | "eprint"
                | "eprintln"
                | "dbg"
                | "env"
                | "option_env"
        ) {
            self.violations.insert(format!("{name}!"));
        }
    }
}
impl<'ast> Visit<'ast> for Policy {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !self.external {
            let guarded = item.attrs.iter().any(|attr| {
                attr.path().is_ident("cfg")
                    && attr
                        .parse_args::<syn::Ident>()
                        .is_ok_and(|arg| arg == "test")
            });
            if !guarded
                && (item.ident.to_string().ends_with("_test")
                    || item.attrs.iter().any(|attr| attr.path().is_ident("path")))
            {
                self.violations.insert("unguarded module attachment".into());
            }
        }
        visit::visit_item_mod(self, item);
    }
    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        if !self.external && item.unsafety.is_some() {
            self.violations.insert("unsafe trait".into());
        }
        visit::visit_item_trait(self, item);
    }
    fn visit_item_foreign_mod(&mut self, item: &'ast syn::ItemForeignMod) {
        if !self.external && item.unsafety.is_some() {
            self.violations.insert("unsafe extern".into());
        }
        visit::visit_item_foreign_mod(self, item);
    }
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        let mut names = BTreeMap::new();
        imports(&item.tree, "", &mut names);
        for (alias, name) in names {
            if !self.external {
                self.check_path(&name)
            }
            self.aliases.insert(alias, name);
        }
    }
    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        if !self.external && item.unsafety.is_some() {
            self.violations.insert("unsafe impl".into());
        }
        if self.external
            && let Some((_, path, _)) = &item.trait_
        {
            let name = self.resolve(&path_text(path)).replace("r#", "");
            if matches!(
                name.rsplit("::").next(),
                Some("CentralEndpointTarget" | "SessionEndpointResolver")
            ) && !staged(&item.attrs)
            {
                self.violations.insert(format!("unguarded {name}"));
            }
        }
        visit::visit_item_impl(self, item);
    }
    fn visit_path(&mut self, path: &'ast syn::Path) {
        if !self.external {
            self.check_path(&path_text(path));
        }
        visit::visit_path(self, path)
    }
    fn visit_pat_type(&mut self, p: &'ast syn::PatType) {
        if let Pat::Ident(i) = p.pat.as_ref()
            && self.path_type(&p.ty)
        {
            self.path_bindings.insert(i.ident.to_string());
        }
        visit::visit_pat_type(self, p)
    }
    fn visit_field(&mut self, f: &'ast syn::Field) {
        if let Some(name) = &f.ident
            && self.path_type(&f.ty)
        {
            self.path_bindings.insert(name.to_string());
        }
        visit::visit_field(self, f)
    }
    fn visit_local(&mut self, l: &'ast syn::Local) {
        if let Pat::Ident(i) = &l.pat
            && let Some(init) = &l.init
            && self.path_expr(&init.expr)
        {
            self.path_bindings.insert(i.ident.to_string());
        }
        visit::visit_local(self, l)
    }
    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if !self.external {
            let name = m.method.to_string();
            self.check_path(&name);
            if filesystem_query(&name) && self.path_expr(&m.receiver) {
                self.violations.insert(format!("Path.{name}"));
            }
        }
        visit::visit_expr_method_call(self, m)
    }
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        if self.external {
            return;
        }
        if let Some(last) = m.path.segments.last() {
            let name = last.ident.to_string();
            self.check_macro(&name);
            if name == "cfg" && is_platform(m.tokens.clone()) {
                self.violations.insert("platform cfg!".into());
            }
        }
        self.macro_tokens(m.tokens.clone());
    }
    fn visit_attribute(&mut self, a: &'ast Attribute) {
        if self.external {
            return;
        }
        if a.path().is_ident("allow")
            || a.path().is_ident("expect")
            || a.path().is_ident("cfg_attr")
        {
            self.violations.insert(path_text(a.path()));
        }
        if a.path().is_ident("cfg")
            && let syn::Meta::List(list) = &a.meta
            && is_platform(list.tokens.clone())
        {
            self.violations.insert("platform cfg".into());
        }
    }
    fn visit_expr_unsafe(&mut self, _: &'ast syn::ExprUnsafe) {
        if !self.external {
            self.violations.insert("unsafe".into());
        }
    }
    fn visit_signature(&mut self, s: &'ast syn::Signature) {
        if !self.external && s.unsafety.is_some() {
            self.violations.insert("unsafe".into());
        }
        visit::visit_signature(self, s)
    }
}
pub(super) fn violations(file: &syn::File, external: bool) -> BTreeSet<String> {
    let mut policy = Policy {
        external,
        ..Policy::default()
    };
    // Collect aliases before checking uses, including imports below the implementation.
    for item in &file.items {
        if let syn::Item::Use(u) = item {
            policy.visit_item_use(u)
        }
    }
    policy.visit_file(file);
    policy.violations
}
