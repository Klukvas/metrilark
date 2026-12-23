use crate::origin::{self, Origin};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
pub(crate) struct Bindings {
    aliases: BTreeMap<String, String>,
    frozen: BTreeMap<String, Result<String, &'static str>>,
    frozen_namespace: BTreeMap<String, Result<String, &'static str>>,
    ambiguous: BTreeSet<String>,
    qualified_ambiguous: BTreeSet<String>,
    declared_here: BTreeSet<String>,
    modules: BTreeSet<String>,
}

impl Bindings {
    pub fn child_block(&self) -> Self {
        let mut child = self.clone();
        // Rust imports capture the declaration scope, not the later call scope.
        // Freeze against the complete parent scope before collecting local items.
        let canonical = |result: Result<String, &'static str>| {
            result.and_then(|path| {
                if ["self::", "super::", "crate::"]
                    .iter()
                    .any(|prefix| path.starts_with(prefix))
                {
                    Err("unsupported-import")
                } else {
                    Ok(format!("::{}", path.trim_start_matches("::")))
                }
            })
        };
        child.frozen = self
            .aliases
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    canonical(self.resolve(std::slice::from_ref(name), false)),
                )
            })
            .collect();
        // A macro-only import and its type/module namespace can have distinct
        // origins. Freeze both, including an ambiguous namespace failure, so
        // another alias or deeper block cannot erase that failure.
        child.frozen_namespace = self
            .aliases
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    canonical(self.resolve_in_namespace(std::slice::from_ref(name), false, true)),
                )
            })
            .collect();
        child.declared_here.clear();
        child
    }
    pub fn module(&mut self, name: String) {
        self.modules.insert(name);
    }
    pub fn import(&mut self, name: String, path: String, conditional: bool) {
        if self.declared_here.insert(name.clone()) {
            self.ambiguous.remove(&name);
        } else if self.aliases.get(&name).is_some_and(|prior| *prior != path) {
            self.ambiguous.insert(name.clone());
        }
        if conditional {
            self.ambiguous.insert(name.clone());
        }
        // A new macro-only import need not shadow an inherited type/module
        // namespace with the same spelling. Until those namespaces are fully
        // modeled, qualified calls through any replaced capture fail closed.
        if self.frozen.remove(&name).is_some() {
            self.qualified_ambiguous.insert(name.clone());
        }
        self.aliases.insert(name, path);
    }
    pub fn resolve(&self, names: &[String], absolute: bool) -> Result<String, &'static str> {
        self.resolve_in_namespace(names, absolute, false)
    }
    fn resolve_in_namespace(
        &self,
        names: &[String],
        mut absolute: bool,
        namespace: bool,
    ) -> Result<String, &'static str> {
        let mut path = names.join("::");
        let mut applied = BTreeSet::new();
        for _ in 0..64 {
            if path.len() > 4096 {
                return Err("unsupported-import");
            }
            if let Some(external) = path.strip_prefix("::") {
                absolute = true;
                path = external.to_owned();
            }
            let (root, suffix) = path
                .split_once("::")
                .map_or((path.as_str(), ""), |(root, rest)| (root, rest));
            if absolute {
                return Ok(format!("::{path}"));
            }
            let qualified = namespace || !suffix.is_empty();
            if qualified && self.modules.contains(root) {
                return Err("unsupported-macro-origin");
            }
            if qualified && self.qualified_ambiguous.contains(root) {
                return Err("unsupported-import");
            }
            let captures = if qualified {
                &self.frozen_namespace
            } else {
                &self.frozen
            };
            if let Some(frozen) = captures.get(root) {
                let frozen = frozen.as_ref().map_err(|rule| *rule)?;
                return Ok(if suffix.is_empty() {
                    frozen.clone()
                } else {
                    format!("{frozen}::{suffix}")
                });
            }
            let Some(alias) = self.aliases.get(root) else {
                return Ok(path);
            };
            // A known imported macro binds only the macro namespace. Thus
            // `use log::log; log!()` resolves once, while log::log! still
            // names the external crate and never grows log::log::log::... .
            if self.ambiguous.contains(root) {
                return Err("unsupported-import");
            }
            if qualified && origin::classify(alias) != Origin::Unknown {
                return Ok(path);
            }
            if !applied.insert(root.to_owned()) {
                return Err("unsupported-import");
            }
            let next = if suffix.is_empty() {
                alias.clone()
            } else {
                format!("{alias}::{suffix}")
            };
            if next == path {
                return Ok(path);
            }
            path = next;
        }
        Err("unsupported-import")
    }
    pub fn approved_names(&self) -> BTreeSet<String> {
        self.aliases
            .keys()
            .filter(|name| {
                self.resolve(&[(*name).clone()], false).is_ok_and(|path| {
                    origin::classify(&path) != Origin::Unknown
                        || origin::NAMESPACES.contains(&path.as_str())
                })
            })
            .cloned()
            .collect()
    }
}
