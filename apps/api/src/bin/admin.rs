//! Admin CLI for trusted shells: migrations, user creation, secret rotation,
//! schedule ops, org bootstrap.

use std::env;

use anyhow::{bail, Context, Result};
use sqlx::postgres::PgPoolOptions;

use migration_api::config::Config;
use migration_api::security::{license, passwords, MasterKey};
use migration_api::telemetry;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    // Offline verification for CI: no env file, and nothing but the report on
    // stdout (tracing logs to stdout), so `--json` output stays valid JSON.
    if args.first().map(String::as_str) == Some("release-verify") {
        return release_verify(&args[1..]);
    }

    dotenvy::dotenv().ok();
    telemetry::init_tracing("migration-admin", None).ok();

    if args.is_empty() {
        print_help();
        return Ok(());
    }

    // License commands run offline on the vendor's machine — they must not
    // demand the deployment env (MASTER_KEY, DATABASE_URL, ...).
    match args[0].as_str() {
        "license-keygen" => return license_keygen(&args[1..]),
        "license-sign" => return license_sign(&args[1..]),
        "license-verify" => return license_verify(&args[1..]),
        "help" | "-h" | "--help" => {
            print_help();
            return Ok(());
        }
        _ => {}
    }

    let cfg = Config::from_env()?;
    match args[0].as_str() {
        "migrate" => migrate(&cfg).await,
        "create-org" => create_org(&cfg, &args[1..]).await,
        "create-user" => create_user(&cfg, &args[1..]).await,
        "create-service-account" => create_service_account(&cfg, &args[1..]).await,
        "upsert-secret" => upsert_secret(&cfg, &args[1..]).await,
        "rotate-secrets" => rotate_secrets(&cfg, &args[1..]).await,
        "merge-cursors" => merge_cursors(&cfg, &args[1..]).await,
        "release-export" => release_export(&cfg, &args[1..]).await,
        "release-import" => release_import(&cfg, &args[1..]).await,
        "audit-verify" => audit_verify(&cfg, &args[1..]).await,
        "audit-prune" => audit_prune(&cfg, &args[1..]).await,
        other => bail!("unknown subcommand {other}; run `admin help` for usage"),
    }
}

fn print_help() {
    eprintln!(
        r#"migration-admin CLI

    admin migrate
    admin create-org     --name <name> [--slug <slug>]
    admin create-user    --org <id> --email <email> --role <role> --password <pw>
                         (creates or updates the account; recorded in Activity)
    admin create-service-account --org <id> --name <name> --role <role> [--description <text>]
                         [--scopes a,b | *] [--key-name <name>] [--expires-days <n>] [--no-key]
                         (machine identity for agents and the MCP server; prints the API key
                          once; recorded in Activity. Default scopes: * ; default key name: default)
    admin audit-verify   --org <id>    (re-check the tamper-evident activity chain)
    admin audit-prune    --org <id> [--days <n>]
                         (retention job: remove activity older than --days, default
                          AUDIT_RETENTION_DAYS or 2555 = 7 years; recorded in Activity)
    admin upsert-secret  --org <id> --name <n>       --value <raw_string>
    admin rotate-secrets [--dry-run] [--batch-size <n>]
                         (master-key rotation: re-wrap every stored credential and data key
                          that opens only with MASTER_KEY_PREV under MASTER_KEY, in batches;
                          idempotent, re-run to resume; recorded in Activity per organization.
                          Fails if any value opens with neither key)
    admin merge-cursors  [--connector <id>]          (fold per-schedule discovery
                         cursors into the connector-wide cursor; run before rolling
                         the orchestrator back to a build without ADR 0005)
    admin license-keygen --out-dir <dir>
    admin license-sign   --key <private.pem> --licensee <name> --expires <YYYY-MM-DD>
                         [--features a,b] [--max-seats <n>] [--kind trial|commercial]
                         [--fingerprint <hex>] [--require-heartbeat] --out <license.json>
                         (--require-heartbeat needs --fingerprint; the install must then
                          reach the license server every 24h, with 72h offline grace)
    admin license-verify --file <license.json> [--public-key <public.pem>]
    admin release-export --org <id> --actor <email> [--template <key>]... [--plan <key>]...
                         [--all] [--fixtures <fixtures.json>] [--label <text>] [--commit <sha>]
                         --out <bundle.json>   (or --out-dir <dir>: writes sha256-<hex>.json)
    admin release-import --org <id> --actor <admin email> --file <bundle.json> [--commit <sha>]
                         (verifies and records the release; approval and activation happen
                          in the API/UI so they stay server-enforced and audited)
    admin release-verify --file <bundle.json> [--json] [--digest-addressed]
                         (offline: format, schema, checksums, digest, fixtures, compatibility;
                          --digest-addressed also requires the file name sha256-<hex>.json)
"#
    );
}

