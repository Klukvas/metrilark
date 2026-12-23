//! The report answers of an export job (4-06 S11b, D-14): the routes' own
//! assembly after their admission, for the job's requester without a
//! session. Every read repeats that member's admission under the report
//! operation's rule, only for the job's organization and project; the query
//! is the job's stored request, parsed as a report query is. One call at a
//! time, each through the organization's report queue.

use super::params::ReportParams;
use super::{breakdown, goals, overview, overview_frame, timeseries};
use crate::authz;
use crate::error::ApiError;
use crate::exports::job::{ExportRequest, ReportSource, SourceError, SourceFuture};
use crate::http::App;
use axum::http::StatusCode;
use metrilark_control::authz::Rule;
use metrilark_query::export::{BREAKDOWN_LIMIT, Dataset, EXPORT_METRICS, ReportAnswers};
use metrilark_query::{builtin_dimensions, scope_of};
use metrilark_storage::export::{FailCode, RunningExport};
use metrilark_storage::projects::{ExportReader, PgProjects, ProjectView, ReportReader};
use serde_json::Value;
use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

/// A call the report queue turns away is asked again after its
/// `Retry-After`, this many times in all: an export waits behind its
/// organization's own reports rather than failing (ADR-0004 §12).
const QUEUE_ATTEMPTS: u32 = 12;

const OVERVIEW: &str = "getOverviewReport";
const BREAKDOWN: &str = "getBreakdownReport";
const TIMESERIES: &str = "getTimeseriesReport";
const GOALS: &str = "getGoalsReport";

/// The answers of export jobs from the report assembly of this process.
#[derive(Debug, Clone)]
pub struct ExportReports {
    app: App,
}

impl ExportReports {
    pub fn new(app: App) -> Self {
        Self { app }
    }
}

impl ReportSource for ExportReports {
    fn answers<'a>(
        &'a self,
        job: &'a RunningExport,
        request: &'a ExportRequest,
    ) -> SourceFuture<'a> {
        Box::pin(async move {
            let reader = job.reader();
            let call = ExportCall {
                app: &self.app,
                repository: self.app.auth.projects(),
                reader: &reader,
                requester: job.requested_by,
                request,
            };
            call.answers().await.map_err(|error| refused(&error))
        })
    }
}

/// A refusal of a report read as the job's failure: the requester's account
/// (401), membership or project (403, 404, 409) as the checks around the
/// build would fail it; anything else is the job's own failure.
fn refused(error: &ApiError) -> SourceError {
    let code = match error.status {
        StatusCode::UNAUTHORIZED => FailCode::AccountDeleted,
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::CONFLICT => {
            FailCode::EntityDeleted
        }
        _ => return SourceError::internal(error.code),
    };
    SourceError {
        cause: error.code,
        code,
    }
}

struct ExportCall<'a> {
    app: &'a App,
    repository: PgProjects,
    reader: &'a ExportReader,
    /// The job's requester: the user gate of the report queue counts their
    /// exports with their own reports.
    requester: uuid::Uuid,
    request: &'a ExportRequest,
}

