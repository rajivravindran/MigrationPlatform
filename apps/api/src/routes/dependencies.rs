//! Cross-package dependencies (P4, ADR 0008): the coordinator's campaign
//! graph, the history drilldown for one dependency, and the two actions a
//! coordinator takes on evidence — reopening (retiring) a completion and
//! acknowledging a dependent that was affected by withdrawn evidence.
//!
//! The completion index and the claims are written by the database
//! (migration 0031 triggers) and the orchestrator (claims at dispatch); this
//! module reads them and records the coordinator's decisions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};

use crate::dependency_graph::{find_cycle, DepRef, WorkNode};
use crate::error::{ApiError, ApiResult};
use crate::middleware::auth::{require_person, require_role, AuthUser};
use crate::security::audit::record_audit;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/dependencies", get(campaign_graph))
        .route("/dependencies/node", get(node_detail))
        .route(
            "/dependencies/completions/:id/reopen",
            post(reopen_completion),
        )
        .route(
            "/dependencies/claims/:id/acknowledge",
            post(acknowledge_claim),
        )
}

/// Roles that may act on dependency evidence (the coordinator workspace).
const ACTORS: &[&str] = &["admin", "editor", "operator"];

/// The scope a dependency is resolved in.
#[derive(Debug, Clone)]
pub struct Scope {
    pub org: i64,
    pub campaign_id: i64,
    pub campaign_name: String,
    pub environment: Option<String>,
}

pub async fn installation_environment(db: &PgPool) -> ApiResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT environment FROM installation LIMIT 1")
            .fetch_optional(db)
            .await?,
    )
}

async fn scope_of(db: &PgPool, org: i64, campaign_id: Option<i64>) -> ApiResult<Scope> {
    let campaign = crate::routes::campaigns::admit_campaign(db, org, campaign_id).await?;
    Ok(Scope {
        org,
        campaign_id: campaign.id,
        campaign_name: campaign.name,
        environment: installation_environment(db).await?,
    })
}

/// dependency_resolve's answer for one requirement.
#[derive(Debug, Clone, Serialize, FromRow)]
pub struct Resolution {
    pub outcome: String,
    pub completion_id: Option<i64>,
    pub evidence_revision: Option<i64>,
    pub job_id: Option<i64>,
    pub provider_key: Option<String>,
    pub reason: String,
}

