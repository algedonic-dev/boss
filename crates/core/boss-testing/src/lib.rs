//! Shared test utilities for Boss services.
//!
//! Provides:
//! - `TestRequest` builder for sending HTTP requests to an axum Router
//! - `TestResponse` wrapper with assertion helpers that produce
//!   useful error messages
//! - `RecordingEventBus` that captures published events for verification
//! - Custom assertion functions designed for agent-friendly failure messages
//! - `scratch_dir` for a fixture root this process and uid own outright
//! - `dark_port`, a loopback port that refuses every connect and that no
//!   other test can be handed while it is held
//! - `git_config_isolated`, the one way a test closes every channel git
//!   reads `safe.directory` from, so a host's `[safe] directory = *`
//!   cannot switch off an ownership refusal the test depends on
//! - `without_proxy`, the one way a test keeps the proxy variables of
//!   the shell that ran the suite off a child, so the machine-token host
//!   rule's proxy withholding cannot turn a stamped row red (50708d76)
//! - `announce`, the one definition of a stub server stating its port
//!   to the test that spawned it, written whole or not at all
//! - `leaked_policy`, the AST pass behind `boss-leaked-policy`: it counts
//!   the code branches CLAUDE.md §9 names, which is the half of the §9
//!   measurement `infra/codebase-metrics.sh` could not count with a
//!   regex. It lives here because this crate already holds the tests
//!   that read the repository AS AN ARTEFACT (`gate_sh.rs`,
//!   `codebase_metrics_sh.rs`) rather than any service's behaviour.
//! - `log_capture`, the one way a test inside a many-test binary reads
//!   what `tracing` logged (backlog 8a2b216a gap 3)
//! - `reexec`, the one way a test re-runs its own binary as a child and
//!   bounds only the child's work, never its start (backlog 7e30ddb0)
//! - `path_stub`, the one spelling of a stub bin directory first on
//!   PATH: the call log, the handoff to the real binary, and which calls
//!   the fixture never answers (backlog 59f4b65d)
//! - `pinned_toolchain`, the one way a test that builds a crate outside
//!   the repository runs the repository's cargo (backlog 42041d35)
//! - `adapters_agree!`, one body of assertions run against every adapter
//!   of a port, one test per (case, adapter) — see `adapter_suite`
//!   (design 3036296f, mechanism C)

pub mod adapter_suite;
pub mod announce;
pub mod assertions;
pub mod dark_port;
pub mod feed;
pub mod git;
pub mod kubectl_secret_stub;
pub mod leaked_policy;
pub mod log_capture;
pub mod ops_runner_stub;
pub mod passkey;
pub mod path_stub;
pub mod production_source;
pub mod proxy;
pub mod rbac;
pub mod recording_bus;
pub mod reexec;
pub mod request;
pub mod root_tree;
pub mod scratch;
pub mod signals;
#[cfg(feature = "postgres")]
pub mod test_db;
pub mod test_values;
pub mod toolchain;
pub mod tree;

pub use assertions::*;
pub use dark_port::{DarkPort, dark_port};
pub use feed::feed_stdin;
pub use git::git_config_isolated;
pub use proxy::{PROXY_VARS, without_proxy};
pub use recording_bus::RecordingEventBus;
pub use request::{TestRequest, TestResponse};
pub use root_tree::export_root_generation;
pub use scratch::{copy_exec, create_dir, scratch_dir, scratch_path, write_exec, write_file};
pub use signals::with_default_signals;
#[cfg(feature = "postgres")]
pub use test_db::TestDb;
pub use toolchain::pinned_toolchain;
pub use tree::{
    CRATE_PIN_FILE_PATTERN, CRATE_PIN_TEST_PATTERN, LINT_LIB_DIRS, PREFLIGHT_PIN_FILE_PATTERN,
    TREE_WIDE_FILE_PATTERN, TREE_WIDE_TEST_PATTERN, copy_gate_sh, copy_lint_libs,
    dispatcher_rules_dir, repo_root, tree_match, tree_wide_pattern, tunnel_ingress_summary,
};
