//! Control-plane rows read by column name, and the record they assemble.
//!
//! Every row is read by name, never by position: a position shifted by one
//! once took the neighbouring column and closed ingestion for every valid key.
//! A missing or mistyped column is a control-plane failure, never "unknown".
use super::lifetime::fresh_coverage;
use super::source::LoadError;
use super::verdict::unverified;
use crate::SourceClass;
use crate::http::{
    Credential, EntitlementState, KeyChannel, PlanEntitlements, ProjectState, Resolved,
};
use crate::journal::{
    AuthorizedTenant, EnvKind, IngestContext, TariffVersion, TimezoneState, TimezoneSwitch,
    VisitorSalt,
};
use crate::privacy::ProjectSettings;
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn unreadable(_: sqlx::Error) -> LoadError {
    LoadError::Unavailable
}

pub(super) struct KeyRow {
    pub(super) id: Uuid,
    pub(super) environment: Uuid,
    /// Suspended in the cancel window, or revoked by the fence (the query
    /// returns no other revoked row): the key belongs to a deletion.
    pub(super) suspended: bool,
    /// A rotated identifier's `valid_until` or a backend key's `expires_at`.
    pub(super) not_after: Option<DateTime<Utc>>,
}

impl KeyRow {
    pub(super) fn read(row: &PgRow, channel: KeyChannel) -> Result<Self, LoadError> {
        let not_after = match channel {
            KeyChannel::Public => {
                let rotated: Option<DateTime<Utc>> =
                    row.try_get("rotated_at").map_err(unreadable)?;
                let valid_until: Option<DateTime<Utc>> =
                    row.try_get("valid_until").map_err(unreadable)?;
                // `valid_until` bounds an identifier only once it was rotated.
                rotated.and(valid_until)
            }
            KeyChannel::Backend => row.try_get("expires_at").map_err(unreadable)?,
        };
        Ok(Self {
            id: row.try_get("id").map_err(unreadable)?,
            environment: row.try_get("environment_id").map_err(unreadable)?,
            suspended: row
                .try_get::<Option<DateTime<Utc>>, _>("suspended_at")
                .map_err(unreadable)?
                .is_some()
                || row
                    .try_get::<Option<String>, _>("revoke_reason")
                    .map_err(unreadable)?
                    .is_some(),
            not_after,
        })
    }
}

pub(super) struct EnvironmentRow {
    pub(super) project_id: Uuid,
    pub(super) kind: EnvKind,
    pub(super) hostname_filter: bool,
    pub(super) paused: Option<DateTime<Utc>>,
}

impl EnvironmentRow {
    pub(super) fn read(row: &PgRow) -> Result<Self, LoadError> {
        let kind = match row
            .try_get::<String, _>("kind")
            .map_err(unreadable)?
            .as_str()
        {
            "production" => EnvKind::Production,
            "staging" => EnvKind::Staging,
            _ => return Err(LoadError::Unavailable),
        };
        Ok(Self {
            project_id: row.try_get("project_id").map_err(unreadable)?,
            kind,
            hostname_filter: row.try_get("hostname_filter_enabled").map_err(unreadable)?,
            paused: row.try_get("ingest_paused_at").map_err(unreadable)?,
        })
    }
}

pub(super) struct ProjectRow {
    pub(super) organization_id: Uuid,
    generation: i64,
    lifecycle: String,
    config_version: i32,
    /// `None` outside `active`: such a project only answers 410, and a
    /// purged one has neither zone nor settings left (2-29, ADR-0007 п. 9).
    pub(super) timezone: Option<TimezoneState>,
    settings: ProjectSettings,
}

