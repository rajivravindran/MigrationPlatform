package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strings"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/batch"
)

// Cross-package prerequisites (P4, ADR 0008).
//
// A requirement {key, version} of a package file or a plan step is satisfied
// by a provider inside the same package/plan or by a qualified historical
// completion in the same campaign and environment, chosen by the database
// rule dependency_resolve. Readiness is evaluated and the dispatch intent
// recorded in one transaction: the candidate completions are share-locked,
// resolved, and the chosen evidence identity (completion id, provider job,
// evidence revision) is written to dependency_claims before the job is
// created. An invalidation of that evidence either waits for the claim and
// then marks it affected, or lands first and makes the claim refuse.

const (
	PolicyExecution  = "execution"
	PolicyReconciled = "reconciled"
)

// depScope is the campaign and environment a requirement is resolved in.
type depScope struct {
	OrgID       int64
	CampaignID  int64
	Environment *string
}

// dependentRef is the work claiming the prerequisites.
type dependentRef struct {
	Kind         string // batch_stage | plan_run
	BatchID      int64
	BatchStageID int64
	PlanRunID    int64
}

// requirement is one prerequisite to resolve. Provider, when set, restricts
// candidates to that provider key (a file of the same package, a step of the
// same plan); Source records which it was.
type requirement struct {
	Ref      batch.DependencyRef
	Provider string
	Source   string // package | history
}

// resolution is dependency_resolve's answer for one requirement.
type resolution struct {
	Ref              batch.DependencyRef
	Outcome          string
	CompletionID     int64
	EvidenceRevision int64
	JobID            int64
	ProviderKey      string
	Reason           string
}

// gateOutcome is the decision for a set of requirements.
type gateOutcome struct {
	Ready   bool
	Blocked bool
	Reason  string
}

type querier interface {
	QueryRow(ctx context.Context, sql string, args ...any) pgx.Row
	Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error)
	Exec(ctx context.Context, sql string, args ...any) (pgconn.CommandTag, error)
}

// resolveRequirement asks the database which completion satisfies r under
// policy. With lock, the candidate rows are share-locked first so the answer
// holds until the caller's transaction ends.
func resolveRequirement(ctx context.Context, q querier, scope depScope, r requirement, policy string, lock bool) (resolution, error) {
	res := resolution{Ref: r.Ref}
	if lock {
		rows, err := q.Query(ctx, `
			SELECT id FROM dependency_completions
			WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3
			  AND dependency_key = $4 AND dependency_version = $5
			FOR SHARE`, scope.OrgID, scope.CampaignID, scope.Environment, r.Ref.Key, r.Ref.Version)
		if err != nil {
			return res, fmt.Errorf("lock completions of %s: %w", r.Ref, err)
		}
		rows.Close()
		if err := rows.Err(); err != nil {
			return res, err
		}
	}
	var completionID, revision, jobID *int64
	var providerKey *string
	err := q.QueryRow(ctx, `
		SELECT outcome, completion_id, evidence_revision, job_id, provider_key, reason
		FROM dependency_resolve($1, $2, $3, $4, $5, $6, $7)`,
		scope.OrgID, scope.CampaignID, scope.Environment, r.Ref.Key, r.Ref.Version, policy, nullIfEmpty(r.Provider),
	).Scan(&res.Outcome, &completionID, &revision, &jobID, &providerKey, &res.Reason)
	if err != nil {
		return res, fmt.Errorf("resolve %s: %w", r.Ref, err)
	}
	if completionID != nil {
		res.CompletionID = *completionID
	}
	if revision != nil {
		res.EvidenceRevision = *revision
	}
	if jobID != nil {
		res.JobID = *jobID
	}
	if providerKey != nil {
		res.ProviderKey = *providerKey
	}
	return res, nil
}

// decide folds resolutions into one gate decision. Invalidated or ambiguous
// evidence blocks (a person must act); anything not yet provided waits.
func decide(rs []resolution) gateOutcome {
	var waiting, blocked []string
	for _, r := range rs {
		switch r.Outcome {
		case "selected":
		case "ambiguous", "invalidated":
			blocked = append(blocked, r.Reason)
		default:
			waiting = append(waiting, r.Reason)
		}
	}
	switch {
	case len(blocked) > 0:
		return gateOutcome{Blocked: true, Reason: "blocked: " + strings.Join(append(blocked, waiting...), "; ")}
	case len(waiting) > 0:
		return gateOutcome{Reason: "waiting: " + strings.Join(waiting, "; ")}
	default:
		return gateOutcome{Ready: true}
	}
}

