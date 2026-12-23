//! Control-plane state of one golden case, in a fresh copy of the migrated
//! template (fixtures/README.md: organization, project, environments, goals,
//! funnels and `data_gaps` with the fixture's UUID and TypeID, directly in the
//! database, because `visitor_id` depends on the project and environment UUID).
//!
//! The organization runs on the `internal` plan: trial and paid windows are
//! derived from the control plane's `now()` and the ingestion clock, which the
//! fixtures do not fix; `internal` has no window quota and no stop (ADR-0004
//! §2а). Keys and public identifiers are issued as the product issues them.
use super::case;
use super::report::{Outcome, Verdict};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_control::authz::rule_for;
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{RawToken, SessionDigest};
use metrilark_storage::auth::PgAuth;
use metrilark_storage::projects::BackendKeyInput;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::BTreeMap;
use uuid::Uuid;

/// `vectors/visitor.json` salt: the root of every zone's fixed salt.
const SALT_HEX: &str = "202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f";
/// The internal plan starts before every golden input.
const INTERNAL_FROM: &str = "2026-01-01T00:00:00Z";

/// Credentials of one environment as a client sends them.
#[derive(Clone, Debug)]
pub struct Credentials {
    pub public_id: String,
    pub backend_secret: String,
}

/// One seeded project of the case and its credentials.
#[derive(Debug)]
pub struct Tenant {
    pub project: Uuid,
    /// `project.environments` key → (environment id, credentials).
    pub environments: BTreeMap<String, (Uuid, Credentials)>,
}

/// The organization of a case with its owner, whose session reads reports.
pub struct Organization {
    pub id: Uuid,
    pub session: RawToken,
}

impl std::fmt::Debug for Organization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Organization")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

pub fn uuid(value: &Value, what: &str) -> Uuid {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what}: not a string"))
        .parse()
        .unwrap_or_else(|error| panic!("{what}: {error}"))
}

fn typeid(value: &Value, prefix: &str) -> Uuid {
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("{prefix} id: not a string"));
    metrilark_ingestion::ids::parse_typeid(text, prefix)
        .unwrap_or_else(|error| panic!("{prefix} id {text}: {error:?}"))
}

pub fn settings(url: &sqlx::postgres::PgConnectOptions, role: &str) -> PostgresSettings {
    PostgresSettings {
        host: url.get_host().to_owned(),
        port: url.get_port(),
        user: role.into(),
        database: url.get_database().expect("control database").to_owned(),
        max_connections: 4,
        acquire_timeout_ms: 5000,
        password: Some("fixture-only-unused-trust-password".into()),
        password_file: None,
    }
}

/// The organization of `case` (shared by every part), on the internal plan.
pub async fn seed_organization(admin: &PgPool, case: &Value) -> Organization {
    let session = RawToken::generate().expect("session entropy");
    let owner = owner(admin, &session.session_digest()).await;
    let id = uuid(&case["project"]["organization_id"], "organization_id");
    for part in case::parts(case) {
        assert_eq!(
            uuid(&part["project"]["organization_id"], "organization_id"),
            id,
            "fixtures/README.md: one organization per case"
        );
    }
    organization_row(admin, id, owner).await;
    Organization { id, session }
}

