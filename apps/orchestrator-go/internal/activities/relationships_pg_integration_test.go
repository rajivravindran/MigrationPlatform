//go:build integration

package activities

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
	"github.com/migration-platform/orchestrator/internal/testdb"
)

// keyedServer answers per path: /ok... 201 {"id":"<prefix><n>"}, /bad 422,
// /down 503. It counts requests per path.
type keyedServer struct {
	mu    sync.Mutex
	hits  map[string]int
	n     int
	delay time.Duration
	srv   *httptest.Server
}

func newKeyedServer(t *testing.T) *keyedServer {
	k := &keyedServer{hits: map[string]int{}}
	k.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		if k.delay > 0 {
			time.Sleep(k.delay)
		}
		k.mu.Lock()
		k.hits[r.URL.Path]++
		k.n++
		n := k.n
		k.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		switch {
		case strings.HasPrefix(r.URL.Path, "/bad"):
			w.WriteHeader(http.StatusUnprocessableEntity)
			_, _ = w.Write([]byte(`{"error":"invalid email"}`))
		case strings.HasPrefix(r.URL.Path, "/down"):
			w.WriteHeader(http.StatusServiceUnavailable)
		default:
			var in map[string]any
			_ = json.Unmarshal(body, &in)
			w.WriteHeader(http.StatusCreated)
			out := map[string]any{"id": fmt.Sprintf("%s-%d", strings.Trim(r.URL.Path, "/"), n), "sent": in}
			_ = json.NewEncoder(w).Encode(out)
		}
	}))
	t.Cleanup(k.srv.Close)
	return k
}

func (k *keyedServer) count(path string) int {
	k.mu.Lock()
	defer k.mu.Unlock()
	return k.hits[path]
}

func identityCall(job, row int64, url string, id *RowIdentity) CallEndpointInput {
	return CallEndpointInput{
		JobID: job, RowIndex: row, StepName: "main", Method: "POST", URL: url,
		Payload: map[string]any{"row": row}, HasBody: true,
		IdempotencyKey: ComputeIdempotencyKey(job, row, "main", map[string]any{"row": row}), IdempotencyHeader: "Idempotency-Key",
		DeliveryMode: template.DeliveryIdempotent, Identity: id,
	}
}

func lookupOne(t *testing.T, a *Activities, job int64, entity, key string) ResolvedLookup {
	t.Helper()
	out, err := a.ResolveLookups(context.Background(), ResolveLookupsInput{JobID: job, Refs: []template.LookupRef{{Entity: entity, Key: key}}, WithReceipts: true})
	require.NoError(t, err)
	if len(out.Values) == 0 {
		return ResolvedLookup{}
	}
	return out.Values[0]
}

