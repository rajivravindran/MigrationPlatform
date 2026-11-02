package activities

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// The duplicate policy table of decideKeyClaim (ADR 0009).
func TestDecideKeyClaimPolicies(t *testing.T) {
	now := time.Now()
	me := func(policy string) RowIdentity {
		return RowIdentity{Entity: "customer", Key: "C-1", IDPath: "$.id", OnDuplicate: policy}
	}
	held := func(state string, age time.Duration) *keyHolder {
		return &keyHolder{State: state, JobID: 1, RowIndex: 4, DestinationID: "cust_1", UpdatedAt: now.Add(-age)}
	}
	cases := []struct {
		name    string
		holder  *keyHolder
		policy  string
		kind    keyClaimKind
		pending bool
		reason  string
	}{
		{"unclaimed", nil, "", keyProceed, true, ""},
		{"own confirmed key (redelivery or resend)", &keyHolder{State: "confirmed", JobID: 9, RowIndex: 0}, "", keyProceed, false, ""},
		{"own pending key", &keyHolder{State: "pending", JobID: 9, RowIndex: 0, UpdatedAt: now}, "", keyProceed, true, ""},
		{"confirmed by another row, fail", held("confirmed", 0), template.DuplicateFail, keyRefuse, false, "duplicate business key: customer \"C-1\" is already migrated as destination record cust_1 by job 1 row 4"},
		{"confirmed by another row, default policy is fail", held("confirmed", 0), "", keyRefuse, false, "nothing was sent"},
		{"confirmed by another row, first wins", held("confirmed", 0), template.DuplicateFirstWins, keySkip, false, "duplicate business key (first wins)"},
		{"confirmed by another row, latest wins", held("confirmed", 0), template.DuplicateLatestWins, keyProceed, false, ""},
		{"live pending, fail", held("pending", time.Second), template.DuplicateFail, keyBusy, false, "is being sent by job 1 row 4"},
		{"live pending, first wins", held("pending", time.Second), template.DuplicateFirstWins, keyBusy, false, ""},
		{"live pending, latest wins", held("pending", time.Second), template.DuplicateLatestWins, keyProceed, true, ""},
		{"stale pending, fail", held("pending", keyClaimStale+time.Minute), template.DuplicateFail, keyRefuse, false, "outcome is unknown"},
		{"unresolved, first wins", held("unresolved", 0), template.DuplicateFirstWins, keyRefuse, false, "may duplicate it"},
		{"unresolved, latest wins", held("unresolved", 0), template.DuplicateLatestWins, keyProceed, true, ""},
		{"failed by another row: take over", held("failed", 0), template.DuplicateFail, keyProceed, true, ""},
		{"blocked by another row: take over", held("blocked", 0), template.DuplicateFirstWins, keyProceed, true, ""},
	}
	for _, c := range cases {
		d := decideKeyClaim(c.holder, me(c.policy), 9, 0, now)
		require.Equal(t, c.kind, d.Kind, c.name)
		require.Equal(t, c.pending, d.Pending, c.name)
		require.Contains(t, d.Reason, c.reason, c.name)
	}
}

func TestDestinationIDFromReceipt(t *testing.T) {
	for raw, want := range map[string]string{`{"id":"c-1"}`: "c-1", `{"id":42}`: "42", `{"data":{"id":7}}`: ""} {
		got, err := destinationIDFromReceipt(json.RawMessage(raw), "$.id")
		if want == "" {
			require.Error(t, err, raw)
			continue
		}
		require.NoError(t, err)
		require.Equal(t, want, got)
	}
	_, err := destinationIDFromReceipt(json.RawMessage(`{"id":null}`), "$.id")
	require.Error(t, err)
	_, err = destinationIDFromReceipt(nil, "$.id")
	require.Error(t, err)
}

// keyedFx is a fake chunk whose identity calls confirm their key in the
// fake map, as the ledger does in the receipt transaction.
func keyedFx() *fakeChunkFx {
	fx := newFakeChunkFx()
	fx.keys = map[template.LookupRef]ResolvedLookup{}
	fx.callFn = func(_ context.Context, in CallEndpointInput, _ string) (CallEndpointOutput, error) {
		body := fmt.Sprintf(`{"id":"d-%d"}`, in.RowIndex)
		if in.Identity != nil {
			fx.mu.Lock()
			fx.keys[template.LookupRef{Entity: in.Identity.Entity, Key: in.Identity.Key}] = ResolvedLookup{
				Entity: in.Identity.Entity, Key: in.Identity.Key, State: "confirmed", DestinationID: fmt.Sprintf("d-%d", in.RowIndex),
				JobID: in.JobID, RowIndex: in.RowIndex,
			}
			fx.mu.Unlock()
		}
		return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded, Body: []byte(body)}, nil
	}
	return fx
}

func subscriptionTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_subs", Version: 1, Name: "subscriptions",
		Retry:    &template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1},
		Identity: &template.Identity{Entity: "subscription", Key: map[string]any{"$from": "sub"}, IDPath: "$.id"},
		Mapping: map[string]any{"payload": map[string]any{
			"customerId": map[string]any{"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}}},
			"plan":       map[string]any{"$from": "plan"},
		}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://billing.test/subscriptions"},
	}
}

// One batched read serves the whole chunk; rows whose parent is absent,
// failed or unresolved are blocked and nothing is sent for them.
func TestChunkBatchesLookupsAndBlocksRowsWithoutAParent(t *testing.T) {
	fx := keyedFx()
	fx.keys[template.LookupRef{Entity: "customer", Key: "C-1"}] = ResolvedLookup{Entity: "customer", Key: "C-1", State: "confirmed", DestinationID: "cust_1", JobID: 3, RowIndex: 0}
	fx.keys[template.LookupRef{Entity: "customer", Key: "C-2"}] = ResolvedLookup{Entity: "customer", Key: "C-2", State: "failed", Reason: "status 422: invalid email", JobID: 3, RowIndex: 1}
	fx.keys[template.LookupRef{Entity: "customer", Key: "C-4"}] = ResolvedLookup{Entity: "customer", Key: "C-4", State: "unresolved", JobID: 3, RowIndex: 3}
	rows := []connectors.Row{
		{Index: 0, Data: map[string]any{"sub": "S-0", "customer": "C-1", "plan": "pro"}},
		{Index: 1, Data: map[string]any{"sub": "S-1", "customer": "C-2", "plan": "pro"}},
		{Index: 2, Data: map[string]any{"sub": "S-2", "customer": "C-3", "plan": "pro"}},
		{Index: 3, Data: map[string]any{"sub": "S-3", "customer": "C-4", "plan": "pro"}},
		{Index: 4, Data: map[string]any{"sub": "S-4", "customer": "C-1", "plan": "basic"}},
	}
	out, stopped, err := chunkActs(fx).runChunk(context.Background(),
		ProcessRowChunkInput{JobID: 9, Template: subscriptionTemplate(), Rows: rows, Parallel: 4}, testRun)
	require.NoError(t, err)
	require.False(t, stopped)
	require.Equal(t, int64(2), out.Processed)
	require.Equal(t, int64(3), out.Blocked)

	require.Len(t, fx.lookupCalls, 1, "one batched read per chunk, no read per row")
	require.Len(t, fx.lookupCalls[0], 4, "distinct parents of the chunk: C-1..C-4")
	require.Len(t, fx.calls, 2, "only rows with a confirmed parent are sent")
	for _, c := range fx.calls {
		require.Equal(t, "cust_1", c.Payload["customerId"])
		require.NotNil(t, c.Identity, "the identity step claims the row's own key")
	}
	for idx, want := range map[int64]string{1: "is failed: status 422", 2: "has not been migrated in this campaign (absent)", 3: "is unresolved"} {
		o := fx.outcomes[idx]
		require.Equal(t, "blocked", o.Status, idx)
		require.Contains(t, o.LastError, `parent customer "C-`, idx)
		require.Contains(t, o.LastError, want, idx)
		require.Equal(t, &RowIdentity{Entity: "subscription", Key: fmt.Sprintf("S-%d", idx), IDPath: "$.id", OnDuplicate: "fail"}, o.Identity,
			"a blocked row claims its own key so its children say why")
	}
	links := fx.outcomes[0].Links
	require.Equal(t, []template.Link{{Entity: "customer", Key: "C-1", DestinationID: "cust_1", ParentJobID: 3, ParentRowIndex: 0}}, links)
}

func employeeTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_emp", Version: 1, Name: "employees",
		Retry:    &template.Retry{MaxAttempts: 2, Backoff: "fixed", InitialIntervalMs: 1},
		Identity: &template.Identity{Entity: "employee", Key: map[string]any{"$from": "id"}, IDPath: "$.id"},
		Mapping: map[string]any{"payload": map[string]any{
			"name":      map[string]any{"$from": "name"},
			"managerId": map[string]any{"$lookup": map[string]any{"entity": "employee", "key": map[string]any{"$from": "manager"}, "optional": true}},
		}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://hr.test/employees"},
	}
}

