//! Runtime configuration shared by the orchestrator and the agents.
//!
//! Both processes read the same environment, but they are separate binaries
//! that can be started independently. Anything they both need has to
//! resolve the same way, or a tool silently loses its backend: the agents
//! fall back to a default PostgreSQL connection, while the orchestrator
//! used its own copy of the same default. One place to change it.

/// Default PostgreSQL connection string for the local compose stack.
pub const DEFAULT_DATABASE_URL: &str = "postgres://council:council@127.0.0.1:5434/council";

/// Resolve the PostgreSQL connection string.
///
/// `COUNCIL_DATABASE_URL` wins when it is set to a non-empty value;
/// otherwise the local compose default is used.
pub fn database_url() -> String {
    std::env::var("COUNCIL_DATABASE_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string())
}
