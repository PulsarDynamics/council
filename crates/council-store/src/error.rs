//! Error types for [`crate::PgStore`].

/// Errors returned by PostgreSQL storage operations.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Underlying SQLx query or connection failure.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    /// SQL migration failure.
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),

    /// Expected entity was not present in the database.
    #[error("not found: {0}")]
    NotFound(String),
}