impl ProjectRow {
    pub(super) fn read(row: &PgRow, environment: &EnvironmentRow) -> Result<Self, LoadError> {
        let lifecycle: String = row.try_get("lifecycle_state").map_err(unreadable)?;
        let organization_id = row.try_get("organization_id").map_err(unreadable)?;
        let generation = row.try_get("generation").map_err(unreadable)?;
        if lifecycle != "active" {
            return Ok(Self {
                organization_id,
                generation,
                lifecycle,
                config_version: 0,
                timezone: None,
                settings: ProjectSettings::default(),
            });
        }
        let policy: String = row.try_get("property_policy").map_err(unreadable)?;
        let allowlist: Option<Vec<String>> =
            row.try_get("property_allowlist").map_err(unreadable)?;
        Ok(Self {
            organization_id,
            generation,
            lifecycle,
            config_version: row.try_get("config_version").map_err(unreadable)?,
            timezone: Some(timezone(row)?),
            settings: ProjectSettings {
                production: environment.kind == EnvKind::Production,
                hostname_filter: environment.hostname_filter,
                project_domains: row.try_get("domains").map_err(unreadable)?,
                path_templates: row.try_get("path_templates").map_err(unreadable)?,
                blocked_event_names: row.try_get("blocked_event_names").map_err(unreadable)?,
                property_denylist: row.try_get("property_denylist").map_err(unreadable)?,
                property_allowlist: (policy == "allowlist")
                    .then_some(allowlist.unwrap_or_default()),
                deleted_property_keys: row.try_get("deleted_property_keys").map_err(unreadable)?,
            },
        })
    }
}

fn timezone(row: &PgRow) -> Result<TimezoneState, LoadError> {
    let zone: String = row.try_get("timezone").map_err(unreadable)?;
    let next: Option<String> = row.try_get("timezone_next").map_err(unreadable)?;
    let switch_at: Option<DateTime<Utc>> = row.try_get("timezone_switch_at").map_err(unreadable)?;
    let pending = match (next, switch_at) {
        (Some(next), Some(at)) => Some(TimezoneSwitch {
            timezone: parse_zone(&next)?,
            effective_at: at,
        }),
        _ => None,
    };
    Ok(TimezoneState {
        timezone: parse_zone(&zone)?,
        floor_date: row
            .try_get::<Option<NaiveDate>, _>("timezone_floor_date")
            .map_err(unreadable)?,
        floor_day_start: row
            .try_get("timezone_floor_day_start")
            .map_err(unreadable)?,
        effective_at: row.try_get("timezone_effective_at").map_err(unreadable)?,
        pending,
    })
}

/// An alias of `config/timezones.allow` becomes its canonical zone, so salts
/// and dates are keyed the same however the row spells it; a zone that left
/// the file with a tzdata update keeps working for the project that has it.
///
/// A project whose zone is no longer on the allow-list still loads (ADR-0006
/// «Проверка»); `ingest_project_timezone_unsupported_total` counts each such
/// load, with no label, so the operator learns it without a zone name or a
/// project id. It runs on every record load, a cold-cache one inside a request
/// included; the cost there is one scan of the 600-line allow-list next to the
/// database read of the record, and a counter increment only for an off-list zone.
pub(super) fn parse_zone(name: &str) -> Result<Tz, LoadError> {
    if !crate::time::is_on_allow_list(name) {
        metrics::counter!("ingest_project_timezone_unsupported_total").increment(1);
    }
    crate::time::project_timezone(name).map_err(|_| LoadError::Unavailable)
}

type VersionBoundary = (DateTime<Utc>, i32);

pub(super) struct Plan {
    entitlements: PlanEntitlements,
    hold: bool,
    version: i64,
    tariff_versions: Vec<TariffVersion>,
    /// The nearest future `effective_from`: the record must not outlive it.
    pub(super) next_version_at: Option<DateTime<Utc>>,
}

impl Plan {
    /// The version in effect at `now` is the newest one already effective; a
    /// row without a version stands for an organization without a plan.
    pub(super) fn read(rows: &[PgRow], now: DateTime<Utc>) -> Result<Self, LoadError> {
        // Successful SQL can still leave the plan unreadable. Preserve the
        // failed stage just as PgLoader::plan does for query failures.
        Self::decode(rows, now).map_err(|_| LoadError::PlanUnavailable)
    }