// claimRequirements resolves every requirement under policy with the
// candidates locked and, when all are satisfied, records one claim per
// requirement for dep in the same transaction. Nothing is written when any
// requirement is unsatisfied. Idempotent: existing claims for dep mean it
// was already dispatched on recorded evidence, and that evidence is not
// re-evaluated (an invalidation since then marked the claims affected).
func (a *Activities) claimRequirements(ctx context.Context, tx pgx.Tx, scope depScope, dep dependentRef, policy string, reqs []requirement) (gateOutcome, error) {
	if len(reqs) == 0 {
		return gateOutcome{Ready: true}, nil
	}
	var existing int
	if err := tx.QueryRow(ctx, `
		SELECT count(*) FROM dependency_claims
		WHERE ($1::bigint IS NULL OR batch_stage_id = $1) AND ($2::bigint IS NULL OR plan_run_id = $2)
		  AND ($1::bigint IS NOT NULL OR $2::bigint IS NOT NULL)`,
		nullIfZero(dep.BatchStageID), nullIfZero(dep.PlanRunID)).Scan(&existing); err != nil {
		return gateOutcome{}, err
	}
	if existing >= len(reqs) {
		return gateOutcome{Ready: true}, nil
	}
	rs := make([]resolution, 0, len(reqs))
	for _, r := range reqs {
		res, err := resolveRequirement(ctx, tx, scope, r, policy, true)
		if err != nil {
			return gateOutcome{}, err
		}
		rs = append(rs, res)
	}
	if a.claimHook != nil {
		a.claimHook()
	}
	d := decide(rs)
	if !d.Ready {
		return d, nil
	}
	// Re-lock each selected completion and confirm the evidence the claim
	// will name: a completion committed after the candidates were locked is
	// not covered by that lock, and an invalidation that was waiting on the
	// lock shows here as a new revision (READ COMMITTED re-reads the locked
	// row). Either way the claim is refused rather than recorded on stale
	// evidence; the caller retries on its next poll.
	for i, r := range reqs {
		var revision int64
		var qualifies bool
		if err := tx.QueryRow(ctx, `
			SELECT c.evidence_revision, dependency_completion_qualifies(c, $2, $3)
			FROM dependency_completions c WHERE c.id = $1 FOR SHARE`,
			rs[i].CompletionID, policy, r.Provider != "").Scan(&revision, &qualifies); err != nil {
			return gateOutcome{}, fmt.Errorf("lock completion %d of %s: %w", rs[i].CompletionID, r.Ref, err)
		}
		if !qualifies || revision != rs[i].EvidenceRevision {
			return gateOutcome{Reason: fmt.Sprintf("waiting: the evidence for %s changed while it was being claimed; re-evaluating", r.Ref)}, nil
		}
	}
	for i, r := range reqs {
		res := rs[i]
		if _, err := tx.Exec(ctx, `
			INSERT INTO dependency_claims (org_id, campaign_id, environment, dependency_key, dependency_version,
				dependent_kind, batch_id, batch_stage_id, plan_run_id, source, completion_id, provider_job_id,
				evidence_revision, completion_policy)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
			ON CONFLICT DO NOTHING`,
			scope.OrgID, scope.CampaignID, scope.Environment, r.Ref.Key, r.Ref.Version,
			dep.Kind, nullIfZero(dep.BatchID), nullIfZero(dep.BatchStageID), nullIfZero(dep.PlanRunID),
			r.Source, res.CompletionID, nullIfZero(res.JobID), res.EvidenceRevision, policy,
		); err != nil {
			return gateOutcome{}, fmt.Errorf("record claim of %s: %w", r.Ref, err)
		}
	}
	return d, nil
}

// completionPolicyOfPlan is the plan's policy, or 'execution' without a plan.
func completionPolicyOfPlan(ctx context.Context, q querier, planID *int64) (string, error) {
	if planID == nil {
		return PolicyExecution, nil
	}
	var policy string
	if err := q.QueryRow(ctx, `SELECT completion_policy FROM plans WHERE id = $1`, *planID).Scan(&policy); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return PolicyExecution, nil
		}
		return "", err
	}
	return policy, nil
}

func parseRefs(raw []byte) ([]batch.DependencyRef, error) {
	if len(raw) == 0 {
		return nil, nil
	}
	var refs []batch.DependencyRef
	if err := json.Unmarshal(raw, &refs); err != nil {
		return nil, fmt.Errorf("dependency refs: %w", err)
	}
	return refs, nil
}