fn license_keygen(args: &[String]) -> Result<()> {
    let mut out_dir = ".".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-dir" => {
                out_dir = args[i + 1].clone();
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
    let mut rng = rand::thread_rng();
    let priv_key = rsa::RsaPrivateKey::new(&mut rng, 2048)?;
    let pub_key = rsa::RsaPublicKey::from(&priv_key);
    std::fs::create_dir_all(&out_dir)?;
    let priv_path = format!("{out_dir}/license_signing_key.pem");
    let pub_path = format!("{out_dir}/license_public_key.pem");
    std::fs::write(
        &priv_path,
        priv_key
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)?
            .as_bytes(),
    )?;
    std::fs::write(
        &pub_path,
        pub_key.to_public_key_pem(rsa::pkcs8::LineEnding::LF)?,
    )?;
    println!(
        "wrote {priv_path} (keep OFFLINE) and {pub_path} (embed in builds via infra/license/)"
    );
    Ok(())
}

fn license_sign(args: &[String]) -> Result<()> {
    let mut key_path = None;
    let mut licensee = None;
    let mut expires = None;
    let mut features: Vec<String> = Vec::new();
    let mut max_seats = None;
    let mut kind = license::LicenseKind::Commercial;
    let mut fingerprint: Option<String> = None;
    let mut require_heartbeat = false;
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--require-heartbeat" => {
                require_heartbeat = true;
                i += 1
            }
            "--key" => {
                key_path = Some(args[i + 1].clone());
                i += 2
            }
            "--licensee" => {
                licensee = Some(args[i + 1].clone());
                i += 2
            }
            "--expires" => {
                expires = Some(args[i + 1].clone());
                i += 2
            }
            "--features" => {
                features = args[i + 1]
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .collect();
                i += 2
            }
            "--max-seats" => {
                max_seats = Some(args[i + 1].parse::<u32>()?);
                i += 2
            }
            "--kind" => {
                kind = match args[i + 1].as_str() {
                    "trial" => license::LicenseKind::Trial,
                    "commercial" => license::LicenseKind::Commercial,
                    other => bail!("--kind must be trial or commercial, got {other}"),
                };
                i += 2;
            }
            "--fingerprint" => {
                fingerprint = Some(args[i + 1].clone());
                i += 2
            }
            "--out" => {
                out = Some(args[i + 1].clone());
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let key_path = key_path.context("--key required")?;
    let licensee = licensee.context("--licensee required")?;
    let expires = expires.context("--expires required (YYYY-MM-DD or RFC3339)")?;
    let out = out.context("--out required")?;

    let expires_at = chrono::DateTime::parse_from_rfc3339(&expires)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDate::parse_from_str(&expires, "%Y-%m-%d")
                .map(|d| d.and_hms_opt(23, 59, 59).unwrap().and_utc())
        })
        .context("--expires must be YYYY-MM-DD or RFC3339")?;
    if expires_at <= chrono::Utc::now() {
        bail!("--expires is already in the past");
    }
    if let Some(fp) = fingerprint.as_deref() {
        if fp.len() < 16 || !fp.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("--fingerprint must be the full hex install ID (see Settings → License)");
        }
    }
    if require_heartbeat && fingerprint.is_none() {
        bail!("--require-heartbeat requires --fingerprint so the server can bind the heartbeat");
    }

    let doc = license::LicenseDoc {
        licensee,
        expires_at,
        features,
        max_seats,
        issued_at: Some(chrono::Utc::now()),
        kind,
        fingerprint: fingerprint.map(|f| f.to_ascii_lowercase()),
        requires_heartbeat: require_heartbeat,
    };
    let pem = std::fs::read_to_string(&key_path).with_context(|| format!("reading {key_path}"))?;
    let signed = license::sign_license(&doc, &pem)?;
    std::fs::write(&out, &signed)?;
    println!(
        "license for {:?} kind={:?} (expires {}, heartbeat={}) written to {out}",
        doc.licensee, doc.kind, doc.expires_at, doc.requires_heartbeat
    );
    Ok(())
}

