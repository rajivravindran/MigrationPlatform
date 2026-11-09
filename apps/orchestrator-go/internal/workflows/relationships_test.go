package workflows

import (
	"context"
	"sync"
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

func lookupTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_subs", Version: 1, Name: "subscriptions",
		Identity: &template.Identity{Entity: "subscription", Key: map[string]any{"$from": "sub"}, IDPath: "$.id"},
		Mapping: map[string]any{"payload": map[string]any{
			"customerId": map[string]any{"$lookup": map[string]any{"entity": "customer", "key": map[string]any{"$from": "customer"}}},
		}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://billing.test/subscriptions"},
	}
}

// Rows kept in the workflow read their parents in one ResolveLookups per
// ingest batch; a row whose parent is absent is blocked, and the end-of-run
// sweep retries it once the parent is confirmed (here by another job).
func TestMigrationWorkflowBlocksRowsAndSweepsThemWhenTheParentResolves(t *testing.T) {
	rows := []connectors.Row{
		{Index: 0, Data: map[string]any{"sub": "S-0", "customer": "C-1"}},
		{Index: 1, Data: map[string]any{"sub": "S-1", "customer": "C-2"}},
		{Index: 2, Data: map[string]any{"sub": "S-2", "customer": "C-1"}},
	}
	h := newDeliveryHarness(t, lookupTemplate(), rows)
	h.rowState = activities.LoadRowStateOutput{Found: true, Row: rows[1].Data}

	var mu sync.Mutex
	keys := map[template.LookupRef]activities.ResolvedLookup{
		{Entity: "customer", Key: "C-1"}: {Entity: "customer", Key: "C-1", State: "confirmed", DestinationID: "cust_1", JobID: 7},
	}
	var resolves [][]template.LookupRef
	h.env.RegisterActivityWithOptions(func(_ context.Context, in activities.ResolveLookupsInput) (activities.ResolveLookupsOutput, error) {
		mu.Lock()
		defer mu.Unlock()
		resolves = append(resolves, in.Refs)
		var out activities.ResolveLookupsOutput
		for _, r := range in.Refs {
			if v, ok := keys[r]; ok {
				out.Values = append(out.Values, v)
			}
		}
		return out, nil
	}, activities.RegisterOptions("ResolveLookups"))
	sweeps := 0
	h.env.RegisterActivityWithOptions(func(_ context.Context, in activities.ListResolvableBlockedRowsInput) (activities.ListResolvableBlockedRowsOutput, error) {
		mu.Lock()
		defer mu.Unlock()
		sweeps++
		if sweeps > 1 {
			return activities.ListResolvableBlockedRowsOutput{}, nil
		}
		// The parent was confirmed by another job while this one ran.
		keys[template.LookupRef{Entity: "customer", Key: "C-2"}] = activities.ResolvedLookup{Entity: "customer", Key: "C-2", State: "confirmed", DestinationID: "cust_2", JobID: 8}
		return activities.ListResolvableBlockedRowsOutput{RowIndexes: []int64{1}}, nil
	}, activities.RegisterOptions("ListResolvableBlockedRows"))

	res, err := h.run(t)
	require.NoError(t, err)
	require.Equal(t, int64(3), res.Processed)
	require.Zero(t, res.Blocked, "the swept row is no longer counted as blocked")

	require.Len(t, resolves, 2, "one read for the ingest batch, one for the swept row")
	require.Equal(t, []template.LookupRef{{Entity: "customer", Key: "C-1"}, {Entity: "customer", Key: "C-2"}}, resolves[0])
	require.Equal(t, []template.LookupRef{{Entity: "customer", Key: "C-2"}}, resolves[1])

	require.Len(t, h.calls, 3, "nothing is sent for the blocked row until its parent resolves")
	got := map[int64]any{}
	for _, c := range h.calls {
		got[c.RowIndex] = c.Payload["customerId"]
		require.NotNil(t, c.Identity)
		require.Equal(t, "subscription", c.Identity.Entity)
	}
	require.Equal(t, map[int64]any{0: "cust_1", 1: "cust_2", 2: "cust_1"}, got)

	var statuses []string
	for _, r := range h.rows {
		if r.RowIndex == 1 {
			statuses = append(statuses, r.Status)
		}
	}
	require.Equal(t, []string{"blocked", "succeeded"}, statuses)
	require.Contains(t, h.rows[1].LastError, `parent customer "C-2" has not been migrated in this campaign (absent)`)
	last := h.rows[len(h.rows)-1]
	require.Equal(t, []template.Link{{Entity: "customer", Key: "C-2", DestinationID: "cust_2", ParentJobID: 8}}, last.Links)
}

// A template without identity or $lookup records no business-key marker and
// calls no business-key activity (histories before R10 replay unchanged).
func TestPlainTemplatesCallNoBusinessKeyActivity(t *testing.T) {
	h := newDeliveryHarness(t, singleStepPlainTemplate(), oneRow())
	res, err := h.run(t)
	require.NoError(t, err)
	require.Equal(t, int64(1), res.Processed)
	require.Nil(t, h.calls[0].Identity)
	require.Nil(t, h.rows[0].Identity)
	require.Empty(t, h.rows[0].Links)
}

func singleStepPlainTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt", Version: 1, Name: "plain",
		Mapping:     map[string]any{"payload": map[string]any{"email": map[string]any{"$from": "email"}}},
		Destination: template.Destination{Type: "http", Method: "POST", URL: "http://crm.test/contacts"},
	}
}
