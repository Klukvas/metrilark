//! Check 4: `count() = 0` in ClickHouse, the journal and exports for every
//! registry entry of the restored control plane, counted with the deletion
//! verifier's own readers (ADR-0007 п. 12) after the restore's registry pass.
//!
//! An organization covers every project ClickHouse still holds for it; a
//! project entry covers all its generations, as the registry pass deleted
//! them. Not every kind has rows in every store, and those pairs are listed
//! as skipped rather than counted: a `user` entry keys no analytics, journal
//! or export rows; a property key has no journal index (its events age out
//! with the journal) and its exports are check 3's shredded keys.
use super::Outcome;
use metrilark_processing::deletion::ch::keys::Key;
use metrilark_processing::deletion::ch::partitions::organization_projects;
use metrilark_processing::deletion::ch::{MaintClient, MaintError};
use metrilark_processing::deletion::journal::PurgeScope;
use metrilark_processing::deletion::verify::journal::JournalRows;
use metrilark_processing::deletion::verify::{ch, store};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_storage::export_store::{ExportObjects, ExportPrefix};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStore {
    ClickHouse,
    Journal,
    Exports,
}

impl RowStore {
    pub fn as_str(self) -> &'static str {
        match self {
            RowStore::ClickHouse => "clickhouse",
            RowStore::Journal => "journal",
            RowStore::Exports => "exports",
        }
    }
}

/// A registry entry as the report names it; a key by its hash, never its
/// name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryTarget {
    Organization(Uuid),
    Project(Uuid),
    PropertyKey { project: Uuid, key_hash: u64 },
}

impl RegistryTarget {
    fn to_json(self) -> Value {
        match self {
            RegistryTarget::Organization(id) => json!({"kind": "organization", "id": id}),
            RegistryTarget::Project(id) => json!({"kind": "project", "id": id}),
            RegistryTarget::PropertyKey { project, key_hash } => {
                json!({"kind": "property_key", "project": project, "key_hash": format!("{key_hash:016x}")})
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryCount {
    pub target: RegistryTarget,
    pub store: RowStore,
    pub rows: u64,
}

/// A project entry whose organization the registry does not name: its
/// journal rows and export objects cannot be addressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntrySkipped {
    pub target: RegistryTarget,
    pub store: RowStore,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryRowsEvidence {
    pub counts: Vec<EntryCount>,
    pub skipped: Vec<EntrySkipped>,
}

/// The kind/store pairs that never hold rows, whatever the registry says.
fn kinds_not_counted() -> Value {
    json!([
        {"kind": "user", "stores": ["clickhouse", "journal", "exports"], "reason": "no_rows_keyed_by_user"},
        {"kind": "property_key", "stores": ["journal"], "reason": "journal_keeps_no_key_index"},
        {"kind": "property_key", "stores": ["exports"], "reason": "export_keys_checked_by_export_keys"},
    ])
}

pub fn registry_rows(evidence: &RegistryRowsEvidence) -> Outcome {
    let skipped: Vec<Value> = evidence
        .skipped
        .iter()
        .map(|skip| json!({"entry": skip.target.to_json(), "store": skip.store.as_str(), "reason": skip.reason}))
        .collect();
    let remaining: Vec<Value> = evidence
        .counts
        .iter()
        .filter(|count| count.rows > 0)
        .map(|count| json!({"entry": count.target.to_json(), "store": count.store.as_str(), "rows": count.rows}))
        .collect();
    let mut details = json!({
        "counted": evidence.counts.len(),
        "skipped": skipped,
        "not_counted": kinds_not_counted(),
    });
    if remaining.is_empty() {
        return Outcome::Passed(details);
    }
    details["remaining"] = Value::Array(remaining);
    Outcome::Failed {
        code: "registry_rows_remain",
        details,
    }
}

/// The readers of check 4, each under its own login.
pub struct RowSources<'a> {
    pub maint: &'a MaintClient,
    pub journal: &'a dyn JournalRows,
    pub exports: &'a dyn ExportObjects,
    /// `(project, environment)` of the restored control plane: the journal's
    /// dedup keys are found by environment.
    pub environments: &'a [(Uuid, Uuid)],
    /// `(project, organization)` of the control plane's projects of the
    /// registry's organizations.
    pub organization_projects: &'a [(Uuid, Uuid)],
}

impl std::fmt::Debug for RowSources<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowSources")
            .field("environments", &self.environments.len())
            .finish_non_exhaustive()
    }
}

/// Another session holds the journal's cleanup key: no count this time.
const JOURNAL_BUSY: &str = "registry_rows_journal_busy";

impl RowSources<'_> {
    /// The dedup key tables are keyed by environment alone, so a scope must
    /// name only the entry's own environments.
    fn environments_of(&self, projects: &[Uuid]) -> Vec<Uuid> {
        self.environments
            .iter()
            .filter(|(owner, _)| projects.contains(owner))
            .map(|(_, environment)| *environment)
            .collect()
    }

