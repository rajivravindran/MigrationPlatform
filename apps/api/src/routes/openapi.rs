//! Lightweight OpenAPI description served at /openapi.json and a Swagger UI
//! mount at /docs. The full typed spec is generated at build time from utoipa
//! macros on individual routes - for brevity we ship a static JSON here.

use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/openapi.json", get(spec))
        .route("/docs", get(|| async { Redirect::temporary("/docs/") }))
}

async fn spec() -> impl IntoResponse {
    Json(json!({
        "openapi": "3.0.3",
        "info": {"title": "Migration Platform API", "version": env!("CARGO_PKG_VERSION")},
        "paths": {
            "/healthz": {"get": {"summary": "liveness", "responses": {"200": {"description": "ok"}}}},
            "/readyz": {"get": {"summary": "readiness", "responses": {"200": {"description": "ok"}}}},
            "/auth/login": {"post": {"summary": "issue JWT", "responses": {"200": {"description": "ok"}}}},
            "/auth/me": {"get": {"summary": "current user: {id, email (null for a service account), org_id, role, kind person|service, service_account?, api_key_id?}", "responses": {"200": {"description": "ok"}}}},
            "/service-accounts": {"get": {"summary": "list service accounts (admin, signed-in person): {items, total}; q, limit, offset"}, "post": {"summary": "create a service account (admin): body {name, role, description?}"}},
            "/service-accounts/scopes": {"get": {"summary": "API key scopes: {items: [{scope, description}]}"}},
            "/service-accounts/{id}": {"get": {"summary": "service account with its keys (prefixes only)"}, "patch": {"summary": "change description, role or disabled; disabling stops every key at once"}},
            "/service-accounts/{id}/keys": {"get": {"summary": "the account's keys: prefix, scopes, expires_at, last_used_at, revoked_at"}, "post": {"summary": "issue a key: body {name, scopes: [...], expires_in_days?} -> key metadata plus `key` (the clear key, returned once)"}},
            "/service-accounts/{id}/keys/{key_id}": {"delete": {"summary": "revoke a key; it fails on its next request"}},
            "/rule-templates": {"get": {"summary": "list"}, "post": {"summary": "create"}},
            "/jobs": {"get": {"summary": "list"}, "post": {"summary": "create"}},
            "/jobs/{id}/stream": {"get": {"summary": "SSE progress"}},
            "/jobs/{id}/rows/{row_index}/retry": {"post": {"summary": "retry one row; body {from_start, confirm_not_applied}; 409 while the job or another retry runs, or for an unresolved row without confirm_not_applied"}},
            "/jobs/{id}/retry-failed": {"post": {"summary": "retry failed rows (not unresolved ones); 409 while the job or another retry runs"}},
            "/jobs/{id}/rows/{row_index}/inputs": {"get": {"summary": "input revisions of a row (0 = record as read)"}, "post": {"summary": "test executions only (403 otherwise): save a correction; body {base_revision, values, note?}; 422 with error.details.fields"}},
            "/jobs/{id}/rows/{row_index}/preview": {"post": {"summary": "test executions only: payloads a retry would send; body {revision?} or {values, base_revision?}, mode resume|restart"}},
            "/jobs/{id}/rows/{row_index}/inputs/{revision}/retry": {"post": {"summary": "test executions only: retry just this row from a revision; body {request_id, mode?, recovery_decision?}; idempotent per request_id; 202"}},
            "/jobs/{id}/rows/{row_index}/attempts": {"get": {"summary": "correction retries with replaced evidence, and operation-ledger sends"}},
            "/jobs/{id}/pause": {"post": {"summary": "pause a running job; 409 in any other state"}},
            "/jobs/{id}/resume": {"post": {"summary": "resume a paused job; 409 in any other state"}},
            "/jobs/{id}/cancel": {"post": {"summary": "cancel a pending, running or paused job; 409 once finished"}},
            "/jobs/{id}/export": {"post": {"summary": "re-run only the results export of a finished job (no destination calls); 202, or 409 while the job or another export runs"}},
            "/secrets": {"get": {"summary": "list destination secrets (never values): {items: [{name, kind, label?, created_at, updated_at, updated_by_email?, revoked_at?, used_by: [{template_id, name, version}]}], total}; optional limit, offset, q, include_revoked"}},
            "/secrets/{name}": {"get": {"summary": "secret metadata"}, "put": {"summary": "create or rotate (admin); body {value, label?}"}, "delete": {"summary": "revoke (admin)"}},
            "/crypto-keys": {"get": {"summary": "list data keys for $crypto steps (never material): {items: [{name, label?, current_version, versions: [{version, created_at, created_by_email}], token_count, created_at, updated_at, updated_by_email?, revoked_at?, used_by: [{template_id, name, version}]}], total}; optional limit, offset, q, include_revoked"}, "post": {"summary": "create a data key with version 1 (admin); body {name, label?}; 409 if the name exists"}},
            "/crypto-keys/{name}": {"get": {"summary": "data key metadata"}, "delete": {"summary": "revoke (admin): every $crypto step naming it fails before sending"}},
            "/crypto-keys/{name}/rotate": {"post": {"summary": "rotate (admin): a new current version; earlier versions keep decrypting"}},
            "/destinations/test": {"post": {"summary": "Test connection (admin/editor): body {destination: {url, method?, auth?, headers?}} -> {ok, status, message, details?}; OAuth2 runs only the token request, others a HEAD/GET; never creates data"}},
            "/schedules": {"get": {"summary": "list"}, "post": {"summary": "create"}},
            "/dry-run": {"post": {"summary": "preview up to 20 rows through the real transform path with fixture responses; never calls a destination (admin/editor)"}},
            "/rule-templates/{id}/fixtures": {"get": {"summary": "list saved fixtures for the template key"}, "post": {"summary": "create or replace a named fixture (admin/editor)"}},
            "/rule-templates/{id}/fixtures/{fixture_id}": {"delete": {"summary": "delete a fixture (admin/editor)"}},
            "/rule-templates/{id}/fixtures/{fixture_id}/run": {"post": {"summary": "preview this template version against a fixture and compare expected payloads"}},
            "/preflight": {"get": {"summary": "list preflights (summaries without issues)"}, "post": {"summary": "start a full-source preflight of a file against a template version; never calls a destination"}},
            "/preflight/{id}": {"get": {"summary": "preflight status and summary with actionable issues"}}
        }
    }))
}
