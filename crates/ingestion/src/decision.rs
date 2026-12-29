//! Pure resolution under writer-owned locks. No input or durable state is mutated.
use crate::{
    SourceClass,
    journal::{
        BusinessKey, Candidate, Coverage, EventKey, EventOutcome, EventResult, KeyMatches,
        Persistence, PreparedEvent, RefusalCode, Step6Witness, TimezoneState, UnavailableReason,
        VersionedTag, WriteError, WriteInput, WriteOutput, WritePlan,
    },
    record::{BillClass, JournalRecord, PayloadV1},
    time,
    ua::{DeviceType, ParsedUa},
    validation::BATCH_LIMIT,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use chrono_tz::Tz;

pub fn resolve_batch(
    input: &WriteInput,
    received_at: DateTime<Utc>,
    matches: &KeyMatches,
) -> Result<WritePlan, WriteError> {
    validate_input(input, received_at)?;
    let mut plan = WritePlan {
        output: WriteOutput { events: Vec::new() },
        records: Vec::new(),
        event_keys: Vec::new(),
        business_keys: Vec::new(),
        cleaner_mismatches: 0,
    };
    for candidate in &input.candidates {
        let outcome = resolve_one(input, candidate, received_at, matches, &mut plan)?;
        plan.output.events.push(EventResult {
            index: candidate.index,
            event_id: candidate.event_id.clone(),
            outcome,
        });
    }
    check_admission(input, plan.event_keys.len(), received_at)?;
    plan.records = build_records(input, received_at, &plan.output)?;
    check_budget(input, &plan)?;
    Ok(plan)
}
fn build_records(
    input: &WriteInput,
    received_at: DateTime<Utc>,
    output: &WriteOutput,
) -> Result<Vec<JournalRecord>, WriteError> {
    input
        .candidates
        .iter()
        .zip(&output.events)
        .filter_map(|(candidate, result)| match result.outcome {
            EventOutcome::Accepted {
                late, clock_skew, ..
            } => Some(
                candidate
                    .prepared
                    .as_ref()
                    .map_err(|_| unavailable(UnavailableReason::InvalidWriteInput))
                    .and_then(|event| {
                        enrich(
                            input,
                            candidate,
                            event,
                            received_at,
                            time::TimeFlags { late, clock_skew },
                        )
                    }),
            ),
            _ => None,
        })
        .collect()
}
fn validate_input(input: &WriteInput, now: DateTime<Utc>) -> Result<(), WriteError> {
    // First: when budget-snapshot and CP-evidence failures coincide, the longer
    // 15 s class must win, otherwise clients would retry into a closed journal.
    check_budget_snapshot(&input.context.budgets.coverage, now)?;
    if now >= input.context.cp_valid_until {
        // Same 5 s class either way; the cause follows the key channel.
        return Err(unavailable(match input.tenant.source_class {
            SourceClass::PublicBrowser => UnavailableReason::StaleIfErrorPublicId,
            SourceClass::TrustedServer => UnavailableReason::BackendKeyTtlExpired,
        }));
    }
    if !input.context.coverage.contains(now) {
        return Err(unavailable(UnavailableReason::ProjectSnapshot));
    }
    // A candidate prepared for another tenant or snapshot is a writer-contract
    // violation, not a snapshot that failed to cover `received_at`.
    if !all_bound(input) {
        return Err(unavailable(UnavailableReason::InvalidWriteInput));
    }
    if !valid_indexes(input) {
        return Err(unavailable(UnavailableReason::InvalidWriteInput));
    }
    if input
        .context
        .ingest_paused_at
        .is_some_and(|paused| paused <= now)
    {
        return Err(WriteError::Refused {
            code: RefusalCode::QuotaExceeded,
            retry_after: 300,
        });
    }
    Ok(())
}
fn all_bound(input: &WriteInput) -> bool {
    input.candidates.iter().all(|candidate| {
        candidate.prepared.as_ref().map_or(true, |event| {
            event.is_bound_to(&input.tenant, &input.context)
        })
    })
}
fn valid_indexes(input: &WriteInput) -> bool {
    !input.candidates.is_empty()
        && input.candidates.len() <= BATCH_LIMIT
        && input
            .candidates
            .iter()
            .all(|candidate| usize::from(candidate.index) < BATCH_LIMIT)
        && input
            .candidates
            .windows(2)
            .all(|pair| pair[0].index < pair[1].index)
}
/// Nothing was written; the retry class comes from the reason alone.
fn invalid_input() -> WriteError {
    unavailable(UnavailableReason::InvalidWriteInput)
}
fn unavailable(reason: UnavailableReason) -> WriteError {
    WriteError::unavailable(reason, Persistence::NotWritten)
}
/// ADR-0001 §9: a budget snapshot that is old (> 30 s) or not yet published
/// closes admission with the 15 s class, not the 5 s CP-evidence class.
/// A `now` before the window means no snapshot covers it yet (initial state).
fn check_budget_snapshot(coverage: &Coverage, now: DateTime<Utc>) -> Result<(), WriteError> {
    let reason = if now < coverage.from {
        UnavailableReason::BudgetSnapshotMissing
    } else if now >= coverage.until {
        UnavailableReason::BudgetSnapshotStale
    } else {
        return Ok(());
    };
    Err(WriteError::unavailable(reason, Persistence::NotWritten))
}
fn resolve_one(
    input: &WriteInput,
    candidate: &Candidate,
    now: DateTime<Utc>,
    matches: &KeyMatches,
    plan: &mut WritePlan,
) -> Result<EventOutcome, WriteError> {
    let event = match &candidate.prepared {
        Ok(event) => event,
        Err(rejection) => return Ok(EventOutcome::Rejected(rejection.clone())),
    };
    let event_id = candidate.event_id.as_ref().ok_or_else(invalid_input)?;
    if let Some(key) = event_match(input, event_id, now, matches, plan) {
        let (outcome, mismatch) = compare_event(event, key)?;
        plan.cleaner_mismatches += usize::from(mismatch);
        return Ok(outcome);
    }
    if let Some(key) = business_match(input, event, now, matches, plan) {
        return Ok(EventOutcome::Duplicate {
            accepted_at: key.accepted_at,
            original_event_id: Some(key.original_event_id.clone()),
            business_key_duplicate: true,
        });
    }
    let flags = match time::check_time(event.occurred_at, now, input.tenant.source_class) {
        Ok(flags) => flags,
        Err(rejection) => return Ok(EventOutcome::Rejected(rejection)),
    };
    stage_keys(input, event_id, event, now, plan)?;
    Ok(EventOutcome::Accepted {
        accepted_at: now,
        late: flags.late,
        clock_skew: flags.clock_skew,
    })
}
fn live(accepted: DateTime<Utc>, now: DateTime<Utc>, hours: i64) -> bool {
    accepted >= now - Duration::hours(hours) && accepted < now + Duration::hours(1)
}
fn event_match<'a>(
    input: &WriteInput,
    id: &str,
    now: DateTime<Utc>,
    matches: &'a KeyMatches,
    plan: &'a WritePlan,
) -> Option<&'a EventKey> {
    plan.event_keys
        .iter()
        .chain(&matches.events)
        .filter(|key| {
            key.environment_id == input.tenant.environment_id
                && key.source_class == input.tenant.source_class
                && key.event_id == id
                && live(key.accepted_at, now, 96)
        })
        .min_by_key(|key| key.accepted_at)
}
fn business_match<'a>(
    input: &WriteInput,
    event: &PreparedEvent,
    now: DateTime<Utc>,
    matches: &'a KeyMatches,
    plan: &'a WritePlan,
) -> Option<&'a BusinessKey> {
    if input.tenant.source_class != SourceClass::TrustedServer {
        return None;
    }
    plan.business_keys
        .iter()
        .chain(&matches.businesses)
        .filter(|key| {
            key.environment_id == input.tenant.environment_id
                && key.name == event.name
                && live(key.accepted_at, now, 168)
                && event
                    .business_tags
                    .iter()
                    .any(|tag| tag.tag == key.fingerprint.tag)
        })
        .min_by_key(|key| key.accepted_at)
}
fn compare_event(
    event: &PreparedEvent,
    key: &EventKey,
) -> Result<(EventOutcome, bool), WriteError> {
    let current = event.event_tags.first().ok_or_else(invalid_input)?;
    let mismatch = current.fp_v != key.fingerprint.fp_v
        || current.cleaner_version != key.fingerprint.cleaner_version;
    let same = if mismatch {
        true
    } else {
        let tag = event
            .event_tags
            .iter()
            .find(|tag| tag.kid == key.fingerprint.kid)
            .ok_or_else(invalid_input)?;
        tag.tag == key.fingerprint.tag
    };
    Ok((
        if same {
            EventOutcome::Duplicate {
                accepted_at: key.accepted_at,
                original_event_id: None,
                business_key_duplicate: false,
            }
        } else {
            EventOutcome::Conflict
        },
        mismatch,
    ))
}
fn current_tag(tags: &[VersionedTag], kid: u8) -> Result<VersionedTag, WriteError> {
    tags.iter()
        .find(|tag| tag.kid == kid)
        .cloned()
        .ok_or_else(invalid_input)
}
fn stage_keys(
    input: &WriteInput,
    id: &str,
    event: &PreparedEvent,
    now: DateTime<Utc>,
    plan: &mut WritePlan,
) -> Result<(), WriteError> {
    plan.event_keys.push(EventKey {
        environment_id: input.tenant.environment_id,
        source_class: input.tenant.source_class,
        event_id: id.into(),
        accepted_at: now,
        fingerprint: current_tag(&event.event_tags, input.context.current_kid)?,
    });
    if event.has_business_key {
        plan.business_keys.push(BusinessKey {
            environment_id: input.tenant.environment_id,
            name: event.name.clone(),
            accepted_at: now,
            original_event_id: id.into(),
            fingerprint: current_tag(&event.business_tags, input.context.current_kid)?,
        });
    }
    Ok(())
}
fn enrich(
    input: &WriteInput,
    candidate: &Candidate,
    event: &PreparedEvent,
    now: DateTime<Utc>,
    flags: time::TimeFlags,
) -> Result<JournalRecord, WriteError> {
    let (date, tariff, payload) = enriched_payload(input, event, now)?;
    let record_bytes = i32::try_from(payload.len() + 120).map_err(|_| invalid_input())?;
    Ok(JournalRecord {
        accepted_at: now,
        environment_id: input.tenant.environment_id,
        source_class: input.tenant.source_class,
        event_id: candidate.event_id.clone().ok_or_else(invalid_input)?,
        organization_id: input.tenant.organization_id,
        project_id: input.tenant.project_id,
        env_kind: input.tenant.env_kind,
        record_bytes,
        batch_index: candidate.index,
        generation: input.tenant.generation,
        analytic_date: date,
        tariff_rules_version: tariff,
        // A signal is not a billable event: it reports on a pageview already
        // paid for. The class outside every quota and metric is reused.
        bill_class: if input.diagnostic || event.engagement.is_some() {
            BillClass::Diagnostic
        } else if input.tenant.source_class == SourceClass::PublicBrowser
            && input.visitor_input.parsed_ua.device_type == DeviceType::Bot
        {
            BillClass::Bot
        } else {
            BillClass::Billable
        },
        schema_version: event.schema_version,
        cleaner_version: crate::pii::CLEANER_VERSION,
        payload_format: 1,
        late: flags.late,
        clock_skew: flags.clock_skew,
        has_business_key: event.has_business_key,
        payload,
    })
}
fn enriched_payload(
    input: &WriteInput,
    event: &PreparedEvent,
    now: DateTime<Utc>,
) -> Result<(NaiveDate, i64, Vec<u8>), WriteError> {
    let context = &input.context;
    let (timezone, date, start) = calendar(&context.timezone, now)?;
    let tariff = context
        .tariff_versions
        .iter()
        .filter(|version| version.effective_from <= now)
        .max_by_key(|version| (version.effective_from, version.version))
        // Plan cache is loaded but has no version effective at `accepted_at`.
        .ok_or_else(|| unavailable(UnavailableReason::PlanVersionMissing))?;
    // A signal may name a pageview of another day or address: with a visitor
    // of its own it would tie two daily identifiers together (ADR-0011).
    let (visitor, ua) = if event.engagement.is_some() {
        (None, ParsedUa::default())
    } else {
        (
            visitor(input, timezone, date, now)?,
            input.visitor_input.parsed_ua.clone(),
        )
    };
    let payload = PayloadV1 {
        name: event.name.clone(),
        occurred_at: event.occurred_at.timestamp_millis(),
        url: event.url.clone(),
        referrer_host: event.referrer_host.clone(),
        referrer_source: event.referrer_source.clone(),
        properties: event.properties.clone(),
        visitor_id: visitor,
        ua,
        project_tz: timezone.name().into(),
        day_start: start,
        config_version: context.config_version,
        redactions: event.redactions.clone(),
        engagement: event.engagement.clone(),
    };
    let payload = serde_json::to_vec(&payload).map_err(|_| invalid_input())?;
    Ok((date, tariff.version, payload))
}
#[derive(Debug)]
struct ActiveTimezone {
    zone: Tz,
    floor: Option<NaiveDate>,
    floor_start: Option<DateTime<Utc>>,
    effective_at: Option<DateTime<Utc>>,
}
fn calendar(
    state: &TimezoneState,
    now: DateTime<Utc>,
) -> Result<(Tz, NaiveDate, DateTime<Utc>), WriteError> {
    // A floor date without its day start (or the reverse) contradicts itself: a
    // consistency error (15 s). A zone not yet effective at `now` is the coverage
    // race against `received_at` (5 s).
    if state.floor_date.is_some() != state.floor_day_start.is_some() {
        return Err(unavailable(UnavailableReason::CpSnapshotInconsistent));
    }
    if state.effective_at.is_some_and(|start| now < start) {
        return Err(unavailable(UnavailableReason::ProjectSnapshot));
    }
    let active = active_timezone(state, now);
    let local = now.with_timezone(&active.zone).date_naive();
    let date = active.floor.map_or(local, |floor| floor.max(local));
    let start = if active.floor == Some(date) {
        active.floor_start
    } else {
        time::local_day_start(date, active.zone).map(|midnight| {
            active
                .effective_at
                .map_or(midnight, |start| midnight.max(start))
        })
    }
    .ok_or_else(|| unavailable(UnavailableReason::CpSnapshotInconsistent))?;
    Ok((active.zone, date, start))
}
fn active_timezone(state: &TimezoneState, now: DateTime<Utc>) -> ActiveTimezone {
    match &state.pending {
        Some(pending) if pending.effective_at <= now => {
            let switched_date =
                time::analytic_date(pending.effective_at, state.timezone, state.floor_date);
            let grew = state.floor_date.is_none_or(|floor| switched_date > floor);
            ActiveTimezone {
                zone: pending.timezone,
                floor: Some(switched_date),
                floor_start: if grew {
                    Some(pending.effective_at)
                } else {
                    state.floor_day_start
                },
                effective_at: Some(pending.effective_at),
            }
        }
        _ => ActiveTimezone {
            zone: state.timezone,
            floor: state.floor_date,
            floor_start: state.floor_day_start,
            effective_at: state.effective_at,
        },
    }
}
/// One visitor salt a control-plane snapshot taken at `now` must carry: a zone
/// and analytic date [`calendar`] can return while the snapshot is valid, and
/// the interval in which that date is in use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SaltDate {
    pub zone: Tz,
    pub date: NaiveDate,
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
}
/// A date is loaded this long before its first use: the rotator's lead (ADR-0005 §3).
const SALT_LEAD: Duration = Duration::hours(1);
/// The rotator keeps a salt this long after its local date has ended.
const SALT_GRACE: Duration = Duration::minutes(5);

