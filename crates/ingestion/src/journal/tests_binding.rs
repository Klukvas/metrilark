use super::*;
use super::{test_support::*, tests_review::assert_invalid_input};
use crate::{SourceClass, decision::resolve_batch, privacy::ProjectSettings};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

fn auth_variants() -> Vec<AuthorizedTenant> {
    let base = tenant(SourceClass::TrustedServer);
    vec![
        AuthorizedTenant {
            organization_id: Uuid::from_u128(99),
            ..base.clone()
        },
        AuthorizedTenant {
            project_id: Uuid::from_u128(99),
            ..base.clone()
        },
        AuthorizedTenant {
            environment_id: Uuid::from_u128(99),
            ..base.clone()
        },
        AuthorizedTenant {
            env_kind: EnvKind::Staging,
            ..base.clone()
        },
        AuthorizedTenant {
            source_class: SourceClass::PublicBrowser,
            ..base.clone()
        },
        AuthorizedTenant {
            generation: base.generation + 1,
            ..base
        },
    ]
}
#[tokio::test]
async fn prepared_binding_refuses_every_changed_authorized_scope() {
    let writer = journal();
    let input = request(&[event("bound", instant(), Some("bound-order"))], &writer);
    for tenant in auth_variants() {
        let swapped = WriteInput {
            tenant,
            ..input.clone()
        };
        let error =
            resolve_batch(&swapped, instant(), &KeyMatches::default()).expect_err("scope guard");
        assert_invalid_input(Err(error));
        assert_invalid_input(writer.write(swapped).await);
    }
    assert!(writer.snapshot().records.is_empty());
    assert!(writer.snapshot().keys.events.is_empty());
    assert!(writer.snapshot().keys.businesses.is_empty());
}
fn changed_contexts() -> Vec<IngestContext> {
    let settings = ProjectSettings {
        property_denylist: vec!["plan".into()],
        ..Default::default()
    };
    vec![
        IngestContext {
            cp_version: 2,
            settings: settings.clone(),
            ..context()
        },
        IngestContext {
            config_version: 43,
            settings: settings.clone(),
            ..context()
        },
        IngestContext {
            cp_version: 2,
            config_version: 43,
            settings,
            ..context()
        },
        IngestContext {
            current_kid: 2,
            ..context()
        },
    ]
}
fn event_with_plan() -> crate::validation::Event {
    crate::validation::Event {
        properties: serde_json::from_value(json!({"plan":"pro"})).expect("properties"),
        ..event("bound-settings", instant(), None)
    }
}
#[tokio::test]
async fn prepared_binding_refuses_changed_snapshot_versions_before_any_resolution() {
    let writer = journal();
    let input = request(
        &[event("first", instant(), None), event_with_plan()],
        &writer,
    );
    for context in changed_contexts() {
        let swapped = WriteInput {
            context: Arc::new(context),
            ..input.clone()
        };
        let error =
            resolve_batch(&swapped, instant(), &KeyMatches::default()).expect_err("snapshot guard");
        assert_invalid_input(Err(error));
        assert_invalid_input(writer.write(swapped).await);
    }
    assert!(writer.snapshot().records.is_empty());
    assert!(writer.snapshot().keys.events.is_empty());
}
#[tokio::test]
async fn newly_prepared_snapshot_stamps_matching_config_and_privacy_output() {
    let writer = journal();
    let context = IngestContext {
        cp_version: 2,
        config_version: 43,
        settings: ProjectSettings {
            property_denylist: vec!["plan".into()],
            ..Default::default()
        },
        ..context()
    };
    let input = input(
        &[event_with_plan()],
        SourceClass::TrustedServer,
        context,
        writer.clocks.monotonic(),
    );
    assert!(accepted(&outcome(
        writer.write(input.clone()).await.expect("bound snapshot")
    )));
    assert!(duplicate(&outcome(
        writer.write(input).await.expect("same binding retry")
    )));
    let snapshot = writer.snapshot();
    assert_eq!(snapshot.records.len(), 1);
    let payload: serde_json::Value =
        serde_json::from_slice(&snapshot.records[0].payload).expect("payload");
    assert_eq!(payload["config_version"], 43);
    assert_eq!(payload["properties"], json!({}));
}
#[tokio::test]
async fn same_binding_allows_replaced_salt_and_budget_values() {
    let writer = journal();
    let input = request(&[event("same-binding", instant(), None)], &writer);
    let context = IngestContext {
        salts: vec![VisitorSalt {
            timezone: chrono_tz::UTC,
            analytic_date: instant().date_naive(),
            usage: context().coverage,
            bytes: vec![8; 32].into(),
        }],
        budgets: BudgetSnapshot {
            available_record_bytes: 100_000,
            ..context().budgets
        },
        ..context()
    };
    let refreshed = WriteInput {
        context: Arc::new(context),
        ..input
    };
    assert!(accepted(&outcome(
        writer.write(refreshed).await.expect("same binding")
    )));
}
