//! Route-level tests for the Jobs pages and Exceptions (WS2: DEF-001,
//! DEF-008, DEF-010, DEF-011): paging and counts, running jobs and
//! destination capacity, template matching (CSV, JSON, XML, packages),
//! exception groups and bulk actions.
//! Run with: `cargo test --test jobs_ui -- --ignored`

mod common;

use std::io::Write;

use axum::http::StatusCode;
use common::*;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

async fn template(h: &Harness, org: &Org, key: &str, name: &str, schema: Value) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, $2, 1, $3, $4, true) RETURNING id",
    )
    .bind(org.id)
    .bind(key)
    .bind(name)
    .bind(schema)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

async fn job(h: &Harness, org: &Org, tpl: i64, status: &str, file: &str, totals: Value) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status,
                           temporal_workflow_id, totals_json, started_at, finished_at, paused_at)
         VALUES ($1, $2, 1, $3, $4::job_status, $5, $6, now() - interval '5 minutes',
                 CASE WHEN $4 IN ('succeeded', 'failed', 'cancelled') THEN now() END,
                 CASE WHEN $4 = 'paused' THEN now() END)
         RETURNING id",
    )
    .bind(org.id)
    .bind(tpl)
    .bind(json!({"type": "minio", "filename": file, "key": format!("uploads/x/{file}")}))
    .bind(status)
    .bind(format!("mig-{}-{}", org.id, uuid::Uuid::new_v4()))
    .bind(totals)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

async fn row(h: &Harness, job: i64, i: i64, status: &str, error: Option<&str>, data: Value) {
    sqlx::query(
        "INSERT INTO job_rows (job_id, row_index, status, attempts, last_error, row_json)
         VALUES ($1, $2, $3::row_status, 1, $4, $5)",
    )
    .bind(job)
    .bind(i)
    .bind(status)
    .bind(error)
    .bind(data)
    .execute(&h.db)
    .await
    .unwrap();
}

fn ids(v: &Value) -> Vec<i64> {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
#[ignore] // requires docker
async fn jobs_list_pages_counts_and_searches() {
    let h = setup().await;
    let g = template(&h, &h.a, "rt_guests", "CRS Guest Migration", json!({})).await;
    let l = template(&h, &h.a, "rt_loyalty", "Loyalty accounts", json!({})).await;
    let j1 = job(
        &h,
        &h.a,
        g,
        "succeeded",
        "guests_01.csv",
        json!({"processed": 10, "total": 10}),
    )
    .await;
    let j2 = job(
        &h,
        &h.a,
        l,
        "failed",
        "rates.xml",
        json!({"processed": 1, "failed": 2, "total": 3}),
    )
    .await;
    let j3 = job(&h, &h.a, g, "running", "guests_full.csv", json!({})).await;
    let j4 = job(&h, &h.a, l, "pending", "loyalty.csv", json!({})).await;
    let j5 = job(&h, &h.a, l, "paused", "loyalty_test.csv", json!({})).await;
    let j6 = job(&h, &h.a, g, "cancelled", "g2.csv", json!({})).await;
    let j7 = job(&h, &h.a, g, "succeeded", "guests_02.csv", json!({})).await;
    job(
        &h,
        &h.b,
        h.b.template_id,
        "running",
        "other-org.csv",
        json!({}),
    )
    .await;

    let (s, p1) = h.call(&h.a, "GET", "/jobs?page=1&page_size=3", None).await;
    assert_eq!(s, StatusCode::OK, "{p1}");
    assert_eq!(p1["total"], 7);
    assert_eq!(ids(&p1), vec![j7, j6, j5]);
    assert_eq!(p1["items"][0]["template_name"], "CRS Guest Migration");
    let c = &p1["counts"];
    assert_eq!(
        (
            c["all"].as_i64(),
            c["running"].as_i64(),
            c["paused"].as_i64()
        ),
        (Some(7), Some(2), Some(1))
    );
    assert_eq!(
        (
            c["succeeded"].as_i64(),
            c["failed"].as_i64(),
            c["cancelled"].as_i64()
        ),
        (Some(2), Some(1), Some(1))
    );

    let (_, p3) = h.call(&h.a, "GET", "/jobs?page=3&page_size=3", None).await;
    assert_eq!(ids(&p3), vec![j1]);

    let (_, running) = h
        .call(
            &h.a,
            "GET",
            "/jobs?page=1&page_size=10&status=running",
            None,
        )
        .await;
    assert_eq!(running["total"], 2);
    assert_eq!(ids(&running), vec![j4, j3]);

    let (_, found) = h
        .call(&h.a, "GET", "/jobs?page=1&page_size=10&q=guests", None)
        .await;
    assert_eq!(ids(&found), vec![j7, j3, j1]);
    assert_eq!(found["counts"]["all"], 3, "chip counts follow the search");

    let (_, by_id) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs?page=1&page_size=10&q=%23{j2}"),
            None,
        )
        .await;
    assert_eq!(ids(&by_id), vec![j2]);

    let (_, by_tpl) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs?page=1&page_size=10&template_id={g}"),
            None,
        )
        .await;
    assert_eq!(ids(&by_tpl), vec![j7, j6, j3, j1]);
    let (_, by_key) = h
        .call(
            &h.a,
            "GET",
            "/jobs?page=1&page_size=10&template=rt_loyalty",
            None,
        )
        .await;
    assert_eq!(by_key["total"], 3);

    // Old callers: cursor paging keeps working.
    let (_, old) = h.call(&h.a, "GET", "/jobs?limit=2", None).await;
    assert_eq!(ids(&old), vec![j7, j6]);
    assert_eq!(old["next_cursor"], j6);
    let (_, next) = h
        .call(&h.a, "GET", &format!("/jobs?limit=2&cursor={j6}"), None)
        .await;
    assert_eq!(ids(&next), vec![j5, j4]);

    let (s, _) = h.call(&h.a, "GET", "/jobs?status=bogus", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore] // requires docker