/// The dates of [`calendar`] for the current zone and for a timezone change
/// that takes effect within the lead. Both functions read the same floor, so a
/// salt exists for every date an event can be stamped with.
pub(crate) fn salt_dates(state: &TimezoneState, now: DateTime<Utc>) -> Vec<SaltDate> {
    let mut dates = Vec::new();
    let change = state.pending.as_ref().map(|pending| pending.effective_at);
    // Until the change takes effect, events are still stamped in the old zone.
    if change.is_none_or(|at| at > now) {
        push_zone_dates(&mut dates, &active_timezone(state, now), now, now);
    }
    if let Some(at) = change.filter(|at| *at - now <= SALT_LEAD) {
        let first_use = at.max(now);
        push_zone_dates(
            &mut dates,
            &active_timezone(state, first_use),
            first_use,
            now,
        );
    }
    dates
}
fn push_zone_dates(
    dates: &mut Vec<SaltDate>,
    active: &ActiveTimezone,
    at: DateTime<Utc>,
    now: DateTime<Utc>,
) {
    let local = at.with_timezone(&active.zone).date_naive();
    let today = active.floor.map_or(local, |floor| floor.max(local));
    push_salt_date(dates, active, today);
    // A floor ahead of the local date stays the analytic date past midnight.
    let next = local.succ_opt().filter(|next| *next > today);
    if let Some(next) = next
        && time::local_day_start(next, active.zone)
            .is_some_and(|start| start > at && start - now <= SALT_LEAD)
    {
        push_salt_date(dates, active, next);
    }
}
fn push_salt_date(dates: &mut Vec<SaltDate>, active: &ActiveTimezone, date: NaiveDate) {
    let start = time::local_day_start(date, active.zone);
    let end = date
        .succ_opt()
        .and_then(|next| time::local_day_start(next, active.zone));
    let (Some(start), Some(end)) = (start, end) else {
        return;
    };
    // A floor date is in use from the change that raised it, which precedes its
    // local midnight after a westward change.
    let from = match active.floor_start {
        Some(floor_start) if active.floor == Some(date) => start.min(floor_start),
        _ => start,
    };
    if !dates
        .iter()
        .any(|known| known.zone == active.zone && known.date == date)
    {
        dates.push(SaltDate {
            zone: active.zone,
            date,
            from,
            until: end + SALT_GRACE,
        });
    }
}
fn visitor(
    input: &WriteInput,
    timezone: Tz,
    date: NaiveDate,
    now: DateTime<Utc>,
) -> Result<Option<u64>, WriteError> {
    if input.tenant.source_class == SourceClass::TrustedServer || input.visitor_input.ip.is_none() {
        return Ok(None);
    }
    let salt = input
        .context
        .salts
        .iter()
        .find(|salt| {
            salt.timezone == timezone && salt.analytic_date == date && salt.usage.contains(now)
        })
        .ok_or_else(salt_unavailable)?;
    crate::visitor::visitor_id(
        &salt.bytes,
        input.tenant.project_id,
        input.tenant.environment_id,
        input.visitor_input.ip,
        Some(&input.visitor_input.normalized_ua),
        input.tenant.source_class,
    )
    .map_err(|_| salt_unavailable())
}
fn salt_unavailable() -> WriteError {
    WriteError::unavailable(UnavailableReason::SaltStore, Persistence::NotWritten)
}
fn check_admission(
    input: &WriteInput,
    new_count: usize,
    received_at: DateTime<Utc>,
) -> Result<(), WriteError> {
    if new_count == 0 {
        return Ok(());
    }
    // A missing or too small step-6 grant is an admission decision (2-03 seam),
    // the class the HTTP layer uses for a missing request admission.
    let missing = || unavailable(UnavailableReason::AdmissionGrantMissing);
    match input.context.step6.as_ref().ok_or_else(missing)? {
        Step6Witness::Admitted { max_new_events } if new_count <= *max_new_events => Ok(()),
        Step6Witness::Admitted { .. } => Err(missing()),
        Step6Witness::Quota {
            max_new_events,
            check,
        } if new_count <= *max_new_events => {
            if input.tenant.source_class == SourceClass::PublicBrowser {
                return Ok(());
            }
            match check.stopped_at(received_at).map_err(unavailable)? {
                false => Ok(()),
                true => Err(WriteError::Refused {
                    code: RefusalCode::QuotaExceeded,
                    retry_after: 300,
                }),
            }
        }
        Step6Witness::Quota { .. } => Err(missing()),
        Step6Witness::Refused { code, retry_after } => Err(WriteError::Refused {
            code: *code,
            retry_after: *retry_after,
        }),
    }
}
/// Bytes beyond the snapshot are a full journal (ADR-0001 §9); event or business
/// keys beyond it are the service-wide key budget. Both are 15 s.
fn check_budget(input: &WriteInput, plan: &WritePlan) -> Result<(), WriteError> {
    let budgets = &input.context.budgets;
    let bytes = plan
        .records
        .iter()
        .try_fold(0usize, |sum, record| {
            usize::try_from(record.record_bytes)
                .ok()
                .and_then(|bytes| sum.checked_add(bytes))
        })
        .ok_or_else(|| unavailable(UnavailableReason::JournalFull))?;
    if bytes > budgets.available_record_bytes {
        return Err(unavailable(UnavailableReason::JournalFull));
    }
    if plan.event_keys.len() > budgets.available_event_keys
        || plan.business_keys.len() > budgets.available_business_keys
    {
        return Err(unavailable(UnavailableReason::KeyBudget));
    }
    Ok(())
}

