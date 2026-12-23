//! Typed report rejects mapped to OpenAPI `ReportError` / `Error`.

use chrono::NaiveDate;
use serde_json::{Value, json};

/// Why a report request is refused before (or instead of) reading data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportReject {
    /// 422 `validation_failed` with `details.fields`.
    Validation {
        path: &'static str,
        code: &'static str,
    },
    /// 422 with a top-level report code and optional `allowed_period`.
    Limit {
        code: &'static str,
        allowed_from: Option<NaiveDate>,
        allowed_to: Option<NaiveDate>,
    },
    /// 422 `filter_not_allowed` with `details.fields` pointing at the request field.
    FilterNotAllowed { path: String },
    /// 409 while the project (or held project) is fenced.
    ProjectDeleting,
    /// 503 — ClickHouse unreachable or report backend not ready.
    Unavailable { retry_after: u64 },
}

impl ReportReject {
    pub fn field(path: &'static str, code: &'static str) -> Self {
        Self::Validation { path, code }
    }

    pub fn history_not_retained(allowed_from: Option<NaiveDate>, to: NaiveDate) -> Self {
        Self::Limit {
            code: "history_not_retained",
            allowed_from,
            allowed_to: allowed_from.map(|_| to),
        }
    }

    pub fn raw_not_retained(allowed_from: Option<NaiveDate>, to: NaiveDate) -> Self {
        Self::Limit {
            code: "raw_not_retained",
            allowed_from,
            allowed_to: allowed_from.map(|_| to),
        }
    }

    pub fn range_too_large(allowed_from: NaiveDate, to: NaiveDate) -> Self {
        Self::Limit {
            code: "range_too_large",
            allowed_from: Some(allowed_from),
            allowed_to: Some(to),
        }
    }

    pub fn unavailable() -> Self {
        Self::Unavailable { retry_after: 1 }
    }

    /// Dimension / property key excluded from reports (held, deleted, cardinality).
    ///
    /// `path` is the OpenAPI request field (`path.dimension` or `query.filter[i]`).
    pub fn filter_not_allowed(path: impl Into<String>) -> Self {
        Self::FilterNotAllowed { path: path.into() }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation { .. } => "validation_failed",
            Self::Limit { code, .. } => code,
            Self::FilterNotAllowed { .. } => "filter_not_allowed",
            Self::ProjectDeleting => "project_deleting",
            Self::Unavailable { .. } => "temporarily_unavailable",
        }
    }

    pub fn details(&self) -> Option<Value> {
        match self {
            Self::Validation { path, code } => {
                Some(json!({"fields":[{"path": path, "code": code}]}))
            }
            Self::FilterNotAllowed { path } => {
                Some(json!({"fields":[{"path": path, "code": "not_allowed"}]}))
            }
            Self::Limit {
                allowed_from: Some(from),
                allowed_to: Some(to),
                ..
            } => {
                let max_days = (*to - *from).num_days() + 1;
                Some(json!({
                    "allowed_period": {
                        "from": from.to_string(),
                        "to": to.to_string(),
                        "max_days": max_days,
                    }
                }))
            }
            Self::Limit { .. } | Self::ProjectDeleting | Self::Unavailable { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn allowed_period_includes_max_days() {
        let from = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let to = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap();
        let details = ReportReject::range_too_large(from, to)
            .details()
            .expect("details");
        assert_eq!(details["allowed_period"]["from"], "2026-01-01");
        assert_eq!(details["allowed_period"]["to"], "2026-01-10");
        assert_eq!(details["allowed_period"]["max_days"], 10);
    }

    #[test]
    fn filter_not_allowed_includes_fields_path() {
        let err = ReportReject::filter_not_allowed("path.dimension");
        assert_eq!(err.code(), "filter_not_allowed");
        let details = err.details().expect("details");
        assert_eq!(details["fields"][0]["path"], "path.dimension");
        assert_eq!(details["fields"][0]["code"], "not_allowed");
    }
}