async fn job_rows_page_with_counts_search_and_recent() {
    let h = setup().await;
    let j = job(
        &h,
        &h.a,
        h.a.template_id,
        "running",
        "people.csv",
        json!({"total": 25}),
    )
    .await;
    for i in 0..25 {
        let (status, err) = match i {
            7 => ("unresolved", Some("timeout after send")),
            24 => ("running", None),
            _ if i % 5 == 0 => ("failed", Some("status 422: invalid email")),
            _ => ("succeeded", None),
        };
        row(
            &h,
            j,
            i,
            status,
            err,
            json!({"email": format!("user{i}@x.test")}),
        )
        .await;
    }
    sqlx::query("UPDATE job_rows SET updated_at = now() + interval '1 minute' WHERE job_id = $1 AND row_index = 15")
        .bind(j)
        .execute(&h.db)
        .await
        .unwrap();

    let (s, p) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?page=2&page_size=10"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["total"], 25);
    let idx: Vec<i64> = p["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["row_index"].as_i64().unwrap())
        .collect();
    assert_eq!(idx, (10..20).collect::<Vec<_>>());
    assert_eq!(
        p["counts"],
        json!({"all": 25, "succeeded": 18, "failed": 5, "unresolved": 1, "blocked": 0, "in_flight": 1, "skipped": 0})
    );
    assert_eq!(p["counts_exact"], true);

    let (_, f) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?status=failed&page=1&page_size=3"),
            None,
        )
        .await;
    assert_eq!(f["total"], 5);
    let idx: Vec<i64> = f["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["row_index"].as_i64().unwrap())
        .collect();
    assert_eq!(idx, vec![0, 5, 10]);

    let (_, q) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?q=user13&page=1&page_size=10"),
            None,
        )
        .await;
    assert_eq!(q["total"], 1);
    assert_eq!(q["items"][0]["row_index"], 13);

    let (_, fl) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?status=in_flight&page=1&page_size=10"),
            None,
        )
        .await;
    assert_eq!(fl["items"][0]["row_index"], 24);

    let (_, recent) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{j}/rows?status=failed&sort=recent&page=1&page_size=4"),
            None,
        )
        .await;
    assert_eq!(recent["items"][0]["row_index"], 15);

    // Cursor callers are unchanged.
    let (_, old) = h
        .call(&h.a, "GET", &format!("/jobs/{j}/rows?limit=5"), None)
        .await;
    assert_eq!(old["items"].as_array().unwrap().len(), 5);
    assert_eq!(old["next_cursor"], 4);
    assert!(old.get("total").is_none());

    let (s, _) = h
        .call(&h.b, "GET", &format!("/jobs/{j}/rows?page=1"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

async fn sample(h: &Harness, job: i64, secs_ago: i64, settled: i64) {
    sqlx::query(
        "INSERT INTO job_progress_samples (job_id, sampled_at, committed_rows, settled_rows)
         VALUES ($1, now() - make_interval(secs => $2), $3, $3)",
    )
    .bind(job)
    .bind(secs_ago as f64)
    .bind(settled)
    .execute(&h.db)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore] // requires docker
async fn running_jobs_capacity_progress_and_activity() {
    let h = setup().await;
    let crs = json!({
        "source": {"type": "csv"},
        "destination": {"url": "https://crs.test/v1/guests", "quota": {"key": "crs", "requestsPerSecond": 40}},
        "execution": {"rows": "independent", "maxParallelRows": 16}
    });
    let t1 = template(&h, &h.a, "rt_guests", "Guests", crs).await;
    let t2 = template(
        &h,
        &h.a,
        "rt_loyalty",
        "Loyalty",
        json!({"destination": {"url": "https://loyalty.test/api"}}),
    )
    .await;
    let a = job(
        &h,
        &h.a,
        t1,
        "running",
        "guests.csv",
        json!({"processed": 1180, "failed": 15, "unresolved": 5, "total": 1264, "expected": 20000}),
    )
    .await;
    let b = job(
        &h,
        &h.a,
        t1,
        "running",
        "more.csv",
        json!({"processed": 300, "total": 300}),
    )
    .await;
    let c = job(
        &h,
        &h.a,
        t2,
        "paused",
        "loyalty.csv",
        json!({"processed": 3}),
    )
    .await;
    job(
        &h,
        &h.a,
        t1,
        "succeeded",
        "done.csv",
        json!({"processed": 9}),
    )
    .await;
    // With the engine's per-row totals trigger (migration 0027, WS5) the
    // counts in totals_json follow every row write, so a job's totals
    // start empty and the rows below build them.
    let e = job(&h, &h.a, t2, "running", "loyalty2.csv", json!({})).await;
    for i in 0..5 {
        row(
            &h,
            e,
            i,
            if i == 3 { "failed" } else { "succeeded" },
            None,
            json!({}),
        )
        .await;
    }
    row(&h, e, 5, "running", None, json!({})).await;
    for (ago, settled) in [(45, 300), (30, 600), (15, 900), (1, 1200)] {
        sample(&h, a, ago, settled).await;
    }
    sample(&h, b, 31, 0).await;
    sample(&h, b, 1, 300).await;

    let (s, r) = h.call(&h.a, "GET", "/jobs/running", None).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(ids(&r), vec![e, c, b, a]);
    let ja = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == a)
        .unwrap();
    assert_eq!(ja["expected"], 20000);
    assert_eq!(ja["done"], 1200);
    assert_eq!(ja["in_flight"], 64);
    assert_eq!(ja["mode"]["rows"], "independent");
    assert_eq!(ja["mode"]["max_parallel_rows"], 16);
    assert_eq!(ja["destination"], "crs");
    let rate = ja["rate_rps"].as_f64().unwrap();
    assert!((19.0..22.0).contains(&rate), "{rate}");
    assert_eq!(ja["eta_status"], "estimated");
    let eta = ja["eta_seconds"].as_i64().unwrap();
    assert!((850..1000).contains(&eta), "{eta}");
    let jb = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == b)
        .unwrap();
    assert_eq!(jb["expected"], Value::Null);
    assert_eq!(jb["eta_seconds"], Value::Null);
    // The per-row totals trigger keeps totals_json live, so counts come
    // straight from it (counts_source "totals") and move per row (DEF-008).
    let je = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == e)
        .unwrap();
    assert_eq!(je["counts_source"], "totals");
    assert_eq!(
        (je["processed"].as_i64(), je["failed"].as_i64()),
        (Some(4), Some(1))
    );
    assert_eq!(
        (je["read"].as_i64(), je["in_flight"].as_i64()),
        (Some(6), Some(1))
    );
    assert_eq!(ja["counts_source"], "totals");
    assert_eq!(ja["processed"], 1180);

    // Without the trigger (an API deployed ahead of migration 0027) an
    // active job's counts come from its rows instead, so the page still
    // moves per row rather than per 500-row chunk.
    sqlx::query("DROP TRIGGER jobs_keep_progress_facts ON jobs")
        .execute(&h.db)
        .await
        .unwrap();
    let (_, r2) = h.call(&h.a, "GET", "/jobs/running", None).await;
    let je = r2["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == e)
        .unwrap();
    assert_eq!(je["counts_source"], "job_rows");
    assert_eq!(
        (je["processed"].as_i64(), je["failed"].as_i64()),
        (Some(4), Some(1))
    );
    assert_eq!(
        (je["read"].as_i64(), je["in_flight"].as_i64()),
        (Some(6), Some(1))
    );
    let ja2 = r2["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == a)
        .unwrap();
    assert_eq!(
        ja2["counts_source"], "job_rows",
        "rows never lag behind published totals"
    );
    assert_eq!(
        ja2["processed"], 1180,
        "published totals stand when no row is newer"
    );
    sqlx::query(
        "CREATE TRIGGER jobs_keep_progress_facts BEFORE UPDATE OF totals_json, expected_rows ON jobs
         FOR EACH ROW EXECUTE FUNCTION jobs_keep_progress_facts()",
    )
    .execute(&h.db)
    .await
    .unwrap();
    let combined = r["combined_rps"].as_f64().unwrap();
    assert!((29.0..32.0).contains(&combined), "{combined}");

    let (_, cap) = h.call(&h.a, "GET", "/destinations/capacity", None).await;
    let items = cap["items"].as_array().unwrap();
    let crs = items.iter().find(|d| d["destination"] == "crs").unwrap();
    assert_eq!(crs["limit_rps"], 40.0);
    assert_eq!(crs["jobs"].as_array().unwrap().len(), 2);
    let used = crs["used_rps"].as_f64().unwrap();
    assert!((29.0..32.0).contains(&used), "{used}");
    let loyalty = items
        .iter()
        .find(|d| d["destination"] == "loyalty.test")
        .unwrap();
    assert_eq!(loyalty["limit_rps"], 50.0, "the default limit");
    assert_eq!(loyalty["declared_limit"], false);

    let (s, p) = h
        .call(&h.a, "GET", &format!("/jobs/{a}/progress"), None)
        .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["series"].as_array().unwrap().len(), 3);
    assert_eq!(p["capacity"][0]["destination"], "crs");
    let (s, _) = h
        .call(&h.b, "GET", &format!("/jobs/{a}/progress"), None)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let user: String = sqlx::query_scalar("SELECT id::text FROM users WHERE org_id = $1 LIMIT 1")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    migration_api::security::audit::record_audit(
        &h.db,
        h.a.id,
        &user,
        "job",
        Some(a.to_string()),
        "create",
        None,
        None,
    )
    .await
    .unwrap();
    let (_, act) = h
        .call(
            &h.a,
            "GET",
            &format!("/jobs/{a}/timeline?page=1&page_size=10"),
            None,
        )
        .await;
    let texts: Vec<&str> = act["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["text"].as_str().unwrap())
        .collect();
    assert!(
        texts.contains(&"Job created by admin@org-a.test"),
        "{texts:?}"
    );
    assert!(texts.contains(&"Job started"), "{texts:?}");
    assert_eq!(act["total"], 2);
}

/// Registers an object as an upload of `org` and serves `body` for it.
async fn source(h: &Harness, org: &Org, filename: &str, body: Vec<u8>) -> i64 {
    let key = format!("uploads/{}/t/{}", org.id, uuid::Uuid::new_v4().simple());
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO sources (org_id, bucket, object_key, size_bytes, filename, format, provenance)
         VALUES ($1, $2, $3, $4, $5, NULL, 'upload') RETURNING id",
    )
    .bind(org.id)
    .bind(BUCKET)
    .bind(&key)
    .bind(body.len() as i64)
    .bind(filename)
    .fetch_one(&h.db)
    .await
    .unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/{BUCKET}/{key}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .with_priority(1)
        .mount(&h.mocks)
        .await;
    id
}