pub async fn resolve(
    db: &PgPool,
    scope: &Scope,
    r: &DepRef,
    policy: &str,
    provider: Option<&str>,
) -> ApiResult<Resolution> {
    Ok(sqlx::query_as(
        "SELECT outcome, completion_id, evidence_revision, job_id, provider_key, reason
         FROM dependency_resolve($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .bind(policy)
    .bind(provider)
    .fetch_one(db)
    .await?)
}

/* ------------------------------------------------------------ work units */

/// A plan step or package file as it takes part in the campaign graph.
#[derive(Debug, Clone)]
struct Unit {
    id: String,
    /// Requirements bound to a sibling (in-plan or in-package): (ref, sibling id).
    internal: Vec<(DepRef, String)>,
    external: Vec<DepRef>,
    provides: Vec<DepRef>,
    /// Running or waiting to run.
    active: bool,
    is_new: bool,
}

impl Unit {
    fn node(&self) -> WorkNode {
        let mut provides = self.provides.clone();
        provides.extend(self.provides.iter().map(|p| DepRef::scoped(&self.id, p)));
        let mut requires: Vec<DepRef> = self
            .internal
            .iter()
            .map(|(r, sibling)| DepRef::scoped(sibling, r))
            .collect();
        requires.extend(self.external.iter().cloned());
        WorkNode {
            id: self.id.clone(),
            requires,
            provides,
            is_new: self.is_new,
        }
    }

    /// Every requirement as a plain dependency (for the graph's edges).
    fn all_requires(&self) -> impl Iterator<Item = &DepRef> {
        self.internal
            .iter()
            .map(|(r, _)| r)
            .chain(self.external.iter())
    }
}

#[derive(FromRow)]
struct StageUnitRow {
    batch_id: i64,
    batch_key: Option<String>,
    active: bool,
    stage_key: String,
    #[sqlx(json)]
    requires: Vec<DepRef>,
    #[sqlx(json)]
    provides: Vec<DepRef>,
}

fn package_id(batch_key: Option<&str>, batch_id: i64, stage: &str) -> String {
    let key = batch_key
        .filter(|k| !k.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("batch-{batch_id}"));
    format!("package {key}/{stage}")
}

/// Package files in scope. `active_only` keeps files still pending or running.
async fn package_units(db: &PgPool, scope: &Scope, active_only: bool) -> ApiResult<Vec<Unit>> {
    let rows: Vec<StageUnitRow> = sqlx::query_as(
        "SELECT b.id AS batch_id, b.batch_key,
           (b.status IN ('pending', 'running') AND s.status IN ('pending', 'running')) AS active,
           s.stage_key, s.requires, s.provides
         FROM batch_stages s JOIN batches b ON b.id = s.batch_id
         WHERE b.org_id = $1 AND b.campaign_id = $2 AND b.environment IS NOT DISTINCT FROM $3
           AND (NOT $4 OR (b.status IN ('pending', 'running') AND s.status IN ('pending', 'running')))
         ORDER BY b.id, s.stage_index",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(active_only)
    .fetch_all(db)
    .await?;
    let mut by_batch: BTreeMap<i64, Vec<StageUnitRow>> = BTreeMap::new();
    for r in rows {
        by_batch.entry(r.batch_id).or_default().push(r);
    }
    let mut units = Vec::new();
    for (batch_id, files) in by_batch {
        let mut provider_of: HashMap<DepRef, String> = HashMap::new();
        for f in &files {
            for p in &f.provides {
                provider_of.insert(
                    p.clone(),
                    package_id(f.batch_key.as_deref(), batch_id, &f.stage_key),
                );
            }
        }
        for f in files {
            let id = package_id(f.batch_key.as_deref(), batch_id, &f.stage_key);
            let mut u = Unit {
                id: id.clone(),
                internal: vec![],
                external: vec![],
                provides: f.provides.clone(),
                active: f.active,
                is_new: false,
            };
            for r in f.requires {
                match provider_of.get(&r) {
                    Some(sibling) if *sibling != id => u.internal.push((r, sibling.clone())),
                    _ => u.external.push(r),
                }
            }
            units.push(u);
        }
    }
    Ok(units)
}

/// One plan step as the cycle check and the graph see it.
#[derive(Debug, Clone)]
pub struct PlanStepUnit {
    pub step_key: String,
    pub dependency_version: String,
    pub depends_on: Vec<String>,
    pub requires: Vec<DepRef>,
}

fn plan_units_of(
    plan_key: &str,
    steps: &[PlanStepUnit],
    is_new: bool,
    active: &HashSet<String>,
) -> Vec<Unit> {
    let version_of: HashMap<&str, &str> = steps
        .iter()
        .map(|s| (s.step_key.as_str(), s.dependency_version.as_str()))
        .collect();
    steps
        .iter()
        .map(|s| {
            let id = format!("plan {plan_key}/{}", s.step_key);
            Unit {
                active: active.contains(&id),
                id,
                internal: s
                    .depends_on
                    .iter()
                    .map(|d| {
                        (
                            DepRef::new(
                                d.clone(),
                                version_of.get(d.as_str()).copied().unwrap_or("1"),
                            ),
                            format!("plan {plan_key}/{d}"),
                        )
                    })
                    .collect(),
                external: s.requires.clone(),
                provides: vec![DepRef::new(
                    s.step_key.clone(),
                    s.dependency_version.clone(),
                )],
                is_new,
            }
        })
        .collect()
}

#[derive(FromRow)]
struct PlanStepRow {
    plan_key: String,
    step_key: String,
    dependency_version: String,
    depends_on: Vec<String>,
    #[sqlx(json)]
    requires: Vec<DepRef>,
}

/// Steps of the latest published version of every plan in scope, except
/// `exclude_plan_key`.
async fn plan_units(
    db: &PgPool,
    scope: &Scope,
    exclude_plan_key: Option<&str>,
) -> ApiResult<Vec<Unit>> {
    let rows: Vec<PlanStepRow> = sqlx::query_as(
        "WITH latest AS (
           SELECT DISTINCT ON (plan_key) id, plan_key FROM plans
           WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3 AND status = 'published'
             AND ($4::text IS NULL OR plan_key <> $4)
           ORDER BY plan_key, version DESC
         )
         SELECT l.plan_key, s.step_key, s.dependency_version, s.depends_on, s.requires
         FROM latest l JOIN plan_steps s ON s.plan_id = l.id
         ORDER BY l.plan_key, s.ordinal, s.id",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(exclude_plan_key)
    .fetch_all(db)
    .await?;
    let active: HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT 'plan ' || p.plan_key || '/' || r.step_key
         FROM plan_runs r JOIN plans p ON p.id = r.plan_id
         WHERE r.org_id = $1 AND r.campaign_id = $2 AND r.environment IS NOT DISTINCT FROM $3
           AND r.status IN ('waiting', 'running') AND r.step_key IS NOT NULL",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let mut by_plan: BTreeMap<String, Vec<PlanStepUnit>> = BTreeMap::new();
    for r in rows {
        by_plan.entry(r.plan_key).or_default().push(PlanStepUnit {
            step_key: r.step_key,
            dependency_version: r.dependency_version,
            depends_on: r.depends_on,
            requires: r.requires,
        });
    }
    Ok(by_plan
        .iter()
        .flat_map(|(k, steps)| plan_units_of(k, steps, false, &active))
        .collect())
}

/// Refuses publishing a plan version whose steps, together with the other
/// published plans and in-flight packages of its campaign, form a loop that
/// nothing could ever start. Requirements already met by a qualified
/// completion (under the plan's policy) are not waits.
pub async fn check_plan_publish(
    db: &PgPool,
    org: i64,
    campaign_id: i64,
    plan_key: &str,
    policy: &str,
    steps: &[PlanStepUnit],
) -> ApiResult<()> {
    if steps.iter().all(|s| s.requires.is_empty()) {
        // Without external requirements the plan cannot wait on anything
        // outside itself, and its own graph is checked by validate_steps.
        return Ok(());
    }
    let scope = Scope {
        org,
        campaign_id,
        campaign_name: String::new(),
        environment: installation_environment(db).await?,
    };
    let mut units = plan_units_of(plan_key, steps, true, &HashSet::new());
    units.extend(plan_units(db, &scope, Some(plan_key)).await?);
    units.extend(package_units(db, &scope, true).await?);
    let nodes: Vec<WorkNode> = units.iter().map(Unit::node).collect();
    let mut met: HashSet<DepRef> = HashSet::new();
    let wanted: BTreeSet<DepRef> = nodes
        .iter()
        .flat_map(|n| n.requires.iter().filter(|r| !r.is_scoped()).cloned())
        .collect();
    for r in wanted {
        if resolve(db, &scope, &r, policy, None).await?.outcome == "selected" {
            met.insert(r);
        }
    }
    if let Some(cycle) = find_cycle(&nodes, |r| met.contains(r)) {
        return Err(ApiError::BadRequest(cycle.message()));
    }
    Ok(())
}

/* ----------------------------------------------------------------- graph */

#[derive(Deserialize)]
pub struct GraphQuery {
    pub campaign_id: Option<i64>,
}

#[derive(Debug, Serialize)]
struct GraphNode {
    id: String,
    key: String,
    version: String,
    /// satisfied | in_progress | waiting | blocked | not_started
    status: &'static str,
    /// dependency_resolve outcome under the 'execution' policy.
    outcome: String,
    reason: String,
    selected_completion_id: Option<i64>,
    selected_job_id: Option<i64>,
    /// The selected completion also has a clean published reconciliation.
    reconciled: bool,
    providers: Vec<String>,
    completions: i64,
    required_by: Vec<String>,
    provided_by: Vec<String>,
    affected: i64,
    in_flight: bool,
}

#[derive(Debug, Serialize)]
struct GraphEdge {
    from: String,
    to: String,
    via: Vec<String>,
}

#[derive(FromRow)]
struct CompletionStat {
    dependency_key: String,
    dependency_version: String,
    providers: Vec<String>,
    completions: i64,
    affected: i64,
}

async fn campaign_graph(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<GraphQuery>,
) -> ApiResult<Json<Value>> {
    let scope = scope_of(&state.db, claims.org, q.campaign_id).await?;
    let mut units = package_units(&state.db, &scope, false).await?;
    units.extend(plan_units(&state.db, &scope, None).await?);

    let stats: Vec<CompletionStat> = sqlx::query_as(
        "SELECT d.dependency_key, d.dependency_version,
           array_agg(DISTINCT d.provider_key) AS providers,
           count(*) AS completions,
           (SELECT count(*) FROM dependency_claims c
              WHERE c.org_id = $1 AND c.campaign_id = $2 AND c.environment IS NOT DISTINCT FROM $3
                AND c.dependency_key = d.dependency_key AND c.dependency_version = d.dependency_version
                AND c.state = 'affected') AS affected
         FROM dependency_completions d
         WHERE d.org_id = $1 AND d.campaign_id = $2 AND d.environment IS NOT DISTINCT FROM $3
         GROUP BY d.dependency_key, d.dependency_version",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .fetch_all(&state.db)
    .await?;

    let mut refs: BTreeSet<DepRef> = BTreeSet::new();
    let mut required_by: HashMap<DepRef, BTreeSet<String>> = HashMap::new();
    let mut provided_by: HashMap<DepRef, BTreeSet<String>> = HashMap::new();
    let mut in_flight: HashSet<DepRef> = HashSet::new();
    let mut edges: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for u in &units {
        for r in u.all_requires() {
            refs.insert(r.clone());
            required_by
                .entry(r.clone())
                .or_default()
                .insert(u.id.clone());
            for p in &u.provides {
                edges
                    .entry((r.to_string(), p.to_string()))
                    .or_default()
                    .insert(u.id.clone());
            }
        }
        for p in &u.provides {
            refs.insert(p.clone());
            provided_by
                .entry(p.clone())
                .or_default()
                .insert(u.id.clone());
            if u.active {
                in_flight.insert(p.clone());
            }
        }
    }
    let mut stat_of: HashMap<DepRef, &CompletionStat> = HashMap::new();
    for s in &stats {
        let r = DepRef::new(s.dependency_key.clone(), s.dependency_version.clone());
        refs.insert(r.clone());
        stat_of.insert(r, s);
    }

    let mut nodes = Vec::with_capacity(refs.len());
    for r in refs {
        let res = resolve(&state.db, &scope, &r, "execution", None).await?;
        let reconciled = match res.completion_id {
            Some(id) => sqlx::query_scalar::<_, bool>(
                "SELECT reconciliation_status = 'clean' FROM dependency_completions WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&state.db)
            .await?,
            None => false,
        };
        let req: Vec<String> = required_by
            .get(&r)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        let prov: Vec<String> = provided_by
            .get(&r)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default();
        let flying = in_flight.contains(&r);
        let status = match res.outcome.as_str() {
            "selected" => "satisfied",
            "ambiguous" | "invalidated" => "blocked",
            _ if flying => "in_progress",
            _ if !req.is_empty() => "waiting",
            _ => "not_started",
        };
        let stat = stat_of.get(&r);
        nodes.push(GraphNode {
            id: r.to_string(),
            key: r.key.clone(),
            version: r.version.clone(),
            status,
            outcome: res.outcome,
            reason: res.reason,
            selected_completion_id: res.completion_id,
            selected_job_id: res.job_id,
            reconciled,
            providers: stat.map(|s| s.providers.clone()).unwrap_or_default(),
            completions: stat.map(|s| s.completions).unwrap_or(0),
            required_by: req,
            provided_by: prov,
            affected: stat.map(|s| s.affected).unwrap_or(0),
            in_flight: flying,
        });
    }
    let edges: Vec<GraphEdge> = edges
        .into_iter()
        .filter(|((from, to), _)| from != to)
        .map(|((from, to), via)| GraphEdge {
            from,
            to,
            via: via.into_iter().collect(),
        })
        .collect();
    Ok(Json(json!({
        "campaign": {"id": scope.campaign_id, "name": scope.campaign_name},
        "environment": scope.environment,
        "nodes": nodes,
        "edges": edges,
    })))
}

/* ----------------------------------------------------------- node detail */

#[derive(Deserialize)]
pub struct NodeQuery {
    pub campaign_id: Option<i64>,
    pub key: String,
    pub version: String,
}

#[derive(Debug, Serialize, FromRow)]
pub struct CompletionView {
    pub id: i64,
    pub dependency_key: String,
    pub dependency_version: String,
    pub provider_kind: String,
    pub provider_key: String,
    pub batch_id: Option<i64>,
    pub batch_key: Option<String>,
    pub batch_stage_id: Option<i64>,
    pub stage_key: Option<String>,
    pub plan_id: Option<i64>,
    pub plan_key: Option<String>,
    pub plan_name: Option<String>,
    pub plan_version: Option<i32>,
    pub plan_run_id: Option<i64>,
    pub job_id: Option<i64>,
    pub job_status: Option<String>,
    pub clean: bool,
    pub execution_status: String,
    pub reconciliation_status: String,
    pub reconciliation_run_id: Option<i64>,
    pub evidence_revision: i64,
    pub completed_at: DateTime<Utc>,
    pub invalidated_at: Option<DateTime<Utc>>,
    pub invalidation_reason: Option<String>,
    pub invalidated_by: Option<String>,
    pub qualifies: bool,
    pub disqualification: Option<String>,
    pub claims: i64,
    pub affected: i64,
}

const COMPLETION_SELECT: &str = "SELECT d.id, d.dependency_key, d.dependency_version, d.provider_kind, d.provider_key,
   d.batch_id, b.batch_key, d.batch_stage_id, s.stage_key, d.plan_id, p.plan_key, p.name AS plan_name, p.version AS plan_version,
   d.plan_run_id, d.job_id, j.status::text AS job_status, d.clean, d.execution_status, d.reconciliation_status,
   d.reconciliation_run_id, d.evidence_revision, d.completed_at, d.invalidated_at, d.invalidation_reason, d.invalidated_by,
   dependency_completion_qualifies(d, 'execution') AS qualifies,
   dependency_completion_disqualification(d, 'execution') AS disqualification,
   (SELECT count(*) FROM dependency_claims c WHERE c.completion_id = d.id) AS claims,
   (SELECT count(*) FROM dependency_claims c WHERE c.completion_id = d.id AND c.state = 'affected') AS affected
 FROM dependency_completions d
 LEFT JOIN batches b ON b.id = d.batch_id
 LEFT JOIN batch_stages s ON s.id = d.batch_stage_id
 LEFT JOIN plans p ON p.id = d.plan_id
 LEFT JOIN jobs j ON j.id = d.job_id";

/// One execution that provided (or tried to provide) the dependency.
#[derive(Debug, Serialize, FromRow)]
pub struct AttemptView {
    pub kind: String,
    pub batch_id: Option<i64>,
    pub batch_key: Option<String>,
    pub batch_stage_id: Option<i64>,
    pub stage_key: Option<String>,
    pub plan_id: Option<i64>,
    pub plan_key: Option<String>,
    pub plan_name: Option<String>,
    pub plan_version: Option<i32>,
    pub plan_run_id: Option<i64>,
    pub status: String,
    pub reason: Option<String>,
    pub job_id: Option<i64>,
    pub job_status: Option<String>,
    pub job_totals: Option<Value>,
    pub completion_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// One unit of work that requires the dependency, with the evidence it was
/// dispatched on when it has been.
#[derive(Debug, Serialize, FromRow)]
pub struct DependentView {
    pub kind: String,
    pub batch_id: Option<i64>,
    pub batch_key: Option<String>,
    pub batch_stage_id: Option<i64>,
    pub stage_key: Option<String>,
    pub plan_id: Option<i64>,
    pub plan_key: Option<String>,
    pub plan_name: Option<String>,
    pub plan_version: Option<i32>,
    pub plan_run_id: Option<i64>,
    pub status: Option<String>,
    pub reason: Option<String>,
    pub job_id: Option<i64>,
    pub claim_id: Option<i64>,
    pub claim_state: Option<String>,
    pub claim_source: Option<String>,
    pub completion_id: Option<i64>,
    pub provider_job_id: Option<i64>,
    pub evidence_revision: Option<i64>,
    pub completion_policy: Option<String>,
    pub affected_reason: Option<String>,
    pub claimed_at: Option<DateTime<Utc>>,
    pub acknowledged_by: Option<String>,
    pub acknowledgement: Option<String>,
}

async fn node_detail(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Query(q): Query<NodeQuery>,
) -> ApiResult<Json<Value>> {
    let scope = scope_of(&state.db, claims.org, q.campaign_id).await?;
    let r = DepRef::new(q.key.trim(), q.version.trim());
    if r.key.is_empty() || r.version.is_empty() {
        return Err(ApiError::BadRequest(
            "name the dependency key and version".into(),
        ));
    }
    let execution = resolve(&state.db, &scope, &r, "execution", None).await?;
    let reconciled = resolve(&state.db, &scope, &r, "reconciled", None).await?;

    let completions: Vec<CompletionView> = sqlx::query_as(&format!(
        "{COMPLETION_SELECT}
         WHERE d.org_id = $1 AND d.campaign_id = $2 AND d.environment IS NOT DISTINCT FROM $3
           AND d.dependency_key = $4 AND d.dependency_version = $5
         ORDER BY d.completed_at DESC, d.id DESC"
    ))
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .fetch_all(&state.db)
    .await?;

    let attempts: Vec<AttemptView> = sqlx::query_as(
        "SELECT * FROM (
           SELECT 'batch_stage'::text AS kind, s.batch_id, b.batch_key, s.id AS batch_stage_id, s.stage_key,
             b.plan_id, p.plan_key, p.name AS plan_name, p.version AS plan_version, NULL::bigint AS plan_run_id,
             s.status::text AS status, s.error_message AS reason, s.job_id, j.status::text AS job_status, j.totals_json AS job_totals,
             (SELECT d.id FROM dependency_completions d WHERE d.batch_stage_id = s.id
                AND d.dependency_key = $4 AND d.dependency_version = $5) AS completion_id,
             s.created_at,
             CASE WHEN s.status IN ('succeeded', 'failed', 'partial', 'quarantined') THEN s.updated_at END AS finished_at
           FROM batch_stages s JOIN batches b ON b.id = s.batch_id
           LEFT JOIN plans p ON p.id = b.plan_id
           LEFT JOIN jobs j ON j.id = s.job_id
           WHERE b.org_id = $1 AND b.campaign_id = $2 AND b.environment IS NOT DISTINCT FROM $3
             AND s.provides @> jsonb_build_array(jsonb_build_object('key', $4::text, 'version', $5::text))
           UNION ALL
           SELECT 'plan_run'::text, NULL::bigint, NULL::text, NULL::bigint, r.step_key,
             r.plan_id, p.plan_key, p.name, p.version, r.id,
             r.status, r.reason, r.job_id, j.status::text, j.totals_json,
             (SELECT d.id FROM dependency_completions d WHERE d.plan_run_id = r.id
                AND d.dependency_key = $4 AND d.dependency_version = $5),
             r.created_at, r.finished_at
           FROM plan_runs r JOIN plans p ON p.id = r.plan_id
           JOIN plan_steps ps ON ps.plan_id = r.plan_id AND ps.step_key = r.step_key
           LEFT JOIN jobs j ON j.id = r.job_id
           WHERE r.org_id = $1 AND r.campaign_id = $2 AND r.environment IS NOT DISTINCT FROM $3
             AND r.step_key = $4 AND ps.dependency_version = $5
         ) a ORDER BY a.created_at DESC, a.job_id DESC NULLS LAST LIMIT 200",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .fetch_all(&state.db)
    .await?;

    let dependents: Vec<DependentView> = sqlx::query_as(
        "SELECT * FROM (
           SELECT 'batch_stage'::text AS kind, s.batch_id, b.batch_key, s.id AS batch_stage_id, s.stage_key,
             b.plan_id, p.plan_key, p.name AS plan_name, p.version AS plan_version, NULL::bigint AS plan_run_id,
             s.status::text AS status, s.error_message AS reason, s.job_id,
             c.id AS claim_id, c.state AS claim_state, c.source AS claim_source, c.completion_id, c.provider_job_id,
             c.evidence_revision, c.completion_policy, c.affected_reason, c.claimed_at, c.acknowledged_by, c.acknowledgement
           FROM batch_stages s JOIN batches b ON b.id = s.batch_id
           LEFT JOIN plans p ON p.id = b.plan_id
           LEFT JOIN dependency_claims c ON c.batch_stage_id = s.id AND c.dependency_key = $4 AND c.dependency_version = $5
           WHERE b.org_id = $1 AND b.campaign_id = $2 AND b.environment IS NOT DISTINCT FROM $3
             AND s.requires @> jsonb_build_array(jsonb_build_object('key', $4::text, 'version', $5::text))
           UNION ALL
           SELECT 'plan_run', NULL, NULL, NULL, r.step_key, r.plan_id, p.plan_key, p.name, p.version, r.id,
             r.status, r.reason, r.job_id,
             c.id, c.state, c.source, c.completion_id, c.provider_job_id, c.evidence_revision, c.completion_policy,
             c.affected_reason, c.claimed_at, c.acknowledged_by, c.acknowledgement
           FROM plan_runs r JOIN plans p ON p.id = r.plan_id
           JOIN plan_steps ps ON ps.plan_id = r.plan_id AND ps.step_key = r.step_key
           LEFT JOIN dependency_claims c ON c.plan_run_id = r.id AND c.dependency_key = $4 AND c.dependency_version = $5
           WHERE r.org_id = $1 AND r.campaign_id = $2 AND r.environment IS NOT DISTINCT FROM $3
             AND (c.id IS NOT NULL OR (r.status = 'waiting' AND (
                   ps.requires @> jsonb_build_array(jsonb_build_object('key', $4::text, 'version', $5::text))
                   OR ($4 = ANY(ps.depends_on) AND EXISTS (SELECT 1 FROM plan_steps d
                         WHERE d.plan_id = ps.plan_id AND d.step_key = $4 AND d.dependency_version = $5)))))
         ) x ORDER BY x.claimed_at DESC NULLS LAST, x.batch_stage_id DESC NULLS LAST, x.plan_run_id DESC NULLS LAST LIMIT 200",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .fetch_all(&state.db)
    .await?;

    // Plan steps (latest published versions) that will require it when a
    // file arrives.
    let planned: Vec<(i64, String, String, i32, String)> = sqlx::query_as(
        "WITH latest AS (
           SELECT DISTINCT ON (plan_key) id, plan_key, name, version FROM plans
           WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3 AND status = 'published'
           ORDER BY plan_key, version DESC
         )
         SELECT l.id, l.plan_key, l.name, l.version, s.step_key
         FROM latest l JOIN plan_steps s ON s.plan_id = l.id
         WHERE s.requires @> jsonb_build_array(jsonb_build_object('key', $4::text, 'version', $5::text))
            OR ($4 = ANY(s.depends_on) AND EXISTS (SELECT 1 FROM plan_steps d
                  WHERE d.plan_id = l.id AND d.step_key = $4 AND d.dependency_version = $5))
         ORDER BY l.plan_key, s.ordinal",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .fetch_all(&state.db)
    .await?;

    let other_versions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT dependency_version FROM dependency_completions
         WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3
           AND dependency_key = $4 AND dependency_version <> $5
         ORDER BY 1",
    )
    .bind(scope.org)
    .bind(scope.campaign_id)
    .bind(&scope.environment)
    .bind(&r.key)
    .bind(&r.version)
    .fetch_all(&state.db)
    .await?;

    // Errors a coordinator should read: failed provider attempts, withdrawn
    // evidence and dependents that started on it.
    let mut errors: Vec<Value> = Vec::new();
    for a in &attempts {
        if matches!(
            a.status.as_str(),
            "failed" | "partial" | "quarantined" | "cancelled"
        ) {
            if let Some(reason) = a.reason.as_deref().filter(|s| !s.is_empty()) {
                errors.push(json!({"kind": "attempt", "job_id": a.job_id, "batch_id": a.batch_id, "plan_run_id": a.plan_run_id, "message": reason}));
            }
        }
    }
    for c in &completions {
        if let Some(why) = c.disqualification.as_deref() {
            errors.push(json!({"kind": "evidence", "completion_id": c.id, "job_id": c.job_id, "message": why}));
        }
    }
    for d in &dependents {
        if d.claim_state.as_deref() == Some("affected") {
            errors.push(json!({"kind": "affected", "claim_id": d.claim_id, "job_id": d.job_id, "batch_id": d.batch_id,
                "plan_run_id": d.plan_run_id, "message": d.affected_reason}));
        }
    }

    let selected = execution
        .completion_id
        .and_then(|id| completions.iter().find(|c| c.id == id));
    Ok(Json(json!({
        "campaign": {"id": scope.campaign_id, "name": scope.campaign_name},
        "environment": scope.environment,
        "key": r.key,
        "version": r.version,
        "resolution": execution,
        "reconciled_resolution": reconciled,
        "selected": selected,
        "completions": completions,
        "attempts": attempts,
        "dependents": dependents,
        "planned_dependents": planned.into_iter().map(|(id, plan_key, name, version, step)| json!({
            "plan_id": id, "plan_key": plan_key, "plan_name": name, "plan_version": version, "step_key": step
        })).collect::<Vec<_>>(),
        "other_versions": other_versions,
        "errors": errors,
    })))
}

/* --------------------------------------------------------------- actions */

#[derive(Deserialize)]
pub struct ReasonBody {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

fn required_text(v: Option<&str>, what: &str) -> ApiResult<String> {
    let t = v.map(str::trim).unwrap_or("");
    if t.is_empty() {
        return Err(ApiError::BadRequest(format!("say {what}")));
    }
    if t.len() > 2000 {
        return Err(ApiError::BadRequest(format!(
            "{what}: at most 2000 characters"
        )));
    }
    Ok(t.to_string())
}

/// Reopens (retires) a completion: it no longer satisfies any requirement.
/// Dependents that have not started are blocked; dependents dispatched on it
/// are marked affected (database trigger). Destination effects are not
/// undone. The completion can satisfy again only through a new successful
/// execution of its provider.
async fn reopen_completion(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<ReasonBody>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, ACTORS)?;
    require_person(&claims)?;
    let reason = required_text(
        body.reason.as_deref(),
        "why this completion must no longer count",
    )?;
    let before: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT execution_status, invalidated_at FROM dependency_completions WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(claims.org)
    .fetch_optional(&state.db)
    .await?;
    let Some((status, _)) = before else {
        return Err(ApiError::NotFound);
    };
    if status == "reopened" {
        return Err(ApiError::Conflict(
            "this completion is already reopened".into(),
        ));
    }
    let actor = actor_name(&state.db, &claims.sub).await?;
    sqlx::query(
        "UPDATE dependency_completions SET execution_status = 'reopened',
           invalidated_at = COALESCE(invalidated_at, now()), invalidation_reason = $2, invalidated_by = $3
         WHERE id = $1 AND org_id = $4",
    )
    .bind(id)
    .bind(&reason)
    .bind(&actor)
    .bind(claims.org)
    .execute(&state.db)
    .await?;
    let after: CompletionView = sqlx::query_as(&format!("{COMPLETION_SELECT} WHERE d.id = $1"))
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "dependency_completion",
        Some(id.to_string()),
        "reopen",
        Some(&json!({"execution_status": status})),
        Some(&json!({"execution_status": "reopened", "reason": reason, "affected_dependents": after.affected})),
    )
    .await?;
    Ok(Json(json!({ "completion": after })))
}

/// Records that a person investigated a dependent affected by withdrawn
/// evidence. It changes no execution; it closes the investigation.
async fn acknowledge_claim(
    State(state): State<AppState>,
    AuthUser(claims): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<ReasonBody>,
) -> ApiResult<Json<Value>> {
    require_role(&claims, ACTORS)?;
    require_person(&claims)?;
    let note = required_text(
        body.note.as_deref().or(body.reason.as_deref()),
        "what the investigation found",
    )?;
    let state_now: Option<String> =
        sqlx::query_scalar("SELECT state FROM dependency_claims WHERE id = $1 AND org_id = $2")
            .bind(id)
            .bind(claims.org)
            .fetch_optional(&state.db)
            .await?;
    let Some(current) = state_now else {
        return Err(ApiError::NotFound);
    };
    if current != "affected" {
        return Err(ApiError::Conflict(format!(
            "only an affected dependent can be acknowledged; this one is {current}"
        )));
    }
    let actor = actor_name(&state.db, &claims.sub).await?;
    let updated = sqlx::query(
        "UPDATE dependency_claims SET state = 'acknowledged', acknowledged_by = $2, acknowledged_at = now(), acknowledgement = $3
         WHERE id = $1 AND org_id = $4 AND state = 'affected'",
    )
    .bind(id)
    .bind(&actor)
    .bind(&note)
    .bind(claims.org)
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::Conflict("the dependent changed; reload".into()));
    }
    record_audit(
        &state.db,
        claims.org,
        &claims.sub,
        "dependency_claim",
        Some(id.to_string()),
        "acknowledge",
        Some(&json!({"state": "affected"})),
        Some(&json!({"state": "acknowledged", "note": note})),
    )
    .await?;
    let claim: Value =
        sqlx::query_scalar("SELECT to_jsonb(c) FROM dependency_claims c WHERE c.id = $1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
    Ok(Json(json!({ "claim": claim })))
}

/// The acting user's email for evidence records, else their id.
async fn actor_name(db: &PgPool, sub: &str) -> ApiResult<String> {
    let id: Option<i64> = sub.parse().ok();
    let email: Option<String> = match id {
        Some(id) => {
            sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
                .bind(id)
                .fetch_optional(db)
                .await?
        }
        None => None,
    };
    Ok(email.unwrap_or_else(|| format!("user {sub}")))
}

/// Claims of one package, per stage, with the evidence they name (package
/// page "Prerequisites").
#[derive(Debug, Serialize, FromRow)]
pub struct ClaimView {
    pub id: i64,
    pub batch_stage_id: Option<i64>,
    pub plan_run_id: Option<i64>,
    pub dependency_key: String,
    pub dependency_version: String,
    pub source: String,
    pub completion_id: i64,
    pub provider_key: String,
    pub provider_batch_id: Option<i64>,
    pub provider_plan_run_id: Option<i64>,
    pub provider_plan_id: Option<i64>,
    pub provider_job_id: Option<i64>,
    pub evidence_revision: i64,
    pub current_evidence_revision: i64,
    pub completion_policy: String,
    pub state: String,
    pub affected_reason: Option<String>,
    pub claimed_at: DateTime<Utc>,
    pub acknowledged_by: Option<String>,
    pub acknowledgement: Option<String>,
}

pub const CLAIM_SELECT: &str = "SELECT c.id, c.batch_stage_id, c.plan_run_id, c.dependency_key, c.dependency_version, c.source,
   c.completion_id, d.provider_key, d.batch_id AS provider_batch_id, d.plan_run_id AS provider_plan_run_id,
   d.plan_id AS provider_plan_id, c.provider_job_id, c.evidence_revision, d.evidence_revision AS current_evidence_revision,
   c.completion_policy, c.state, c.affected_reason, c.claimed_at, c.acknowledged_by, c.acknowledgement
 FROM dependency_claims c JOIN dependency_completions d ON d.id = c.completion_id";

pub async fn claims_of_batch(db: &PgPool, batch_id: i64) -> ApiResult<Vec<ClaimView>> {
    Ok(sqlx::query_as(&format!(
        "{CLAIM_SELECT} WHERE c.batch_id = $1 ORDER BY c.batch_stage_id, c.id"
    ))
    .bind(batch_id)
    .fetch_all(db)
    .await?)
}

pub async fn claims_of_plan(db: &PgPool, org: i64, plan_key: &str) -> ApiResult<Vec<ClaimView>> {
    Ok(sqlx::query_as(&format!(
        "{CLAIM_SELECT} JOIN plan_runs r ON r.id = c.plan_run_id JOIN plans p ON p.id = r.plan_id
         WHERE c.org_id = $1 AND p.plan_key = $2 ORDER BY c.plan_run_id DESC, c.id LIMIT 500"
    ))
    .bind(org)
    .bind(plan_key)
    .fetch_all(db)
    .await?)
}
