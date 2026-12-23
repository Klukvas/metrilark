//! `filter` of a report (OpenAPI `FilterQuery`, metrics.md «Фильтры»):
//! expressions parsed into canonical `AppliedFilter` groups, echoed in
//! `data.filters` and applied to a day's population.
//!
//! - One group per `(dimension, op)`; groups sorted by `dimension`, then
//!   `op`; values percent-decoded, exact duplicates removed, sorted. Every
//!   comparison is bytewise UTF-8 (консилиум 3-14).
//! - `is` / `contains` lists are OR, `is_not` / `not_contains` lists are
//!   NOT IN; groups are AND. `contains` ignores case. An empty value is null.
//! - A negative group excludes an event that matches its positive operator,
//!   and a visit or visitor-day with any such event.

use crate::dimensions::{DimensionScope, scope_of};
use crate::filter_aggregate::AggregateFilter;
use metrilark_metrics::{DayEvent, PopulationFilter};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Longest decoded value: the longest stored value (privacy.md, path).
const MAX_VALUE_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FilterOp {
    Is,
    IsNot,
    Contains,
    NotContains,
}

impl FilterOp {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "is" => Some(Self::Is),
            "is_not" => Some(Self::IsNot),
            "contains" => Some(Self::Contains),
            "not_contains" => Some(Self::NotContains),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::IsNot => "is_not",
            Self::Contains => "contains",
            Self::NotContains => "not_contains",
        }
    }

    fn is_negative(self) -> bool {
        matches!(self, Self::IsNot | Self::NotContains)
    }
}

/// One canonical group (OpenAPI `AppliedFilter`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedFilter {
    pub dimension: String,
    pub op: FilterOp,
    /// Decoded, deduplicated, sorted bytewise.
    pub values: Vec<String>,
    pub scope: DimensionScope,
    /// `values` lowercased for `contains`.
    needles: Vec<String>,
}

impl AppliedFilter {
    /// The positive operator of the group matches the event's value: one of
    /// the values (`is`), or contains one ignoring case (`contains`). Null
    /// (`""`) matches nothing.
    fn matches(&self, event: &DayEvent<'_>) -> bool {
        let value = event.value(&self.dimension);
        if value.is_empty() {
            return false;
        }
        match self.op {
            FilterOp::Is | FilterOp::IsNot => self.values.contains(&value),
            FilterOp::Contains | FilterOp::NotContains => {
                let haystack = value.to_lowercase();
                self.needles.iter().any(|needle| haystack.contains(needle))
            }
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "dimension": self.dimension,
            "op": self.op.as_str(),
            "values": self.values,
            "scope": match self.scope {
                DimensionScope::Event => "event",
                DimensionScope::Visit => "visit",
            },
        })
    }
}

/// The filter of one request: its groups in canonical order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportFilter {
    groups: Vec<AppliedFilter>,
}

/// `query.filter[index]` is not a filter expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFilter {
    pub index: usize,
}

impl ReportFilter {
    /// Parses the `filter` parameters of a request.
    pub fn parse(expressions: &[String]) -> Result<Self, InvalidFilter> {
        let mut parsed: Vec<(String, FilterOp, String)> = Vec::with_capacity(expressions.len());
        for (index, expression) in expressions.iter().enumerate() {
            parsed.push(parse_expression(expression).ok_or(InvalidFilter { index })?);
        }
        let mut keys: Vec<(String, FilterOp)> = parsed
            .iter()
            .map(|(dimension, op, _)| (dimension.clone(), *op))
            .collect();
        keys.sort_by(|a, b| {
            a.0.as_bytes()
                .cmp(b.0.as_bytes())
                .then_with(|| a.1.as_str().as_bytes().cmp(b.1.as_str().as_bytes()))
        });
        keys.dedup();
        let groups = keys
            .into_iter()
            .map(|(dimension, op)| {
                let values: BTreeSet<&str> = parsed
                    .iter()
                    .filter(|(d, o, _)| *d == dimension && *o == op)
                    .map(|(_, _, value)| value.as_str())
                    .collect();
                // `BTreeSet<&str>` orders by bytes: UTF-8 order is byte order.
                let values: Vec<String> = values.into_iter().map(str::to_owned).collect();
                AppliedFilter {
                    scope: scope_of(&dimension).unwrap_or(DimensionScope::Event),
                    needles: values.iter().map(|v| v.to_lowercase()).collect(),
                    dimension,
                    op,
                    values,
                }
            })
            .collect();
        Ok(Self { groups })
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn groups(&self) -> &[AppliedFilter] {
        &self.groups
    }

    /// `data.filters`: the applied groups in canonical order.
    pub fn to_json(&self) -> Value {
        Value::Array(self.groups.iter().map(AppliedFilter::to_json).collect())
    }
}

impl ReportFilter {
    /// The filter as `agg_dim_daily` can answer it, if it can.
    pub fn aggregate_form(&self) -> Option<AggregateFilter> {
        let [group] = self.groups.as_slice() else {
            return None;
        };
        let [value] = group.values.as_slice() else {
            return None;
        };
        matches!(group.op, FilterOp::Is | FilterOp::IsNot).then(|| AggregateFilter {
            dimension: group.dimension.clone(),
            value: value.clone(),
            negated: group.op == FilterOp::IsNot,
        })
    }
}

impl PopulationFilter for ReportFilter {
    fn positive(&self, event: &DayEvent<'_>) -> bool {
        self.groups
            .iter()
            .filter(|group| !group.op.is_negative())
            .all(|group| group.matches(event))
    }

    fn negative(&self, event: &DayEvent<'_>) -> bool {
        self.groups
            .iter()
            .filter(|group| group.op.is_negative())
            .any(|group| group.matches(event))
    }
}

/// `<dimension>:<op>:<value>`; `prop:<key>` takes two tokens, the key has
/// no colon; the value is the rest, percent-encoded.
fn parse_expression(expression: &str) -> Option<(String, FilterOp, String)> {
    let (dimension, rest) = match expression.strip_prefix("prop:") {
        Some(after) => {
            let (key, rest) = after.split_once(':')?;
            (format!("prop:{key}"), rest)
        }
        None => {
            let (dimension, rest) = expression.split_once(':')?;
            (dimension.to_owned(), rest)
        }
    };
    scope_of(&dimension)?;
    let (op, encoded) = rest.split_once(':')?;
    let op = FilterOp::parse(op)?;
    if encoded.is_empty() || encoded.contains('\n') {
        return None;
    }
    let value = percent_decode(encoded)?;
    (1..=MAX_VALUE_BYTES)
        .contains(&value.len())
        .then_some((dimension, op, value))
}

/// `%XX` escapes decoded; any other byte, `+` and a malformed escape kept
/// as written; the result must be UTF-8.
fn percent_decode(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod tests;