    fn decode(rows: &[PgRow], now: DateTime<Utc>) -> Result<Self, LoadError> {
        let mut tariff_versions = Vec::new();
        let mut current: Option<(&PgRow, Option<VersionBoundary>)> = None;
        let mut limits: Option<(&PgRow, VersionBoundary)> = None;
        let mut next_limit = None;
        for row in rows {
            let version: Option<i32> = row.try_get("version").map_err(unreadable)?;
            let from: Option<DateTime<Utc>> = row.try_get("effective_from").map_err(unreadable)?;
            let at: Option<DateTime<Utc>> =
                row.try_get("limits_effective_at").map_err(unreadable)?;
            if let (Some(at), Some(version)) = (at, version) {
                if newer_effective_at(limits.map(|(_, previous)| previous), (at, version), now) {
                    limits = Some((row, (at, version)));
                } else if at > now {
                    next_limit =
                        Some(next_limit.map_or(at, |previous: DateTime<Utc>| previous.min(at)));
                }
            }
            if let (Some(version), Some(from)) = (version, from) {
                tariff_versions.push(TariffVersion {
                    effective_from: from,
                    version: i64::from(version),
                });
                let newer = current.and_then(|(_, previous)| previous);
                if newer_effective_at(newer, (from, version), now) {
                    current = Some((row, Some((from, version))));
                }
            } else if current.is_none() {
                current = Some((row, None));
            }
        }
        let next_version_at = tariff_versions
            .iter()
            .map(|version| version.effective_from)
            .filter(|from| *from > now)
            .chain(next_limit)
            .min();
        let (_, _, version) = entitlements(current.map(|(row, _)| row))?;
        // Admission follows immediate limits; the tariff may remain trial
        // until the next hour. SQL-derived entitlement bounds are shared.
        let admission_row = limits.map(|(row, _)| row).or(current.map(|(row, _)| row));
        let (mut entitlements, hold, _) = entitlements(admission_row)?;
        if let Some((row, _)) = limits {
            // The view populates the quota window on its CP-clock-selected
            // row. Tariff selection above deliberately uses ingestion time.
            let window = select_quota_window(rows.iter().map(|row| {
                Ok((
                    row.try_get("window_start").map_err(unreadable)?,
                    row.try_get("window_end").map_err(unreadable)?,
                    row.try_get("window_credit").map_err(unreadable)?,
                ))
            }))?;
            let credit = window.map_or(0, |(_, _, credit)| credit);
            let window = window.map(|(start, end, _)| (start, end));
            entitlements.quota = quota(row, credit)?
                .zip(window)
                .map(|(limits, (start, end))| {
                    Arc::new(crate::http::control::WindowQuota { limits, start, end })
                });
        }
        Ok(Self {
            entitlements,
            hold,
            version,
            tariff_versions,
            next_version_at,
        })
    }
}

type WindowBounds = (DateTime<Utc>, DateTime<Utc>, i64);

/// The populated CP window is independent of the tariff version selected
/// with ingestion's clock. Partial or conflicting rows fail closed.
fn select_quota_window(
    rows: impl IntoIterator<
        Item = Result<(Option<DateTime<Utc>>, Option<DateTime<Utc>>, i64), LoadError>,
    >,
) -> Result<Option<WindowBounds>, LoadError> {
    let mut selected = None;
    for row in rows {
        let (start, end, credit) = row?;
        match (start, end) {
            (None, None) => {}
            (Some(start), Some(end)) if start < end && selected.is_none() => {
                selected = Some((start, end, credit));
            }
            _ => return Err(LoadError::Unavailable),
        }
    }
    Ok(selected)
}

pub(super) fn newer_effective_at(
    current: Option<(DateTime<Utc>, i32)>,
    candidate: (DateTime<Utc>, i32),
    now: DateTime<Utc>,
) -> bool {
    candidate.0 <= now && current.is_none_or(|current| candidate > current)
}

