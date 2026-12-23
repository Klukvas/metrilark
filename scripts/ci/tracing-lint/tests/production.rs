//! Real CLI entrypoint against tiny local Cargo workspaces, without compiling them.

mod support;
use support::Workspace;

#[test]
fn auto_and_explicit_binary_roots_cannot_bypass_the_real_cli() {
    for explicit in [false, true] {
        let fixture = Workspace::new();
        let path = if explicit {
            "crates/core/custom/secondary.rs"
        } else {
            "crates/core/src/bin/secondary.rs"
        };
        if explicit {
            fixture.write("crates/core/Cargo.toml", "[package]\nname = \"fixture-core\"\nversion = \"0.0.0\"\nedition = \"2024\"\n[[bin]]\nname = \"secondary\"\npath = \"custom/secondary.rs\"\n");
        }
        fixture.write(path, "fn main() { tracing::info!(\"bad {value}\"); }\n");
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "binary root was not audited: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            stderr.contains("secondary.rs:1:") && stderr.contains("tracing-message"),
            "{stderr}"
        );
    }
}

#[test]
fn static_include_is_audited_and_dynamic_include_is_fail_closed() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "include!(\"included.rs\"); pub fn start() { tracing::info!(\"safe\"); }\n",
    );
    fixture.write(
        "crates/core/src/included.rs",
        "pub fn hidden() { tracing::warn!(\"bad {value}\"); }\n",
    );
    let output = fixture.audit();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "include input was not audited: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("included.rs:1:") && stderr.contains("tracing-message"),
        "{stderr}"
    );
    fixture.write("crates/core/src/lib.rs", "use tracing::warn as note; include!(\"included.rs\"); pub fn start() { tracing::info!(\"safe\"); }\n");
    fixture.write(
        "crates/core/src/included.rs",
        "pub fn hidden() { note!(\"bad {value}\"); }\n",
    );
    let output = fixture.audit();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("tracing-message"),
        "include inherits lexical imports: {stderr}"
    );
    fixture.write(
        "crates/core/src/lib.rs",
        "include!(concat!(\"included\", \".rs\")); pub fn start() { tracing::info!(\"safe\"); }\n",
    );
    let output = fixture.audit();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("unsupported-include"),
        "{stderr}"
    );
}

#[test]
fn cargo_inventory_has_a_nonempty_positive_control() {
    let output = Workspace::new().audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("sources=1 macros=1 messages=1 catalog=1")
    );
}

#[test]
fn local_macro_aliases_are_resolved_or_rejected_explicitly() {
    let mut failures = Vec::new();
    for code in [
        "use tracing as t; use self::t::info as note; pub fn bad(value:&str) { note!(\"bad {value}\"); }",
        "use tracing as t; pub fn bad(value:&str) { self::t::warn!(\"bad {value}\"); }",
        "mod nested { use tracing as t; use self::t::info as note; pub fn bad(value:&str) { note!(\"bad {value}\"); } }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ tracing::info!(\"safe\"); }}"),
        );
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !(stderr.contains("unsupported-import") || stderr.contains("tracing-message"))
            || !stderr.contains("lib.rs:1:")
        {
            failures.push(format!(
                "{code}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn block_local_external_modules_do_not_escape_inventory() {
    for body in [
        "#[path=\"hidden.rs\"] mod hidden; hidden::bad(value);",
        "let _ = format!(\"{}\", { #[path=\"hidden.rs\"] mod hidden; hidden::bad(value); \"x\" });",
    ] {
        let fixture = Workspace::new();
        fixture.write("crates/core/src/lib.rs", &format!("pub fn invoke(value:&str) {{ {body} }} pub fn start() {{ tracing::info!(\"safe\"); }}"));
        fixture.write(
            "crates/core/src/hidden.rs",
            "pub fn bad(value:&str) { tracing::info!(\"bad {value}\"); }",
        );
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success()
                && (stderr.contains("unsupported-module") || stderr.contains("tracing-message"))
                && stderr.contains(".rs:1:"),
            "{} {} {stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn raw_protected_fields_are_rejected_by_the_real_cli() {
    for code in [
        "pub fn bad(value:&str) { tracing::warn!(r#message = value); }",
        "pub fn bad(value:&str) { tracing::warn!(r#error = format_args!(\"{value}\"), \"safe\"); }",
        "pub fn bad(value:&str) { tracing::warn!(r#reason = format!(\"{value}\"), \"safe\"); }",
        "use r#tracing as r#t; pub fn bad(value:&str) { r#t::r#info!(\"bad {value}\"); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ tracing::info!(\"safe\"); }}"),
        );
        let result = fixture.audit();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !result.status.success()
                && stderr.contains("tracing-message")
                && stderr.contains("lib.rs:1:"),
            "{} {stderr}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
}

#[test]
fn external_same_name_import_resolution_terminates_with_positive_audit() {
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "use log::log; pub fn ordinary() { log!(log::Level::INFO, \"external\"); log::warn!(\"external\"); } pub fn start() { tracing::info!(\"safe\"); }");
    let result = fixture.audit_bounded();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("macros=1 messages=1 catalog=1"));
}