// packageProviderKey is the provider identity of a file of a package.
func packageProviderKey(batchKey string, batchID int64, stageKey string) string {
	if batchKey == "" {
		batchKey = fmt.Sprintf("batch-%d", batchID)
	}
	return "package:" + batchKey + "/" + stageKey
}

// planProviderKey is the provider identity of a step of a plan.
func planProviderKey(planKey, stepKey string) string { return "plan:" + planKey + "/" + stepKey }

// ---------------- ClaimStagePrerequisites ----------------

type ClaimStagePrerequisitesInput struct {
	OrgID      int64 `json:"orgId"`
	BatchID    int64 `json:"batchId"`
	StageRowID int64 `json:"stageRowId"`
}

type ClaimStagePrerequisitesOutput struct {
	Ready   bool   `json:"ready,omitempty"`
	Blocked bool   `json:"blocked,omitempty"`
	Reason  string `json:"reason,omitempty"`
}

// ClaimStagePrerequisites evaluates a stage's declared requirements (manifest
// v2 `requires`) against providers in its package and qualified historical
// completions in its campaign and environment, under the completion policy
// of the plan the package names, and records the chosen evidence as the
// stage's dispatch intent. A stage without requirements is ready. While not
// ready, the reason is recorded on the stage for the package page.
func (a *Activities) ClaimStagePrerequisites(ctx context.Context, in ClaimStagePrerequisitesInput) (ClaimStagePrerequisitesOutput, error) {
	tx, err := a.d.DB.Begin(ctx)
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var (
		scope    = depScope{OrgID: in.OrgID}
		batchKey string
		planID   *int64
		stageKey string
		status   string
		reqRaw   []byte
	)
	err = tx.QueryRow(ctx, `
		SELECT b.campaign_id, b.environment, COALESCE(b.batch_key, ''), b.plan_id, s.stage_key, s.status::text, s.requires
		FROM batch_stages s JOIN batches b ON b.id = s.batch_id
		WHERE s.id = $1 AND b.id = $2 AND b.org_id = $3
		FOR UPDATE OF s`, in.StageRowID, in.BatchID, in.OrgID,
	).Scan(&scope.CampaignID, &scope.Environment, &batchKey, &planID, &stageKey, &status, &reqRaw)
	if errors.Is(err, pgx.ErrNoRows) {
		return ClaimStagePrerequisitesOutput{}, notAuthorized("stage %d is not part of batch %d for org %d", in.StageRowID, in.BatchID, in.OrgID)
	}
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, fmt.Errorf("load stage %d: %w", in.StageRowID, err)
	}
	refs, err := parseRefs(reqRaw)
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	if len(refs) == 0 {
		return ClaimStagePrerequisitesOutput{Ready: true}, nil
	}
	policy, err := completionPolicyOfPlan(ctx, tx, planID)
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	// Providers inside the package, by what they provide.
	siblings, err := tx.Query(ctx, `SELECT stage_key, provides FROM batch_stages WHERE batch_id = $1 AND id <> $2`, in.BatchID, in.StageRowID)
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	inPackage := map[batch.DependencyRef]string{}
	for siblings.Next() {
		var key string
		var raw []byte
		if err := siblings.Scan(&key, &raw); err != nil {
			siblings.Close()
			return ClaimStagePrerequisitesOutput{}, err
		}
		provided, err := parseRefs(raw)
		if err != nil {
			siblings.Close()
			return ClaimStagePrerequisitesOutput{}, err
		}
		for _, p := range provided {
			inPackage[p] = key
		}
	}
	siblings.Close()
	if err := siblings.Err(); err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	reqs := make([]requirement, 0, len(refs))
	for _, r := range refs {
		req := requirement{Ref: r, Source: "history"}
		if provider, ok := inPackage[r]; ok {
			req.Provider = packageProviderKey(batchKey, in.BatchID, provider)
			req.Source = "package"
		}
		reqs = append(reqs, req)
	}
	d, err := a.claimRequirements(ctx, tx, scope, dependentRef{Kind: "batch_stage", BatchID: in.BatchID, BatchStageID: in.StageRowID}, policy, reqs)
	if err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	// The reason is shown on the pending stage; cleared once dispatched.
	msg := any(nil)
	if !d.Ready {
		msg = truncateErr(d.Reason, 2000)
	}
	if _, err := tx.Exec(ctx, `UPDATE batch_stages SET error_message = $2, updated_at = now() WHERE id = $1 AND status = 'pending'::batch_status`,
		in.StageRowID, msg); err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ClaimStagePrerequisitesOutput{}, err
	}
	return ClaimStagePrerequisitesOutput{Ready: d.Ready, Blocked: d.Blocked, Reason: d.Reason}, nil
}

