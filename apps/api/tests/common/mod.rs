//! Route-level test harness: the real router, real Postgres
//! (testcontainers, or a server named by TEST_DATABASE_URL — each test gets
//! its own database there), and wiremock standing in for S3 and the
//! orchestrator's Temporal bridge so dispatched workflow input can be
//! asserted.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use migration_api::config::Config;
use migration_api::installation::Environment;
use migration_api::security::{JwtKeys, MasterKey};
use migration_api::state::{AppState, AppStateInner};
use migration_api::temporal::TemporalClient;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres as PgImage;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const BUCKET: &str = "migration";
pub const CSV: &str = "email,name\na@example.test,Ada\nb@example.test,Bo\n";

pub struct Org {
    pub id: i64,
    pub token: String,
    pub template_id: i64,
}

pub struct Harness {
    _pg: Option<testcontainers::ContainerAsync<PgImage>>,
    pub db: PgPool,
    pub router: axum::Router,
    pub mocks: MockServer,
    pub a: Org,
    pub b: Org,
    /// Signs extra tokens (other users and roles) for authorization tests.
    pub jwt: JwtKeys,
    /// The router's state, for driving background work (e.g. queue drains).
    pub state: AppState,
}

fn config(mock_uri: &str, environment: Environment) -> Config {
    Config {
        api_bind: "127.0.0.1:0".into(),
        metrics_bind: "127.0.0.1:0".into(),
        database_url: String::new(),
        redis_url: "redis://127.0.0.1:1/0".into(),
        temporal_host_port: String::new(),
        temporal_namespace: "default".into(),
        orchestrator_bridge_url: Some(mock_uri.into()),
        bridge_token: Some("test-bridge".into()),
        otlp_endpoint: None,
        minio_endpoint: mock_uri.into(),
        minio_access_key: "test".into(),
        minio_secret_key: "test".into(),
        minio_bucket: BUCKET.into(),
        watch_allowed_buckets: vec![],
        master_key: "0123456789abcdef0123456789abcdef".into(),
        master_key_prev: None,
        jwt_private_key_path: None,
        jwt_public_key_path: None,
        jwt_issuer: "test".into(),
        jwt_audience: "test".into(),
        db_max_connections: 4,
        installation_environment: Some(environment.as_str().into()),
        installation_id: format!("test-{}", environment.as_str()),
    }
}

pub async fn seed_org(db: &PgPool, jwt: &JwtKeys, name: &str) -> Org {
    let id: i64 = sqlx::query_scalar("INSERT INTO organizations (name) VALUES ($1) RETURNING id")
        .bind(name)
        .fetch_one(db)
        .await
        .unwrap();
    let user: i64 = sqlx::query_scalar(
        "INSERT INTO users (org_id, email, role, password_hash) VALUES ($1, $2, 'admin'::user_role, 'x') RETURNING id",
    )
    .bind(id)
    .bind(format!("admin@{name}.test"))
    .fetch_one(db)
    .await
    .unwrap();
    let template_id: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published, created_by)
         VALUES ($1, 'rt_customers', 1, 'Customers', '{}'::jsonb, true, $2) RETURNING id",
    )
    .bind(id)
    .bind(user)
    .fetch_one(db)
    .await
    .unwrap();
    Org {
        id,
        token: jwt.issue(user, id, "admin").unwrap(),
        template_id,
    }
}

/// Connect to a fresh database: a testcontainers Postgres, or, when
/// TEST_DATABASE_URL names a running server, a new database created there so
/// tests stay isolated without Docker.
async fn fresh_database() -> (Option<testcontainers::ContainerAsync<PgImage>>, PgPool) {
    if let Ok(base) = std::env::var("TEST_DATABASE_URL") {
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&base)
            .await
            .expect("connect TEST_DATABASE_URL");
        let name = format!("mp_test_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE DATABASE {name}"))
            .execute(&admin)
            .await
            .expect("create test database");
        let url = match base.rfind('/') {
            Some(i) if !base[i + 1..].contains('@') => format!("{}/{name}", &base[..i]),
            _ => format!("{base}/{name}"),
        };
        let db = PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test database");
        return (None, db);
    }
    let pg = PgImage::default().start().await.expect("start postgres");
    let port = pg.get_host_port_ipv4(5432).await.unwrap();
    let db = PgPoolOptions::new()
        .max_connections(4)
        .connect(&format!(
            "postgres://postgres:postgres@127.0.0.1:{port}/postgres"
        ))
        .await
        .expect("connect pg");
    (Some(pg), db)
}

pub async fn setup() -> Harness {
    setup_installation(Environment::Uat).await
}