#[test]
fn closed_macro_origins_reject_unknown_shadowed_and_conditional_invocations() {
    let mut failures = Vec::new();
    for code in [
        "mod m { pub(crate) use tracing::info as note; } pub fn bad(v:&str) { m::note!(\"bad {v}\"); }",
        "mod m { pub(crate) use tracing::info as note; } use m::note as renamed; pub fn bad(v:&str) { renamed!(\"bad {v}\"); }",
        "mod m { pub(crate) use tracing::info as note; } pub fn bad(v:&str) { format!(\"{}\", { m::note!(\"bad {v}\"); \"x\" }); }",
        "mod tokio { pub(crate) use tracing::info as select; } pub fn bad(v:&str) { tokio::select!(\"bad {v}\"); }",
        "mod std { pub(crate) use tracing::info as format; } pub fn bad(v:&str) { std::format!(\"bad {v}\"); }",
        "macro_rules! format { ($v:expr) => { tracing::info!($v); }; } pub fn bad() { format!(\"safe\"); }",
        "#[cfg(feature=\"x\")] use other as std; #[cfg(not(feature=\"x\"))] use std::format as std; pub fn bad(v:&str) { std::format!(\"bad {v}\"); }",
        "#[cfg(feature=\"x\")] use tracing::info as format; #[cfg(not(feature=\"x\"))] use std::format; pub fn bad(v:&str) { format!(\"bad {v}\"); }",
        "mod sqlx { pub(crate) use tracing::info as query; } pub fn bad(v:&str) { sqlx::query!(\"bad {v}\"); }",
        "mod sqlx { pub(crate) use tracing::info as migrate; } pub fn bad(v:&str) { sqlx::migrate!(\"bad {v}\"); }",
        "pub fn bad(v:&str) { sqlx::query!(\"SELECT 1\", { tracing::warn!(\"bad {v}\"); 1 }); }",
        "pub fn bad(v:&str) { sqlx::migrate!({ tracing::warn!(\"bad {v}\"); \"migrations\" }); }",
        "use sqlx as db; use db::query as lookup; pub fn bad(v:&str) { lookup!(\"SELECT 1\", { tracing::warn!(\"bad {v}\"); 1 }); }",
        "pub fn bad() { sqlx::query_as!(Row, \"SELECT 1\"); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ tracing::info!(\"safe\"); }}"),
        );
        let result = fixture.audit();
        let stderr = String::from_utf8_lossy(&result.stderr);
        if result.status.success()
            || !(stderr.contains("unsupported-macro-origin")
                || stderr.contains("unsupported-import")
                || stderr.contains("tracing-message"))
            || !stderr.contains(".rs:1:")
        {
            failures.push(format!(
                "{code}: {} {} {stderr}",
                result.status,
                String::from_utf8_lossy(&result.stdout)
            ));
        }
    }
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "include!(\"bindings.rs\"); pub fn bad(v:&str) { tokio::select!(\"bad {v}\"); } pub fn start() { tracing::info!(\"safe\"); }");
    fixture.write(
        "crates/core/src/bindings.rs",
        "mod tokio { pub(crate) use tracing::info as select; }",
    );
    let result = fixture.audit();
    let stderr = String::from_utf8_lossy(&result.stderr);
    if result.status.success()
        || !(stderr.contains("unsupported-macro-origin")
            || stderr.contains("unsupported-import")
            || stderr.contains("unsupported-include"))
    {
        failures.push(format!(
            "include shadows: {} {} {stderr}",
            result.status,
            String::from_utf8_lossy(&result.stdout)
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn import_forms_are_resolved_or_explicitly_rejected_by_real_cli() {
    let mut failures = Vec::new();
    for (label, code, include) in [
        (
            "alias-glob",
            "use tracing as t; use t::*; pub fn bad(value: &str) { info!(\"bad {value}\"); }",
            false,
        ),
        (
            "self-alias-glob",
            "use tracing as t; use self::t::*; pub fn bad(value: &str) { info!(\"bad {value}\"); }",
            false,
        ),
        (
            "extern-alias",
            "extern crate tracing as t; pub fn bad(value: &str) { t::info!(\"bad {value}\"); }",
            false,
        ),
        (
            "macro-use",
            "#[macro_use] extern crate tracing; pub fn bad(value: &str) { info!(\"bad {value}\"); }",
            false,
        ),
        (
            "block-glob",
            "pub fn bad(value: &str) { use tracing as t; use t::*; info!(\"bad {value}\"); }",
            false,
        ),
        (
            "include-glob",
            "use t::*; pub fn bad(value: &str) { info!(\"bad {value}\"); }",
            true,
        ),
    ] {
        let fixture = Workspace::new();
        if include {
            fixture.write("crates/core/src/lib.rs", "use tracing as t; include!(\"imports.rs\"); pub fn start() { tracing::info!(\"safe\"); }");
            fixture.write("crates/core/src/imports.rs", code);
        } else {
            fixture.write(
                "crates/core/src/lib.rs",
                &format!("{code} pub fn start() {{ tracing::info!(\"safe\"); }}"),
            );
        }
        let result = fixture.audit();
        let stderr = String::from_utf8_lossy(&result.stderr);
        if result.status.success()
            || !(stderr.contains("unsupported-import") || stderr.contains("tracing-message"))
            || !stderr.contains(".rs:1:")
        {
            failures.push(format!(
                "{label}: status={} stdout={} stderr={stderr}",
                result.status,
                String::from_utf8_lossy(&result.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn include_in_tracing_or_tokio_tokens_cannot_bypass_real_cli() {
    let mut failures = Vec::new();
    for code in [
        "pub fn bad(value: &str) { tracing::info!(status = { include!(\"events.rs\"); 200 }, \"safe\"); }",
        "pub fn bad(value: &str) { tracing::info!(parent: { include!(\"events.rs\"); tracing::Span::none() }, \"safe\"); }",
        "pub async fn bad(value: &str) { tokio::select! { _ = work() => { include!(\"events.rs\"); } }; }",
        "pub async fn bad(value: &str) { tokio::join!({ include!(\"events.rs\"); work() }); }",
        "use std::include as inject; pub fn bad(value: &str) { inject!(\"events.rs\"); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ tracing::info!(\"safe\"); }}"),
        );
        fixture.write(
            "crates/core/src/events.rs",
            "{ tracing::info!(\"dynamic {value}\"); }",
        );
        let result = fixture.audit();
        let stderr = String::from_utf8_lossy(&result.stderr);
        if result.status.success()
            || !(stderr.contains("unsupported-include") || stderr.contains("tracing-message"))
            || !stderr.contains(".rs:1:")
        {
            failures.push(format!(
                "{code}: status={} stdout={} stderr={stderr}",
                result.status,
                String::from_utf8_lossy(&result.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn conditional_path_attributes_are_inventory_or_policy_checked() {
    let mut failures = Vec::new();
    for attribute in [
        "#[cfg_attr(feature=\"x\", path=\"alternate.rs\")]",
        "#[cfg_attr(feature=\"x\", cfg_attr(feature=\"y\", path=\"alternate.rs\"))]",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!(
                "{attribute} mod implementation; pub fn start() {{ tracing::info!(\"safe\"); }}"
            ),
        );
        fixture.write("crates/core/src/implementation.rs", "pub fn ordinary() {}");
        fixture.write(
            "crates/core/src/alternate.rs",
            "pub fn bad(value: &str) { tracing::info!(\"dynamic {value}\"); }",
        );
        let result = fixture.audit();
        let stderr = String::from_utf8_lossy(&result.stderr);
        if result.status.success()
            || !(stderr.contains("unsupported-path") || stderr.contains("tracing-message"))
            || !stderr.contains(".rs:1:")
        {
            failures.push(format!(
                "{attribute}: status={} stdout={} stderr={stderr}",
                result.status,
                String::from_utf8_lossy(&result.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "#[cfg_attr(feature=\"x\", allow(dead_code))] mod implementation; pub fn start() { tracing::info!(\"safe\"); }");
    fixture.write("crates/core/src/implementation.rs", "pub fn ordinary() {}");
    let result = fixture.audit();
    assert!(
        result.status.success(),
        "safe cfg_attr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn literal_path_modules_are_inspected_not_skipped() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "#[path = \"hidden.rs\"] mod hidden; pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/src/hidden.rs", "pub fn ordinary() {}");
    let result = fixture.audit();
    assert!(
        result.status.success(),
        "safe path module: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    fixture.write(
        "crates/core/src/hidden.rs",
        "pub fn bad(value: &str) { tracing::info!(\"dynamic {value}\"); }",
    );
    let result = fixture.audit();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && stderr.contains("hidden.rs:1:"),
        "bad path module must be judged: {} {stderr}",
        result.status
    );
}

#[test]
fn path_module_children_resolve_next_to_the_path_file() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "#[path = \"flat_parent.rs\"] mod parent; pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/src/flat_parent.rs", "mod child;");
    fixture.write(
        "crates/core/src/child.rs",
        "pub fn bad(value: &str) { tracing::info!(\"dynamic {value}\"); }",
    );
    let result = fixture.audit();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && stderr.contains("child.rs:1:"),
        "{} {stderr}",
        result.status
    );
}

#[test]
fn path_modules_inside_inline_blocks_stay_refused() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "mod inline { #[path = \"hidden.rs\"] mod hidden; } pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/src/hidden.rs", "pub fn ordinary() {}");
    let result = fixture.audit();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        !result.status.success() && stderr.contains("unsupported-path"),
        "{} {stderr}",
        result.status
    );
}

#[test]
fn closed_macro_origins_keep_scoped_absolute_and_type_import_controls() {
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "use serde_json::Value; #[cfg(feature=\"x\")] use arbitrary::SomeType; mod metrics { pub fn record() { metrics::histogram!(\"duration\").record(1.0); } } pub fn start() { ::tracing::info!(\"safe\"); let _ = ::std::format!(\"ordinary\"); tokio::join!({ ::tracing::info!(\"safe\"); }); }");
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=2 messages=1 catalog=1"));
    fixture.write(
        "crates/core/src/lib.rs",
        "include!(\"types.rs\"); pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write(
        "crates/core/src/types.rs",
        "use arbitrary::SomeType; pub fn ordinary() {}",
    );
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn inherited_aliases_keep_their_declaration_scope_origins() {
    let mut failures = Vec::new();
    for code in [
        "use tracing::info as report; use report as note; pub fn bad(value:&str) { use ::std::format as report; note!(\"bad {value}\"); }",
        "use tracing::info as note; pub fn bad(value:&str) { use ::log as tracing; note!(\"bad {value}\"); }",
        "use tracing::info as report; use report as note; pub fn bad(value:&str) { tokio::join!({ use ::std::format as report; note!(\"bad {value}\"); }); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ ::tracing::info!(\"safe\"); }}"),
        );
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !(stderr.contains("tracing-message") || stderr.contains("unsupported-import"))
            || !stderr.contains("lib.rs:1:")
        {
            failures.push(format!(
                "{code}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "use tracing::info as report; use report as note; pub fn start() { use ::std::format as report; note!(\"safe\"); let _ = report!(\"ordinary\"); }");
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=1 messages=1 catalog=1"));
}

#[test]
fn include_owner_shadows_and_alias_capture_are_not_lost() {
    let mut failures = Vec::new();
    for (owner, included) in [
        (
            "mod tokio { pub(crate) use tracing::info as select; } include!(\"events.rs\");",
            "pub fn bad(value:&str) { tokio::select!(\"bad {value}\"); }",
        ),
        (
            "mod custom { pub(crate) use tracing::info as select; } use custom as tokio; include!(\"events.rs\");",
            "pub fn bad(value:&str) { tokio::select!(\"bad {value}\"); }",
        ),
        (
            "use tracing::info as report; use report as note; include!(\"events.rs\");",
            "pub fn bad(value:&str) { use ::std::format as report; note!(\"bad {value}\"); }",
        ),
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{owner} pub fn start() {{ ::tracing::info!(\"safe\"); }}"),
        );
        fixture.write("crates/core/src/events.rs", included);
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !(stderr.contains("unsupported-include")
                || stderr.contains("unsupported-macro-origin")
                || stderr.contains("tracing-message"))
            || !stderr.contains(".rs:1:")
        {
            failures.push(format!(
                "{owner}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn untrusted_test_attributes_do_not_exempt_production_bodies() {
    let mut failures = Vec::new();
    for code in [
        "mod helper { pub use tracing::instrument as test; } #[helper::test] pub fn bad(value:&str) { tracing::info!(\"bad {value}\"); }",
        "mod tokio { pub use tracing::instrument as test; } #[tokio::test] pub fn bad(value:&str) { ::tracing::info!(\"bad {value}\"); }",
        "use tracing::instrument as test; #[test] pub fn bad(value:&str) { tracing::info!(\"bad {value}\"); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ ::tracing::info!(\"safe\"); }}"),
        );
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !stderr.contains("tracing-message")
            || !stderr.contains("lib.rs:1:")
        {
            failures.push(format!(
                "{code}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "#[cfg(test)] mod tests { use tracing::*; #[tokio::test] async fn hidden() { tracing::info!(\"bad {value}\"); } } #[cfg(feature=\"test-hooks\")] pub fn start() { tracing::info!(\"safe\"); }");
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=1 messages=1 catalog=1"));
}

#[test]
fn macro_only_import_cannot_erase_a_captured_namespace() {
    let mut failures = Vec::new();
    for code in [
        "use tracing as log; pub fn bad(value:&str) { use ::std::format as log; log::warn!(\"bad {value}\"); }",
        "use tracing as log; pub fn bad(value:&str) { use ::log::warn as log; log::warn!(\"bad {value}\"); }",
        "use tracing as original; pub fn bad(value:&str) { use ::std::format as original; use original as log; { log::warn!(\"bad {value}\"); } }",
        "use tracing as log; pub fn bad(value:&str) { tokio::join!({ use ::std::format as log; log::info!(\"bad {value}\"); }); }",
    ] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            &format!("{code} pub fn start() {{ ::tracing::info!(\"safe\"); }}"),
        );
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !(stderr.contains("unsupported-import") || stderr.contains("tracing-message"))
            || !stderr.contains("lib.rs:1:")
        {
            failures.push(format!(
                "{code}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let fixture = Workspace::new();
    fixture.write("crates/core/src/lib.rs", "use log::log; use arbitrary::SomeType; pub fn start() { log!(log::Level::INFO, \"external\"); log::warn!(\"external\"); ::tracing::info!(\"safe\"); }");
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("macros=1 messages=1 catalog=1"));
}

#[test]
fn nested_main_and_lib_modules_audit_the_real_child_not_a_decoy() {
    let mut failures = Vec::new();
    for stem in ["main", "lib"] {
        let fixture = Workspace::new();
        fixture.write(
            "crates/core/src/lib.rs",
            "mod feature; pub fn start() { tracing::info!(\"safe\"); }",
        );
        fixture.write("crates/core/src/feature.rs", &format!("mod {stem};"));
        fixture.write(&format!("crates/core/src/feature/{stem}.rs"), "mod child;");
        let actual = format!("feature/{stem}/child.rs");
        fixture.write(
            &format!("crates/core/src/{actual}"),
            "pub fn bad(value:&str) { tracing::info!(\"bad {value}\"); }",
        );
        fixture.write("crates/core/src/feature/child.rs", "pub fn safe_decoy() {}");
        let output = fixture.audit();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success()
            || !stderr.contains(&format!("{actual}:1:"))
            || !stderr.contains("tracing-message")
        {
            failures.push(format!(
                "{stem}: {} {} {stderr}",
                output.status,
                String::from_utf8_lossy(&output.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn mod_rs_and_custom_cargo_roots_keep_their_real_module_directories() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "mod feature; pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/src/feature/mod.rs", "mod child;");
    fixture.write("crates/core/src/feature/child.rs", "pub fn ordinary() {}");
    fixture.write(
        "crates/core/src/feature/mod/child.rs",
        "pub fn decoy(value:&str) { tracing::warn!(\"bad {value}\"); }",
    );
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("sources=3 macros=1 messages=1 catalog=1")
    );
    fixture.write("crates/core/Cargo.toml", "[package]\nname=\"fixture-core\"\nversion=\"0.0.0\"\nedition=\"2024\"\n[lib]\npath=\"custom/root.rs\"\n");
    fixture.write(
        "crates/core/custom/root.rs",
        "mod child; pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/custom/child.rs", "pub fn ordinary() {}");
    fixture.write(
        "crates/core/custom/root/child.rs",
        "pub fn decoy(value:&str) { tracing::warn!(\"bad {value}\"); }",
    );
    let output = fixture.audit();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("sources=2 macros=1 messages=1 catalog=1")
    );
}

#[test]
fn include_fragments_with_modules_are_not_treated_as_cargo_roots() {
    let fixture = Workspace::new();
    fixture.write(
        "crates/core/src/lib.rs",
        "include!(\"fragment.rs\"); pub fn start() { tracing::info!(\"safe\"); }",
    );
    fixture.write("crates/core/src/fragment.rs", "mod child;");
    fixture.write("crates/core/src/child.rs", "pub fn ordinary() {}");
    let output = fixture.audit();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success()
            && stderr.contains("fragment.rs:1:")
            && stderr.contains("unsupported-include"),
        "{} {} {stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
}