// A hierarchy in one file: a sequential chunk re-reads a miss of its own
// entity, so a manager earlier in the file resolves for later rows; a row
// whose manager comes later is blocked (and swept after the run).
func TestChunkResolvesASelfReferencingHierarchyInSourceOrder(t *testing.T) {
	fx := keyedFx()
	rows := []connectors.Row{
		{Index: 0, Data: map[string]any{"id": "E2", "name": "Bo", "manager": "E1"}}, // manager comes later
		{Index: 1, Data: map[string]any{"id": "E1", "name": "Ada", "manager": ""}},  // root: optional lookup
		{Index: 2, Data: map[string]any{"id": "E3", "name": "Cy", "manager": "E1"}}, // manager earlier: re-read
		{Index: 3, Data: map[string]any{"id": "E4", "name": "Di", "manager": "E3"}}, // two levels down
	}
	out, _, err := chunkActs(fx).runChunk(context.Background(),
		ProcessRowChunkInput{JobID: 9, Template: employeeTemplate(), Rows: rows, Parallel: 1}, testRun)
	require.NoError(t, err)
	require.Equal(t, int64(3), out.Processed)
	require.Equal(t, int64(1), out.Blocked)
	require.Equal(t, "blocked", fx.outcomes[0].Status)
	require.Nil(t, fx.calls[0].Payload["managerId"], "the root has no manager")
	require.Equal(t, "d-1", fx.calls[1].Payload["managerId"])
	require.Equal(t, "d-2", fx.calls[2].Payload["managerId"])
	// One batch for the chunk, then one re-read per row that missed its own
	// entity (rows 0, 2 and 3), never a scan.
	require.Len(t, fx.lookupCalls, 4)
	for _, refs := range fx.lookupCalls[1:] {
		require.Len(t, refs, 1)
	}
}

// first_wins skips a duplicate without sending; a key conflict reported by
// the ledger fails the row although its step succeeded.
func TestChunkSkipsFirstWinsDuplicatesAndFailsKeyConflicts(t *testing.T) {
	fx := newFakeChunkFx()
	fx.keys = map[template.LookupRef]ResolvedLookup{}
	fx.callFn = func(_ context.Context, in CallEndpointInput, _ string) (CallEndpointOutput, error) {
		switch in.RowIndex {
		case 1:
			return CallEndpointOutput{Outcome: CallSkipped, Error: template.DuplicateFirstWinsMessage + ": already migrated"}, nil
		case 2:
			return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded, Body: []byte(`{"id":"dup"}`),
				KeyConflict: template.DuplicateKeyMessage + ": held by job 1 row 0; this row created record dup, " + template.DuplicateRecordMarker}, nil
		}
		return CallEndpointOutput{Status: 201, Succeeded: true, Outcome: CallSucceeded, Body: []byte(`{"id":"ok"}`)}, nil
	}
	tpl := subscriptionTemplate()
	tpl.Mapping = map[string]any{"payload": map[string]any{"plan": map[string]any{"$from": "plan"}}}
	rows := []connectors.Row{
		{Index: 0, Data: map[string]any{"sub": "S-0", "plan": "a"}},
		{Index: 1, Data: map[string]any{"sub": "S-0", "plan": "a"}},
		{Index: 2, Data: map[string]any{"sub": "S-0", "plan": "a"}},
	}
	out, _, err := chunkActs(fx).runChunk(context.Background(), ProcessRowChunkInput{JobID: 9, Template: tpl, Rows: rows, Parallel: 1}, testRun)
	require.NoError(t, err)
	require.Equal(t, int64(1), out.Processed)
	require.Equal(t, int64(1), out.Skipped)
	require.Equal(t, int64(1), out.Failed)
	require.Equal(t, "skipped", fx.outcomes[1].Status)
	require.True(t, strings.HasPrefix(fx.outcomes[1].LastError, template.DuplicateFirstWinsMessage))
	require.Equal(t, "failed", fx.outcomes[2].Status)
	require.Contains(t, fx.outcomes[2].LastError, template.DuplicateRecordMarker)
	require.JSONEq(t, `{"id":"dup"}`, string(fx.outcomes[2].Response), "the duplicate's receipt is kept: the record exists")
	require.Empty(t, fx.lookupCalls, "a template without $lookup reads no parents")
}
