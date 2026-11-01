//! Route-level tests for the Python library (DEF-006): upload validation,
//! immutable versions, used-by, template validation of field pipelines and
//! OAuth2 auth, preview scoping, and release bundles carrying modules.
//! Run with: `cargo test --test python_modules -- --ignored`

mod common;

use axum::http::StatusCode;
use common::*;
use migration_api::installation::Environment;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const HELPERS: &str = r#""""Hotel data helpers."""
import re

DIAL_CODES = {"PT": "+351", "JP": "+81"}


def normalize_phone(value, row, default_country="PT"):
    """Phone number in E.164, e.g. +351912345678."""
    digits = re.sub(r"[^0-9+]", "", value or "")
    if not digits.startswith("+"):
        digits = DIAL_CODES[row.get("country") or default_country] + digits.lstrip("0")
    return digits


def full_name(value, row, order="first last"):
    return order
"#;

async fn ok(h: &Harness, org: &Org, m: &str, uri: &str, body: Option<Value>) -> Value {
    let (status, body) = h.call(org, m, uri, body).await;
    assert!(status.is_success(), "{m} {uri}: {status} {body}");
    body
}

fn pipeline_template(base: &str, version: &str) -> Value {
    json!({
        "id": "rt_guests", "version": 1, "name": "Guests",
        "source": {"type": "csv", "schema": [
            {"name": "phone", "type": "string"}, {"name": "name", "type": "string"}]},
        "preprocess": [],
        "mapping": {"payload": {
            "name": {"$from": "name", "$steps": [{"fn": "builtin.trim"}, {"fn": "builtin.title"}]},
            "contact": {"phone": {"$from": "phone", "$steps": [
                {"lib": {"module": "hotel_helpers", "version": version, "function": "normalize_phone"},
                 "args": {"default_country": "PT"}}
            ]}}
        }},
        "destination": {
            "type": "http", "method": "POST", "url": format!("{base}/v1/guests"),
            "auth": {"type": "oauth2_client", "tokenUrl": "https://login.example.test/oauth2/token",
                     "clientId": "migration", "secretRef": "crs.secret", "scope": "guests.write"},
            "idempotencyHeader": "Idempotency-Key",
            "quota": {"requestsPerSecond": 40}
        },
        "execution": {"rows": "independent", "maxParallelRows": 16}
    })
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn upload_validates_and_versions_modules() {
    let h = setup().await;

    let first = ok(
        &h,
        &h.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": HELPERS, "filename": "hotel_helpers.py"})),
    )
    .await;
    assert_eq!(first["version"], "1");
    assert_eq!(first["unchanged"], false);
    let fns: Vec<&str> = first["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(fns, vec!["normalize_phone", "full_name"]);
    assert_eq!(
        first["functions"][0]["params"],
        json!([{"name": "default_country", "default": "PT"}])
    );
    assert_eq!(
        first["functions"][0]["doc"],
        "Phone number in E.164, e.g. +351912345678."
    );
    // The bridge has no inspection endpoint in this harness, so the API's
    // own checks ran and the response says so.
    assert!(first["warnings"][0]
        .as_str()
        .unwrap()
        .contains("checked by the API only"));

    // Same code again: not a new version.
    let again = ok(
        &h,
        &h.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": HELPERS})),
    )
    .await;
    assert_eq!(again["version"], "1");
    assert_eq!(again["unchanged"], true);

    // Changed code: next version; explicit semver works too.
    let changed =
        format!("{HELPERS}\n\ndef shout(value, row):\n    return (value or '').upper()\n");
    let second = ok(
        &h,
        &h.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": changed})),
    )
    .await;
    assert_eq!(second["version"], "2");
    let semver = ok(
        &h,
        &h.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": format!("{changed}\nX = 1\n"), "version": "2.1.0"})),
    )
    .await;
    assert_eq!(semver["version"], "2.1.0");

    // Versions are immutable.
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/python-modules",
            Some(json!({"name": "hotel_helpers", "source": format!("{HELPERS}\nY = 2\n"), "version": "1"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let err = sqlx::query("UPDATE python_module_versions SET source = 'x' WHERE version = '1'")
        .execute(&h.db)
        .await;
    assert!(err.is_err(), "the database refuses to change a version");

    // Unsafe or invalid code is refused with every problem listed.
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/python-modules",
            Some(json!({"name": "bad", "source": "import os\nimport socket\n\ndef f(value, row):\n    return os.getcwd()\n"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let errors = body["error"]["details"]["errors"].as_array().unwrap();
    assert!(errors.iter().any(|e| e.as_str().unwrap().contains("'os'")));
    assert!(errors
        .iter()
        .any(|e| e.as_str().unwrap().contains("'socket'")));
    let (status, _) = h
        .call(
            &h.a,
            "POST",
            "/python-modules",
            Some(json!({"name": "bad-name", "source": HELPERS})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Viewers read the library but cannot change it.
    let viewer = h.user(&h.a, "viewer@org-a.test", "viewer").await;
    let (status, _) = h
        .call(
            &viewer,
            "POST",
            "/python-modules",
            Some(json!({"name": "x", "source": HELPERS})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let list = ok(&h, &viewer, "GET", "/python-modules", None).await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["latest_version"], "2.1.0");
    assert_eq!(list["items"][0]["version_count"], 3);
    let found = ok(&h, &viewer, "GET", "/python-modules?q=phone", None).await;
    assert_eq!(found["total"], 1, "search matches function names");
    let none = ok(&h, &viewer, "GET", "/python-modules?q=nothing", None).await;
    assert_eq!(none["total"], 0);

    let detail = ok(&h, &viewer, "GET", "/python-modules/hotel_helpers", None).await;
    let versions: Vec<&str> = detail["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["version"].as_str().unwrap())
        .collect();
    assert_eq!(versions, vec!["2.1.0", "2", "1"]);
    let source = ok(
        &h,
        &viewer,
        "GET",
        "/python-modules/hotel_helpers/versions/1",
        None,
    )
    .await;
    assert_eq!(source["source"], HELPERS);

    // Another organization sees nothing.
    let other = ok(&h, &h.b, "GET", "/python-modules", None).await;
    assert_eq!(other["total"], 0);
    let (status, _) = h
        .call(&h.b, "GET", "/python-modules/hotel_helpers", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn worker_inspection_is_authoritative_when_available() {
    let h = setup().await;
    Mock::given(method("POST"))
        .and(path("/v1/workflows/execute"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": {
            "ok": false, "errors": ["SyntaxError: line 3: invalid syntax"], "functions": [], "imports": []
        }})))
        .mount(&h.mocks)
        .await;
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/python-modules",
            Some(json!({"name": "hotel_helpers", "source": HELPERS})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(
        body["error"]["details"]["errors"],
        json!(["SyntaxError: line 3: invalid syntax"])
    );
    let sent: Vec<Value> = h
        .mocks
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == "/v1/workflows/execute")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(sent[0]["workflowType"], "InspectPythonModuleWorkflow");
    assert_eq!(sent[0]["input"]["source"], HELPERS);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn templates_with_pipelines_and_oauth2_validate_and_show_as_used_by() {
    let h = setup().await;
    ok(
        &h,
        &h.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": HELPERS})),
    )
    .await;
    let tpl = ok(
        &h,
        &h.a,
        "POST",
        "/rule-templates",
        Some(json!({"template_key": "rt_guests", "name": "Guests",
                    "schema_json": pipeline_template("https://crs.example.test", "1")})),
    )
    .await;
    // Saving keeps the definition exactly (DEF-014 server side).
    assert_eq!(
        tpl["schema_json"],
        pipeline_template("https://crs.example.test", "1")
    );

    let mut bad = pipeline_template("https://crs.example.test", "1");
    bad["mapping"]["payload"]["name"]["$steps"][0] = json!({"fn": "python"});
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({"name": "Bad", "schema_json": bad})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let mut no_client = pipeline_template("https://crs.example.test", "1");
    no_client["destination"]["auth"]
        .as_object_mut()
        .unwrap()
        .remove("clientId");
    let (status, body) = h
        .call(
            &h.a,
            "POST",
            "/rule-templates",
            Some(json!({"name": "Bad", "schema_json": no_client})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("clientId"));

    let detail = ok(&h, &h.a, "GET", "/python-modules/hotel_helpers", None).await;
    let used = &detail["used_by"][0];
    assert_eq!(used["template_key"], "rt_guests");
    assert_eq!(used["module_versions"], json!(["1"]));
    assert_eq!(used["functions"], json!(["normalize_phone"]));
    let list = ok(&h, &h.a, "GET", "/python-modules", None).await;
    assert_eq!(list["items"][0]["used_by_count"], 1);

    // Preview runs are scoped to the organization so the worker loads its
    // library modules.
    Mock::given(method("POST"))
        .and(path("/v1/workflows/execute"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": {
            "engine": "transform-worker", "python_evaluated": true, "rows": []}})))
        .mount(&h.mocks)
        .await;
    ok(
        &h,
        &h.a,
        "POST",
        "/dry-run",
        Some(
            json!({"template": pipeline_template("https://crs.example.test", "1"),
                    "rows": [{"phone": "912345678", "name": " ana "}]}),
        ),
    )
    .await;
    let sent: Vec<Value> = h
        .mocks
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.url.path() == "/v1/workflows/execute")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let preview = sent
        .iter()
        .find(|s| s["workflowType"] == "PreviewWorkflow")
        .expect("preview ran");
    assert_eq!(preview["input"]["orgId"], h.a.id);
}

#[tokio::test]
#[ignore = "needs Docker (testcontainers) or TEST_DATABASE_URL"]
async fn release_bundles_carry_and_restore_library_modules() {
    let dev = setup_installation(Environment::Development).await;
    let test = setup_installation(Environment::Development).await;
    for h in [&dev, &test] {
        ok(
            h,
            &h.a,
            "PUT",
            "/secrets/crs.secret",
            Some(json!({"value": "client-secret-value-123"})),
        )
        .await;
        ok(
            h,
            &h.a,
            "PUT",
            "/release-bindings/destination/crs",
            Some(json!({"local_value": "https://crs.example.test"})),
        )
        .await;
    }
    ok(
        &dev,
        &dev.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": HELPERS, "version": "1.2.0"})),
    )
    .await;
    let tpl = ok(
        &dev,
        &dev.a,
        "POST",
        "/rule-templates",
        Some(json!({"template_key": "rt_guests", "name": "Guests",
                    "schema_json": pipeline_template("https://crs.example.test", "1.2.0")})),
    )
    .await;
    let id = tpl["id"].as_i64().unwrap();
    ok(
        &dev,
        &dev.a,
        "POST",
        &format!("/rule-templates/{id}/publish"),
        None,
    )
    .await;
    let bundle = ok(
        &dev,
        &dev.a,
        "POST",
        "/releases/export",
        Some(json!({"templates": ["rt_guests"], "label": "guests"})),
    )
    .await;
    let modules = bundle["content"]["pythonModules"].as_array().unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0]["name"], "hotel_helpers");
    assert_eq!(modules[0]["version"], "1.2.0");
    assert_eq!(modules[0]["source"], HELPERS);
    assert!(bundle["content"]["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("transform:python_library")));

    // The target has a different 1.2.0: the import is refused clearly.
    let clash = ok(
        &test,
        &test.a,
        "POST",
        "/python-modules",
        Some(json!({"name": "hotel_helpers", "source": format!("{HELPERS}\nZ = 3\n"), "version": "1.2.0"})),
    )
    .await;
    assert_eq!(clash["version"], "1.2.0");
    let (status, body) = test
        .call(
            &test.a,
            "POST",
            "/releases/import",
            Some(json!({"bundle": bundle})),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("hotel_helpers@1.2.0 already exists here with different code"));

    // A clean installation restores the module on activation.
    let fresh = setup_installation(Environment::Development).await;
    ok(
        &fresh,
        &fresh.a,
        "PUT",
        "/secrets/crs.secret",
        Some(json!({"value": "client-secret-value-123"})),
    )
    .await;
    ok(
        &fresh,
        &fresh.a,
        "PUT",
        "/release-bindings/destination/crs",
        Some(json!({"local_value": "https://crs.example.test"})),
    )
    .await;
    let imported = ok(
        &fresh,
        &fresh.a,
        "POST",
        "/releases/import",
        Some(json!({"bundle": bundle})),
    )
    .await;
    let rid = imported["release"]["id"].as_i64().unwrap();
    let activated = ok(
        &fresh,
        &fresh.a,
        "POST",
        &format!("/releases/{rid}/activate"),
        None,
    )
    .await;
    assert_eq!(
        activated["items"]["python_modules"],
        json!([{"name": "hotel_helpers", "version": "1.2.0", "created": true}])
    );
    let restored = ok(
        &fresh,
        &fresh.a,
        "GET",
        "/python-modules/hotel_helpers/versions/1.2.0",
        None,
    )
    .await;
    assert_eq!(restored["source"], HELPERS);
    assert_eq!(restored["functions"][0]["name"], "normalize_phone");
}
