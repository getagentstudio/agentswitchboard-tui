//! D175. Every production source is inspected, including nested modules.
use crate::{
    cargo_metadata_model::{read_metadata, workspace_root},
    portable_syntax::violations,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use syn::{Attribute, Expr, Item, Lit, Meta};
type Check = Result<(), Box<dyn std::error::Error>>;
fn sources(root: &Path, strict: bool, files: &mut BTreeSet<PathBuf>) -> Check {
    if root.symlink_metadata()?.is_symlink() {
        return Err(format!("symlink {}", root.display()).into());
    }
    if root.is_dir() {
        for entry in fs::read_dir(root)? {
            sources(&entry?.path(), strict, files)?
        }
    } else if root.is_file() && root.extension().is_some_and(|e| e == "rs") {
        files.insert(root.to_owned());
    } else if strict {
        return Err(format!("unexpected attachment {}", root.display()).into());
    }
    Ok(())
}
fn test_cfg(a: &Attribute) -> bool {
    a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|id| id == "test")
}
fn test_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|s| s.to_string_lossy().ends_with("_test.rs"))
}
fn attachments(file: &syn::File, path: &Path, found: &mut BTreeSet<PathBuf>) -> Check {
    for item in &file.items {
        let Item::Mod(module) = item else { continue };
        let guarded = module.attrs.iter().any(test_cfg);
        if !guarded && module.ident.to_string().ends_with("_test") {
            return Err("production attachment of test".into());
        }
        for attr in module.attrs.iter().filter(|a| a.path().is_ident("path")) {
            let Meta::NameValue(pair) = &attr.meta else {
                return Err("invalid path".into());
            };
            let Expr::Lit(value) = &pair.value else {
                return Err("path is not a literal".into());
            };
            let Lit::Str(name) = &value.lit else {
                return Err("not a filename".into());
            };
            let name = name.value();
            if !guarded
                || module.content.is_some()
                || name.contains(['/', '\\'])
                || name.contains("..")
                || !name.ends_with("_test.rs")
                || name == "_test.rs"
            {
                return Err(format!("invalid test attachment {name}").into());
            }
            let sibling = path.with_file_name(&name);
            if !found.insert(sibling) {
                return Err(format!("duplicate attachment {name}").into());
            }
        }
    }
    Ok(())
}
fn inspect_core(root: &Path) -> Check {
    let manifest: toml::Value = toml::from_str(&fs::read_to_string(root.join("Cargo.toml"))?)?;
    if root.join("build.rs").try_exists()?
        || manifest
            .get("package")
            .and_then(|p| p.get("build"))
            .is_some()
    {
        return Err("build script forbidden".into());
    }
    let mut files = BTreeSet::new();
    sources(&root.join("src"), true, &mut files)?;
    let mut attached = BTreeSet::new();
    let mut tests = BTreeSet::new();
    for path in files {
        if test_file(&path) {
            tests.insert(path);
            continue;
        }
        let parsed = syn::parse_file(&fs::read_to_string(&path)?)?;
        attachments(&parsed, &path, &mut attached)?;
        let bad = violations(&parsed, false);
        if !bad.is_empty() {
            return Err(format!("{}: {bad:?}", path.display()).into());
        }
    }
    if attached != tests {
        return Err(format!(
            "mismatched attachments {:?}",
            attached.symmetric_difference(&tests).collect::<Vec<_>>()
        )
        .into());
    }
    Ok(())
}
#[test]
fn production_core_sources_are_platform_free() -> Check {
    for package in [
        "agentstudio-link-core",
        "agentstudio-gateway-core",
        "agstui-projection",
        "agstui-driving-core",
    ] {
        inspect_core(&workspace_root().join("crates").join(package))?;
    }
    Ok(())
}
#[test]
fn external_endpoint_implementations_require_staged_authority() -> Check {
    for package in read_metadata(&workspace_root())?
        .members()
        .filter(|p| p.name != "agentstudio-gateway-core")
    {
        let root = package.manifest_path.parent().ok_or("missing crate root")?;
        let mut files = BTreeSet::new();
        for dir in ["src", "tests", "examples", "benches", "build.rs"] {
            let path = root.join(dir);
            if path.try_exists()? {
                sources(&path, false, &mut files)?
            }
        }
        for path in files {
            let file = syn::parse_file(&fs::read_to_string(&path)?)?;
            let bad = violations(&file, true);
            if !bad.is_empty() {
                return Err(format!("{}: {bad:?}", path.display()).into());
            }
        }
    }
    Ok(())
}
fn fixture(source: &str) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("Cargo.toml"), "[package]\nname='test'\n")?;
    fs::create_dir(dir.path().join("src"))?;
    fs::write(dir.path().join("src/lib.rs"), source)?;
    Ok(dir)
}
fn rejects(snippets: &[&str]) -> Check {
    for source in snippets {
        syn::parse_file(source)?;
        let dir = fixture(source)?;
        let reason = inspect_core(dir.path())
            .err()
            .ok_or_else(|| format!("accepted {source}"))?
            .to_string();
        if !reason.contains("lib.rs:") {
            return Err(format!("wrong failure for {source}: {reason}").into());
        }
    }
    Ok(())
}
#[test]
fn grouped_aliased_and_absolute_imports_are_inspected() -> Check {
    rejects(&[
        "use std::{env,fs};",
        "use ::std::fs as files;",
        "use std::{net::{TcpStream as S}};",
        "use std::net::TcpListener;",
        "use std::net::ToSocketAddrs;",
        "use tokio::{signal,net};",
        "use tokio::runtime as rt;",
        "use std::io::stderr;",
        "use std::time::Instant as Stamp;fn f(){Stamp::now();}",
        "use std as platform;fn f(){platform::fs::read(p);}",
    ])
}
#[test]
fn timer_thread_and_entropy_access_are_rejected() -> Check {
    rejects(&[
        "fn f(){SystemTime::now();}",
        "fn f(){std::time::Instant::now();}",
        "fn f(){tokio::time::interval(t);}",
        "fn f(){std::thread::spawn(job);}",
        "fn f(){tokio::spawn(job);}",
        "fn f(){sleep(t);}",
        "fn f(){Uuid::now_v7();}",
        "fn f(){uuid::Uuid::new_v4();}",
        "fn f(){CorrelationId::mint(ts);}",
        "fn f(){getrandom(buf);}",
        "fn f(){tokio::select!{_ = tokio::time::sleep(t)=>{}}}",
    ])
}
#[test]
fn filesystem_network_and_stdio_are_rejected() -> Check {
    rejects(&[
        "fn f(){::std::fs::read(p);}",
        "fn f(){std::env::var(k);}",
        "fn f(){std::process::exit(1);}",
        "use std::os::unix;",
        "fn f(){tokio::net::UdpSocket::bind(addr);}",
        "use tokio::process::Command;",
        "use tokio::fs;",
        "fn f(){std::net::TcpStream::connect(addr);}",
        "fn f(){print!(\"x\");}",
        "fn f(){eprint!(\"x\");}",
        "fn f(){println!(\"x\");}",
        "fn f(){eprintln!(\"x\");}",
        "fn f(){dbg!(x);}",
        "fn f(){stdout();}",
        "fn f(){stderr();}",
        "fn f(){stdin();}",
    ])
}
#[test]
fn path_queries_depend_on_the_receiver() -> Check {
    for method in [
        "exists",
        "try_exists",
        "metadata",
        "symlink_metadata",
        "read_dir",
        "canonicalize",
        "is_file",
        "is_dir",
        "is_symlink",
    ] {
        rejects(&[
            &format!("fn f(path:&std::path::Path){{path.{method}();}}"),
            &format!("fn f(){{let p=PathBuf::new();p.{method}();}}"),
            &format!("fn f(){{Path::{method}(p);}}"),
        ])?;
    }
    let good = fixture(
        "use std::{time::Duration,net::{IpAddr,Ipv4Addr,Ipv6Addr,SocketAddr}};fn f(dto:Dto,clock:LinkInstant){dto.metadata();sleep_for(clock);clock.sleep_until(t);}",
    )?;
    inspect_core(good.path())
}
#[test]
fn platform_cfg_inclusions_and_suppression_are_rejected() -> Check {
    rejects(&[
        r#"#[cfg(target_os="macos")]fn f(){}"#,
        "fn f(){cfg!(unix);}",
        "#[cfg_attr(test,path=\"bad.rs\")]mod x;",
        "fn f(){unsafe{work()}}",
        "unsafe trait Outside {}",
        "unsafe impl Outside for Host {}",
        "unsafe extern \"C\" {fn outside();}",
        r#"mod nested { #[path="runtime.rs"] mod host; }"#,
        "#[allow(dead_code)]fn f(){}",
        "#[expect(dead_code)]fn f(){}",
        "include!(\"x\");",
        "fn f(){include_str!(\"x\");}",
        "fn f(){include_bytes!(\"x\");}",
    ])
}
#[test]
fn only_guarded_sibling_test_attachments_are_exempt() -> Check {
    for source in [
        "#[path=\"foo_test.rs\"]mod foo;",
        "#[cfg(any(test,unix))]#[path=\"foo_test.rs\"]mod foo;",
        "#[cfg(test)]#[path=\"../foo_test.rs\"]mod foo;",
        "#[cfg(test)]#[path=\"foo.rs\"]mod foo;",
        "mod foo_test;",
        "",
    ] {
        let dir = fixture(source)?;
        fs::write(dir.path().join("src/foo_test.rs"), "fn f(){println!();}")?;
        if inspect_core(dir.path()).is_ok() {
            return Err(format!("accepted {source}").into());
        }
    }
    let dir = fixture("mod nested;")?;
    let child = dir.path().join("src/nested");
    fs::create_dir(&child)?;
    fs::write(
        child.join("mod.rs"),
        r#"#[cfg(test)]#[path="foo_test.rs"]pub(crate) mod unit;#[cfg(test)]#[path="foo_hegel_test.rs"]pub(super) mod histories;"#,
    )?;
    for name in ["foo_test.rs", "foo_hegel_test.rs"] {
        fs::write(child.join(name), "fn test_helper(){println!();}")?
    }
    inspect_core(dir.path())
}
#[test]
fn rejects_build_hooks_and_unexpected_files() -> Check {
    for name in ["build.rs", "src/x.txt"] {
        let dir = fixture("")?;
        fs::write(dir.path().join(name), "")?;
        if inspect_core(dir.path()).is_ok() {
            return Err("unexpected acceptance".into());
        }
    }
    let dir = fixture("")?;
    fs::write(dir.path().join("Cargo.toml"), "[package]\nbuild='hook.rs'")?;
    if inspect_core(dir.path()).is_ok() {
        return Err("unexpected acceptance".into());
    }
    Ok(())
}
#[cfg(unix)]
#[test]
fn rejects_symlinked_sources() -> Check {
    let dir = fixture("")?;
    std::os::unix::fs::symlink("lib.rs", dir.path().join("src/hidden.rs"))?;
    if inspect_core(dir.path()).is_ok() {
        return Err("unexpected acceptance".into());
    }
    Ok(())
}
#[test]
fn staged_trait_guard_rejects_qualified_generic_and_aliased_implementations() -> Check {
    for name in ["CentralEndpointTarget", "SessionEndpointResolver"] {
        for prefix in [
            "",
            "#[cfg(test)]",
            r#"#[cfg(not(feature="staged-authority"))]"#,
        ] {
            let source = format!("{prefix} impl<T> ports::{name} for Target<T>{{}}");
            if violations(&syn::parse_file(&source)?, true).is_empty() {
                return Err(format!("accepted {source}").into());
            }
        }
        let alias = format!("use ports::{name} as Port;impl Port for Target{{}}");
        if violations(&syn::parse_file(&alias)?, true).is_empty() {
            return Err(format!("accepted {alias}").into());
        }
        let gated =
            format!(r#"#[cfg(feature="staged-authority")]impl ports::{name} for Target{{}}"#);
        if !violations(&syn::parse_file(&gated)?, true).is_empty() {
            return Err(format!("refused {gated}").into());
        }
    }
    Ok(())
}