// Only a succeeded, recorded receipt confirms a key; a rejection or an
// unknown outcome leaves a claim with the reason and no destination id.
func TestPGBusinessKeyConfirmedOnlyByALedgerSuccess(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	job := testdb.Job(t, pool, org, tpl, "running", "wf-keys")
	k := newKeyedServer(t)
	a := pgChunkActs(pool, k.srv.Client())
	ctx := context.Background()
	id := func(key string) *RowIdentity {
		return &RowIdentity{Entity: "customer", Key: key, IDPath: "$.id"}
	}

	out, err := a.callEndpoint(ctx, identityCall(job, 0, k.srv.URL+"/ok", id("C-1")), "a0")
	require.NoError(t, err)
	require.True(t, out.Succeeded)
	got := lookupOne(t, a, job, "customer", "C-1")
	require.Equal(t, "confirmed", got.State)
	require.Equal(t, "ok-1", got.DestinationID)
	require.Contains(t, string(got.Receipt), `"ok-1"`)
	require.Equal(t, job, got.JobID)

	out, err = a.callEndpoint(ctx, identityCall(job, 1, k.srv.URL+"/bad", id("C-2")), "a1")
	require.NoError(t, err)
	require.Equal(t, CallFailed, out.Outcome)
	got = lookupOne(t, a, job, "customer", "C-2")
	require.Equal(t, "failed", got.State)
	require.Empty(t, got.DestinationID)
	require.Contains(t, got.Reason, "422")

	unknown := identityCall(job, 2, k.srv.URL+"/down", id("C-3"))
	unknown.DeliveryMode = template.DeliveryManual
	out, err = a.callEndpoint(ctx, unknown, "a2")
	require.NoError(t, err)
	require.Equal(t, CallUnresolved, out.Outcome)
	got = lookupOne(t, a, job, "customer", "C-3")
	require.Equal(t, "unresolved", got.State)
	require.Empty(t, got.DestinationID)

	// A receipt without the id is not a confirmation.
	noID := identityCall(job, 3, k.srv.URL+"/ok", &RowIdentity{Entity: "customer", Key: "C-4", IDPath: "$.data.id"})
	out, err = a.callEndpoint(ctx, noID, "a3")
	require.NoError(t, err)
	require.True(t, out.Succeeded)
	got = lookupOne(t, a, job, "customer", "C-4")
	require.Equal(t, "failed", got.State)
	require.Contains(t, got.Reason, "no destination id")

	// A redelivered success replays its receipt and keeps the mapping.
	out, err = a.callEndpoint(ctx, identityCall(job, 0, k.srv.URL+"/ok", id("C-1")), "a0-redelivered")
	require.NoError(t, err)
	require.True(t, out.Replayed)
	require.Equal(t, 1, k.count("/ok")-1, "C-4 sent once; C-1 not re-sent")
	require.Equal(t, "ok-1", lookupOne(t, a, job, "customer", "C-1").DestinationID)
}