// ---------------- admission: cross-package cycles and version mismatches ----------------

// workUnit is one piece of in-flight or planned work in a campaign: a file
// of a package or a step of a published plan, with its requirements split
// into those a sibling provides (bound to that sibling) and external ones.
type workUnit struct {
	id       string
	internal map[batch.DependencyRef]string // requirement -> sibling node id
	external []batch.DependencyRef
	provides []batch.DependencyRef
	isNew    bool
}

// scopedRef names "what sibling X provides at version v" so in-package and
// in-plan edges bind only to that sibling, never to another provider of the
// same key elsewhere in the campaign.
func scopedRef(nodeID string, r batch.DependencyRef) batch.DependencyRef {
	return batch.DependencyRef{Key: "@" + nodeID + "#" + r.Key, Version: r.Version}
}

func (u workUnit) node() batch.WorkNode {
	n := batch.WorkNode{ID: u.id, New: u.isNew}
	n.Provides = append(n.Provides, u.provides...)
	for _, p := range u.provides {
		n.Provides = append(n.Provides, scopedRef(u.id, p))
	}
	for r, sibling := range u.internal {
		n.Requires = append(n.Requires, scopedRef(sibling, r))
	}
	n.Requires = append(n.Requires, u.external...)
	return n
}

// packageUnits splits a package's files into work units.
func packageUnits(batchKey string, batchID int64, files []unitFile, isNew bool) []workUnit {
	providerOf := map[batch.DependencyRef]string{}
	for _, f := range files {
		for _, p := range f.provides {
			providerOf[p] = packageNodeID(batchKey, batchID, f.stage)
		}
	}
	units := make([]workUnit, 0, len(files))
	for _, f := range files {
		id := packageNodeID(batchKey, batchID, f.stage)
		u := workUnit{id: id, internal: map[batch.DependencyRef]string{}, provides: f.provides, isNew: isNew}
		for _, r := range f.requires {
			if sibling, ok := providerOf[r]; ok && sibling != id {
				u.internal[r] = sibling
			} else {
				u.external = append(u.external, r)
			}
		}
		units = append(units, u)
	}
	return units
}

type unitFile struct {
	stage    string
	requires []batch.DependencyRef
	provides []batch.DependencyRef
}

