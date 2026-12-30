use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use workspace_architecture_check::scan_workspace;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui-rs")
}
use super::cargo_metadata_model::{CargoMetadata, DependencyKind, read_metadata, workspace_root};
use super::manifest_standards::valid_member_license;
#[derive(Deserialize)]
struct Manifest {
    package: Settings,
    lints: Lints,
}
#[derive(Deserialize)]
struct Settings {
    autotests: bool,
}
#[derive(Deserialize)]
struct Lints {
    workspace: bool,
}

#[test]
fn ui_rs_crate_layer_boundaries() {
    let root = read_metadata(&workspace_root()).unwrap();
    let driving_core = root
        .members()
        .find(|p| p.name == "agstui-driving-core")
        .unwrap();
    for dep in &driving_core.dependencies {
        if dep.kind != Some(DependencyKind::Dev) {
            assert!(
                !matches!(
                    dep.name.as_str(),
                    "opentui"
                        | "opencode-tui"
                        | "opencode-tui-ui"
                        | "opencode-plugin"
                        | "opencode-plugin-abi"
                        | "agstui-native-ui"
                        | "agstui-switchboard-plugin"
                        | "agstui-opencode-transport"
                ),
                "agstui-driving-core depends on {}",
                dep.name
            );
        }
    }
    let output = Command::new("cargo")
        .current_dir(workspace().parent().unwrap())
        .args([
            "metadata",
            "--manifest-path",
            "ui-rs/Cargo.toml",
            "--format-version",
            "1",
            "--locked",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: CargoMetadata = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(metadata.workspace_members.len(), 3);
    let mut checked = BTreeSet::new();
    for package in &metadata.packages {
        if matches!(package.name.as_str(), "opencode-tui" | "opencode-plugin") {
            let node = metadata
                .resolve
                .nodes
                .iter()
                .find(|n| n.id == package.id)
                .unwrap();
            assert!(
                !node
                    .features
                    .iter()
                    .any(|f| matches!(f.as_str(), "ts" | "script")),
                "{} {:?}",
                package.name,
                node.features
            );
            checked.insert(package.name.as_str());
        }
        assert!(!package.name.starts_with("psychoscript"));
        if !metadata.workspace_members.contains(&package.id) {
            continue;
        }
        assert!(
            valid_member_license(package.license.as_deref(), package.license_file.as_deref()),
            "{}: expected Apache-2.0 without license-file",
            package.name
        );
        let manifest: Manifest =
            toml::from_str(&fs::read_to_string(&package.manifest_path).unwrap()).unwrap();
        assert!(
            !manifest.package.autotests && manifest.lints.workspace,
            "{}",
            package.name
        );
        let deps: BTreeSet<_> = package
            .dependencies
            .iter()
            .filter(|d| d.kind != Some(DependencyKind::Dev))
            .map(|d| d.name.as_str())
            .collect();
        assert!(!deps.contains("ring"));
        match package.name.as_str() {
            "agstui-switchboard-plugin" => assert_eq!(
                deps,
                BTreeSet::from([
                    "opencode-plugin-abi",
                    "state-machine-core",
                    "agstui-driving-core",
                    "agstui-projection",
                    "agentstudio-gateway-contract"
                ])
            ),
            "agstui-opencode-transport" => {
                for forbidden in [
                    "agstui-switchboard-plugin",
                    "agstui-native-ui",
                    "opentui",
                    "opencode-plugin",
                    "opencode-tui",
                    "opencode-tui-ui",
                    "local-peer-auth",
                ] {
                    assert!(!deps.contains(forbidden), "{forbidden}");
                }
            }
            "agstui-native-ui" => {
                assert!(deps.contains("opencode-tui") && deps.contains("opencode-plugin"));
                for forbidden in [
                    "agentstudio-link-quiche",
                    "agentstudio-router-broker",
                    "security-framework",
                    "keyring",
                    "reqwest",
                    "aws-lc-rs",
                    "boring",
                ] {
                    assert!(!deps.contains(forbidden), "{forbidden}");
                }
            }
            name => panic!("unclassified UI crate {name}"),
        }
    }
    assert_eq!(checked, BTreeSet::from(["opencode-tui", "opencode-plugin"]));
}

fn check_source(path: &Path, native_src: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = fs::read_to_string(path)?;
    let syntax = syn::parse_file(&source)?;
    if let Ok(relative) = path.strip_prefix(native_src) {
        check_native_calls(relative, &syntax)?;
    }
    let mut policy = Purity {
        env_allowed: ["main.rs", "process_hardening.rs", "cli_arguments.rs"]
            .iter()
            .any(|file| path == native_src.join(file)),
        clock_allowed: path == native_src.join("system_link_clock.rs"),
        violations: vec![],
    };
    syn::visit::Visit::visit_file(&mut policy, &syntax);
    if !policy.violations.is_empty() {
        return Err(format!("{}: {:?}", path.display(), policy.violations).into());
    }
    Ok(())
}

const LAYOUT_OWNERS: &[&str] = &[
    "chat_recovery.rs",
    "slash_commands.rs",
    "notices/delivery_notices.rs",
    "host_commands.rs",
];
const KEY_OWNERS: &[&str] = &[
    "shell_assembly.rs",
    "prompt_wait.rs",
    "session_picker_view.rs",
    "attachment_editor.rs",
];

#[derive(Default)]
struct NativeCalls {
    hooks: BTreeSet<String>,
    sends_toast: bool,
}

impl NativeCalls {
    fn record_call(&mut self, method: &syn::Ident, on_toasts: bool) {
        match method.to_string().trim_start_matches("r#") {
            name @ ("on_layout_changed" | "on_key_capture") => {
                self.hooks.insert(name.to_owned());
            }
            "show" | "error" if on_toasts => self.sends_toast = true,
            _ => {}
        }
    }

    // Macro bodies can be arbitrary token trees, including nested calls in select! arms.
    fn macro_calls(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::{Delimiter, TokenTree};
        let mut previous = None;
        let mut receiver = None;
        let mut tokens = tokens.into_iter().peekable();
        while let Some(token) = tokens.next() {
            match &token {
                TokenTree::Group(group) => self.macro_calls(group.stream()),
                TokenTree::Ident(name)
                    if matches!(&previous, Some(TokenTree::Punct(p)) if p.as_char() == '.')
                        && matches!(tokens.peek(), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis) =>
                {
                    self.record_call(
                        name,
                        matches!(&receiver, Some(TokenTree::Ident(id)) if id == "toasts"),
                    );
                }
                _ => {}
            }
            receiver = previous;
            previous = Some(token);
        }
    }
}

impl<'ast> syn::visit::Visit<'ast> for NativeCalls {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs = match item {
            syn::Item::Mod(module) => &module.attrs,
            syn::Item::Fn(function) => &function.attrs,
            syn::Item::Impl(block) => &block.attrs,
            _ => return syn::visit::visit_item(self, item),
        };
        if !attrs.iter().any(|attr| {
            attr.path().is_ident("test")
                || (attr.path().is_ident("cfg")
                    && attr.parse_args::<syn::Ident>().is_ok_and(|id| id == "test"))
        }) {
            syn::visit::visit_item(self, item);
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let mut receiver = call.receiver.as_ref();
        while let syn::Expr::Paren(paren) = receiver {
            receiver = &paren.expr;
        }
        let on_toasts = matches!(receiver, syn::Expr::Field(field)
            if matches!(&field.member, syn::Member::Named(name) if name == "toasts"));
        self.record_call(&call.method, on_toasts);
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_calls(mac.tokens.clone());
    }
}

fn check_native_calls(relative: &Path, syntax: &syn::File) -> Result<(), String> {
    let mut calls = NativeCalls::default();
    syn::visit::Visit::visit_file(&mut calls, syntax);
    if calls.sends_toast && relative != Path::new("notices/toast_notices.rs") {
        return Err(format!(
            "{}: send through toast_notices",
            relative.display()
        ));
    }
    for (hook, owners) in [
        ("on_layout_changed", LAYOUT_OWNERS),
        ("on_key_capture", KEY_OWNERS),
    ] {
        if calls.hooks.contains(hook) != owners.iter().any(|owner| relative == Path::new(owner)) {
            return Err(format!(
                "{}: {hook} owner mismatch (shrink only)",
                relative.display()
            ));
        }
    }
    Ok(())
}

#[test]
fn native_calls_reject_new_owners_and_stale_exceptions() {
    for (owner, call) in [
        ("notices/toast_notices.rs", "tui.toasts.show(options)"),
        ("notices/toast_notices.rs", "(ui.toasts).error(err)"),
        (
            "notices/toast_notices.rs",
            "outer!(inner!(ui.toasts.error(err)))",
        ),
        ("chat_recovery.rs", "app.on_layout_changed(callback)"),
        (
            "notices/delivery_notices.rs",
            "app.on_layout_changed(callback)",
        ),
        ("prompt_wait.rs", "app.on_key_capture(callback)"),
    ] {
        let syntax = syn::parse_file(&format!("fn run() {{ {call}; }}")).unwrap();
        check_native_calls(Path::new(owner), &syntax).unwrap();
        if let Some(old_path) = owner.strip_prefix("notices/") {
            assert!(check_native_calls(Path::new(old_path), &syntax).is_err());
        }
        assert!(
            check_native_calls(&Path::new("nested").join(owner), &syntax).is_err(),
            "{call}"
        );
    }
    let clean = syn::parse_file("fn run() { ui.toasts.current(); } #[cfg(test)] mod tests { fn run() { ui.toasts.error(err); } }").unwrap();
    check_native_calls(Path::new("new.rs"), &clean).unwrap();
    assert!(check_native_calls(Path::new("prompt_wait.rs"), &clean).is_err());
}

fn forbidden_literal(tokens: proc_macro2::TokenStream, forbidden: &[&str]) -> Option<String> {
    use proc_macro2::TokenTree;
    tokens.into_iter().find_map(|token| match token {
        TokenTree::Group(group) => forbidden_literal(group.stream(), forbidden),
        TokenTree::Literal(literal) => {
            let value = syn::parse_str::<syn::LitStr>(&literal.to_string())
                .ok()?
                .value();
            forbidden
                .iter()
                .any(|needle| value.contains(needle))
                .then_some(value)
        }
        _ => None,
    })
}

fn check_literals(file: &str, needles: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let source = fs::read_to_string(workspace().join("crates").join(file))?;
    if let Some(value) = forbidden_literal(source.parse()?, needles) {
        return Err(format!("{file}: forbidden literal {value:?}").into());
    }
    Ok(())
}

#[test]
fn folder_dialog_does_not_grab_choice_commands() {
    let commands = ["model.list", "agent.list", "prompt.skills"];
    for command in commands {
        let regression = format!(r#"matches!(key, Some("{command}"))"#);
        assert_eq!(
            forbidden_literal(regression.parse().unwrap(), &commands).as_deref(),
            Some(command)
        );
    }
    check_literals("agstui-switchboard-plugin/src/folder_dialog.rs", &commands).unwrap();
}

#[test]
fn page_steps_does_not_emit_debug_notices() {
    let formats = ["{notice:?}", "{notice:#?}"];
    let regression = r#"refusal(409, &format!("{notice:?}"))"#;
    assert!(forbidden_literal(regression.parse().unwrap(), &formats).is_some());
    check_literals("agstui-opencode-transport/src/page_steps.rs", &formats).unwrap();
}

struct Purity {
    env_allowed: bool,
    clock_allowed: bool,
    violations: Vec<String>,
}
impl Purity {
    fn check(&mut self, path: String) {
        let parts: Vec<_> = path.split("::").collect();
        let pair = |a, b| parts.windows(2).any(|w| w == [a, b]);
        if pair("SystemTime", "now")
            || pair("Instant", "now")
            || pair("time", "sleep")
            || pair("thread", "sleep")
            || parts.contains(&"ring")
            || (!self.clock_allowed
                && (parts.contains(&"clock_gettime") || pair("futures_timer", "Delay")))
            || (!self.env_allowed && pair("std", "env"))
        {
            self.violations.push(path);
        }
    }
    fn macro_paths(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::TokenTree;
        let mut path = String::new();
        for token in tokens {
            match token {
                TokenTree::Ident(name) => {
                    if !path.ends_with("::") {
                        path.clear();
                    }
                    path.push_str(&name.to_string());
                    self.check(path.clone());
                }
                TokenTree::Punct(p) if p.as_char() == ':' => path.push(':'),
                TokenTree::Group(group) => {
                    path.clear();
                    self.macro_paths(group.stream());
                }
                _ => path.clear(),
            }
        }
    }
    fn imports(&mut self, prefix: &str, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(p) => self.imports(&format!("{prefix}{}::", p.ident), &p.tree),
            syn::UseTree::Group(g) => {
                for item in &g.items {
                    self.imports(prefix, item);
                }
            }
            syn::UseTree::Name(n) => self.check(format!("{prefix}{}", n.ident)),
            syn::UseTree::Rename(n) => self.check(format!("{prefix}{}", n.ident)),
            syn::UseTree::Glob(_) => self.check(prefix.into()),
        }
    }
}
impl<'ast> syn::visit::Visit<'ast> for Purity {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_paths(mac.tokens.clone());
        syn::visit::visit_macro(self, mac);
    }
    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.check(
            path.segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::"),
        );
        syn::visit::visit_path(self, path);
    }
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.imports("", &item.tree);
    }
}