// fail refuses before sending; first_wins skips; latest_wins re-points the
// key. A race the claim could not prevent is reported as a key conflict
// with the receipt kept.
func TestPGDuplicateBusinessKeyPolicies(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	k := newKeyedServer(t)
	a := pgChunkActs(pool, k.srv.Client())
	ctx := context.Background()

	for i, policy := range []string{template.DuplicateFail, template.DuplicateFirstWins, template.DuplicateLatestWins} {
		job := testdb.Job(t, pool, org, tpl, "running", fmt.Sprintf("wf-dup-%d", i))
		key := fmt.Sprintf("K-%d", i)
		path := fmt.Sprintf("/ok%d", i)
		id := &RowIdentity{Entity: "customer", Key: key, IDPath: "$.id", OnDuplicate: policy}
		first, err := a.callEndpoint(ctx, identityCall(job, 0, k.srv.URL+path, id), fmt.Sprintf("p%d-r0", i))
		require.NoError(t, err)
		require.True(t, first.Succeeded)
		second, err := a.callEndpoint(ctx, identityCall(job, 1, k.srv.URL+path, id), fmt.Sprintf("p%d-r1", i))
		require.NoError(t, err, policy)
		got := lookupOne(t, a, job, "customer", key)
		switch policy {
		case template.DuplicateFail:
			require.Equal(t, CallFailed, second.Outcome)
			require.True(t, strings.HasPrefix(second.Error, template.DuplicateKeyMessage+":"), second.Error)
			require.Contains(t, second.Error, "nothing was sent")
			require.Equal(t, 1, k.count(path), "the duplicate is never sent")
			require.Equal(t, int64(0), got.RowIndex)
			var state string
			require.NoError(t, pool.QueryRow(ctx, `SELECT state FROM operations WHERE job_id = $1 AND row_index = 1`, job).Scan(&state))
			require.Equal(t, "failed", state)
		case template.DuplicateFirstWins:
			require.Equal(t, CallSkipped, second.Outcome)
			require.True(t, strings.HasPrefix(second.Error, template.DuplicateFirstWinsMessage), second.Error)
			require.Equal(t, 1, k.count(path))
			require.Equal(t, int64(0), got.RowIndex)
		case template.DuplicateLatestWins:
			require.True(t, second.Succeeded)
			require.Equal(t, 2, k.count(path))
			require.Equal(t, int64(1), got.RowIndex, "the latest record holds the key")
			require.NotEqual(t, first.Body, second.Body)
		}
		require.Equal(t, "confirmed", got.State)
	}

	// The race: row 2 claims the key, another row confirms it meanwhile (a
	// stale claim taken over), then row 2's receipt arrives.
	job := testdb.Job(t, pool, org, tpl, "running", "wf-dup-race")
	id := RowIdentity{Entity: "customer", Key: "R-1", IDPath: "$.id"}
	l := pgOperationLedger{db: pool}
	op := operationRef{JobID: job, RowIndex: 2, StepName: "main"}
	res, err := l.begin(ctx, beginInput{Op: op, AttemptID: "race-1", OperationKey: "k", Intent: attemptIntent{PayloadSHA256: "p", Mode: template.DeliveryIdempotent, RetentionHours: 24}, Identity: &id})
	require.NoError(t, err)
	require.Equal(t, decideSend, res.Decision.Kind)
	_, err = pool.Exec(ctx, `UPDATE business_keys SET state = 'confirmed', destination_id = 'winner', job_id = $1, row_index = 9 WHERE entity = 'customer' AND business_key = 'R-1'`, job)
	require.NoError(t, err)
	conflict, err := l.finish(ctx, finishInput{Op: op, AttemptID: "race-1", Outcome: outcomeResponded, State: opSucceeded, HTTPStatus: 201, Receipt: []byte(`{"id":"loser"}`), Identity: &id})
	require.NoError(t, err)
	require.Contains(t, conflict, template.DuplicateRecordMarker)
	require.Contains(t, conflict, "loser")
	got := lookupOne(t, pgChunkActs(pool, nil), job, "customer", "R-1")
	require.Equal(t, "winner", got.DestinationID, "the conflict never moves the key")
	var receipt []byte
	require.NoError(t, pool.QueryRow(ctx, `SELECT receipt_json FROM operations WHERE job_id = $1 AND row_index = 2`, job).Scan(&receipt))
	require.Contains(t, string(receipt), "loser", "the duplicate's receipt is recorded: the record exists")

	// A redelivery of the losing attempt reports the conflict again.
	res, err = l.begin(ctx, beginInput{Op: op, AttemptID: "race-2", OperationKey: "k", Intent: attemptIntent{PayloadSHA256: "p", Mode: template.DeliveryIdempotent, RetentionHours: 24}, Identity: &id})
	require.NoError(t, err)
	require.Equal(t, decideReplay, res.Decision.Kind)
	require.Contains(t, res.Decision.KeyConflict, template.DuplicateRecordMarker)

	// A refused duplicate cannot erase another row's unresolved claim.
	u := RowIdentity{Entity: "customer", Key: "U-1", IDPath: "$.id"}
	require.NoError(t, claimKey(ctx, pool, job, 20, u, "unresolved", "outcome unknown"))
	require.NoError(t, claimKey(ctx, pool, job, 21, u, "failed", "duplicate business key: ..."))
	require.Equal(t, "unresolved", lookupOne(t, pgChunkActs(pool, nil), job, "customer", "U-1").State)
}

