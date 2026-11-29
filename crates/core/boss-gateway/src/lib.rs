//! `boss-gateway` library exports.
//!
//! The crate is primarily a binary (the gateway daemon), but a few
//! modules need to be reachable from sibling binaries (notably
//! `boss-auth`, the credentials-file CLI). Re-exporting via lib.rs
//! keeps the implementation in one place; main.rs just `use`s
//! these instead of redeclaring them.

pub mod audit;
pub mod break_glass;
pub mod break_glass_alarm;
pub mod elevation;
pub mod flights_inline;
pub mod local_auth;
#[cfg(test)]
pub(crate) mod login_doubles;
pub mod machine_client;
pub mod mail;
pub mod native_auth;
pub mod oidc;
pub mod passkey;
pub mod perf;
pub mod promotion;
pub mod session;
pub mod session_verifier;
pub mod timing;
