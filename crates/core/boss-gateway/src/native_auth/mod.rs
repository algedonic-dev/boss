//! Native sign-in handoff, decided on a6811b70; source delivery702eb491.
pub(crate) mod ceremony;
pub(crate) mod crypto;
mod http;
pub mod registry;
pub(crate) mod store;
pub use http::{NativeAuthState, native_router};
