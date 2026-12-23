//! The query string of a report request.

use crate::error::ApiError;
use metrilark_query::ReportFilter;

/// One path segment as the client meant it. An OpenAPI client percent-encodes
/// a path parameter (`prop:label` arrives as `prop%3Alabel`), and the router
/// hands over the raw segment. A malformed escape or a result that is not
/// UTF-8 is no segment at all.
pub(super) fn decode_path_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let escape = raw
                .get(index + 1..index + 3)
                .filter(|escape| escape.bytes().all(|digit| digit.is_ascii_hexdigit()))?;
            decoded.push(u8::from_str_radix(escape, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

pub(super) fn require_environment(environment: Option<&str>) -> Result<&str, ApiError> {
    match environment {
        Some(env @ ("production" | "staging")) => Ok(env),
        Some(_) => Err(ApiError::field("query.environment", "invalid_format")),
        None => Err(ApiError::field("query.environment", "required")),
    }
}

#[derive(Debug, Default)]
pub(super) struct ReportParams {
    pub(super) environment: Option<String>,
    pub(super) from: Option<String>,
    pub(super) to: Option<String>,
    pub(super) timezone: Option<String>,
    pub(super) compare: Option<String>,
    pub(super) limit: Option<u32>,
    pub(super) search: Option<String>,
    pub(super) filters: Vec<String>,
    /// `filters` parsed into canonical groups (metrics.md «Фильтры»).
    pub(super) filter: ReportFilter,
    pub(super) goal_id: Option<String>,
    pub(super) metric: Option<String>,
    pub(super) interval: Option<String>,
    pub(super) report: Option<String>,
    pub(super) dimension: Option<String>,
    pub(super) funnel_id: Option<String>,
}

impl ReportParams {
    pub(super) fn parse(query: &str) -> Result<Self, ApiError> {
        let mut params = Self::default();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "environment" => params.environment = Some(value.into_owned()),
                "from" => params.from = Some(value.into_owned()),
                "to" => params.to = Some(value.into_owned()),
                "timezone" => params.timezone = Some(value.into_owned()),
                "compare" => params.compare = Some(value.into_owned()),
                "limit" => {
                    let parsed: u32 = value
                        .parse()
                        .map_err(|_| ApiError::field("query.limit", "invalid_format"))?;
                    params.limit = Some(parsed);
                }
                "search" => params.search = Some(value.into_owned()),
                "filter" => {
                    if params.filters.len() >= 10 {
                        return Err(ApiError::field("query.filter", "too_long"));
                    }
                    let owned = value.into_owned();
                    if !(5..=512).contains(&owned.len()) {
                        return Err(ApiError::field(
                            filter_path(params.filters.len()),
                            "invalid_format",
                        ));
                    }
                    params.filters.push(owned);
                }
                "goal_id" => params.goal_id = Some(value.into_owned()),
                "metric" => params.metric = Some(value.into_owned()),
                "interval" => params.interval = Some(value.into_owned()),
                "report" => params.report = Some(value.into_owned()),
                "dimension" => params.dimension = Some(value.into_owned()),
                "funnel_id" => params.funnel_id = Some(value.into_owned()),
                _ => {}
            }
        }
        params.filter = ReportFilter::parse(&params.filters)
            .map_err(|invalid| ApiError::field(filter_path(invalid.index), "invalid_format"))?;
        Ok(params)
    }
}

/// `query.filter[i]`; the index is bounded by the ten expressions a request
/// may carry, so the path is one of a closed set of static strings.
fn filter_path(index: usize) -> &'static str {
    match index {
        0 => "query.filter[0]",
        1 => "query.filter[1]",
        2 => "query.filter[2]",
        3 => "query.filter[3]",
        4 => "query.filter[4]",
        5 => "query.filter[5]",
        6 => "query.filter[6]",
        7 => "query.filter[7]",
        8 => "query.filter[8]",
        _ => "query.filter[9]",
    }
}

#[cfg(test)]
mod tests {
    use super::decode_path_segment;

    #[test]
    fn path_segments_are_percent_decoded_strictly() {
        assert_eq!(
            decode_path_segment("prop%3Alabel").as_deref(),
            Some("prop:label")
        );
        assert_eq!(
            decode_path_segment("prop:label").as_deref(),
            Some("prop:label")
        );
        assert_eq!(
            decode_path_segment("prop%3Aplan%20name").as_deref(),
            Some("prop:plan name")
        );
        assert_eq!(
            decode_path_segment("prop%3A%D0%BA").as_deref(),
            Some("prop:к")
        );
        // `+` is a space only in a query string, never in a path.
        assert_eq!(decode_path_segment("a+b").as_deref(), Some("a+b"));
        for broken in ["prop%3", "prop%", "prop%zz", "prop%3A%FF", "%+1"] {
            assert_eq!(decode_path_segment(broken), None, "{broken}");
        }
    }
}
