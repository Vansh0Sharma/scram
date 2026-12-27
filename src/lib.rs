//! Shared circuit-breaker rules with in-memory and SQLite-backed dispatch.
pub mod dashboard;
pub mod database;
pub mod detector;
pub mod ledger;
pub mod policy;
pub mod pricing;
pub mod profile;
pub mod prompt;
pub mod proxy;
pub mod report;
mod retry;
pub mod semantic;
pub mod state;