    async fn clickhouse(&self, projects: &[Uuid]) -> Result<u64, &'static str> {
        let tables = ch::project_rows(self.maint, projects)
            .await
            .map_err(|error| error.code())?;
        Ok(tables.values().sum())
    }

    async fn journal(&self, scope: &PurgeScope) -> Result<u64, &'static str> {
        let rows = self
            .journal
            .remaining(scope)
            .await
            .map_err(|error| error.code)?
            .ok_or(JOURNAL_BUSY)?;
        Ok(u64::try_from(rows).unwrap_or(u64::MAX))
    }

    async fn exports(&self, prefix: ExportPrefix) -> Result<u64, &'static str> {
        let objects = store::objects(self.exports, &[prefix])
            .await
            .map_err(|error| error.code())?;
        Ok(u64::try_from(objects).unwrap_or(u64::MAX))
    }
}

/// The organization's projects in the control plane, those ClickHouse still
/// holds rows of (orphans included, ADR-0007 п. 8) and those of its own
/// project entries, as the deletion verifier scopes an organization.
async fn organization_scope(
    sources: &RowSources<'_>,
    registry: &RegistrySnapshot,
    organization: Uuid,
) -> Result<Vec<Uuid>, &'static str> {
    let mut projects: BTreeSet<Uuid> = organization_projects(sources.maint, organization)
        .await
        .map_err(|error| error.code())?
        .into_iter()
        .collect();
    projects.extend(
        sources
            .organization_projects
            .iter()
            .filter(|(_, owner)| *owner == organization)
            .map(|(project, _)| *project),
    );
    projects.extend(
        registry
            .project_organizations
            .iter()
            .filter(|(_, owner)| **owner == organization)
            .map(|(project, _)| *project),
    );
    Ok(projects.into_iter().collect())
}

async fn organizations(
    sources: &RowSources<'_>,
    registry: &RegistrySnapshot,
    evidence: &mut RegistryRowsEvidence,
) -> Result<(), &'static str> {
    let mut organizations: Vec<Uuid> = registry.organizations.iter().copied().collect();
    organizations.sort();
    for organization in organizations {
        let target = RegistryTarget::Organization(organization);
        let projects = organization_scope(sources, registry, organization).await?;
        let scope = PurgeScope::organization(organization, sources.environments_of(&projects));
        let counted = [
            (RowStore::ClickHouse, sources.clickhouse(&projects).await?),
            (RowStore::Journal, sources.journal(&scope).await?),
            (
                RowStore::Exports,
                sources
                    .exports(ExportPrefix::organization(organization))
                    .await?,
            ),
        ];
        push(evidence, target, &counted);
    }
    Ok(())
}

async fn projects(
    sources: &RowSources<'_>,
    registry: &RegistrySnapshot,
    evidence: &mut RegistryRowsEvidence,
) -> Result<(), &'static str> {
    let mut projects: Vec<Uuid> = registry.projects.keys().copied().collect();
    projects.sort();
    for project in projects {
        let target = RegistryTarget::Project(project);
        let clickhouse = sources.clickhouse(&[project]).await?;
        push(evidence, target, &[(RowStore::ClickHouse, clickhouse)]);
        let Some(&organization) = registry.project_organizations.get(&project) else {
            for store in [RowStore::Journal, RowStore::Exports] {
                evidence.skipped.push(EntrySkipped {
                    target,
                    store,
                    reason: "project_organization_unknown",
                });
            }
            continue;
        };
        let scope = PurgeScope::project(organization, project, sources.environments_of(&[project]));
        let counted = [
            (RowStore::Journal, sources.journal(&scope).await?),
            (
                RowStore::Exports,
                sources
                    .exports(ExportPrefix::project(organization, project))
                    .await?,
            ),
        ];
        push(evidence, target, &counted);
    }
    Ok(())
}

async fn property_keys(
    sources: &RowSources<'_>,
    registry: &RegistrySnapshot,
    evidence: &mut RegistryRowsEvidence,
) -> Result<(), MaintError> {
    for (project, names) in &registry.deleted_keys {
        for name in names {
            let key = Key::resolve(sources.maint, *project, name).await?;
            let rows = ch::key_rows(sources.maint, &key).await?.values().sum();
            let target = RegistryTarget::PropertyKey {
                project: *project,
                key_hash: key.hash,
            };
            push(evidence, target, &[(RowStore::ClickHouse, rows)]);
        }
    }
    Ok(())
}

fn push(evidence: &mut RegistryRowsEvidence, target: RegistryTarget, counted: &[(RowStore, u64)]) {
    evidence
        .counts
        .extend(counted.iter().map(|&(store, rows)| EntryCount {
            target,
            store,
            rows,
        }));
}

/// Every entry's counts; the first failed read stops the check.
pub async fn read_registry_rows(
    sources: &RowSources<'_>,
    registry: &RegistrySnapshot,
) -> Result<RegistryRowsEvidence, &'static str> {
    let mut evidence = RegistryRowsEvidence::default();
    organizations(sources, registry, &mut evidence).await?;
    projects(sources, registry, &mut evidence).await?;
    property_keys(sources, registry, &mut evidence)
        .await
        .map_err(|error| error.code())?;
    Ok(evidence)
}

/// Check 4 end to end; a failed read makes it unavailable.
pub async fn run_registry_rows(sources: &RowSources<'_>, registry: &RegistrySnapshot) -> Outcome {
    match read_registry_rows(sources, registry).await {
        Ok(evidence) => registry_rows(&evidence),
        Err(code) => Outcome::Unavailable { code },
    }
}
