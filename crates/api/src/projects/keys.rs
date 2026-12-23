use super::{Scoped, not_found};
use crate::{dto, error::ApiError};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use metrilark_storage::projects::{BackendKeyInput, BackendKeyView};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn run(
    request: &Scoped<'_>,
    name: &str,
    segments: &[&str],
    query: &str,
    body: &[u8],
) -> Result<Response, ApiError> {
    let Scoped {
        repository,
        session,
        rule,
        org,
        project,
    } = request;
    let digest = &session.digest;
    match name {
        "listBackendKeys" => {
            let environment = filter(query)?;
            let items = repository
                .list_backend_keys(digest, rule, *org, *project, environment.as_deref())
                .await?;
            Ok(Json(json!({"items":items.iter().map(view).collect::<Vec<_>>()})).into_response())
        }
        "createBackendKey" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                environment: String,
                name: String,
                expires_at: Option<chrono::DateTime<chrono::Utc>>,
            }
            let input: Input = dto::parse(body)?;
            let created = repository
                .create_backend_key(
                    digest,
                    rule,
                    *org,
                    *project,
                    &BackendKeyInput {
                        environment: input.environment,
                        name: input.name,
                        expires_at: input.expires_at,
                    },
                )
                .await?;
            Ok((
                StatusCode::CREATED,
                Json(json!({"key":view(&created.key),"secret":created.secret})),
            )
                .into_response())
        }
        _ => {
            let key = segments
                .get(8)
                .and_then(|s| dto::parse_id("key", s))
                .ok_or_else(not_found)?;
            repository
                .revoke_backend_key(digest, rule, *org, *project, key)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
    }
}

fn filter(query: &str) -> Result<Option<String>, ApiError> {
    let mut value = None;
    for (name, environment) in url::form_urlencoded::parse(query.as_bytes()) {
        if name != "environment"
            || value.is_some()
            || !matches!(environment.as_ref(), "production" | "staging")
        {
            return Err(ApiError::field("/environment", "invalid_format"));
        }
        value = Some(environment.into_owned());
    }
    Ok(value)
}
fn view(key: &BackendKeyView) -> Value {
    let mut result = json!({"id":dto::typeid("key",key.id),"environment":key.environment,"name":key.name,"prefix":key.prefix,
        "display_suffix":key.display_suffix,"scopes":key.scopes,"created_at":key.created_at,
        "expires_at":key.expires_at,"last_used_at":key.last_used_at,"browser_use_seen_at":key.browser_use_seen_at,
        "revoked_at":key.revoked_at,"unused_90d":key.unused_90d});
    if let Some(actor) = &key.created_by {
        result["created_by"] = json!({"kind":"user","user_id":dto::typeid("usr",actor.id),"name":actor.name,"user_deleted":actor.user_deleted});
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_is_closed_and_single_valued() {
        assert_eq!(filter("").unwrap(), None);
        assert_eq!(
            filter("environment=staging").unwrap().as_deref(),
            Some("staging")
        );
        for query in [
            "environment=foreign",
            "environment=",
            "environment=staging&environment=production",
            "foreign=staging",
        ] {
            assert!(filter(query).is_err());
        }
    }
}
