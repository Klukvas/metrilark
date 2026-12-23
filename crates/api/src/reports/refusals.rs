//! Typed report refusals: held or not allowed property keys, and
//! [`ReportReject`] as the API error.

use crate::error::ApiError;
use axum::http::StatusCode;
use metrilark_query::{
    HiddenPropertyKeys, ReportReject, prop_key_filter_allowed, prop_key_from_filter,
};

/// A `prop:` dimension that is hidden or not allowed for reports (privacy.md).
#[allow(clippy::too_many_arguments)]
pub(super) async fn refuse_disallowed_dimension(
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
    dimension: &str,
    hidden: &HiddenPropertyKeys,
    path: &'static str,
) -> Result<(), ApiError> {
    let Some(key) = dimension.strip_prefix("prop:") else {
        return Ok(());
    };
    if hidden.contains(key) {
        return Err(reject_to_api(ReportReject::filter_not_allowed(path)));
    }
    if let Some((status, probable)) = repository
        .property_key_filter_state(reader, rule, org, project, key)
        .await
        .map_err(ApiError::from)?
        && !prop_key_filter_allowed(&status, probable)
    {
        return Err(reject_to_api(ReportReject::filter_not_allowed(path)));
    }
    Ok(())
}

pub(super) async fn refuse_disallowed_filters(
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
    filters: &[String],
    hidden: &HiddenPropertyKeys,
) -> Result<(), ApiError> {
    match first_disallowed_filter(repository, reader, rule, org, project, filters, hidden).await? {
        Some(index) => Err(reject_to_api(ReportReject::filter_not_allowed(format!(
            "query.filter[{index}]"
        )))),
        None => Ok(()),
    }
}

/// The index of the first `prop:` filter whose key is hidden, or not
/// allowed by the registry (cardinality, deny, probable identifier).
pub(crate) async fn first_disallowed_filter(
    repository: &metrilark_storage::projects::PgProjects,
    reader: metrilark_storage::projects::ReportReader<'_>,
    rule: &metrilark_control::authz::Rule,
    org: uuid::Uuid,
    project: uuid::Uuid,
    filters: &[String],
    hidden: &HiddenPropertyKeys,
) -> Result<Option<usize>, ApiError> {
    for (index, expression) in filters.iter().enumerate() {
        let Some(key) = prop_key_from_filter(expression) else {
            continue;
        };
        if hidden.contains(key) {
            return Ok(Some(index));
        }
        if let Some((status, probable)) = repository
            .property_key_filter_state(reader, rule, org, project, key)
            .await
            .map_err(ApiError::from)?
            && !prop_key_filter_allowed(&status, probable)
        {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

pub(crate) fn reject_to_api(reject: ReportReject) -> ApiError {
    match &reject {
        ReportReject::Validation { path, code } => ApiError::field(path, code),
        ReportReject::Limit { .. } | ReportReject::FilterNotAllowed { .. } => {
            let mut err = ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, reject.code());
            err.details = reject.details();
            err
        }
        ReportReject::ProjectDeleting => ApiError::new(StatusCode::CONFLICT, "project_deleting"),
        ReportReject::Unavailable { retry_after } => ApiError {
            retry: Some((*retry_after).max(1)),
            ..ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
        },
    }
}