/// Seeds `part["project"]` of the case's organization.
pub async fn seed_project(
    admin: &PgPool,
    control: &sqlx::postgres::PgConnectOptions,
    organization: &Organization,
    part: &Value,
) -> Tenant {
    let project = &part["project"];
    let digest = organization.session.session_digest();
    let project_id = uuid(&project["project_id"], "project_id");
    project_rows(admin, organization.id, project_id, project).await;
    let mut environments = BTreeMap::new();
    let auth = PgAuth::new(&settings(control, "cp_api")).expect("cp_api pool");
    for (key, id) in project["environments"].as_object().expect("environments") {
        let id = uuid(id, "environment id");
        let kind = environment_kind(key);
        sqlx::query(
            "INSERT INTO public.environment (id,project_id,kind,hostname_filter_enabled) VALUES ($1,$2,$3,$4)",
        )
        .bind(id)
        .bind(project_id)
        .bind(kind)
        .bind(kind == "production")
        .execute(admin)
        .await
        .expect("environment");
        let public_id = public_identifier(admin, id, kind).await;
        let created = auth
            .projects()
            .create_backend_key(
                &digest,
                rule_for("createBackendKey").expect("createBackendKey rule"),
                organization.id,
                project_id,
                &BackendKeyInput {
                    environment: kind.into(),
                    name: format!("golden-{kind}"),
                    expires_at: None,
                },
            )
            .await
            .unwrap_or_else(|error| panic!("backend key of {key}: {error:?}"));
        environments.insert(
            key.clone(),
            (
                id,
                Credentials {
                    public_id,
                    backend_secret: created.secret,
                },
            ),
        );
    }
    goals_and_funnels(admin, project_id, project).await;
    data_gaps(admin, project_id, project, &environments).await;
    salts(admin, part).await;
    Tenant {
        project: project_id,
        environments,
    }
}

fn environment_kind(key: &str) -> &'static str {
    match key {
        "production" => "production",
        "staging" => "staging",
        other => panic!("unknown environment key {other}"),
    }
}

async fn owner(admin: &PgPool, digest: &SessionDigest) -> Uuid {
    let email = format!("golden-{}@example.test", Uuid::new_v4().simple());
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,'Golden owner') RETURNING id",
    )
    .bind(&email)
    .fetch_one(admin)
    .await
    .expect("owner user");
    sqlx::query(
        "INSERT INTO public.auth_session (id_hash,user_id,idle_expires_at,absolute_expires_at,reauth_at,amr,device_label) \
         VALUES ($1,$2,now()+interval '1 day',now()+interval '2 days',now(),ARRAY['password'],'Golden harness')",
    )
    .bind(digest.as_bytes().as_slice())
    .bind(user)
    .execute(admin)
    .await
    .expect("owner session");
    user
}

/// Organization, owner membership and plan in one transaction: the owner
/// check is deferred to commit.
async fn organization_row(admin: &PgPool, organization: Uuid, owner: Uuid) {
    let mut transaction = admin.begin().await.expect("transaction");
    sqlx::query(
        "INSERT INTO public.organization (id,name,created_by,trial_eligible) VALUES ($1,'Golden organization',$2,false)",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *transaction)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *transaction)
    .await
    .expect("owner membership");
    let from: DateTime<Utc> = INTERNAL_FROM.parse().expect("internal plan start");
    sqlx::query(
        "INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id) \
         VALUES ($1,1,$2,$2,'internal')",
    )
    .bind(organization)
    .bind(from)
    .execute(&mut *transaction)
    .await
    .expect("internal plan version");
    transaction.commit().await.expect("organization commit");
}

/// The zone that is current before the first switch of the history.
pub fn initial_timezone(project: &Value) -> String {
    project["timezone_history"]
        .as_array()
        .and_then(|history| history.first())
        .map_or(&project["timezone"], |first| &first["timezone"])
        .as_str()
        .expect("timezone")
        .to_owned()
}

/// `(timezone_next, timezone_switch_at)` while `history[index]` is current.
pub fn pending_switch(project: &Value, index: usize) -> (Option<String>, Option<DateTime<Utc>>) {
    let Some(history) = project["timezone_history"].as_array() else {
        return (None, None);
    };
    let Some(entry) = history.get(index) else {
        return (None, None);
    };
    let next = history
        .get(index + 1)
        .map_or(&project["timezone"], |next| &next["timezone"]);
    (
        Some(next.as_str().expect("next timezone").to_owned()),
        Some(case::instant(&entry["until"], "timezone_history.until")),
    )
}