impl ExportCall<'_> {
    fn reader(&self) -> ReportReader<'_> {
        ReportReader::Export(self.reader)
    }

    async fn answers(&self) -> Result<ReportAnswers, ApiError> {
        let view = self
            .repository
            .get_project(
                self.reader(),
                authz::rule(OVERVIEW)?,
                self.reader.organization(),
                self.reader.project(),
            )
            .await
            .map_err(ApiError::from)?;
        let mut answers = ReportAnswers {
            overview: queued(|| self.frame_report(&view, None)).await?,
            ..ReportAnswers::default()
        };
        for dataset in &self.request.datasets {
            match dataset {
                Dataset::Overview => {}
                Dataset::TimeseriesDay => answers.timeseries = self.timeseries(&view).await?,
                Dataset::Breakdowns => answers.breakdowns = self.breakdowns(&view).await?,
                Dataset::Goals => {
                    answers.goals = Some(data(queued(|| self.goals(&view)).await?)?);
                }
            }
        }
        Ok(answers)
    }

    /// The job's request as a report query string, plus `extra` pairs.
    fn params(&self, extra: &[(&str, &str)]) -> Result<ReportParams, ApiError> {
        let request = self.request;
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("environment", &request.environment)
            .append_pair("from", &request.period.from.to_string())
            .append_pair("to", &request.period.to.to_string())
            .append_pair("timezone", &request.timezone);
        for filter in &request.filters {
            query.append_pair("filter", filter);
        }
        for (key, value) in extra {
            query.append_pair(key, value);
        }
        ReportParams::parse(&query.finish())
    }

    /// `getOverviewReport` (whole envelope) or one `getBreakdownReport`.
    async fn frame_report(
        &self,
        view: &ProjectView,
        dimension: Option<&str>,
    ) -> Result<Value, ApiError> {
        let (rule, params) = match dimension {
            None => (authz::rule(OVERVIEW)?, self.params(&[])?),
            Some(_) => (
                authz::rule(BREAKDOWN)?,
                self.params(&[("limit", &BREAKDOWN_LIMIT.to_string())])?,
            ),
        };
        let (frame, _) = overview_frame::admit_overview(
            self.app,
            &self.repository,
            self.reader(),
            rule,
            self.reader.organization(),
            self.requester,
            self.reader.project(),
            view,
            dimension,
            &params,
        )
        .await?;
        match dimension {
            Some(dimension) => breakdown::breakdown_report(frame, dimension).await,
            None => overview::overview_report(frame, None).await,
        }
    }

    async fn timeseries(&self, view: &ProjectView) -> Result<Vec<Value>, ApiError> {
        let rule = authz::rule(TIMESERIES)?;
        let mut series = Vec::with_capacity(EXPORT_METRICS.len());
        for metric in EXPORT_METRICS {
            let params = self.params(&[("interval", "day"), ("metric", metric)])?;
            let envelope = queued(|| {
                timeseries::timeseries_report(
                    self.app,
                    &self.repository,
                    self.reader(),
                    rule,
                    self.reader.organization(),
                    self.requester,
                    self.reader.project(),
                    view,
                    &params,
                )
            })
            .await?;
            series.push(data(envelope)?);
        }
        Ok(series)
    }

    async fn goals(&self, view: &ProjectView) -> Result<Value, ApiError> {
        goals::goals_report(
            self.app,
            &self.repository,
            self.reader(),
            authz::rule(GOALS)?,
            self.reader.organization(),
            self.requester,
            self.reader.project(),
            view,
            &self.params(&[])?,
        )
        .await
    }

    /// The built-ins in their order, then the property keys `allowed` and not
    /// probable identifiers when the job reads them, by key; each breakdown
    /// still passes the registry check of the route.
    async fn breakdowns(&self, view: &ProjectView) -> Result<Vec<(String, Value)>, ApiError> {
        let rule = authz::rule(BREAKDOWN)?;
        let mut dimensions: Vec<String> = builtin_dimensions()
            .into_iter()
            .map(|info| info.dimension)
            .collect();
        dimensions.extend(self.property_dimensions(rule).await?);
        let mut answers = Vec::with_capacity(dimensions.len());
        for dimension in dimensions {
            let envelope = queued(|| self.frame_report(view, Some(&dimension))).await?;
            answers.push((dimension, data(envelope)?));
        }
        Ok(answers)
    }

    async fn property_dimensions(&self, rule: &Rule) -> Result<Vec<String>, ApiError> {
        let (org, project) = (self.reader.organization(), self.reader.project());
        let hidden: BTreeSet<String> = self
            .repository
            .hidden_property_keys(self.reader(), rule, org, project)
            .await
            .map_err(ApiError::from)?
            .into_iter()
            .collect();
        let keys: BTreeSet<String> = self
            .repository
            .registry_dimension_keys(self.reader(), rule, org, project)
            .await
            .map_err(ApiError::from)?
            .into_iter()
            .filter(|row| {
                row.status == "allowed" && !row.probable_identifier && !hidden.contains(&row.key)
            })
            .map(|row| format!("prop:{}", row.key))
            .filter(|dimension| scope_of(dimension).is_some())
            .collect();
        Ok(keys.into_iter().collect())
    }
}

/// The `data` object of an operation's envelope.
fn data(envelope: Value) -> Result<Value, ApiError> {
    match envelope {
        Value::Object(mut fields) => fields.remove("data"),
        _ => None,
    }
    .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))
}

/// `call` until the report queue admits it, at most [`QUEUE_ATTEMPTS`] times.
async fn queued<F, Answer>(mut call: F) -> Result<Value, ApiError>
where
    F: FnMut() -> Answer,
    Answer: Future<Output = Result<Value, ApiError>>,
{
    let mut attempt = 1;
    loop {
        match call().await {
            Err(error) if error.code == "rate_limited" && attempt < QUEUE_ATTEMPTS => {
                attempt += 1;
                let wait = error.retry.unwrap_or(super::queue::RETRY_AFTER_SECS);
                tokio::time::sleep(Duration::from_secs(wait)).await;
            }
            answer => return answer,
        }
    }
}