// checkCrossPackageAdmission refuses, at admission, a package that can never
// run to completion because of other work in its campaign and environment:
//
//   - a cross-package cycle: its requirements, together with in-flight
//     packages and published plans, form a loop through it in which no
//     requirement is already met by a qualified completion;
//   - a version mismatch: an external requirement whose key is provided in
//     the campaign (by a completion, an in-flight package or a published
//     plan) only at other versions.
//
// Requirements nothing provides yet are admitted: they wait at dispatch.
func checkCrossPackageAdmission(ctx context.Context, tx pgx.Tx, scope depScope, batchID int64, batchKey string, stages []StagedFile, policy string) error {
	files := make([]unitFile, 0, len(stages))
	anyDeps := false
	for _, st := range stages {
		files = append(files, unitFile{stage: st.StageKey, requires: st.Requires, provides: st.Provides})
		anyDeps = anyDeps || len(st.Requires) > 0
	}
	if !anyDeps {
		return nil
	}
	units := packageUnits(batchKey, batchID, files, true)

	// Other in-flight packages of the campaign.
	rows, err := tx.Query(ctx, `
		SELECT b.id, COALESCE(b.batch_key, ''), s.stage_key, s.requires, s.provides
		FROM batch_stages s JOIN batches b ON b.id = s.batch_id
		WHERE b.org_id = $1 AND b.campaign_id = $2 AND b.environment IS NOT DISTINCT FROM $3 AND b.id <> $4
		  AND b.status IN ('pending'::batch_status, 'running'::batch_status)
		  AND s.status IN ('pending'::batch_status, 'running'::batch_status)
		ORDER BY b.id, s.stage_index`,
		scope.OrgID, scope.CampaignID, scope.Environment, batchID)
	if err != nil {
		return err
	}
	type pkgKey struct {
		id  int64
		key string
	}
	var order []pkgKey
	byPkg := map[pkgKey][]unitFile{}
	for rows.Next() {
		var k pkgKey
		var stage string
		var reqRaw, provRaw []byte
		if err := rows.Scan(&k.id, &k.key, &stage, &reqRaw, &provRaw); err != nil {
			rows.Close()
			return err
		}
		reqs, err := parseRefs(reqRaw)
		if err != nil {
			rows.Close()
			return err
		}
		provs, err := parseRefs(provRaw)
		if err != nil {
			rows.Close()
			return err
		}
		if _, seen := byPkg[k]; !seen {
			order = append(order, k)
		}
		byPkg[k] = append(byPkg[k], unitFile{stage: stage, requires: reqs, provides: provs})
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return err
	}
	for _, k := range order {
		units = append(units, packageUnits(k.key, k.id, byPkg[k], false)...)
	}

	// Published plans of the campaign (latest published version per plan):
	// each step provides its key at its dependency version, waits for its
	// in-plan prerequisites and requires its external keys.
	planUnits, err := campaignPlanUnits(ctx, tx, scope)
	if err != nil {
		return err
	}
	units = append(units, planUnits...)

	// Version mismatch: what the campaign provides, per key, at which versions.
	versions := map[string]map[string]bool{}
	note := func(r batch.DependencyRef) {
		if versions[r.Key] == nil {
			versions[r.Key] = map[string]bool{}
		}
		versions[r.Key][r.Version] = true
	}
	for _, u := range units {
		if u.isNew {
			continue
		}
		for _, p := range u.provides {
			note(p)
		}
	}
	crows, err := tx.Query(ctx, `
		SELECT DISTINCT dependency_key, dependency_version FROM dependency_completions
		WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3`,
		scope.OrgID, scope.CampaignID, scope.Environment)
	if err != nil {
		return err
	}
	for crows.Next() {
		var r batch.DependencyRef
		if err := crows.Scan(&r.Key, &r.Version); err != nil {
			crows.Close()
			return err
		}
		note(r)
	}
	crows.Close()
	if err := crows.Err(); err != nil {
		return err
	}
	var mismatches []string
	for _, u := range units {
		if !u.isNew {
			continue
		}
		for _, r := range u.external {
			have := versions[r.Key]
			if len(have) == 0 || have[r.Version] {
				continue
			}
			other := make([]string, 0, len(have))
			for v := range have {
				other = append(other, v)
			}
			sort.Strings(other)
			mismatches = append(mismatches, fmt.Sprintf("%s requires %s, but this campaign provides %s only at version %s",
				u.id, r, r.Key, strings.Join(other, ", ")))
		}
	}
	if len(mismatches) > 0 {
		msg := "version mismatch: " + strings.Join(mismatches, "; ") +
			". A completion at another version never satisfies a requirement; require the version that is provided, or submit the package or plan that provides the required version first"
		return temporal.NewNonRetryableApplicationError(msg, ErrTypeInvalidManifest, nil)
	}

	nodes := make([]batch.WorkNode, 0, len(units))
	for _, u := range units {
		nodes = append(nodes, u.node())
	}
	var resolveErr error
	satisfied := func(r batch.DependencyRef) bool {
		if strings.HasPrefix(r.Key, "@") {
			return false // an in-package or in-plan edge: always a wait on that sibling
		}
		res, err := resolveRequirement(ctx, tx, scope, requirement{Ref: r}, policy, false)
		if err != nil {
			resolveErr = err
			return false
		}
		return res.Outcome == "selected"
	}
	cycle := batch.FindCrossPackageCycle(nodes, satisfied)
	if resolveErr != nil {
		return resolveErr
	}
	if cycle != nil {
		return temporal.NewNonRetryableApplicationError(cleanCycleMessage(cycle.Error()), ErrTypeInvalidManifest, cycle)
	}
	return nil
}

// cleanCycleMessage replaces scoped edge names ("@package x/y#customers@1")
// with the dependency they stand for.
func cleanCycleMessage(msg string) string {
	for {
		i := strings.Index(msg, "@package ")
		if i < 0 {
			i = strings.Index(msg, "@plan ")
		}
		if i < 0 {
			return msg
		}
		j := strings.Index(msg[i:], "#")
		if j < 0 {
			return msg
		}
		msg = msg[:i] + msg[i+j+1:]
	}
}

