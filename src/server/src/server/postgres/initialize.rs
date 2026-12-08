//! At every start: waits for the database, brings its schema up to date
//! (`schema.rs`) and makes sure the default users exist.

use std::time::Duration;

use crate::server::logger;
use crate::server::postgres::client::{configure_pool, pool};
use crate::server::postgres::repositories::users::{search_user, write_user};
use crate::server::postgres::schema;

/// The app's data version, reported by `GET /login`.
pub const VERSION: &str = "6";

/// Brings the schema up to date, logging each table, column and index added.
pub async fn migrate_schema() -> anyhow::Result<schema::Migration> {
    let migration = schema::migrate().await?;
    for line in &migration.added {
        logger::info(line, None);
    }
    for warning in &migration.warnings {
        logger::warn(warning, None, None);
    }
    Ok(migration)
}

pub async fn initialize_database() -> anyhow::Result<()> {
    logger::info("Initialization started", None);
    configure_pool()?;
    loop {
        match pool().ping().await {
            Ok(()) => {
                logger::info("Database connection established", None);
                break;
            }
            Err(error) => {
                logger::warn(
                    "Database connection failed, retrying in 10 seconds",
                    None,
                    Some(&error),
                );
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    }

    if let Err(error) = migrate_schema().await {
        logger::error("Failed to create tables", None, Some(&error));
        anyhow::bail!("Failed to set up the database tables.");
    }
    logger::info("Schema migration check complete", None);

    let password_of = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "budget".to_string())
    };

    let existing_admin = search_user(None, Some("admin")).await?;
    let created = write_user(
        existing_admin.as_ref().map(|u| u.user_id.as_str()),
        "admin",
        &password_of("ADMIN_PASSWORD"),
    )
    .await?;
    if created.is_none() {
        anyhow::bail!("Failed to create admin user");
    }

    let existing_demo = search_user(None, Some("demo")).await?;
    write_user(
        existing_demo.as_ref().map(|u| u.user_id.as_str()),
        "demo",
        &password_of("DEMO_PASSWORD"),
    )
    .await?;

    logger::info(
        "Successfully initialized the database and set up default users",
        None,
    );
    Ok(())
}
