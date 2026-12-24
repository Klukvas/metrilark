//! Cargo extern bindings are identities, not trusted spellings.
mod support;
use support::Workspace;

fn prepare_registry_rename(kind: &str, binding: &str) -> Workspace {
    let fixture = Workspace::new();
    fixture.write(
        "Cargo.toml",
        "[workspace]\nmembers=[\"crates/core\",\"crates/safe\"]\nresolver=\"3\"\n",
    );
    fixture.write("crates/safe/Cargo.toml", "[package]\nname=\"fixture-safe\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\ntracing={version=\"=0.1.44\",default-features=false,features=[\"std\"]}\n");
    fixture.write(
        "crates/safe/src/lib.rs",
        "pub fn start() { tracing::info!(\"safe\"); }",
    );
    let (section, optional, features) = match kind {
        "target" => ("[target.'cfg(target_os=\"none\")'.dependencies]", "", ""),
        "optional" => (
            "[dependencies]",
            ",optional=true",
            "[features]\nhijack=[\"dep:log\"]\n",
        ),
        _ => ("[dependencies]", "", ""),
    };
    let features = features.replace("dep:log", &format!("dep:{binding}"));
    fixture.write("crates/core/Cargo.toml", &format!("[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n{features}{section}\n{binding}={{package=\"tracing\",version=\"=0.1.44\",default-features=false,features=[\"std\"]{optional}}}\n"));
    let attr = match kind {
        "target" => "#[cfg(target_os=\"none\")]",
        "optional" => "#[cfg(feature=\"hijack\")]",
        _ => "",
    };
    fixture.write(
        "crates/core/src/lib.rs",
        &format!("{attr} pub fn bad(value:&str) {{ ::{binding}::warn!(\"bad {{value}}\"); }}"),
    );
    generate_fixture_lock(&fixture);
    fixture
}

/// The version of `name` in the workspace's Cargo.lock. The fixtures resolve
/// offline, so they can only use packages the workspace already fetched; a
/// version pinned here by hand is in the cache only on a machine that once
/// built it. Two locked versions of `name` would leave the choice to the
/// order of the lock file, so that fails here by name.
fn workspace_locked_version(name: &str) -> String {
    let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Cargo.lock"))
        .expect("workspace Cargo.lock");
    let entry = format!("name = \"{name}\"\nversion = \"");
    let versions: Vec<&str> = lock
        .match_indices(&entry)
        .filter_map(|(start, _)| lock[start + entry.len()..].split('"').next())
        .collect();
    assert!(
        versions.len() == 1,
        "the workspace Cargo.lock must hold exactly one `{name}` package for the offline fixture, found {versions:?}"
    );
    versions[0].to_owned()
}

fn generate_fixture_lock(fixture: &Workspace) {
    let output = std::process::Command::new("cargo")
        .args(["generate-lockfile", "--offline", "--manifest-path"])
        .arg(fixture.0.join("Cargo.toml"))
        .output()
        .expect("owned fixture lock");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn real_tracing_renamed_to_log_is_not_a_trusted_foreign_macro() {
    let mut failures = Vec::new();
    for (kind, binding) in [
        ("normal", "log"),
        ("optional", "log"),
        ("target", "log"),
        ("normal", "std"),
        ("optional", "core"),
        ("target", "alloc"),
        ("normal", "sqlx"),
        ("optional", "sqlx"),
        ("target", "sqlx"),
    ] {
        let fixture = prepare_registry_rename(kind, binding);
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !stderr.contains("unsupported-cargo-binding")
            || !stderr.contains("Cargo.toml:")
        {
            failures.push(format!(
                "{kind}/{binding}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn custom_lib_names_and_builtin_hijacks_are_not_trusted_externs() {
    let mut failures = Vec::new();
    for (name, external) in ["log", "tracing", "std", "core", "alloc", "sqlx"]
        .into_iter()
        .flat_map(|name| [(name, false), (name, true)])
    {
        let fixture = Workspace::new();
        if external {
            fixture.write("Cargo.toml", "[workspace]\nmembers=[\"crates/core\"]\nexclude=[\"crates/unrelated\"]\nresolver=\"3\"\n");
        }
        fixture.write("crates/core/Cargo.toml", "[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\nunrelated={path=\"../unrelated\"}\n");
        fixture.write("crates/unrelated/Cargo.toml", &format!("[package]\nname=\"unrelated\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[lib]\nname=\"{name}\"\n"));
        fixture.write("crates/unrelated/src/lib.rs", "pub fn ordinary() {}");
        generate_fixture_lock(&fixture);
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !stderr.contains("unsupported-cargo-binding")
            || !stderr.contains("Cargo.toml:")
        {
            failures.push(format!(
                "{name}/external={external}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn canonical_registry_bindings_and_unrelated_type_aliases_are_supported() {
    let fixture = prepare_registry_rename("normal", "log");
    fixture.write("crates/core/Cargo.toml", "[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\nobserver={package=\"tracing\",version=\"=0.1.44\",default-features=false,features=[\"std\"]}\n");
    fixture.write(
        "crates/core/src/lib.rs",
        "use observer::Level; pub fn ordinary() {}",
    );
    generate_fixture_lock(&fixture);
    let output = fixture.audit_bounded();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=1 messages=1 catalog=1"));
    fixture.write("crates/core/Cargo.toml", &format!("[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\nsqlx={{version=\"={}\",default-features=false}}\n", workspace_locked_version("sqlx")));
    fixture.write("crates/core/src/lib.rs", "use sqlx as database; use database::query as lookup; pub fn ordinary() { let _ = sqlx::migrate!(\"migrations/postgres\"); let _ = ::sqlx::query!(\"SELECT 1\"); let _ = lookup!(\"SELECT 1\", { tracing::info!(\"safe\"); 1 }); }");
    generate_fixture_lock(&fixture);
    let output = fixture.audit_bounded();
    assert!(
        output.status.success(),
        "canonical SQLx: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=2 messages=1 catalog=1"));
    fixture.write("crates/core/Cargo.toml", "[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[dependencies]\nunrelated={path=\"../unrelated\"}\n");
    fixture.write("crates/unrelated/Cargo.toml", "[package]\nname=\"unrelated\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[lib]\nname=\"observer\"\n");
    fixture.write("crates/unrelated/src/lib.rs", "pub struct Type;");
    fixture.write(
        "crates/core/src/lib.rs",
        "use observer::Type; pub fn ordinary() {}",
    );
    generate_fixture_lock(&fixture);
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=1 messages=1 catalog=1"));
}