/// A complete, separate installation (own database) of the given
/// environment, for promotion tests between Dev, UAT and Prod.
pub async fn setup_installation(environment: Environment) -> Harness {
    let (pg, db) = fresh_database().await;
    sqlx::migrate!("./migrations")
        .run(&db)
        .await
        .expect("migrate");

    let mocks = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"etag-1\""))
        .mount(&mocks)
        .await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Length", CSV.len().to_string().as_str())
                .set_body_string(CSV),
        )
        .mount(&mocks)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/workflows/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"runId": "run-test"})))
        .mount(&mocks)
        .await;

    let cfg = config(&mocks.uri(), environment);
    migration_api::installation::ensure(&db, cfg.installation_environment.as_deref())
        .await
        .expect("record installation");
    let jwt = JwtKeys::load(&cfg).unwrap();
    let s3 = aws_sdk_s3::Client::from_conf(
        aws_sdk_s3::Config::builder()
            .endpoint_url(mocks.uri())
            .region(aws_sdk_s3::config::Region::new("us-east-1"))
            .force_path_style(true)
            .credentials_provider(aws_sdk_s3::config::Credentials::new(
                "test", "test", None, None, "static",
            ))
            .behavior_version_latest()
            .build(),
    );
    let a = seed_org(&db, &jwt, "org-a").await;
    let b = seed_org(&db, &jwt, "org-b").await;
    let state = AppState::new(AppStateInner {
        temporal: TemporalClient::new(Some(&mocks.uri()), "test-bridge", "default"),
        redis: redis::Client::open(cfg.redis_url.as_str()).unwrap(),
        master_key: MasterKey::from_config(&cfg).unwrap(),
        metrics_handle: metrics_exporter_prometheus::PrometheusBuilder::new()
            .build_recorder()
            .handle(),
        db: db.clone(),
        s3,
        jwt: jwt.clone(),
        cfg,
    });
    Harness {
        _pg: pg,
        db,
        router: migration_api::build_router(state.clone()),
        state,
        mocks,
        a,
        b,
        jwt,
    }
}

impl Harness {
    /// Another user in `org` with `role`, returned as an `Org` handle whose
    /// token acts as that user.
    pub async fn user(&self, org: &Org, email: &str, role: &str) -> Org {
        let user: i64 = sqlx::query_scalar(
            "INSERT INTO users (org_id, email, role, password_hash) VALUES ($1, $2, $3::user_role, 'x') RETURNING id",
        )
        .bind(org.id)
        .bind(email)
        .bind(role)
        .fetch_one(&self.db)
        .await
        .unwrap();
        Org {
            id: org.id,
            token: self.jwt.issue(user, org.id, role).unwrap(),
            template_id: org.template_id,
        }
    }

    pub async fn call(
        &self,
        org: &Org,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.call_on(&self.router, org, method, uri, body).await
    }

    /// The same installation (database, mocks, signing keys) behind a router
    /// with another master key, e.g. the new key plus `MASTER_KEY_PREV`.
    pub fn router_with_master_key(&self, key: MasterKey) -> axum::Router {
        let s = &self.state;
        migration_api::build_router(AppState::new(AppStateInner {
            cfg: s.cfg.clone(),
            db: s.db.clone(),
            redis: s.redis.clone(),
            temporal: s.temporal.clone(),
            s3: s.s3.clone(),
            jwt: s.jwt.clone(),
            master_key: key,
            metrics_handle: s.metrics_handle.clone(),
        }))
    }

    /// [`Harness::call`] on another router (see `router_with_master_key`).
    pub async fn call_on(
        &self,
        router: &axum::Router,
        org: &Org,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", org.token));
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = router
            .clone()
            .oneshot(req.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, body)
    }

    pub async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, body)
    }

    pub async fn upload(&self, org: &Org, filename: &str) -> Value {
        let boundary = "harness-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
             Content-Type: text/csv\r\n\r\n{CSV}\r\n--{boundary}--\r\n"
        );
        let req = Request::builder()
            .method("POST")
            .uri("/files")
            .header("authorization", format!("Bearer {}", org.token))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        let (status, body) = self.send(req).await;
        assert_eq!(status, StatusCode::OK, "upload: {body}");
        body
    }

    pub async fn job_count(&self, org: &Org) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM jobs WHERE org_id = $1")
            .bind(org.id)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }

    pub async fn workflow_starts(&self) -> Vec<Value> {
        self.mocks
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.url.path() == "/v1/workflows/start")
            .map(|r| serde_json::from_slice(&r.body).unwrap())
            .collect()
    }

    pub fn job_body(&self, org: &Org, source_ref: Value) -> Value {
        json!({"rule_template_id": org.template_id, "source_ref": source_ref})
    }
}
