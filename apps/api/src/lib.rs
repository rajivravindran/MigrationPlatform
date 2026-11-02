//! migration-api library. Shared by the main HTTP binary and the admin CLI.

pub mod activity;
pub mod admission;
pub mod archive;
pub mod config;
pub mod db;
pub mod dependency_graph;
pub mod error;
pub mod installation;
pub mod job_source;
pub mod license_server;
pub mod middleware;
pub mod notifications;
pub mod priority;
pub mod progress;
pub mod python_library;
pub mod releases;
pub mod routes;
pub mod row_corrections;
pub mod rule_template_types;
pub mod sampling;
pub mod security;
pub mod service_accounts;
pub mod sources;
pub mod state;
pub mod telemetry;
pub mod template_versions;
pub mod temporal;
pub mod user_admin;

pub fn build_router(state: state::AppState) -> axum::Router {
    use axum::Router;
    use tower_http::cors::CorsLayer;
    use tower_http::trace::TraceLayer;

    Router::new()
        .merge(routes::health::router())
        .merge(routes::auth::router())
        .merge(routes::templates::router())
        .merge(routes::template_versions::router())
        .merge(routes::activity::router())
        .merge(routes::rerun::router())
        .merge(routes::files::router())
        .merge(routes::connectors::router())
        .merge(routes::jobs::router())
        .merge(routes::jobs_live::router())
        .merge(routes::template_match::router())
        .merge(routes::reconciliation::router())
        .merge(routes::exceptions::router())
        .merge(routes::exception_groups::router())
        .merge(routes::row_corrections::router())
        .merge(routes::secrets::router())
        .merge(routes::crypto_keys::router())
        .merge(routes::service_accounts::router())
        .merge(routes::python_modules::router())
        .merge(routes::destinations::router())
        .merge(routes::batches::router())
        .merge(routes::schedules::router())
        .merge(routes::plans::router())
        .merge(routes::dependencies::router())
        .merge(routes::campaigns::router())
        .merge(routes::business_keys::router())
        .merge(routes::releases::router())
        .merge(routes::notifications::router())
        .merge(routes::reports::router())
        .merge(routes::dry_run::router())
        .merge(routes::fixtures::router())
        .merge(routes::preflight::router())
        .merge(routes::openapi::router())
        .merge(routes::specs::router())
        .merge(routes::llm::router())
        .merge(routes::license::router())
        .layer(axum::middleware::from_fn(
            security::audit::capture_client_ip,
        ))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(
            middleware::request_id::request_id_layer,
        ))
        .layer(axum::middleware::from_fn(
            middleware::security_headers::security_headers,
        ))
        .with_state(state)
}