fn license_verify(args: &[String]) -> Result<()> {
    use rsa::pkcs8::DecodePublicKey;
    let mut file = None;
    let mut public_key = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file" => {
                file = Some(args[i + 1].clone());
                i += 2
            }
            "--public-key" => {
                public_key = Some(args[i + 1].clone());
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let file = file.context("--file required")?;
    let raw = std::fs::read_to_string(&file)?;
    let key = match public_key {
        Some(p) => rsa::RsaPublicKey::from_public_key_pem(&std::fs::read_to_string(&p)?)?,
        None => rsa::RsaPublicKey::from_public_key_pem(include_str!(
            "../../../../infra/license/license_public_key.pem"
        ))?,
    };
    let doc = license::verify_license(&raw, &key)?;
    println!(
        "VALID: licensee={:?} kind={:?} expires={} features={:?} max_seats={:?} fingerprint={:?} requires_heartbeat={}",
        doc.licensee,
        doc.kind,
        doc.expires_at,
        doc.features,
        doc.max_seats,
        doc.fingerprint,
        doc.requires_heartbeat
    );
    Ok(())
}

async fn migrate(cfg: &Config) -> Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
    println!("migrations applied");
    Ok(())
}

async fn create_org(cfg: &Config, args: &[String]) -> Result<()> {
    let mut name = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => {
                name = Some(args[i + 1].clone());
                i += 2
            }
            // accepted for backward-compat with older docs/scripts; ignored
            // because the schema only has organizations(name).
            "--slug" => i += 2,
            other => bail!("unknown flag {other}"),
        }
    }
    let name = name.context("--name required")?;

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let row: (i64,) = sqlx::query_as(
        "INSERT INTO organizations (name) VALUES ($1)
         ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name
         RETURNING id",
    )
    .bind(&name)
    .fetch_one(&pool)
    .await?;
    println!("org id={} name={}", row.0, name);
    Ok(())
}

async fn create_user(cfg: &Config, args: &[String]) -> Result<()> {
    let mut org = None;
    let mut email = None;
    let mut role = "viewer".to_string();
    let mut password = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--org" => {
                org = Some(args[i + 1].parse::<i64>()?);
                i += 2
            }
            "--email" => {
                email = Some(args[i + 1].clone());
                i += 2
            }
            "--role" => {
                role = args[i + 1].clone();
                i += 2
            }
            "--password" => {
                password = Some(args[i + 1].clone());
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let org = org.context("--org required")?;
    let email = email.context("--email required")?;
    let password = password.context("--password required")?;

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let hash = passwords::hash_password(&password).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Audited as `user create` / `user update` by the CLI (DEF-015).
    let user = migration_api::user_admin::upsert_user(
        &pool,
        org,
        &email,
        &role,
        &hash,
        &migration_api::user_admin::cli_operator(),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "user id={} email={} role={} ({})",
        user.id,
        email,
        role,
        if user.created { "created" } else { "updated" }
    );
    Ok(())
}