fn entitlements(row: Option<&PgRow>) -> Result<(PlanEntitlements, bool, i64), LoadError> {
    let Some(row) = row else {
        let inactive = PlanEntitlements {
            quota: None,
            state: EntitlementState::Inactive,
            ingest_allowed_from: None,
            ingest_stops_at: None,
        };
        return Ok((inactive, false, 0));
    };
    let kind: Option<String> = row.try_get("plan_kind").map_err(unreadable)?;
    let trial_eligible: bool = row.try_get("trial_eligible").map_err(unreadable)?;
    let hold: bool = row.try_get("organization_hold").map_err(unreadable)?;
    let ingest_allowed_from = row.try_get("ingest_allowed_from").map_err(unreadable)?;
    let window_start: Option<DateTime<Utc>> = row.try_get("window_start").map_err(unreadable)?;
    let window_end: Option<DateTime<Utc>> = row.try_get("window_end").map_err(unreadable)?;
    if window_start.is_some() != window_end.is_some() {
        return Err(LoadError::Unavailable);
    }
    let entitlements = PlanEntitlements {
        quota: None,
        state: entitlement_state(kind.as_deref(), trial_eligible, hold, ingest_allowed_from),
        ingest_allowed_from,
        ingest_stops_at: row.try_get("ingest_stops_at").map_err(unreadable)?,
    };
    let version: Option<i32> = row.try_get("version").map_err(unreadable)?;
    Ok((entitlements, hold, version.map(i64::from).unwrap_or(0)))
}

/// The state of the plan row in effect. A row without a plan version that
/// still allows ingestion is a started trial whose version is missing: the
/// view derives the bounds from the organization, but no tariff stands behind
/// them (2-02, M-2). Without that allowance it is no plan at all.
pub(super) fn entitlement_state(
    kind: Option<&str>,
    trial_eligible: bool,
    hold: bool,
    ingest_allowed_from: Option<DateTime<Utc>>,
) -> EntitlementState {
    match kind {
        _ if hold => EntitlementState::Hold,
        Some("trial") => EntitlementState::Trial { trial_eligible },
        Some("internal") => EntitlementState::Internal,
        Some("paid") => EntitlementState::Paid,
        None if ingest_allowed_from.is_some() => EntitlementState::VersionMissing,
        _ => EntitlementState::Inactive,
    }
}

fn quota(row: &PgRow, credit: i64) -> Result<Option<metrilark_metering::QuotaLimits>, LoadError> {
    let kind: Option<String> = row.try_get("plan_kind").map_err(unreadable)?;
    if kind.as_deref().is_none_or(|kind| kind == "internal") {
        return Ok(None);
    }
    let limits = metrilark_metering::QuotaLimits {
        included_events: row.try_get("included_events").map_err(unreadable)?,
        stop_point_pct: row.try_get("stop_point_pct").map_err(unreadable)?,
        trusted_stop_pct: row.try_get("trusted_stop_pct").map_err(unreadable)?,
        tolerance: row.try_get("tolerance").map_err(unreadable)?,
        staging_limit: row.try_get("staging_limit").map_err(unreadable)?,
        window_credit: credit,
        trial: kind.as_deref() == Some("trial"),
    };
    limits
        .valid()
        .then_some(Some(limits))
        .ok_or(LoadError::Unavailable)
}

/// Everything one load read, before the budget verdict.
pub(super) struct Parts {
    pub(super) key: KeyRow,
    pub(super) environment: EnvironmentRow,
    pub(super) project: ProjectRow,
    pub(super) plan: Plan,
    pub(super) salts: Vec<VisitorSalt>,
    pub(super) current_kid: u8,
}

pub(super) fn record(
    parts: Parts,
    credential: &Credential,
    sent: Instant,
    sent_utc: DateTime<Utc>,
) -> Resolved {
    let Parts {
        key,
        environment,
        project,
        plan,
        salts,
        current_kid,
    } = parts;
    let not_after = key.not_after.into_iter().chain(plan.next_version_at).min();
    let coverage = fresh_coverage(sent_utc, not_after);
    Resolved {
        tenant: tenant(&key, &environment, &project, credential.channel),
        key_channel: credential.channel,
        project_state: project_state(&key, &project),
        organization_hold: plan.hold,
        ingest_paused_at: environment.paused,
        fetched_at: sent,
        fetched_at_utc: sent_utc,
        plan: plan.entitlements,
        context: Arc::new(IngestContext {
            cp_version: plan.version,
            cp_valid_until: coverage.until,
            ingest_paused_at: environment.paused,
            coverage,
            config_version: i64::from(project.config_version),
            settings: project.settings,
            tariff_versions: plan.tariff_versions,
            timezone: project.timezone.unwrap_or_else(gone_timezone),
            salts,
            budgets: unverified(sent_utc),
            step6: None,
            current_kid,
        }),
        budget_refusal: None,
        admission: None,
        key_id: key.id,
        stale_until: None,
        not_after,
    }
}