// Lookups and claims are scoped by organization and campaign: the same
// entity and key are independent records in another campaign or tenant.
func TestPGBusinessKeysNeverCrossOrganizationsOrCampaigns(t *testing.T) {
	pool := testdb.New(t)
	ctx := context.Background()
	orgA, tplA := testdb.Seed(t, pool)
	var orgB, tplB int64
	require.NoError(t, pool.QueryRow(ctx, `INSERT INTO organizations (name) VALUES ('tenant-b') RETURNING id`).Scan(&orgB))
	require.NoError(t, pool.QueryRow(ctx, `INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
		SELECT $1, template_key, version, name, schema_json, published FROM rule_templates WHERE id = $2 RETURNING id`, orgB, tplA).Scan(&tplB))
	k := newKeyedServer(t)
	a := pgChunkActs(pool, k.srv.Client())

	jobA := testdb.Job(t, pool, orgA, tplA, "running", "wf-a")
	var campaign2 int64
	require.NoError(t, pool.QueryRow(ctx, `INSERT INTO campaigns (org_id, campaign_key, name) VALUES ($1, 'wave-2', 'Wave 2') RETURNING id`, orgA).Scan(&campaign2))
	var jobA2 int64
	require.NoError(t, pool.QueryRow(ctx, `
		INSERT INTO jobs (org_id, rule_template_id, rule_template_version, source_ref, status, temporal_workflow_id, campaign_id)
		VALUES ($1, $2, 1, '{}', 'running', 'wf-a2', $3) RETURNING id`, orgA, tplA, campaign2).Scan(&jobA2))
	jobB := testdb.Job(t, pool, orgB, tplB, "running", "wf-b")

	id := &RowIdentity{Entity: "customer", Key: "C-1", IDPath: "$.id"}
	_, err := a.callEndpoint(ctx, identityCall(jobA, 0, k.srv.URL+"/a", id), "a")
	require.NoError(t, err)
	require.Equal(t, "a-1", lookupOne(t, a, jobA, "customer", "C-1").DestinationID)

	require.Equal(t, ResolvedLookup{}, lookupOne(t, a, jobA2, "customer", "C-1"), "another campaign of the same organization")
	require.Equal(t, ResolvedLookup{}, lookupOne(t, a, jobB, "customer", "C-1"), "another organization")

	// The same key in the other scopes is not a duplicate of A's record.
	out, err := a.callEndpoint(ctx, identityCall(jobA2, 0, k.srv.URL+"/a2", id), "a2")
	require.NoError(t, err)
	require.True(t, out.Succeeded)
	out, err = a.callEndpoint(ctx, identityCall(jobB, 0, k.srv.URL+"/b", id), "b")
	require.NoError(t, err)
	require.True(t, out.Succeeded)
	require.NoError(t, a.keys.claim(ctx, jobB, 1, RowIdentity{Entity: "customer", Key: "C-9"}, "failed", "x"))

	require.Equal(t, "a-1", lookupOne(t, a, jobA, "customer", "C-1").DestinationID)
	require.Equal(t, "a2-2", lookupOne(t, a, jobA2, "customer", "C-1").DestinationID)
	require.Equal(t, "b-3", lookupOne(t, a, jobB, "customer", "C-1").DestinationID)
	require.Equal(t, ResolvedLookup{}, lookupOne(t, a, jobA, "customer", "C-9"))
	var n int
	require.NoError(t, pool.QueryRow(ctx, `SELECT count(*) FROM business_keys WHERE entity = 'customer' AND business_key = 'C-1'`).Scan(&n))
	require.Equal(t, 3, n)
}

func parentTemplate(url string) template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_customers", Version: 1, Name: "customers",
		Retry:     &template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1},
		Execution: &template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 8},
		Identity:  &template.Identity{Entity: "customer", Key: map[string]any{"$from": "customer"}, IDPath: "$.id"},
		Mapping:   map[string]any{"payload": map[string]any{"number": map[string]any{"$from": "customer"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: url, IdempotencyHeader: "Idempotency-Key",
			Delivery: &template.Delivery{Mode: template.DeliveryIdempotent}},
	}
}

func childTemplate(url string) template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_subs", Version: 1, Name: "subscriptions",
		Retry:     &template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1},
		Execution: &template.Execution{Rows: template.RowsIndependent, MaxParallelRows: 8},
		Identity:  &template.Identity{Entity: "subscription", Key: map[string]any{"$from": "sub"}, IDPath: "$.id"},
		Mapping: map[string]any{"payload": map[string]any{
			"customerId": map[string]any{"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}}},
			"sub":        map[string]any{"$from": "sub"},
		}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: url, IdempotencyHeader: "Idempotency-Key",
			Delivery: &template.Delivery{Mode: template.DeliveryIdempotent}},
	}
}