async fn create_service_account(cfg: &Config, args: &[String]) -> Result<()> {
    let mut org = None;
    let mut name = None;
    let mut role = "viewer".to_string();
    let mut description = None;
    let mut scopes: Vec<String> = vec!["*".to_string()];
    let mut key_name = "default".to_string();
    let mut expires_days = None;
    let mut no_key = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--org" => {
                org = Some(
                    args.get(i + 1)
                        .context("--org needs a value")?
                        .parse::<i64>()?,
                );
                i += 2
            }
            "--name" => {
                name = Some(args.get(i + 1).context("--name needs a value")?.clone());
                i += 2
            }
            "--role" => {
                role = args.get(i + 1).context("--role needs a value")?.clone();
                i += 2
            }
            "--description" => {
                description = Some(
                    args.get(i + 1)
                        .context("--description needs a value")?
                        .clone(),
                );
                i += 2
            }
            "--scopes" => {
                scopes = args
                    .get(i + 1)
                    .context("--scopes needs a value")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                i += 2
            }
            "--key-name" => {
                key_name = args.get(i + 1).context("--key-name needs a value")?.clone();
                i += 2
            }
            "--expires-days" => {
                expires_days = Some(
                    args.get(i + 1)
                        .context("--expires-days needs a value")?
                        .parse::<i64>()?,
                );
                i += 2
            }
            "--no-key" => {
                no_key = true;
                i += 1
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let org = org.context("--org required")?;
    let name = name.context("--name required")?;

    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let actor =
        migration_api::service_accounts::Actor::Cli(migration_api::user_admin::cli_operator());
    let account = migration_api::service_accounts::create_account(
        &pool,
        org,
        &name,
        &role,
        description.as_deref(),
        &actor,
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "service account id={} name={} role={} org={}",
        account.id, account.name, account.role, account.org_id
    );
    if no_key {
        return Ok(());
    }
    let issued = migration_api::service_accounts::issue_key(
        &pool,
        org,
        account.id,
        &key_name,
        &scopes,
        expires_days,
        &actor,
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "api key id={} name={} prefix={} scopes={} expires={}",
        issued.meta.id,
        issued.meta.name,
        issued.meta.key_prefix,
        issued.meta.scopes.join(","),
        issued
            .meta
            .expires_at
            .map(|e| e.to_rfc3339())
            .unwrap_or_else(|| "never".into())
    );
    println!("API key (shown once, store it now):");
    println!("{}", issued.key);
    Ok(())
}

fn org_flag(args: &[String]) -> Result<i64> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--org" {
            return Ok(args.get(i + 1).context("--org needs a value")?.parse()?);
        }
        i += 1;
    }
    bail!("--org required")
}

/// Re-checks one organization's tamper-evident activity chain.
async fn audit_verify(cfg: &Config, args: &[String]) -> Result<()> {
    let org = org_flag(args)?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let report = migration_api::security::audit::verify_chain(&pool, org)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if !report.ok {
        bail!("activity chain verification failed");
    }
    Ok(())
}

