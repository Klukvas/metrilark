//! Storage clients. sqlx and clickhouse are pre-1.0 (ADR-0009), so they stay
//! behind this crate; domain crates get repositories from here later.

pub mod analytics_schema_apply;
pub mod clickhouse;
pub mod clickhouse_migrations;
pub mod diagnostics_ch;
pub mod postgres;
pub mod reconcile_ch;
pub mod report_ch;
pub mod report_ch_error;
pub mod report_ch_portfolio;
pub mod report_ch_portfolio_raw;
pub mod report_ch_realtime;
pub mod staging_floor;

pub(crate) use clickhouse::AnalyticsHttp;
pub mod projects;

pub mod auth;
pub mod backup_store;
pub mod billing;
pub mod deletion_runner;
pub mod export;
pub mod export_store;
pub mod janitor;
pub mod ledger_archive;
pub mod lifecycle_copy;
pub mod mail;
pub mod migrations;
pub mod operator;
pub mod quota_notices;
pub mod registration;
mod s3_http;
pub mod sdk_deprecation;
pub mod tenancy;
