//! Shared StepMatch body parsing for goals and funnels.
use crate::error::ApiError;
use metrilark_control::goal::{SourceClass, StepKind, StepMatch};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawStep {
    #[serde(rename = "type")]
    kind: String,
    path: Option<String>,
    name: Option<String>,
    source_class: Option<String>,
}

pub(super) fn parse(raw: RawStep, path: &str) -> Result<StepMatch, ApiError> {
    let kind = match raw.kind.as_str() {
        "pageview" => StepKind::Pageview,
        "event" => StepKind::Event,
        _ => {
            return Err(ApiError::field_owned(
                format!("{path}/type"),
                "invalid_format",
            ));
        }
    };
    let source_class = match raw.source_class.as_deref() {
        None => None,
        Some(value) => Some(SourceClass::parse(value).ok_or_else(|| {
            ApiError::field_owned(format!("{path}/source_class"), "invalid_format")
        })?),
    };
    Ok(StepMatch {
        kind,
        path: raw.path,
        name: raw.name,
        source_class,
    })
}
