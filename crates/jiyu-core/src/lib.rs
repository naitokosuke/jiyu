//! Naming rules, the assignment table, degradation records, and approval checks.
//!
//! This crate holds the rules and performs no I/O.

pub mod approval;
pub mod compat;
pub mod cors;
pub mod devcmd;
pub mod forward;
pub mod health;
pub mod ignore;
pub mod judge;
pub mod label;
pub mod lan;
pub mod login;
pub mod name;
pub mod ports;
pub mod probe;
pub mod proxy;
pub mod registry;
pub mod reserve;
pub mod rewrite;
pub mod routes;
pub mod server;
pub mod state;
pub mod table;
pub mod tld;
pub mod unified;
pub mod unknown;
pub mod view;