func customerRows(n int, reverse bool) []connectors.Row {
	rows := make([]connectors.Row, n)
	for i := 0; i < n; i++ {
		idx := i
		if reverse {
			idx = n - 1 - i
		}
		rows[i] = connectors.Row{Index: int64(idx), Data: map[string]any{"customer": fmt.Sprintf("C-%d", idx)}}
	}
	return rows
}

func subscriptionRows(n, customers int) []connectors.Row {
	rows := make([]connectors.Row, n)
	for i := range rows {
		rows[i] = connectors.Row{Index: int64(i), Data: map[string]any{"sub": fmt.Sprintf("S-%d", i), "customer": fmt.Sprintf("C-%d", i%customers)}}
	}
	return rows
}

// Children first, parents in reverse order, a sweep, then restarts: every
// child ends linked to its own customer's confirmed record and nothing is
// sent twice.
func TestPGRelationshipsSurviveReorderingAndRestart(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	k := newKeyedServer(t)
	a := pgChunkActs(pool, k.srv.Client())
	parentJob := testdb.Job(t, pool, org, tpl, "running", "wf-parents")
	childJob := testdb.Job(t, pool, org, tpl, "running", "wf-children")
	const customers, subs = 10, 50

	// 1. Children before their parents: every row blocked, nothing sent.
	out, _, err := a.runChunk(ctx, ProcessRowChunkInput{JobID: childJob, Template: childTemplate(k.srv.URL + "/subscriptions"),
		Rows: subscriptionRows(subs, customers), Parallel: 8}, chunkRun{runID: "child-run-1", callPrefix: "child-run-1:c:1"})
	require.NoError(t, err)
	require.Equal(t, int64(subs), out.Blocked)
	require.Zero(t, k.count("/subscriptions"))
	var blocked int64
	require.NoError(t, pool.QueryRow(ctx, `SELECT (totals_json->>'blocked')::bigint FROM jobs WHERE id = $1`, childJob).Scan(&blocked))
	require.Equal(t, int64(subs), blocked, "live totals count blocked rows")
	var reason string
	require.NoError(t, pool.QueryRow(ctx, `SELECT last_error FROM job_rows WHERE job_id = $1 AND row_index = 7`, childJob).Scan(&reason))
	require.Contains(t, reason, `parent customer "C-7" has not been migrated in this campaign (absent)`)
	none, err := a.ListResolvableBlockedRows(ctx, ListResolvableBlockedRowsInput{JobID: childJob, Template: childTemplate(""), Limit: 500})
	require.NoError(t, err)
	require.Empty(t, none.RowIndexes, "no parent is confirmed yet")

	// 2. Parents in reverse source order, eight at a time.
	out, _, err = a.runChunk(ctx, ProcessRowChunkInput{JobID: parentJob, Template: parentTemplate(k.srv.URL + "/customers"),
		Rows: customerRows(customers, true), Parallel: 8}, chunkRun{runID: "parent-run-1", callPrefix: "parent-run-1:c:1"})
	require.NoError(t, err)
	require.Equal(t, int64(customers), out.Processed)
	parentIDs := map[string]string{}
	for i := 0; i < customers; i++ {
		v := lookupOne(t, a, childJob, "customer", fmt.Sprintf("C-%d", i))
		require.Equal(t, "confirmed", v.State)
		require.Equal(t, int64(i), v.RowIndex, "each key maps to its own source row whatever the order")
		parentIDs[fmt.Sprintf("C-%d", i)] = v.DestinationID
	}

	// 3. The sweep finds every blocked child, in one batched lookup per page.
	ready, err := a.ListResolvableBlockedRows(ctx, ListResolvableBlockedRowsInput{JobID: childJob, Template: childTemplate(""), Limit: 500})
	require.NoError(t, err)
	require.Len(t, ready.RowIndexes, subs)

	// 4. Retried (a new run of the rows): every child links its customer.
	out, _, err = a.runChunk(ctx, ProcessRowChunkInput{JobID: childJob, Template: childTemplate(k.srv.URL + "/subscriptions"),
		Rows: subscriptionRows(subs, customers), Parallel: 8}, chunkRun{runID: "child-run-2", callPrefix: "child-run-2:c:1"})
	require.NoError(t, err)
	require.Equal(t, int64(subs), out.Processed)
	require.Equal(t, subs, k.count("/subscriptions"))
	rs, err := pool.Query(ctx, `SELECT row_index, status::text, payload_json, links_json FROM job_rows WHERE job_id = $1 ORDER BY row_index`, childJob)
	require.NoError(t, err)
	n := 0
	for rs.Next() {
		var idx int64
		var status string
		var payload, links []byte
		require.NoError(t, rs.Scan(&idx, &status, &payload, &links))
		cust := fmt.Sprintf("C-%d", idx%customers)
		require.Equal(t, "succeeded", status)
		require.JSONEq(t, fmt.Sprintf(`{"customerId":%q,"sub":"S-%d"}`, parentIDs[cust], idx), string(payload))
		var got []template.Link
		require.NoError(t, json.Unmarshal(links, &got))
		require.Equal(t, []template.Link{{Entity: "customer", Key: cust, DestinationID: parentIDs[cust], ParentJobID: parentJob, ParentRowIndex: idx % customers}}, got)
		n++
	}
	rs.Close()
	require.Equal(t, subs, n)
	require.NoError(t, pool.QueryRow(ctx, `SELECT (totals_json->>'blocked')::bigint FROM jobs WHERE id = $1`, childJob).Scan(&blocked))
	require.Zero(t, blocked)

	// 5. Restart: a redelivered parent chunk resumes; a new run of the same
	// job replays receipts. Neither sends nor moves a key.
	before := k.count("/customers")
	out, _, err = a.runChunk(ctx, ProcessRowChunkInput{JobID: parentJob, Template: parentTemplate(k.srv.URL + "/customers"),
		Rows: customerRows(customers, false), Parallel: 8}, chunkRun{runID: "parent-run-1", callPrefix: "parent-run-1:c:2"})
	require.NoError(t, err)
	require.Equal(t, int64(customers), out.Resumed)
	out, _, err = a.runChunk(ctx, ProcessRowChunkInput{JobID: parentJob, Template: parentTemplate(k.srv.URL + "/customers"),
		Rows: customerRows(customers, false), Parallel: 8}, chunkRun{runID: "parent-run-2", callPrefix: "parent-run-2:c:1"})
	require.NoError(t, err)
	require.Equal(t, int64(customers), out.Processed)
	require.Equal(t, before, k.count("/customers"), "a restart sends no parent again")
	for c, want := range parentIDs {
		require.Equal(t, want, lookupOne(t, a, childJob, "customer", c).DestinationID)
	}

	// 6. Retry-all lists blocked rows with failed ones.
	_, err = pool.Exec(ctx, `UPDATE job_rows SET status = 'blocked' WHERE job_id = $1 AND row_index IN (3, 4)`, childJob)
	require.NoError(t, err)
	_, err = pool.Exec(ctx, `UPDATE job_rows SET status = 'failed' WHERE job_id = $1 AND row_index = 5`, childJob)
	require.NoError(t, err)
	page, err := a.ListFailedRows(ctx, ListFailedRowsInput{JobID: childJob, Limit: 10})
	require.NoError(t, err)
	require.Equal(t, []int64{3, 4, 5}, page.RowIndexes)
}

