//! Installation identity (product plan P1).
//!
//! Development, UAT and Production are separate installations, so a database
//! belongs to exactly one environment. The environment is configured by the
//! operator (`INSTALLATION_ENVIRONMENT`) and recorded in the `installation`
//! row at startup; once recorded it cannot be silently changed by
//! reconfiguring, and nothing a client or an archive sends can set it.
//! Execution rows are stamped from that row by a database trigger.

use std::fmt;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Development,
    Uat,
    Production,
}

impl Environment {
    pub fn as_str(self) -> &'static str {
        match self {
            Environment::Development => "development",
            Environment::Uat => "uat",
            Environment::Production => "production",
        }
    }

    /// Parses the configured value. Common short forms are accepted; anything
    /// else is an error rather than a guess.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Ok(Environment::Development),
            "uat" => Ok(Environment::Uat),
            "production" | "prod" => Ok(Environment::Production),
            other => bail!(
                "INSTALLATION_ENVIRONMENT {other:?} is not one of development, uat, production"
            ),
        }
    }
}

impl Environment {
    /// UAT and Production activate a release only after an admin approval
    /// (docs/promotion.md).
    pub fn requires_approval(self) -> bool {
        !matches!(self, Environment::Development)
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Installation {
    pub installation_id: Uuid,
    pub environment: String,
    pub configured_at: DateTime<Utc>,
}

/// Records the installation environment on first start and checks it on
/// every later start. With no configured value an already-recorded
/// environment is kept, and a new installation defaults to development.
/// A configured value that disagrees with the recorded one is an error: the
/// database's executions were made in the recorded environment.
///
/// Rows written before the environment was recorded (older releases, or a
/// worker that ran before the first API start) are stamped with it: every
/// row in this database was executed by this installation.
pub async fn ensure(db: &PgPool, configured: Option<&str>) -> Result<Installation> {
    let configured = configured.map(Environment::parse).transpose()?;
    let mut tx = db.begin().await?;
    sqlx::query("LOCK TABLE installation IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let existing: Option<Installation> =
        sqlx::query_as("SELECT installation_id, environment, configured_at FROM installation")
            .fetch_optional(&mut *tx)
            .await?;
    let installation = match (existing, configured) {
        (Some(row), Some(env)) if row.environment != env.as_str() => bail!(
            "this database belongs to a {} installation but INSTALLATION_ENVIRONMENT is {env}; \
             environments are separate installations and cannot be relabelled",
            row.environment
        ),
        (Some(row), _) => row,
        (None, configured) => {
            let env = configured.unwrap_or_else(|| {
                tracing::warn!(
                    "INSTALLATION_ENVIRONMENT is not set; recording this installation as development"
                );
                Environment::Development
            });
            sqlx::query_as(
                "INSERT INTO installation (installation_id, environment) VALUES ($1, $2)
                 RETURNING installation_id, environment, configured_at",
            )
            .bind(Uuid::new_v4())
            .bind(env.as_str())
            .fetch_one(&mut *tx)
            .await?
        }
    };
    for table in [
        "jobs",
        "batches",
        "plans",
        "plan_runs",
        "plan_intakes",
        "dependency_completions",
        "dependency_claims",
    ] {
        sqlx::query(&format!(
            "UPDATE {table} SET environment = $1 WHERE environment IS NULL"
        ))
        .bind(&installation.environment)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("stamping environment on {table}"))?;
    }
    tx.commit().await?;
    Ok(installation)
}

/// The environment recorded for this database. This, not the configured
/// value, is authoritative: an installation started without
/// INSTALLATION_ENVIRONMENT keeps the environment it was recorded with, so a
/// Production database can never be treated as Development.
pub async fn current(db: &PgPool) -> Result<Environment> {
    let env: Option<String> = sqlx::query_scalar("SELECT environment FROM installation")
        .fetch_optional(db)
        .await?;
    match env {
        Some(env) => Environment::parse(&env),
        None => bail!("installation environment is not recorded; the API records it at startup"),
    }
}

#[cfg(test)]
mod tests {
    use super::Environment;

    #[test]
    fn parses_known_environments_only() {
        assert_eq!(
            Environment::parse("UAT").unwrap(),
            Environment::Uat,
            "case-insensitive"
        );
        assert_eq!(Environment::parse("prod").unwrap(), Environment::Production);
        assert_eq!(
            Environment::parse(" development ").unwrap(),
            Environment::Development
        );
        for bad in ["staging", "", "production-eu"] {
            assert!(Environment::parse(bad).is_err(), "{bad:?}");
        }
    }
}