// campaignPlanUnits lists the steps of the latest published version of every
// plan in the scope as work units.
func campaignPlanUnits(ctx context.Context, tx pgx.Tx, scope depScope) ([]workUnit, error) {
	rows, err := tx.Query(ctx, `
		WITH latest AS (
		  SELECT DISTINCT ON (plan_key) id, plan_key FROM plans
		  WHERE org_id = $1 AND campaign_id = $2 AND environment IS NOT DISTINCT FROM $3 AND status = 'published'
		  ORDER BY plan_key, version DESC
		)
		SELECT l.plan_key, s.step_key, s.dependency_version, s.depends_on, s.requires
		FROM latest l JOIN plan_steps s ON s.plan_id = l.id
		ORDER BY l.plan_key, s.ordinal, s.id`,
		scope.OrgID, scope.CampaignID, scope.Environment)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	type stepRow struct {
		planKey, step, version string
		deps                   []string
		external               []batch.DependencyRef
	}
	var steps []stepRow
	versionOf := map[string]string{} // plan/step -> dependency version
	for rows.Next() {
		var s stepRow
		var reqRaw []byte
		if err := rows.Scan(&s.planKey, &s.step, &s.version, &s.deps, &reqRaw); err != nil {
			return nil, err
		}
		if s.external, err = parseRefs(reqRaw); err != nil {
			return nil, err
		}
		steps = append(steps, s)
		versionOf[s.planKey+"/"+s.step] = s.version
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	units := make([]workUnit, 0, len(steps))
	for _, s := range steps {
		u := workUnit{
			id:       planNodeID(s.planKey, s.step),
			internal: map[batch.DependencyRef]string{},
			external: s.external,
			provides: []batch.DependencyRef{{Key: s.step, Version: s.version}},
		}
		for _, d := range s.deps {
			u.internal[batch.DependencyRef{Key: d, Version: versionOf[s.planKey+"/"+d]}] = planNodeID(s.planKey, d)
		}
		units = append(units, u)
	}
	return units, nil
}

func packageNodeID(batchKey string, batchID int64, stageKey string) string {
	if batchKey == "" {
		batchKey = fmt.Sprintf("batch-%d", batchID)
	}
	return "package " + batchKey + "/" + stageKey
}

func planNodeID(planKey, stepKey string) string { return "plan " + planKey + "/" + stepKey }

// ErrTypePrerequisiteWithdrawn marks a stage whose claimed evidence was
// invalidated after the claim but before its job was created: the stage did
// not start and is failed with the reason (ADR 0008).
const ErrTypePrerequisiteWithdrawn = "PrerequisiteWithdrawn"

// errPrerequisiteWithdrawn is what prerequisiteWithdrawn matches with errors.Is.
var errPrerequisiteWithdrawn = errors.New("prerequisite withdrawn")

type prerequisiteWithdrawn struct{ reason string }

func (e prerequisiteWithdrawn) Error() string        { return e.reason }
func (e prerequisiteWithdrawn) Is(target error) bool { return target == errPrerequisiteWithdrawn }

// releaseWithdrawnClaims runs where a stage's job is about to be created.
// When the job does not exist yet and an invalidation has marked one of the
// stage's claims affected, the stage has not started on that evidence: the
// claims are released and the start is refused. The claims are locked, so
// an invalidation that commits after this check marks them affected with
// the job already recorded — the dependent started, and needs investigation.
func releaseWithdrawnClaims(ctx context.Context, tx pgx.Tx, workflowID string, stageRowID int64) error {
	var existing int64
	err := tx.QueryRow(ctx, `SELECT id FROM jobs WHERE temporal_workflow_id = $1`, workflowID).Scan(&existing)
	if err == nil {
		return nil // already started: a redelivery
	}
	if !errors.Is(err, pgx.ErrNoRows) {
		return err
	}
	rows, err := tx.Query(ctx, `SELECT state, COALESCE(affected_reason, '') FROM dependency_claims WHERE batch_stage_id = $1 ORDER BY id FOR UPDATE`, stageRowID)
	if err != nil {
		return err
	}
	var reasons []string
	for rows.Next() {
		var state, reason string
		if err := rows.Scan(&state, &reason); err != nil {
			rows.Close()
			return err
		}
		if state == "affected" {
			reasons = append(reasons, strings.Replace(reason, " after this started", " before this started", 1))
		}
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return err
	}
	if len(reasons) == 0 {
		return nil
	}
	if _, err := tx.Exec(ctx, `
		UPDATE dependency_claims SET state = 'released',
			affected_reason = replace(affected_reason, ' after this started', ' before this started')
		WHERE batch_stage_id = $1 AND state = 'affected'`, stageRowID); err != nil {
		return err
	}
	return prerequisiteWithdrawn{reason: "blocked, not started: " + strings.Join(reasons, "; ")}
}