fn check_tree(path: &Path, native_src: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_symlink() {
        return Err(format!("symlink at {}", path.display()).into());
    }
    if kind.is_dir() {
        return fs::read_dir(path)?
            .map(|e| check_tree(&e?.path(), native_src))
            .sum();
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid source filename")?;
    if name.ends_with(".rs") && !name.ends_with("_test.rs") {
        check_source(path, native_src)?;
        return Ok(1);
    }
    Ok(0)
}

#[test]
fn ui_rs_di_purity_and_no_direct_ring() {
    let crates = workspace().join("crates");
    let native_src = crates.join("agstui-native-ui/src");
    for owner in LAYOUT_OWNERS.iter().chain(KEY_OWNERS) {
        assert!(
            native_src.join(owner).is_file(),
            "remove stale hook owner {owner}"
        );
    }
    for package in fs::read_dir(crates).unwrap() {
        let package = package.unwrap();
        let kind = package.file_type().unwrap();
        assert!(
            !kind.is_symlink(),
            "symlink at {}",
            package.path().display()
        );
        if kind.is_dir() {
            assert!(check_tree(&package.path().join("src"), &native_src).unwrap() > 0);
        }
    }
}

#[test]
fn ui_rs_forbidden_paths_include_nested_macro_arguments() {
    for path in [
        "std::thread::sleep",
        "thread::sleep",
        "tokio::time::sleep",
        "time::sleep",
        "SystemTime::now",
        "Instant::now",
        "ring",
        "rustix::time::clock_gettime",
        "clock_gettime",
        "futures_timer::Delay",
    ] {
        for body in [
            format!("{path}();"),
            format!("tokio::select! {{ _ = outer!({path}()) => {{}} }}"),
        ] {
            let syntax = syn::parse_file(&format!("fn example() {{ {body} }}")).unwrap();
            let mut policy = Purity {
                env_allowed: false,
                clock_allowed: false,
                violations: vec![],
            };
            syn::visit::Visit::visit_file(&mut policy, &syntax);
            assert!(policy.violations.iter().any(|p| p == path), "{body}");
        }
    }
}

#[test]
fn ui_rs_nested_source_cannot_borrow_the_clock_exception() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(
        nested.join("system_link_clock.rs"),
        "fn read() { clock_gettime(); }",
    )
    .unwrap();
    assert!(
        check_tree(dir.path(), dir.path())
            .unwrap_err()
            .to_string()
            .contains("clock_gettime")
    );
}

#[cfg(unix)]
#[test]
fn ui_rs_refuses_nested_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
    assert!(
        check_tree(dir.path(), dir.path())
            .unwrap_err()
            .to_string()
            .contains("symlink at")
    );
}

#[test]
#[ignore = "requires cargo-modules 0.28.0"]
fn ui_rs_module_cycles_are_zero() {
    let scan = scan_workspace(
        &workspace().canonicalize().unwrap(),
        std::num::NonZeroUsize::MIN,
    )
    .unwrap();
    assert_eq!(scan.packages.len(), 3);
    for (package, graphs) in scan.packages {
        assert!(!graphs.is_empty());
        for graph in graphs {
            assert_eq!(
                graph.cycle_components(),
                Vec::<Vec<String>>::new(),
                "{package}"
            );
        }
    }
}