#[cfg(test)]
mod salt_date_tests {
    use super::{calendar, salt_dates};
    use crate::journal::{TimezoneState, TimezoneSwitch};
    use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
    use chrono_tz::Tz;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().expect("instant")
    }

    fn zone(name: &str) -> Tz {
        name.parse().expect("zone")
    }

    fn plain(timezone: Tz) -> TimezoneState {
        TimezoneState {
            timezone,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        }
    }

    fn changing(from: Tz, to: Tz, effective_at: DateTime<Utc>) -> TimezoneState {
        TimezoneState {
            pending: Some(TimezoneSwitch {
                timezone: to,
                effective_at,
            }),
            ..plain(from)
        }
    }

    /// The date `calendar` stamps at `received` has a salt in a snapshot taken
    /// at `received` and in one taken a full cache TTL earlier.
    fn assert_salted(state: &TimezoneState, received: DateTime<Utc>) {
        let Ok((timezone, date, _)) = calendar(state, received) else {
            return; // Not covered by this snapshot at all: a 503 before any salt.
        };
        for age in [0, 59] {
            let dates = salt_dates(state, received - Duration::seconds(age));
            assert!(
                dates.iter().any(|salt| salt.zone == timezone
                    && salt.date == date
                    && salt.from <= received
                    && received < salt.until),
                "no salt for {timezone} {date} at {received}, snapshot {age} s old: {dates:?}"
            );
        }
    }

    /// Every seven minutes over `hours`, and every second around each pivot.
    fn assert_salted_through(
        state: &TimezoneState,
        from: DateTime<Utc>,
        hours: i64,
        pivots: &[DateTime<Utc>],
    ) {
        let mut received = from;
        while received < from + Duration::hours(hours) {
            assert_salted(state, received);
            received += Duration::minutes(7);
        }
        for pivot in pivots {
            for offset in -90..=90 {
                assert_salted(state, *pivot + Duration::seconds(offset));
            }
            assert_salted(state, *pivot - Duration::milliseconds(1));
        }
    }

    /// Local dates of 2027 whose midnight does not exist in `timezone`.
    fn midnight_gaps(timezone: Tz) -> Vec<NaiveDate> {
        NaiveDate::from_ymd_opt(2027, 1, 1)
            .expect("date")
            .iter_days()
            .take(365)
            .filter(|date| {
                let midnight = date.and_hms_opt(0, 0, 0).expect("midnight");
                timezone.from_local_datetime(&midnight).earliest().is_none()
            })
            .collect()
    }

    #[test]
    fn a_midnight_inside_a_dst_gap_keeps_both_days_salted() {
        let mut gaps = 0;
        for name in [
            "Africa/Cairo",
            "America/Santiago",
            "Asia/Beirut",
            "America/Havana",
            "Atlantic/Azores",
        ] {
            let timezone = zone(name);
            for date in midnight_gaps(timezone) {
                gaps += 1;
                let start = crate::time::local_day_start(date, timezone).expect("first instant");
                assert_salted_through(&plain(timezone), start - Duration::hours(30), 60, &[start]);
                // The day before the gap ends at that first instant, not never.
                let before = salt_dates(&plain(timezone), start - Duration::minutes(30));
                let previous = date.pred_opt().expect("previous date");
                assert!(
                    before
                        .iter()
                        .any(|salt| salt.date == previous && salt.until > start),
                    "{name}: {before:?}"
                );
                assert!(
                    before
                        .iter()
                        .any(|salt| salt.date == date && salt.from == start),
                    "{name}: the gap date is loaded inside the lead: {before:?}"
                );
            }
        }
        assert!(gaps > 0, "the pinned tzdata has a midnight gap in 2027");
    }

    #[test]
    fn a_westward_change_salts_the_floor_date_from_the_change() {
        // UTC is already on the 12th; New York is still on the 11th for 5 h.
        let change = at("2026-11-12T03:00:00Z");
        let new_york = zone("America/New_York");
        let floor = NaiveDate::from_ymd_opt(2026, 11, 12).expect("date");
        let pending = changing(chrono_tz::UTC, new_york, change);
        assert_salted_through(&pending, change - Duration::hours(3), 40, &[change]);
        let at_change = salt_dates(&pending, change);
        assert!(
            at_change
                .iter()
                .any(|salt| salt.zone == new_york && salt.date == floor && salt.from <= change),
            "{at_change:?}"
        );

        // The same state after the control plane materialized the change.
        let materialized = TimezoneState {
            floor_date: Some(floor),
            floor_day_start: Some(change),
            effective_at: Some(change),
            ..plain(new_york)
        };
        assert_salted_through(&materialized, change, 40, &[change]);
    }

    #[test]
    fn two_westward_changes_in_a_row_never_lose_the_salt() {
        // Golden 41: Kiritimati → Pago_Pago → UTC, a floor a day ahead.
        let kiritimati = zone("Pacific/Kiritimati");
        let pago_pago = zone("Pacific/Pago_Pago");
        let first = at("2026-11-11T12:00:00Z");
        let second = first + Duration::hours(6);
        let floor = NaiveDate::from_ymd_opt(2026, 11, 12).expect("date");
        assert_salted_through(
            &changing(kiritimati, pago_pago, first),
            first - Duration::hours(3),
            12,
            &[first],
        );
        let after_first = TimezoneState {
            floor_date: Some(floor),
            floor_day_start: Some(first),
            effective_at: Some(first),
            pending: Some(TimezoneSwitch {
                timezone: chrono_tz::UTC,
                effective_at: second,
            }),
            ..plain(pago_pago)
        };
        assert_salted_through(&after_first, first, 30, &[second]);
        // The second change does not raise the floor: its day start stays.
        let after_second = TimezoneState {
            floor_date: Some(floor),
            floor_day_start: Some(first),
            effective_at: Some(second),
            ..plain(chrono_tz::UTC)
        };
        assert_salted_through(&after_second, second, 40, &[second]);
    }

    #[test]
    fn an_eastward_change_is_salted_on_both_sides() {
        let change = at("2026-11-11T20:00:00Z");
        let state = changing(chrono_tz::UTC, zone("Pacific/Kiritimati"), change);
        assert_salted_through(&state, change - Duration::hours(3), 40, &[change]);
    }

    #[test]
    fn the_next_date_and_a_distant_change_wait_for_the_lead() {
        let tomorrow = NaiveDate::from_ymd_opt(2026, 11, 12).expect("date");
        let early = salt_dates(&plain(chrono_tz::UTC), at("2026-11-11T22:59:00Z"));
        assert!(early.iter().all(|salt| salt.date != tomorrow), "{early:?}");
        let inside = salt_dates(&plain(chrono_tz::UTC), at("2026-11-11T23:00:00Z"));
        assert!(
            inside.iter().any(|salt| salt.date == tomorrow),
            "{inside:?}"
        );

        // A change a day away needs no salt of the new zone yet.
        let new_york = zone("America/New_York");
        let distant = changing(chrono_tz::UTC, new_york, at("2026-11-12T12:00:00Z"));
        let dates = salt_dates(&distant, at("2026-11-11T12:00:00Z"));
        assert!(dates.iter().all(|salt| salt.zone != new_york), "{dates:?}");
    }
}