// R11: reconciliation compares each record's parent links with the map now.
func TestPGReconciliationChecksParentLinks(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	k := newKeyedServer(t)
	a := pgChunkActs(pool, k.srv.Client())
	parentJob := testdb.Job(t, pool, org, tpl, "running", "wf-p")
	_, _, err := a.runChunk(ctx, ProcessRowChunkInput{JobID: parentJob, Template: parentTemplate(k.srv.URL + "/customers"),
		Rows: customerRows(2, false), Parallel: 1}, chunkRun{runID: "p1", callPrefix: "p1:c:1"})
	require.NoError(t, err)

	childTpl := childTemplate(k.srv.URL + "/subscriptions")
	childTpl.Reconciliation = &template.Reconciliation{IDPath: "$.id"}
	raw, err := json.Marshal(childTpl)
	require.NoError(t, err)
	var childTplID int64
	require.NoError(t, pool.QueryRow(ctx, `INSERT INTO rule_templates (org_id, template_key, version, name, schema_json, published)
		VALUES ($1, 'subs', 1, 'Subs', $2, true) RETURNING id`, org, raw).Scan(&childTplID))
	childJob := testdb.Job(t, pool, org, childTplID, "running", "wf-c")
	_, _, err = a.runChunk(ctx, ProcessRowChunkInput{JobID: childJob, Template: childTpl, Rows: subscriptionRows(4, 2), Parallel: 1},
		chunkRun{runID: "c1", callPrefix: "c1:c:1"})
	require.NoError(t, err)
	_, err = pool.Exec(ctx, `UPDATE jobs SET status = 'succeeded' WHERE id = $1`, childJob)
	require.NoError(t, err)

	reconcileRows := func(revision int64) map[int64][2]string {
		run := newReconcileRun(t, pool, org, childJob, revision)
		env := reconcileEnv(a)
		_, err := env.ExecuteActivity(a.StartReconciliation, ReconcileRunInput{RunID: run})
		require.NoError(t, err)
		_, err = env.ExecuteActivity(a.ReconcilePage, ReconcilePageInput{RunID: run, After: -1, Limit: 100})
		require.NoError(t, err)
		out := map[int64][2]string{}
		rs, err := pool.Query(ctx, `SELECT row_index, verdict, basis, reason FROM reconciliation_rows WHERE run_id = $1`, run)
		require.NoError(t, err)
		defer rs.Close()
		for rs.Next() {
			var idx int64
			var verdict, basis, reason string
			require.NoError(t, rs.Scan(&idx, &verdict, &basis, &reason))
			out[idx] = [2]string{verdict + "/" + basis, reason}
		}
		return out
	}
	first := reconcileRows(1)
	require.Len(t, first, 4)
	for idx, v := range first {
		require.Equal(t, "matched/receipt", v[0], idx)
		require.Contains(t, v[1], "1 parent link(s) match the business-key map")
	}

	// Customer C-1 is re-migrated under latest_wins: its children still link
	// the old record.
	moved := RowIdentity{Entity: "customer", Key: "C-1", IDPath: "$.id", OnDuplicate: template.DuplicateLatestWins}
	_, err = a.callEndpoint(ctx, identityCall(parentJob, 7, k.srv.URL+"/customers", &moved), "move")
	require.NoError(t, err)
	second := reconcileRows(2)
	for idx, v := range second {
		if idx%2 == 1 {
			require.Equal(t, "mismatched/relationship", v[0], idx)
			require.Contains(t, v[1], `parent customer "C-1" links`)
			require.Contains(t, v[1], "but the confirmed parent is now")
		} else {
			require.Equal(t, "matched/receipt", v[0], idx)
		}
	}
}