/// The retention job: removes one organization's activity entries older than
/// AUDIT_RETENTION_DAYS (or --days), and records that it did.
async fn audit_prune(cfg: &Config, args: &[String]) -> Result<()> {
    let org = org_flag(args)?;
    let mut days = migration_api::security::audit::retention_days();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--org" => i += 2,
            "--days" => {
                days = args.get(i + 1).context("--days needs a value")?.parse()?;
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    if days < 1 {
        bail!("--days must be at least 1");
    }
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let report = migration_api::security::audit::prune(
        &pool,
        org,
        days,
        &migration_api::user_admin::cli_operator(),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn upsert_secret(cfg: &Config, args: &[String]) -> Result<()> {
    let mut org = None;
    let mut name = None;
    let mut value = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--org" => {
                org = Some(args[i + 1].parse::<i64>()?);
                i += 2
            }
            "--name" => {
                name = Some(args[i + 1].clone());
                i += 2
            }
            "--value" => {
                value = Some(args[i + 1].clone());
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let org = org.context("--org required")?;
    let name = name.context("--name required")?;
    let value = value.context("--value required")?;

    let key = MasterKey::from_config(cfg)?;
    let (ct, nonce) = key.encrypt(value.as_bytes())?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let row: (i64,) = sqlx::query_as(
        "INSERT INTO secrets (org_id, name, ciphertext, nonce) VALUES ($1, $2, $3, $4)
         ON CONFLICT (org_id, name) DO UPDATE SET ciphertext = EXCLUDED.ciphertext, nonce = EXCLUDED.nonce, updated_at = now()
         RETURNING id",
    )
    .bind(org)
    .bind(&name)
    .bind(&ct)
    .bind(&nonce)
    .fetch_one(&pool)
    .await?;
    println!("secret id={} name={}", row.0, name);
    Ok(())
}

/// Master-key rotation (docs/operations.md, "Rotating the master key"):
/// re-wraps everything that opens only with `MASTER_KEY_PREV` under
/// `MASTER_KEY`. See `migration_api::security::key_rotation`.
async fn rotate_secrets(cfg: &Config, args: &[String]) -> Result<()> {
    use migration_api::security::key_rotation::{self, RotationOptions};
    let flags = flag_values(args, &["--batch-size"], &[], &["--dry-run"])?;
    let batch_size = match one(&flags, "--batch-size") {
        Some(n) => n
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=10_000).contains(n))
            .context("--batch-size must be a number from 1 to 10000")?,
        None => key_rotation::DEFAULT_BATCH_SIZE,
    };
    let dry_run = flags.contains_key("--dry-run");
    let key = MasterKey::from_config(cfg)?;
    if !key.has_previous() {
        eprintln!(
            "MASTER_KEY_PREV is not set: nothing can be re-wrapped; checking that every \
             stored value opens with MASTER_KEY"
        );
    }
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let report = key_rotation::rewrap_all(
        &pool,
        &key,
        &RotationOptions {
            dry_run,
            batch_size,
            operator: migration_api::user_admin::cli_operator(),
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    let verb = if dry_run { "to re-wrap" } else { "re-wrapped" };
    eprintln!(
        "{} value(s) {verb}; {} unreadable",
        report.rewrapped(),
        report.unreadable()
    );
    if report.unreadable() > 0 {
        bail!(
            "{} stored value(s) open with neither MASTER_KEY nor MASTER_KEY_PREV; \
             they were left as they are (see `unreadable` above)",
            report.unreadable()
        );
    }
    if report.complete() {
        eprintln!("every stored value opens with MASTER_KEY; MASTER_KEY_PREV can be removed");
    }
    Ok(())
}

/// Rollback aid for ADR 0005. Builds before per-schedule cursors read only
/// the connector-wide `cursor.seen`, so objects processed after the upgrade
/// would be rediscovered and executed again by an older orchestrator. Folding
/// every `cursor.bySchedule.<id>.seen` into `cursor.seen` first makes the
/// older build skip them. The per-schedule maps are left in place.
async fn merge_cursors(cfg: &Config, args: &[String]) -> Result<()> {
    let mut connector: Option<i64> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--connector" => {
                connector = Some(args[i + 1].parse::<i64>()?);
                i += 2
            }
            other => bail!("unknown flag {other}"),
        }
    }
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let rows: Vec<(i64, serde_json::Value)> =
        match connector {
            Some(id) => {
                sqlx::query_as("SELECT id, config_json FROM connectors WHERE id = $1")
                    .bind(id)
                    .fetch_all(&pool)
                    .await?
            }
            None => sqlx::query_as(
                "SELECT id, config_json FROM connectors WHERE config_json->'cursor' ? 'bySchedule'",
            )
            .fetch_all(&pool)
            .await?,
        };
    let mut merged_connectors = 0;
    for (id, mut cfg_json) in rows {
        let Some(cursor) = cfg_json.get_mut("cursor").and_then(|c| c.as_object_mut()) else {
            continue;
        };
        let Some(by_schedule) = cursor
            .get("bySchedule")
            .and_then(|b| b.as_object())
            .cloned()
        else {
            continue;
        };
        let mut seen = cursor
            .get("seen")
            .and_then(|s| s.as_object())
            .cloned()
            .unwrap_or_default();
        let mut added = 0usize;
        for (_schedule, own) in by_schedule {
            if let Some(map) = own.get("seen").and_then(|s| s.as_object()) {
                for (key, etag) in map {
                    if seen.insert(key.clone(), etag.clone()).is_none() {
                        added += 1;
                    }
                }
            }
        }
        cursor.insert("seen".into(), serde_json::Value::Object(seen));
        cursor.insert(
            "mergedAt".into(),
            serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
        );
        sqlx::query("UPDATE connectors SET config_json = $1, updated_at = now() WHERE id = $2")
            .bind(&cfg_json)
            .bind(id)
            .execute(&pool)
            .await?;
        merged_connectors += 1;
        println!("connector {id}: {added} per-schedule entries folded into cursor.seen");
    }
    println!("{merged_connectors} connector(s) updated");
    Ok(())
}

