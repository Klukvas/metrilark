//! Only this constructor accepts raw event fields. It retains no business key.
use super::{AuthorizedTenant, Candidate, IngestContext, VersionedTag};
use crate::{
    Rejection,
    fingerprint::Keyring,
    privacy,
    record::{Engagement, Redactions},
    validation::Event,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

#[derive(Clone)]
pub struct PreparedEvent {
    binding: PreparedBinding,
    pub(crate) name: String,
    pub(crate) schema_version: u8,
    pub(crate) occurred_at: DateTime<Utc>,
    pub(crate) url: Option<privacy::CleanUrl>,
    pub(crate) referrer_host: Option<String>,
    pub(crate) referrer_source: Option<String>,
    pub(crate) properties: Map<String, Value>,
    pub(crate) has_business_key: bool,
    pub(crate) redactions: Redactions,
    pub(crate) engagement: Option<Engagement>,
    pub event_tags: Vec<VersionedTag>,
    pub business_tags: Vec<VersionedTag>,
}
#[derive(Clone, PartialEq, Eq)]
struct PreparedBinding {
    tenant: AuthorizedTenant,
    cp_version: i64,
    cp_valid_until: DateTime<Utc>,
    ingest_paused_at: Option<DateTime<Utc>>,
    config_version: i64,
    current_kid: u8,
}
impl PreparedBinding {
    fn new(tenant: &AuthorizedTenant, context: &IngestContext) -> Self {
        Self {
            tenant: tenant.clone(),
            cp_version: context.cp_version,
            cp_valid_until: context.cp_valid_until,
            ingest_paused_at: context.ingest_paused_at,
            config_version: context.config_version,
            current_kid: context.current_kid,
        }
    }
}
impl PreparedEvent {
    pub(crate) fn is_bound_to(&self, tenant: &AuthorizedTenant, context: &IngestContext) -> bool {
        self.binding == PreparedBinding::new(tenant, context)
    }
}
impl std::fmt::Debug for PreparedEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreparedEvent([redacted])")
    }
}
impl Candidate {
    /// An engagement signal (ADR-0011) that passed validation.
    pub(crate) fn is_signal(&self) -> bool {
        self.prepared
            .as_ref()
            .is_ok_and(|event| event.engagement.is_some())
    }
    /// Caller has validated the event schema and rate-limited UA work already.
    pub fn prepare(
        index: u16,
        event: &Event,
        tenant: &AuthorizedTenant,
        context: &IngestContext,
        keyring: &Keyring,
        origin: Option<&str>,
    ) -> Self {
        Self {
            index,
            event_id: Some(event.event_id.clone()),
            prepared: prepare(event, tenant, context, keyring, origin),
        }
    }
}
#[cfg(feature = "test-hooks")]
impl Candidate {
    /// A prepared candidate with the given tags, for the journal fixtures (E3,
    /// E4) that drive the product writer with synthetic keys. No submitted
    /// field passes through it; a production build does not have it.
    pub fn synthetic(
        index: u16,
        event_id: &str,
        name: &str,
        (event_tags, business_tags): (Vec<VersionedTag>, Vec<VersionedTag>),
        tenant: &AuthorizedTenant,
        context: &IngestContext,
    ) -> Self {
        Self {
            index,
            event_id: Some(event_id.to_owned()),
            prepared: Ok(PreparedEvent {
                binding: PreparedBinding::new(tenant, context),
                name: name.to_owned(),
                schema_version: 1,
                occurred_at: Utc::now(),
                url: None,
                referrer_host: None,
                referrer_source: None,
                properties: Map::new(),
                has_business_key: !business_tags.is_empty(),
                redactions: Redactions::default(),
                engagement: None,
                event_tags,
                business_tags,
            }),
        }
    }
}
fn tags(keyring: &Keyring, object: &Value) -> Result<Vec<VersionedTag>, Rejection> {
    keyring
        .business_candidates(object)?
        .into_iter()
        .map(|(kid, tag)| {
            Ok(VersionedTag {
                kid,
                fp_v: 1,
                cleaner_version: crate::pii::CLEANER_VERSION,
                tag,
            })
        })
        .collect()
}
fn prepare(
    event: &Event,
    tenant: &AuthorizedTenant,
    context: &IngestContext,
    keyring: &Keyring,
    origin: Option<&str>,
) -> Result<PreparedEvent, Rejection> {
    let stage1 = privacy::stage_one(event)?;
    privacy::check_project(
        &event.name,
        &stage1,
        origin,
        tenant.source_class,
        &context.settings,
    )?;
    let fingerprint = crate::fingerprint::fingerprint_object(
        event,
        &stage1,
        tenant.environment_id,
        tenant.source_class,
    )?;
    let business_tags = business_tags(&stage1, tenant, event, keyring)?;
    let stage2 = privacy::stage_two(&stage1, &context.settings);
    let redactions = Redactions::from_cleaning(event, &stage1, &stage2);
    let package = is_package(event);
    Ok(PreparedEvent {
        binding: PreparedBinding::new(tenant, context),
        name: event.name.clone(),
        schema_version: event.schema_version,
        occurred_at: crate::time::parse_occurred_at(&event.occurred_at)?,
        referrer_source: privacy::referrer_source(stage2.referrer_host.as_deref(), package),
        url: stage2.url,
        referrer_host: stage2.referrer_host,
        properties: stage2.properties,
        has_business_key: stage1.business_key.is_some(),
        redactions,
        engagement: event.engagement(),
        event_tags: tags(keyring, &fingerprint)?,
        business_tags,
    })
}

fn is_package(event: &Event) -> bool {
    event
        .referrer
        .as_ref()
        .is_some_and(|url| url.starts_with("android-app:"))
}

fn business_tags(
    stage1: &privacy::StageOne,
    tenant: &AuthorizedTenant,
    event: &Event,
    keyring: &Keyring,
) -> Result<Vec<VersionedTag>, Rejection> {
    stage1
        .business_key
        .as_ref()
        .map(|key| {
            tags(
                keyring,
                &crate::fingerprint::business_object(tenant.environment_id, &event.name, key),
            )
        })
        .transpose()
        .map(|tags| tags.unwrap_or_default())
}
