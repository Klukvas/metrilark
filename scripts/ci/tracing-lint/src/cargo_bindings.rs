//! The finite macro-origin catalog assumes canonical crates.io externs.
//! Cargo renames/custom lib targets must not impersonate those identities.

use metrilark_tracing_lint::origin;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Error = Box<dyn std::error::Error>;
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

fn trusted(name: &str) -> bool {
    origin::NAMESPACES.contains(&name)
}
fn builtin(name: &str) -> bool {
    ["std", "core", "alloc"].contains(&name)
}
fn library(target: &Value) -> bool {
    target["kind"].as_array().is_some_and(|kinds| {
        kinds.iter().any(|kind| {
            matches!(
                kind.as_str(),
                Some("lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro")
            )
        })
    })
}
fn reject(owner: &Value, name: &str, actual: &str) -> Error {
    format!(
        "{}:1:1: unsupported-cargo-binding: trusted extern {name} resolves to {actual}",
        owner["manifest_path"].as_str().unwrap_or("Cargo.toml")
    )
    .into()
}

pub(crate) fn validate(metadata: &Value) -> Result<(), Error> {
    let packages: BTreeMap<_, _> = metadata["packages"]
        .as_array()
        .ok_or("metadata packages")?
        .iter()
        .map(|package| Ok((package["id"].as_str().ok_or("package id")?, package)))
        .collect::<Result<_, Error>>()?;
    let members: BTreeSet<_> = metadata["workspace_members"]
        .as_array()
        .ok_or("metadata workspace members")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for id in &members {
        let owner = packages.get(id).ok_or("workspace package identity")?;
        // A local lib can also enter the extern prelude (including its own
        // package's bins), without a dependency key bearing that lib's name.
        for target in owner["targets"].as_array().ok_or("package targets")? {
            let name = target["name"].as_str().ok_or("target name")?;
            if library(target) && trusted(name) {
                return Err(reject(owner, name, "local workspace library target"));
            }
        }
        // Declarations cover every optional/target-specific binding, even if
        // not selected by the host. Unknown type/dependency aliases stay legal.
        for dependency in owner["dependencies"]
            .as_array()
            .ok_or("package dependencies")?
        {
            let package = dependency["name"].as_str().ok_or("dependency name")?;
            let name = dependency["rename"]
                .as_str()
                .unwrap_or(package)
                .replace('-', "_");
            if trusted(&name)
                && (builtin(&name)
                    || package != name
                    || dependency["source"].as_str() != Some(CRATES_IO))
            {
                return Err(reject(owner, &name, package));
            }
        }
    }
    // Cargo's resolved dep.name is the actual extern name, including custom
    // [lib].name and renames. Check the package and real lib target together.
    for node in metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("metadata resolve nodes")?
    {
        let id = node["id"].as_str().ok_or("resolve package id")?;
        if !members.contains(id) {
            continue;
        }
        let owner = packages.get(id).ok_or("resolved owner")?;
        for dependency in node["deps"].as_array().ok_or("resolved dependencies")? {
            let name = dependency["name"].as_str().ok_or("extern name")?;
            if !trusted(name) {
                continue;
            }
            let actual = packages
                .get(dependency["pkg"].as_str().ok_or("resolved dependency id")?)
                .ok_or("resolved dependency package")?;
            let canonical = !builtin(name)
                && actual["name"].as_str() == Some(name)
                && actual["source"].as_str() == Some(CRATES_IO)
                && actual["targets"].as_array().is_some_and(|targets| {
                    targets
                        .iter()
                        .any(|target| library(target) && target["name"].as_str() == Some(name))
                });
            if !canonical {
                return Err(reject(
                    owner,
                    name,
                    actual["name"].as_str().unwrap_or("unknown package"),
                ));
            }
        }
    }
    Ok(())
}