fn flag_values(
    args: &[String],
    allowed_single: &[&str],
    allowed_multi: &[&str],
    switches: &[&str],
) -> Result<std::collections::HashMap<String, Vec<String>>> {
    let mut out: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if switches.contains(&a) {
            out.entry(a.to_string()).or_default().push(String::new());
            i += 1;
        } else if allowed_single.contains(&a) || allowed_multi.contains(&a) {
            let v = args
                .get(i + 1)
                .with_context(|| format!("{a} needs a value"))?;
            let e = out.entry(a.to_string()).or_default();
            if allowed_single.contains(&a) && !e.is_empty() {
                bail!("{a} given twice");
            }
            e.push(v.clone());
            i += 2;
        } else {
            bail!("unknown flag {a}");
        }
    }
    Ok(out)
}

fn one(flags: &std::collections::HashMap<String, Vec<String>>, name: &str) -> Option<String> {
    flags.get(name).and_then(|v| v.first()).cloned()
}

/// Offline bundle verification for CI: needs no database or deployment env.
fn release_verify(args: &[String]) -> Result<()> {
    use migration_api::releases::bundle;
    let flags = flag_values(args, &["--file"], &[], &["--json", "--digest-addressed"])?;
    let file = one(&flags, "--file").context("--file required")?;
    let raw = std::fs::read(&file).with_context(|| format!("reading {file}"))?;
    let value: serde_json::Value =
        serde_json::from_slice(&raw).with_context(|| format!("{file} is not JSON"))?;
    let mut report = bundle::verify_bundle(&value);
    if flags.contains_key("--digest-addressed") {
        let base = std::path::Path::new(&file)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let want = report
            .computed_digest
            .as_deref()
            .map(|d| format!("{}.json", d.replace(':', "-")))
            .unwrap_or_default();
        if base != want {
            report.problems.push(format!(
                "file name {base:?} is not digest-addressed; expected {want:?}"
            ));
            report.ok = false;
        }
    }
    if flags.contains_key("--json") {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{} digest={} templates={:?} plans={:?} fixtures={} transforms={}",
            if report.ok { "VALID" } else { "INVALID" },
            report.computed_digest.as_deref().unwrap_or("-"),
            report.summary.templates,
            report.summary.plans,
            report.summary.fixtures,
            report.summary.transforms,
        );
        for w in &report.warnings {
            println!("warning: {w}");
        }
        for p in &report.problems {
            println!("problem: {p}");
        }
    }
    if !report.ok {
        bail!("bundle {file} failed verification");
    }
    Ok(())
}