fn tenant(
    key: &KeyRow,
    environment: &EnvironmentRow,
    project: &ProjectRow,
    channel: KeyChannel,
) -> AuthorizedTenant {
    AuthorizedTenant {
        organization_id: project.organization_id,
        project_id: environment.project_id,
        environment_id: key.environment,
        env_kind: environment.kind,
        source_class: match channel {
            KeyChannel::Public => SourceClass::PublicBrowser,
            KeyChannel::Backend => SourceClass::TrustedServer,
        },
        generation: project.generation,
    }
}

/// The zone of a record that never reaches the journal: a project outside
/// `active` is refused with 410 before the body is read.
fn gone_timezone() -> TimezoneState {
    TimezoneState {
        timezone: chrono_tz::UTC,
        floor_date: None,
        floor_day_start: None,
        effective_at: None,
        pending: None,
    }
}

/// A suspended key, or one the fence revoked, belongs to a project or
/// organization in deletion (ADR-0007 п. 9). It stays known, so the answer is
/// 410 `project_unavailable`, not 401.
fn project_state(key: &KeyRow, project: &ProjectRow) -> ProjectState {
    if project.lifecycle == "deleted" {
        ProjectState::Deleted
    } else if key.suspended || project.lifecycle != "active" {
        ProjectState::Suspended
    } else {
        ProjectState::Active
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use crate::http::control::WindowQuota;
    use crate::http::tests::support::{self, Harness};
    use metrilark_metering::QuotaLimits;

    #[tokio::test]
    async fn paid_tariff_rollover_keeps_cp_window_and_credit_with_either_clock_ahead() {
        use crate::journal_pg::{LocalDelta, QuotaCell, QuotaCount};
        use crate::pg_control::{budget::Observed, verdict::overlay};
        for cp_version in [0, 1] {
            for ingestion_version in [0, 1] {
                let hour = support::now();
                let start = hour - chrono::Duration::days(10);
                let end = hour + chrono::Duration::days(20);
                let rows = [0, 1].map(|version| {
                    Ok(if version == cp_version {
                        (Some(start), Some(end), 73)
                    } else {
                        (None, None, 0)
                    })
                });
                let (start, end, credit) = select_quota_window(rows).unwrap().unwrap();
                let ingestion_time =
                    hour + chrono::Duration::seconds(if ingestion_version == 0 { -1 } else { 1 });
                let mut selected_tariff = None;
                for boundary in [(hour - chrono::Duration::hours(1), 1), (hour, 2)] {
                    if newer_effective_at(selected_tariff, boundary, ingestion_time) {
                        selected_tariff = Some(boundary);
                    }
                }
                let mut resolved = support::resolved(SourceClass::TrustedServer);
                resolved.context = Arc::new(crate::journal::IngestContext {
                    cp_version: i64::from(selected_tariff.unwrap().1),
                    ..resolved.context.as_ref().clone()
                });
                resolved.plan.quota = Some(Arc::new(WindowQuota {
                    start,
                    end,
                    limits: QuotaLimits {
                        included_events: 100_000,
                        stop_point_pct: 120,
                        trusted_stop_pct: Some(150),
                        tolerance: 20_000,
                        staging_limit: 10_000,
                        window_credit: credit,
                        trial: false,
                    },
                }));
                let mut snapshot = crate::pg_control::tests::fakes::open_budget();
                for env_kind in [1, 2] {
                    for source_class in [1, 2] {
                        for bill_class in [1, 2, 3] {
                            snapshot.quota.insert(
                                QuotaCell {
                                    organization_id: resolved.tenant.organization_id,
                                    env_kind,
                                    source_class,
                                    bill_class,
                                },
                                QuotaCount {
                                    window_start: start,
                                    count: 0,
                                },
                            );
                        }
                    }
                }
                let resolved = overlay(
                    resolved,
                    &Observed::Fresh {
                        snapshot: Arc::new(snapshot),
                        age_ms: 0,
                    },
                    hour,
                    &LocalDelta::default(),
                    None,
                );
                assert_eq!(
                    resolved.plan.quota.as_ref().unwrap().limits.window_credit,
                    73
                );
                assert_eq!(Harness::with(resolved).send(support::event()).await.0, 202);
            }
        }
    }

    #[tokio::test]
    async fn trial_window_end_is_a_429_entitlement_boundary_not_authorization_expiry() {
        for source in [SourceClass::PublicBrowser, SourceClass::TrustedServer] {
            let template = support::resolved(source);
            let stop = support::now();
            let sent_utc = stop - chrono::Duration::seconds(1);
            let plan = Plan {
                entitlements: PlanEntitlements {
                    state: EntitlementState::Trial {
                        trial_eligible: true,
                    },
                    ingest_allowed_from: Some(stop - chrono::Duration::days(30)),
                    ingest_stops_at: Some(stop),
                    quota: Some(Arc::new(WindowQuota {
                        start: stop - chrono::Duration::days(30),
                        end: stop,
                        limits: QuotaLimits {
                            included_events: 100_000,
                            stop_point_pct: 100,
                            trusted_stop_pct: None,
                            tolerance: 4_000,
                            staging_limit: 10_000,
                            window_credit: 0,
                            trial: true,
                        },
                    })),
                },
                hold: false,
                version: 1,
                tariff_versions: template.context.tariff_versions.clone(),
                next_version_at: None,
            };
            let parts = Parts {
                key: KeyRow {
                    id: template.key_id,
                    environment: template.tenant.environment_id,
                    suspended: false,
                    not_after: None,
                },
                environment: EnvironmentRow {
                    project_id: template.tenant.project_id,
                    kind: EnvKind::Production,
                    hostname_filter: false,
                    paused: None,
                },
                project: ProjectRow {
                    organization_id: template.tenant.organization_id,
                    generation: 1,
                    lifecycle: "active".into(),
                    config_version: 1,
                    timezone: Some(template.context.timezone.clone()),
                    settings: Default::default(),
                },
                plan,
                salts: vec![],
                current_kid: 1,
            };
            let credential = Credential::new(
                template.key_channel,
                EnvKind::Production,
                if source == SourceClass::PublicBrowser {
                    support::PUBLIC.into()
                } else {
                    support::BACKEND.into()
                },
            );
            let mut resolved = record(parts, &credential, Instant::now(), sent_utc);
            assert_eq!(resolved.not_after, None);
            assert!(resolved.fresh(stop));
            assert!(resolved.plan.allows(sent_utc));
            assert!(!resolved.plan.allows(stop));
            resolved.admission = template.admission;
            let harness = Harness::with(resolved);
            let (status, headers, body) = harness.send(support::event()).await;
            assert_eq!(status, 429, "{body}");
            assert_eq!(headers["retry-after"], "300");
            assert_eq!(body["code"], "quota_exceeded");
            assert_eq!(harness.writer.calls(), 0);
        }
    }
}

#[cfg(test)]
mod unsupported_zone_counter {
    use super::{LoadError, parse_zone};
    use crate::http::tests::recorder::CounterLog;

    const COUNTER: &str = "ingest_project_timezone_unsupported_total";

    #[test]
    fn listed_names_and_aliases_are_not_counted() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        for name in ["Europe/Kyiv", "Europe/Kiev", "Asia/Calcutta"] {
            assert!(parse_zone(name).is_ok(), "{name}");
        }
        assert_eq!(log.total(COUNTER, &[]), 0);
    }

    #[test]
    fn a_zone_off_the_list_still_loads_and_is_counted_once_per_load() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        // `CET` is a tzdata name the allow-list excludes on purpose.
        assert_eq!(parse_zone("CET"), Ok(chrono_tz::CET));
        assert_eq!(log.total(COUNTER, &[]), 1);
        assert_eq!(parse_zone("CET"), Ok(chrono_tz::CET));
        assert_eq!(log.total(COUNTER, &[]), 2);
    }

    #[test]
    fn an_unknown_name_keeps_its_error_code_and_is_counted() {
        let log = CounterLog::default();
        let _guard = metrics::set_default_local_recorder(&log);
        assert_eq!(parse_zone("Not/AZone"), Err(LoadError::Unavailable));
        assert_eq!(log.total(COUNTER, &[]), 1);
    }
}