fn tar_entry(name: &str, data: &[u8]) -> Vec<u8> {
    let mut hd = [0u8; 512];
    hd[..name.len()].copy_from_slice(name.as_bytes());
    hd[100..107].copy_from_slice(b"0000644");
    hd[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
    hd[156] = b'0';
    hd[257..262].copy_from_slice(b"ustar");
    let mut out = hd.to_vec();
    out.extend_from_slice(data);
    out.resize(out.len() + (512 - data.len() % 512) % 512, 0);
    out
}

fn tar_gz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (n, d) in files {
        tar.extend(tar_entry(n, d));
    }
    tar.extend([0u8; 1024]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

/// The object body of an S3 PUT, decoding `aws-chunked` framing if used.
fn put_body(req: &wiremock::Request) -> Vec<u8> {
    let chunked = req
        .headers
        .get("content-encoding")
        .is_some_and(|v| v.to_str().unwrap_or("").contains("aws-chunked"));
    if !chunked {
        return req.body.clone();
    }
    let mut out = Vec::new();
    let mut rest = &req.body[..];
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n").unwrap();
        let size_hex = std::str::from_utf8(&rest[..line_end])
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let size = usize::from_str_radix(size_hex.trim(), 16).unwrap();
        rest = &rest[line_end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
}

#[tokio::test]
#[ignore] // requires docker
async fn match_ranks_templates_for_csv_json_xml_and_packages() {
    let h = setup().await;
    let col = |names: &[&str]| {
        json!(names
            .iter()
            .map(|n| json!({"name": n, "type": "string"}))
            .collect::<Vec<_>>())
    };
    let guests = template(
        &h,
        &h.a,
        "rt_guests",
        "Guests",
        json!({"source": {"type": "csv", "schema": col(&["email", "first_name", "last_name"])}}),
    )
    .await;
    let loyalty = template(
        &h,
        &h.a,
        "rt_loyalty",
        "Loyalty",
        json!({"source": {"type": "csv", "schema": col(&["email", "points", "tier", "card"])}}),
    )
    .await;
    let bookings = template(&h, &h.a, "rt_bookings", "Bookings", json!({"source": {"type": "json", "schema": col(&["booking_id", "guest_email", "nights"])}})).await;
    let rates = template(&h, &h.a, "rt_rates", "Rates", json!({"source": {"type": "xml", "options": {"recordTag": "rate"}, "schema": col(&["@code", "amount"])}})).await;
    // A newer draft does not replace the published version on offer.
    sqlx::query("INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published) VALUES ($1, 'rt_guests', 2, 'Guests draft', '{}', false)")
        .bind(h.a.id)
        .execute(&h.db)
        .await
        .unwrap();

    let csv = b"email,first_name,last_name,phone\na@x.test,A,B,1\n".to_vec();
    let id = source(&h, &h.a, "guests.csv", csv.clone()).await;
    let (s, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": id}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["kind"], "file");
    assert_eq!(m["best_template_id"], guests);
    assert_eq!(m["candidates"][0]["name"], "Guests");
    assert_eq!(m["candidates"][0]["matched"], 3);
    assert!(
        m["candidates"][0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("3 of 3 columns match"),
        "{m}"
    );
    assert_eq!(m["candidates"][1]["template_id"], loyalty);
    let json_c = m["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["template_id"] == bookings)
        .unwrap();
    assert_eq!(json_c["compatible"], false);

    let js = br#"[{"booking_id": 1, "guest_email": "a", "nights": 2, "promo_code": "X"}]"#.to_vec();
    let id = source(&h, &h.a, "bookings.json", js.clone()).await;
    let (_, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": id}})),
        )
        .await;
    assert_eq!(m["best_template_id"], bookings, "{m}");
    assert!(m["candidates"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("promo_code"));

    let xml = br#"<rates><rate code="A"><amount>1</amount></rate><rate code="B"><amount>2</amount></rate></rates>"#.to_vec();
    let id = source(&h, &h.a, "rates.xml", xml.clone()).await;
    let (_, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": id}})),
        )
        .await;
    assert_eq!(m["best_template_id"], rates, "{m}");
    assert_eq!(m["file"]["record_tag"], "rate");
    assert!(m["candidates"][0]["reason"]
        .as_str()
        .unwrap()
        .starts_with("record tag <rate> and 2 of 2 fields match"));

    // A package: manifest stages plus a data file it does not name.
    let manifest = br#"{"version": 1, "batchId": "wave1", "stages": [
        {"id": "guests", "file": "data/guests.csv", "templateKey": "rt_guests"},
        {"id": "bookings", "file": "data/bookings.json", "templateKey": "rt_bookings", "dependsOn": ["guests"]}]}"#;
    let pkg = tar_gz(&[
        ("manifest.json", manifest),
        ("data/guests.csv", &csv),
        ("data/bookings.json", &js),
        ("data/extra.xml", &xml),
        ("README.md", b"notes"),
    ]);
    let pkg_id = source(&h, &h.a, "wave1.tar.gz", pkg).await;
    let (s, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": pkg_id}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["kind"], "package");
    let p = &m["package"];
    assert_eq!(p["manifest"], true);
    assert_eq!(p["ignored"], json!(["README.md"]));
    let files = p["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(
        (
            files[0]["path"].as_str(),
            files[0]["suggested_template_id"].as_i64()
        ),
        (Some("data/guests.csv"), Some(guests))
    );
    assert_eq!(files[1]["depends_on"], json!(["guests"]));
    assert_eq!(files[1]["suggested_template_id"], bookings);
    assert_eq!(
        (
            files[2]["in_manifest"].as_bool(),
            files[2]["suggested_template_id"].as_i64()
        ),
        (Some(false), Some(rates))
    );

    // Submitting the manifest's own choices runs the original archive.
    let (s, b) = h.call(&h.a, "POST", "/batches", Some(json!({"source_ref": {"source_id": pkg_id}, "stages": [
        {"path": "data/guests.csv", "template_id": guests}, {"path": "data/bookings.json", "template_id": bookings}]}))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b["source_ref"]["filename"]
        .as_str()
        .unwrap()
        .ends_with(".tar.gz"));

    // Different choices: a rewritten .zip package with a v1 manifest.
    let (s, b) = h.call(&h.a, "POST", "/batches", Some(json!({"source_ref": {"source_id": pkg_id}, "stages": [
        {"path": "data/guests.csv", "template_id": loyalty}, {"path": "data/extra.xml", "template_id": rates}]}))).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["source_ref"]["filename"], "wave1.zip");
    let key = b["source_ref"]["key"].as_str().unwrap().to_string();
    let put = h
        .mocks
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.method.as_str() == "PUT" && r.url.path().ends_with(&key))
        .expect("repacked package uploaded");
    let entries = migration_api::archive::read_archive(
        migration_api::archive::ArchiveKind::Zip,
        &put_body(&put),
        None,
    )
    .unwrap();
    let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["manifest.json", "data/guests.csv", "data/extra.xml"]
    );
    let mf: Value = serde_json::from_slice(&entries[0].data).unwrap();
    assert_eq!(mf["batchId"], "wave1");
    assert_eq!(
        mf["stages"],
        json!([
            {"id": "guests", "file": "data/guests.csv", "templateKey": "rt_loyalty"},
            {"id": "extra", "file": "data/extra.xml", "templateKey": "rt_rates"}
        ])
    );
    let start = h
        .workflow_starts()
        .await
        .into_iter()
        .rev()
        .find(|w| w["workflowType"] == "BatchWorkflow")
        .unwrap();
    assert_eq!(start["input"]["filename"], "wave1.zip");

    let (s, _) = h
        .call(
            &h.a,
            "POST",
            "/batches",
            Some(json!({"source_ref": {"source_id": pkg_id}, "stages": [
        {"path": "data/missing.csv", "template_id": guests}]})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = h
        .call(
            &h.b,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": pkg_id}})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "another organization's upload is not found"
    );
}

/// DEF-024: the Upload dialog always sends the operator's per-file choices.
/// For a version 2 package they must not turn it into a v1 package: that
/// dropped pinned template versions, checksums and requires/provides, so a
/// package needing an earlier package ran without its prerequisite gate.
#[tokio::test]
#[ignore] // requires docker
async fn v2_package_from_the_upload_dialog_keeps_its_manifest() {
    use sha2::{Digest, Sha256};
    let h = setup().await;
    let col = |names: &[&str]| {
        json!(names
            .iter()
            .map(|n| json!({"name": n, "type": "string"}))
            .collect::<Vec<_>>())
    };
    let subs = template(
        &h,
        &h.a,
        "rt_subs",
        "Subscriptions",
        json!({"source": {"type": "csv", "schema": col(&["external_id", "plan"])}}),
    )
    .await;
    let other = template(
        &h,
        &h.a,
        "rt_other",
        "Other",
        json!({"source": {"type": "csv", "schema": col(&["external_id", "plan"])}}),
    )
    .await;
    let csv = b"external_id,plan\nS-1,gold\n".to_vec();
    let manifest = json!({"version": 2, "packageKey": "wave-2", "files": [{
        "id": "subscriptions", "path": "subscriptions.csv", "sha256": hex::encode(Sha256::digest(&csv)),
        "template": {"key": "rt_subs", "version": 1},
        "requires": [{"key": "customers", "version": "1"}]}]});
    let pkg = tar_gz(&[
        ("manifest.json", manifest.to_string().as_bytes()),
        ("subscriptions.csv", &csv),
    ]);
    let pkg_id = source(&h, &h.a, "wave-2.tar.gz", pkg).await;

    // The manifest's own files and templates: the original archive runs.
    let (s, b) = h
        .call(
            &h.a,
            "POST",
            "/batches",
            Some(json!({"source_ref": {"source_id": pkg_id}, "stages": [
        {"path": "subscriptions.csv", "template_id": subs}]})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        b["source_ref"]["filename"], "wave-2.tar.gz",
        "not rewritten to a v1 .zip: {b}"
    );
    let start = h
        .workflow_starts()
        .await
        .into_iter()
        .rfind(|w| w["workflowType"] == "BatchWorkflow")
        .unwrap();
    assert_eq!(start["input"]["filename"], "wave-2.tar.gz");

    // A different template would need a rewrite that loses the pins: refused.
    let (s, e) = h
        .call(
            &h.a,
            "POST",
            "/batches",
            Some(json!({"source_ref": {"source_id": pkg_id}, "stages": [
        {"path": "subscriptions.csv", "template_id": other}]})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e.to_string().contains("version 2 manifest"), "{e}");
}

/// DEF-020: after "Make v1 active" the Upload dialog's match must offer v1,
/// the version `GET /rule-templates?published=true` lists, not the newer v2.
#[tokio::test]
#[ignore] // requires docker
async fn match_offers_the_active_version_not_the_latest() {
    let h = setup().await;
    let col = |names: &[&str]| {
        json!(names
            .iter()
            .map(|n| json!({"name": n, "type": "string"}))
            .collect::<Vec<_>>())
    };
    let schema =
        json!({"source": {"type": "csv", "schema": col(&["email", "first_name", "last_name"])}});
    let v1 = template(&h, &h.a, "rt_crm", "CRM customers", schema.clone()).await;
    let v2: i64 = sqlx::query_scalar(
        "INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
         VALUES ($1, 'rt_crm', 2, 'CRM customers', $2, true) RETURNING id",
    )
    .bind(h.a.id)
    .bind(&schema)
    .fetch_one(&h.db)
    .await
    .unwrap();
    // Newest published version is active by default; the match offers it.
    sqlx::query(
        "INSERT INTO template_active_versions (org_id, template_key, rule_template_id) VALUES ($1, 'rt_crm', $2)
         ON CONFLICT (org_id, template_key) DO UPDATE SET rule_template_id = EXCLUDED.rule_template_id",
    )
    .bind(h.a.id)
    .bind(v2)
    .execute(&h.db)
    .await
    .unwrap();
    let csv = b"email,first_name,last_name\na@x.test,A,B\n".to_vec();
    let id = source(&h, &h.a, "crm.csv", csv.clone()).await;
    let (s, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": id}})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert_eq!(m["best_template_id"], v2, "{m}");

    // Roll back: v1 becomes active; the match and the published list agree on v1.
    let (s, b) = h
        .call(
            &h.a,
            "POST",
            &format!("/rule-templates/{v1}/activate"),
            Some(json!({"reason": "roll back to v1"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (_, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": id}})),
        )
        .await;
    assert_eq!(m["best_template_id"], v1, "{m}");
    let offered: Vec<i64> = m["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["template_id"].as_i64())
        .collect();
    assert!(
        !offered.contains(&v2),
        "the inactive v2 is not offered: {m}"
    );
    let (_, list) = h
        .call(&h.a, "GET", "/rule-templates?published=true", None)
        .await;
    let listed = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["template_key"] == "rt_crm")
        .unwrap();
    assert_eq!(listed["id"], v1);

    // A package file is suggested the active version too.
    let manifest =
        br#"{"version": 1, "batchId": "w", "stages": [{"id": "crm", "file": "crm.csv"}]}"#;
    let pkg_id = source(
        &h,
        &h.a,
        "w.tar.gz",
        tar_gz(&[("manifest.json", manifest), ("crm.csv", &csv)]),
    )
    .await;
    let (_, m) = h
        .call(
            &h.a,
            "POST",
            "/templates/match",
            Some(json!({"source_ref": {"source_id": pkg_id}})),
        )
        .await;
    assert_eq!(m["package"]["files"][0]["suggested_template_id"], v1, "{m}");
}

#[tokio::test]
#[ignore] // requires docker
async fn test_runs_take_the_first_records() {
    let h = setup().await;
    let body: String = std::iter::once("email,name\n".to_string())
        .chain((0..250).map(|i| format!("u{i}@x.test,U{i}\n")))
        .collect();
    let id = source(&h, &h.a, "people.csv", body.into_bytes()).await;
    let (s, j) = h
        .call(
            &h.a,
            "POST",
            "/jobs",
            Some(
                json!({"rule_template_id": h.a.template_id, "source_ref": {"source_id": id},
            "execution_mode": "test", "limit_records": 100}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{j}");
    assert_eq!(j["execution_mode"], "test");
    assert_eq!(j["source_ref"]["filename"], "people (first 100).csv");
    let key = j["source_ref"]["key"].as_str().unwrap().to_string();
    let put = h
        .mocks
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.method.as_str() == "PUT" && r.url.path().ends_with(&key))
        .expect("first records stored");
    let text = String::from_utf8(put_body(&put)).unwrap();
    assert_eq!(text.lines().count(), 101);
    assert!(text.ends_with("u99@x.test,U99\n"));
}

const E422: &str =
    r#"step main: status 422: {"error":"email a0@x.test already registered for guest 100"}"#;

#[tokio::test]
#[ignore] // requires docker
async fn exceptions_group_by_cause_and_bulk_actions() {
    let h = setup().await;
    let t = h.a.template_id;
    let j1 = job(&h, &h.a, t, "failed", "a.csv", json!({})).await;
    for i in 0..3 {
        let e = format!(
            r#"step main: status 422: {{"error":"email a{i}@x.test already registered for guest {}"}}"#,
            100 + i
        );
        row(
            &h,
            j1,
            i,
            "failed",
            Some(&e),
            json!({"email": format!("a{i}@x.test")}),
        )
        .await;
    }
    for i in 3..5 {
        row(
            &h,
            j1,
            i,
            "failed",
            Some(r#"status 429: {"message":"rate limited, retries used up"}"#),
            json!({}),
        )
        .await;
    }
    row(
        &h,
        j1,
        5,
        "unresolved",
        Some("timeout after send"),
        json!({}),
    )
    .await;
    row(&h, j1, 6, "succeeded", None, json!({})).await;
    let j2 = job(&h, &h.a, t, "failed", "b.csv", json!({})).await;
    row(
        &h,
        j2,
        0,
        "failed",
        Some(r#"status 422: {"error":"email b@y.test already registered for guest 999"}"#),
        json!({}),
    )
    .await;
    let j3 = job(&h, &h.a, t, "running", "c.csv", json!({})).await;
    row(&h, j3, 0, "failed", Some(E422), json!({})).await;

    let (s, g) = h.call(&h.a, "GET", "/exceptions/groups", None).await;
    assert_eq!(s, StatusCode::OK, "{g}");
    assert_eq!(g["counts"]["open"], 8);
    let items = g["items"].as_array().unwrap();
    let by_cause = |c: &str| {
        items
            .iter()
            .find(|i| i["cause"] == c)
            .unwrap_or_else(|| panic!("{c}: {g}"))
            .clone()
    };
    let dup = by_cause("422 · email <email> already registered for guest #");
    assert_eq!(dup["count"], 5);
    assert_eq!(dup["job_count"], 3);
    assert_eq!(dup["primary_action"], "open_template");
    assert_eq!(dup["jobs"][0]["id"], j3);
    let throttled = by_cause("429 · rate limited, retries used up");
    assert_eq!(
        (
            throttled["count"].as_i64(),
            throttled["primary_action"].as_str()
        ),
        (Some(2), Some("retry"))
    );
    let unknown = by_cause("timeout after send");
    assert_eq!(unknown["kind"], "unresolved");
    assert_eq!(unknown["title"], "Outcome unknown · timeout after send");

    let key = dup["key"].as_str().unwrap();
    let (_, p1) = h
        .call(
            &h.a,
            "GET",
            &format!("/exceptions?group={key}&page=1&page_size=3"),
            None,
        )
        .await;
    assert_eq!(p1["total"], 5);
    let keys: Vec<(i64, i64)> = p1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["job_id"].as_i64().unwrap(),
                e["row_index"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(keys, vec![(j3, 0), (j2, 0), (j1, 0)]);
    let (_, p2) = h
        .call(
            &h.a,
            "GET",
            &format!("/exceptions?group={key}&page=2&page_size=3"),
            None,
        )
        .await;
    assert_eq!(p2["items"].as_array().unwrap().len(), 2);

    // Resolve a whole cause with one reason: audited per job.
    let (s, _) = h
        .call(
            &h.a,
            "POST",
            "/exceptions/bulk",
            Some(json!({"group": throttled["key"], "action": "resolve"})),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a reason is required");
    let (s, r) = h.call(&h.a, "POST", "/exceptions/bulk", Some(json!({"group": throttled["key"], "action": "resolve", "reason": "duplicates of wave 0"}))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(r["applied"], 2);
    let audit: Value = sqlx::query_scalar("SELECT after_json FROM audit_log WHERE entity = 'job' AND entity_id = $1 AND action = 'exceptions_bulk_resolve'")
        .bind(j1.to_string())
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(audit["rows"], json!([3, 4]));
    assert_eq!(audit["reason"], "duplicates of wave 0");
    let (_, g) = h.call(&h.a, "GET", "/exceptions/groups", None).await;
    assert!(g["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["key"] != throttled["key"]));
    let (_, resolved) = h
        .call(&h.a, "GET", "/exceptions/groups?scope=resolved", None)
        .await;
    assert_eq!(resolved["items"][0]["count"], 2);

    // Assign with optimistic versions.
    let me: i64 = sqlx::query_scalar("SELECT id FROM users WHERE org_id = $1 LIMIT 1")
        .bind(h.a.id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    let (_, r) = h.call(&h.a, "POST", "/exceptions/bulk", Some(json!({"items": [{"job_id": j1, "row_index": 0, "version": 5}], "action": "assign", "assignee_id": me}))).await;
    assert_eq!(
        (
            r["applied"].as_i64(),
            r["conflicts"].as_array().unwrap().len()
        ),
        (Some(0), 1)
    );
    let (_, r) = h.call(&h.a, "POST", "/exceptions/bulk", Some(json!({"items": [{"job_id": j1, "row_index": 0, "version": 0}], "action": "assign", "assignee_id": me}))).await;
    assert_eq!(r["applied"], 1, "{r}");
    let (_, mine) = h
        .call(&h.a, "GET", "/exceptions/groups?scope=mine", None)
        .await;
    assert_eq!(mine["counts"]["mine"], 1);
    assert_eq!(mine["items"][0]["count"], 1);

    // Retry a cause: a job whose failed rows are all selected gets one
    // retry-failed workflow; a partial selection is queued; a running job
    // and unresolved rows are skipped.
    let (s, r) = h
        .call(
            &h.a,
            "POST",
            "/exceptions/bulk",
            Some(json!({"group": key, "action": "retry"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!(
        r["started_jobs"],
        json!([{"job_id": j2, "rows": 1, "mode": "all_failed"}])
    );
    assert_eq!(r["queued"], 3);
    assert_eq!(r["applied"], 4);
    assert!(
        r["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("is running"),
        "{r}"
    );
    let starts = h.workflow_starts().await;
    assert!(starts
        .iter()
        .any(|w| w["workflowType"] == "RetryFailedRowsWorkflow" && w["input"]["jobId"] == j2));
    let (_, r) = h
        .call(
            &h.a,
            "POST",
            "/exceptions/bulk",
            Some(json!({"items": [{"job_id": j1, "row_index": 5}], "action": "retry"})),
        )
        .await;
    assert!(
        r["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("unresolved"),
        "{r}"
    );

    // The drainer sends queued rows one at a time through RetryRowWorkflow,
    // skipping rows that changed after they were queued.
    let stats = migration_api::routes::exception_groups::drain_tick(&h.state)
        .await
        .unwrap();
    assert_eq!(stats.started, 1);
    sqlx::query("UPDATE job_rows SET attempts = attempts + 1 WHERE job_id = $1 AND row_index = 1")
        .bind(j1)
        .execute(&h.db)
        .await
        .unwrap();
    let stats = migration_api::routes::exception_groups::drain_tick(&h.state)
        .await
        .unwrap();
    assert_eq!((stats.started, stats.skipped), (1, 1));
    let queue: Vec<(i64, String)> = sqlx::query_as(
        "SELECT row_index, status FROM row_retry_queue WHERE job_id = $1 ORDER BY row_index",
    )
    .bind(j1)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(
        queue,
        vec![
            (0, "started".into()),
            (1, "skipped".into()),
            (2, "started".into())
        ]
    );
    let rows: Vec<i64> = h
        .workflow_starts()
        .await
        .into_iter()
        .filter(|w| w["workflowType"] == "RetryRowWorkflow")
        .map(|w| w["input"]["retryRow"]["rowIndex"].as_i64().unwrap())
        .collect();
    assert_eq!(rows, vec![0, 2]);
    let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE entity = 'job_row' AND action = 'retry' AND after_json ? 'bulk_request_id'")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(audited, 2);

    let (s, _) = h
        .call(
            &h.b,
            "POST",
            "/exceptions/bulk",
            Some(json!({"group": key, "action": "resolve", "reason": "x"})),
        )
        .await;
    assert_eq!(
        s,
        StatusCode::OK,
        "another organization's group is empty for it"
    );
}

/// DEF-036: `POST /files` took axum's default 2 MB body limit, so a
/// 100,000-row CSV (about 4 MB) could not be uploaded.
#[tokio::test]
#[ignore] // requires docker
async fn uploads_larger_than_two_megabytes_are_accepted() {
    let h = setup().await;
    let mut csv = String::from("external_id,email,name,country\n");
    for i in 0..100_000 {
        csv.push_str(&format!("R-{i:06},r{i}@crs.test,Reservation {i},PT\n"));
    }
    assert!(csv.len() > 4 * 1024 * 1024, "{} bytes", csv.len());
    let boundary = "p8-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.csv\"\r\n\
         Content-Type: text/csv\r\n\r\n{csv}\r\n--{boundary}--\r\n"
    );
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/files")
        .header("authorization", format!("Bearer {}", h.a.token))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(axum::body::Body::from(body))
        .unwrap();
    let (s, up) = h.send(req).await;
    assert_eq!(s, StatusCode::OK, "{up}");
    assert_eq!(up["source_ref"]["size"], csv.len() as i64);
}