async fn release_actor(
    pool: &sqlx::PgPool,
    org: i64,
    email: &str,
    roles: &[&str],
) -> Result<migration_api::releases::store::Actor> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, role::text FROM users WHERE org_id = $1 AND email = $2 AND NOT disabled",
    )
    .bind(org)
    .bind(email)
    .fetch_optional(pool)
    .await?;
    let (id, role) = row.with_context(|| format!("no active user {email} in org {org}"))?;
    if !roles.contains(&role.as_str()) {
        bail!("{email} is {role}; this needs one of {roles:?}");
    }
    Ok(migration_api::releases::store::Actor {
        id,
        email: Some(email.to_string()),
    })
}

async fn release_export(cfg: &Config, args: &[String]) -> Result<()> {
    use migration_api::releases::store;
    let flags = flag_values(
        args,
        &[
            "--org",
            "--actor",
            "--fixtures",
            "--label",
            "--commit",
            "--out",
            "--out-dir",
        ],
        &["--template", "--plan"],
        &["--all"],
    )?;
    let org: i64 = one(&flags, "--org").context("--org required")?.parse()?;
    let email = one(&flags, "--actor").context("--actor required")?;
    let fixtures = match one(&flags, "--fixtures") {
        Some(f) => serde_json::from_str(&std::fs::read_to_string(&f)?)
            .with_context(|| format!("{f}: expected a JSON array of fixtures"))?,
        None => Vec::new(),
    };
    let req = store::ExportRequest {
        templates: flags.get("--template").cloned().unwrap_or_default(),
        plans: flags.get("--plan").cloned().unwrap_or_default(),
        all: flags.contains_key("--all"),
        fixtures,
        label: one(&flags, "--label"),
        commit: one(&flags, "--commit"),
    };
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let actor = release_actor(&pool, org, &email, &["admin", "editor"]).await?;
    let key = MasterKey::from_config(cfg)?;
    let bundle = store::export_bundle(&pool, &key, cfg, org, &actor, &req)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let digest = bundle["digest"].as_str().unwrap_or_default().to_string();
    let out = match (one(&flags, "--out"), one(&flags, "--out-dir")) {
        (Some(path), None) => path,
        (None, Some(dir)) => {
            std::fs::create_dir_all(&dir)?;
            format!("{dir}/{}.json", digest.replace(':', "-"))
        }
        _ => bail!("give exactly one of --out or --out-dir"),
    };
    std::fs::write(&out, serde_json::to_string_pretty(&bundle)? + "\n")?;
    println!("release {digest} written to {out}");
    Ok(())
}

async fn release_import(cfg: &Config, args: &[String]) -> Result<()> {
    use migration_api::releases::store;
    let flags = flag_values(args, &["--org", "--actor", "--file", "--commit"], &[], &[])?;
    let org: i64 = one(&flags, "--org").context("--org required")?.parse()?;
    let email = one(&flags, "--actor").context("--actor required")?;
    let file = one(&flags, "--file").context("--file required")?;
    let bundle: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file)?)
        .with_context(|| format!("{file} is not JSON"))?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&cfg.database_url)
        .await?;
    let actor = release_actor(&pool, org, &email, &["admin"]).await?;
    let outcome = store::import_bundle(
        &pool,
        cfg,
        org,
        &actor,
        &bundle,
        one(&flags, "--commit").as_deref(),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "release id={} digest={} status={}{}",
        outcome.release.id,
        outcome.release.digest,
        outcome.release.status,
        if outcome.already_imported {
            " (already imported; nothing changed)"
        } else {
            ""
        }
    );
    Ok(())
}