async fn project_rows(admin: &PgPool, organization: Uuid, project_id: Uuid, project: &Value) {
    let (next, switch_at) = pending_switch(project, 0);
    let first_analytic: Option<NaiveDate> = project["first_analytic_date"]
        .as_str()
        .map(|date| date.parse().expect("first_analytic_date"));
    let raw_floor: Option<NaiveDate> = project["raw_floor_date"]
        .as_str()
        .map(|date| date.parse().expect("raw_floor_date"));
    sqlx::query(
        "INSERT INTO public.project (id,organization_id,name,timezone,timezone_next,timezone_switch_at,first_analytic_date,raw_floor_date) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(project_id)
    .bind(organization)
    .bind(project["name"].as_str().unwrap_or("Golden project"))
    .bind(initial_timezone(project))
    .bind(next)
    .bind(switch_at)
    .bind(first_analytic)
    .bind(raw_floor)
    .execute(admin)
    .await
    .expect("project");
    sqlx::query("INSERT INTO public.project_settings (project_id) VALUES ($1)")
        .bind(project_id)
        .execute(admin)
        .await
        .expect("project settings");
    for domain in project["domains"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO public.project_domain (project_id,hostname) VALUES ($1,$2)")
            .bind(project_id)
            .bind(domain.as_str().expect("domain"))
            .execute(admin)
            .await
            .expect("project domain");
    }
}

/// The switch of `history[index]`: the trigger materializes the next zone
/// (its `timezone_switch_at` is in the past of the control plane's clock).
pub async fn switch_timezone(admin: &PgPool, project_id: Uuid, project: &Value, index: usize) {
    let (next, switch_at) = pending_switch(project, index + 1);
    let updated =
        sqlx::query("UPDATE public.project SET timezone_next=$2,timezone_switch_at=$3 WHERE id=$1")
            .bind(project_id)
            .bind(next)
            .bind(switch_at)
            .execute(admin)
            .await
            .expect("timezone switch");
    assert_eq!(
        updated.rows_affected(),
        1,
        "timezone switch of {project_id}"
    );
}

async fn public_identifier(admin: &PgPool, environment: Uuid, kind: &str) -> String {
    let token = RawToken::generate().expect("identifier entropy").digest();
    let bytes: [u8; 16] = token.as_bytes()[..16].try_into().expect("16 bytes");
    let value = metrilark_control::public_id::encode(kind, &bytes).expect("public identifier");
    sqlx::query("INSERT INTO public.public_identifier (environment_id,value) VALUES ($1,$2)")
        .bind(environment)
        .bind(&value)
        .execute(admin)
        .await
        .expect("public identifier");
    value
}

async fn goals_and_funnels(admin: &PgPool, project_id: Uuid, project: &Value) {
    for goal in project["goals"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO public.goal (id,project_id,definition) VALUES ($1,$2,$3)")
            .bind(typeid(&goal["id"], "goal"))
            .bind(project_id)
            .bind(json!({"name": goal["name"], "match": goal["match"]}))
            .execute(admin)
            .await
            .expect("goal");
    }
    for funnel in project["funnels"].as_array().into_iter().flatten() {
        sqlx::query("INSERT INTO public.funnel (id,project_id,definition) VALUES ($1,$2,$3)")
            .bind(typeid(&funnel["id"], "fnl"))
            .bind(project_id)
            .bind(json!({"name": funnel["name"], "steps": funnel["steps"], "window": funnel["window"]}))
            .execute(admin)
            .await
            .expect("funnel");
    }
    if let Some(primary) = project["primary_goal_id"].as_str() {
        sqlx::query("UPDATE public.project SET primary_goal_id=$2 WHERE id=$1")
            .bind(project_id)
            .bind(typeid(&json!(primary), "goal"))
            .execute(admin)
            .await
            .expect("primary goal");
    }
}

async fn data_gaps(
    admin: &PgPool,
    project_id: Uuid,
    project: &Value,
    environments: &BTreeMap<String, (Uuid, Credentials)>,
) {
    for gap in project["data_gaps"].as_array().into_iter().flatten() {
        let key = gap["environment"].as_str().expect("data_gaps.environment");
        let (environment, _) = environments
            .get(key)
            .unwrap_or_else(|| panic!("data gap of unknown environment {key}"));
        sqlx::query(
            "INSERT INTO public.data_gaps (project_id,environment_id,from_ts,to_ts,reason) VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(project_id)
        .bind(environment)
        .bind(case::instant(&gap["from"], "data_gaps.from"))
        .bind(case::instant(&gap["to"], "data_gaps.to"))
        .bind(gap["reason"].as_str().expect("data_gaps.reason"))
        .execute(admin)
        .await
        .expect("data gap");
    }
}

/// The fixed salt for every (zone, local date) an input of the case can use.
/// Zones are keyed by the product's canonical name (`UTC` is `Etc/UTC`),
/// the name ingestion looks salts up by.
async fn salts(admin: &PgPool, case: &Value) {
    let project = &case["project"];
    let canonical = |zone: &Value| -> Tz {
        let name = zone.as_str().expect("timezone");
        metrilark_ingestion::time::project_timezone(name)
            .unwrap_or_else(|_| panic!("zone {name} is not allowed"))
    };
    let zones: BTreeMap<&str, Tz> = std::iter::once(&project["timezone"])
        .chain(
            project["timezone_history"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|entry| &entry["timezone"]),
        )
        .map(|zone| {
            let tz = canonical(zone);
            (tz.name(), tz)
        })
        .collect();
    let instants: Vec<DateTime<Utc>> = case["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .map(|input| case::instant(&input["received_at"], "received_at"))
        .collect();
    let (Some(first), Some(last)) = (instants.iter().min(), instants.iter().max()) else {
        return;
    };
    for tz in zones.values() {
        let salt = zone_salt(tz.name());
        let mut day = (*first - Duration::days(2)).with_timezone(tz).date_naive();
        let end = (*last + Duration::days(2)).with_timezone(tz).date_naive();
        while day <= end {
            sqlx::query(
                "INSERT INTO public.visitor_salt (timezone,local_date,salt) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(tz.name())
            .bind(day)
            .bind(&salt)
            .execute(admin)
            .await
            .expect("visitor salt");
            day = day.succ_opt().expect("next day");
        }
    }
}

/// The fixed salt of `zone` (canonical name) for every day: the salt is
/// chosen by (zone, analytic day), so one IP and UA in two zones on one
/// analytic day are two visitors (fixtures README, case 41); one salt for
/// every zone would merge them.
fn zone_salt(zone: &str) -> Vec<u8> {
    Sha256::new()
        .chain_update(hex(SALT_HEX))
        .chain_update(zone.as_bytes())
        .finalize()
        .to_vec()
}

/// Every `visitor_salt` row of the case is its zone's fixed salt: a zone
/// seeded under another name than the product looks it up by gets a random
/// salt from ingestion (`INSERT … DEFAULT`), and visitor ids change per run.
pub async fn salt_outcome(admin: &PgPool, case: &str) -> Outcome {
    let rows: Vec<(String, NaiveDate, Vec<u8>)> =
        sqlx::query_as("SELECT timezone, local_date, salt FROM public.visitor_salt ORDER BY 1, 2")
            .fetch_all(admin)
            .await
            .expect("visitor salts");
    let foreign: Vec<String> = rows
        .iter()
        .filter(|(zone, _, salt)| *salt != zone_salt(zone))
        .map(|(zone, day, _)| format!("{zone} {day}"))
        .collect();
    let verdict = if rows.is_empty() {
        Verdict::Failed("no visitor_salt row".into())
    } else if foreign.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(format!(
            "salts not seeded by the case: {}",
            foreign.join(", ")
        ))
    };
    Outcome::new(
        case,
        format!("{} visitor salts are their zone's fixed salt", rows.len()),
        verdict,
    )
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}