// Representative lookup volume (docs/evidence/R10_RELATIONSHIPS.md): a
// 200,000-key map, 10,000 references resolved in one activity, and 4,000
// child rows through chunks with and without $lookup.
func TestPGLookupThroughput(t *testing.T) {
	pool := testdb.New(t)
	org, tpl := testdb.Seed(t, pool)
	ctx := context.Background()
	parentJob := testdb.Job(t, pool, org, tpl, "succeeded", "wf-bench-parents")
	const keys = 200_000
	start := time.Now()
	_, err := pool.Exec(ctx, `
		INSERT INTO business_keys (org_id, campaign_id, entity, business_key, state, destination_id, receipt_status, receipt_json, job_id, row_index, confirmed_at)
		SELECT j.org_id, j.campaign_id, 'customer', 'C-' || g, 'confirmed', 'cust_' || g, 201, jsonb_build_object('id', 'cust_' || g), j.id, g, now()
		FROM jobs j, generate_series(0, $2 - 1) g WHERE j.id = $1`, parentJob, keys)
	require.NoError(t, err)
	_, err = pool.Exec(ctx, `ANALYZE business_keys`)
	require.NoError(t, err)
	t.Logf("seeded %d confirmed keys in %s", keys, time.Since(start).Round(time.Millisecond))

	a := pgChunkActs(pool, http.DefaultClient)
	childJob := testdb.Job(t, pool, org, tpl, "running", "wf-bench-children")
	refs := make([]template.LookupRef, 10_000)
	for i := range refs {
		refs[i] = template.LookupRef{Entity: "customer", Key: fmt.Sprintf("C-%d", (i*7919)%keys)}
	}
	for _, withReceipts := range []bool{false, true} {
		start = time.Now()
		res, err := a.ResolveLookups(ctx, ResolveLookupsInput{JobID: childJob, Refs: refs, WithReceipts: withReceipts})
		require.NoError(t, err)
		require.Len(t, res.Values, len(refs))
		t.Logf("ResolveLookups: %d refs (receipts=%v) against %d keys in %s (2 statements)", len(refs), withReceipts, keys, time.Since(start).Round(time.Millisecond))
	}
	var plan string
	require.NoError(t, pool.QueryRow(ctx, `EXPLAIN (FORMAT TEXT) SELECT k.state FROM jobs j
		CROSS JOIN unnest($2::text[], $3::text[]) AS r(entity, business_key)
		JOIN business_keys k ON k.org_id = j.org_id AND k.campaign_id = j.campaign_id AND k.entity = r.entity AND k.business_key = r.business_key
		WHERE j.id = $1`, childJob, []string{"customer"}, []string{"C-1"}).Scan(&plan))
	t.Logf("lookup plan: %s", plan)

	k := newKeyedServer(t)
	a = pgChunkActs(pool, k.srv.Client())
	const rows = 4000
	run := func(name string, tplFor func(string) template.RuleTemplate) {
		job := testdb.Job(t, pool, org, tpl, "running", "wf-bench-"+name)
		data := make([]connectors.Row, rows)
		for i := range data {
			data[i] = connectors.Row{Index: int64(i), Data: map[string]any{"sub": fmt.Sprintf("S-%d", i), "customer": fmt.Sprintf("C-%d", (i*31)%keys)}}
		}
		start := time.Now()
		var wg sync.WaitGroup
		var mu sync.Mutex
		var processed int64
		for c := 0; c < 8; c++ {
			c := c
			wg.Add(1)
			go func() {
				defer wg.Done()
				part := data[c*rows/8 : (c+1)*rows/8]
				out, _, err := a.runChunk(ctx, ProcessRowChunkInput{JobID: job, Template: tplFor(k.srv.URL + "/" + name), Rows: part, Parallel: 16},
					chunkRun{runID: "bench-" + name, callPrefix: fmt.Sprintf("bench-%s:%d:1", name, c)})
				require.NoError(t, err)
				mu.Lock()
				processed += out.Processed
				mu.Unlock()
			}()
		}
		wg.Wait()
		d := time.Since(start)
		require.Equal(t, int64(rows), processed)
		t.Logf("%s: %d rows, 8 chunks x 16 rows in flight, in %s = %.0f rows/s", name, rows, d.Round(time.Millisecond), float64(rows)/d.Seconds())
	}
	run("plain", func(url string) template.RuleTemplate {
		c := childTemplate(url)
		c.Identity = nil
		c.Mapping = map[string]any{"payload": map[string]any{"customer": map[string]any{"$from": "customer"}, "sub": map[string]any{"$from": "sub"}}}
		return c
	})
	run("lookup", childTemplate)
	var linked int
	require.NoError(t, pool.QueryRow(ctx, `SELECT count(*) FROM business_keys WHERE entity = 'subscription' AND state = 'confirmed'`).Scan(&linked))
	require.Equal(t, rows, linked, "every child confirmed its own key")
}

var _ = pgxpool.Pool{}
