package workflows

import (
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/stretchr/testify/require"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/testsuite"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
	"github.com/migration-platform/orchestrator/internal/template"
)

const (
	testAadhaar = "1234-5678-9012"
	testAccount = "ACC-778899"
)

func cryptoNode(spec map[string]any) map[string]any { return map[string]any{"$crypto": spec} }

// cryptoChainTemplate is the BL-005 acceptance sketch: step 1 sends an
// encrypted source field; step 2 decrypts a value from step 1's response
// into its path.
func cryptoChainTemplate() template.RuleTemplate {
	return template.RuleTemplate{
		ID: "rt_crypto", Version: 1, Name: "crypto", Source: template.Source{Type: "csv"},
		Steps: []template.Step{
			{
				Name: "register",
				Mapping: map[string]any{"payload": map[string]any{
					"id":      map[string]any{"$from": "id"},
					"aadhaar": cryptoNode(map[string]any{"op": "encrypt", "keyRef": "pii-field-key", "alg": "aes-gcm", "$from": "aadhaar"}),
				}},
				Destination: template.Destination{Type: "http", Method: "POST", URL: "https://registry.example.com/v1/patients"},
			},
			{
				Name:    "link",
				Mapping: map[string]any{"payload": map[string]any{"ok": map[string]any{"$literal": "1"}}},
				Destination: template.Destination{
					Type: "http", Method: "PUT", URL: "https://partner.example.com/v1/accounts/{accountId}",
					PathParams: map[string]any{"accountId": cryptoNode(map[string]any{
						"op": "decrypt", "keyRef": "partner-wrap", "$fromResponse": "register", "path": "$.encryptedId",
					})},
				},
			},
		},
	}
}

// historyRecorder keeps every activity input and result the workflow
// exchanged: with the workflow input, that is what workflow history holds.
type historyRecorder struct {
	mu      sync.Mutex
	entries []string
}

func (h *historyRecorder) add(kind, name string, raw []byte) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.entries = append(h.entries, kind+" "+name+" "+string(raw))
}

func (h *historyRecorder) attach(env *testsuite.TestWorkflowEnvironment) {
	env.SetOnActivityStartedListener(func(info *activity.Info, _ context.Context, args converter.EncodedValues) {
		if args != nil && args.HasValues() {
			var raw json.RawMessage
			if err := args.Get(&raw); err == nil {
				h.add("input", info.ActivityType.Name, raw)
			}
		}
	})
	env.SetOnActivityCompletedListener(func(info *activity.Info, result converter.EncodedValue, err error) {
		if result != nil && result.HasValue() {
			var raw json.RawMessage
			if result.Get(&raw) == nil {
				h.add("result", info.ActivityType.Name, raw)
			}
		}
		if err != nil {
			h.add("error", info.ActivityType.Name, []byte(err.Error()))
		}
	})
}

func (h *historyRecorder) dump() string {
	h.mu.Lock()
	defer h.mu.Unlock()
	return strings.Join(h.entries, "\n")
}

func TestCryptoKeysNeverEnterActivityInputsOrHistory(t *testing.T) {
	dek := make([]byte, fieldcrypto.DEKSize)
	_, _ = rand.Read(dek)
	encryptedID, err := fieldcrypto.Encrypt("partner-wrap", 1, dek, []byte(testAccount))
	require.NoError(t, err)

	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	rec := &historyRecorder{}
	rec.attach(env)

	tpl := cryptoChainTemplate()
	stub := &stubActivities{tpl: tpl, rows: []connectors.Row{{Index: 0, Data: map[string]any{"id": "p1", "aadhaar": testAadhaar}}}}
	var (
		mu    sync.Mutex
		calls []activities.CallEndpointInput
		sent  []string
		steps []activities.PersistStepOutcomeInput
		rows  []activities.PersistOutcomeInput
	)
	// Stands in for CallEndpoint: the real activity loads the key by name
	// from Postgres; here the test holds it, outside the workflow.
	call := func(_ context.Context, in activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
		mu.Lock()
		defer mu.Unlock()
		calls = append(calls, in)
		if in.StepName == "register" {
			return activities.CallEndpointOutput{Status: 201, Succeeded: true, Outcome: activities.CallSucceeded,
				Body: json.RawMessage(`{"id":"p1","encryptedId":"` + encryptedID + `"}`)}, nil
		}
		plain, err := fieldcrypto.Decrypt(in.Crypto[0].KeyRef, 1, dek, in.Crypto[0].Value.(string))
		require.NoError(t, err)
		sent = append(sent, strings.Replace(in.URL, in.Crypto[0].Marker, string(plain), 1))
		return activities.CallEndpointOutput{Status: 200, Succeeded: true, Outcome: activities.CallSucceeded,
			Body: json.RawMessage(`{"linked":true}`)}, nil
	}
	env.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(call, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.PersistOutcomeInput) error {
		mu.Lock()
		defer mu.Unlock()
		rows = append(rows, in)
		return nil
	}, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.PersistStepOutcomeInput) error {
		mu.Lock()
		defer mu.Unlock()
		steps = append(steps, in)
		return nil
	}, activities.RegisterOptions("PersistStepOutcome"))
	env.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	registerJobFinish(env)

	input := MigrationWorkflowInput{OrgID: 1, JobID: 42, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"}}
	env.ExecuteWorkflow(MigrationWorkflow, input)
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	var result MigrationWorkflowResult
	require.NoError(t, env.GetWorkflowResult(&result))
	require.EqualValues(t, 1, result.Processed)

	// The calls carry slots: key names and inputs, never a key or a result.
	require.Len(t, calls, 2)
	reg, link := calls[0], calls[1]
	require.Equal(t, template.Marker(0), reg.Payload["aadhaar"])
	require.Equal(t, []template.CryptoSlot{{Marker: template.Marker(0), Target: template.TargetBody, Location: "aadhaar",
		Op: "encrypt", KeyRef: "pii-field-key", Value: testAadhaar}}, reg.Crypto)
	require.Equal(t, "https://partner.example.com/v1/accounts/"+template.Marker(0), link.URL)
	require.Len(t, link.Crypto, 1)
	require.Equal(t, "decrypt", link.Crypto[0].Op)
	require.Equal(t, "partner-wrap", link.Crypto[0].KeyRef)
	require.Equal(t, encryptedID, link.Crypto[0].Value, "the input is the ciphertext from step 1's response")
	require.Equal(t, []string{"https://partner.example.com/v1/accounts/" + testAccount}, sent, "the activity can complete the request")

	// History: the workflow input plus every activity input and result.
	raw, _ := json.Marshal(input)
	history := string(raw) + "\n" + rec.dump()
	require.Contains(t, history, "CallEndpoint", "the recorder saw the calls")
	for _, form := range []string{string(dek), hex.EncodeToString(dek), base64.StdEncoding.EncodeToString(dek), base64.RawURLEncoding.EncodeToString(dek), base64.RawStdEncoding.EncodeToString(dek)} {
		require.NotContains(t, history, form, "the data key must never enter workflow history")
	}
	require.NotContains(t, history, testAccount, "a decrypted value must never enter workflow history")

	// Job records (payload_json, response_json, job_row_steps request and
	// response) show placeholders: no plaintext, no markers.
	require.Len(t, steps, 2)
	require.Len(t, rows, 1)
	records, _ := json.Marshal(map[string]any{"steps": steps, "payload": rows[0].Payload, "response": rows[0].Response})
	require.NotContains(t, string(records), testAadhaar)
	require.NotContains(t, string(records), testAccount)
	require.NotContains(t, string(records), template.MarkerPrefix)
	require.Equal(t, "<encrypted with pii-field-key>", steps[0].Request["aadhaar"])
	require.Equal(t, "https://partner.example.com/v1/accounts/<decrypted with partner-wrap>", steps[1].RequestURL)
	require.Equal(t, "succeeded", rows[0].Status)
	// Known P0 limit (docs/security.md): job_rows.row_json keeps the source
	// record as read so retries can re-render it; it is not a decrypted
	// value and never holds one.
	require.Equal(t, testAadhaar, rows[0].Row["aadhaar"])
	require.NotContains(t, func() string { b, _ := json.Marshal(rows[0].Row); return string(b) }(), testAccount)
}

// Source data carrying the reserved marker cannot redirect a crypto result.
func TestCryptoForgedMarkerFailsTheRowWithoutCalling(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	tpl := cryptoChainTemplate()
	tpl.Steps = tpl.Steps[:1]
	tpl.Steps[0].Mapping["payload"].(map[string]any)["note"] = map[string]any{"$from": "note"}
	stub := &stubActivities{tpl: tpl, rows: []connectors.Row{{Index: 0, Data: map[string]any{"id": "p1", "aadhaar": testAadhaar, "note": template.Marker(0)}}}}
	called := false
	var rows []activities.PersistOutcomeInput
	env.RegisterActivityWithOptions(stub.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	env.RegisterActivityWithOptions(stub.Ingest, activities.RegisterOptions("Ingest"))
	env.RegisterActivityWithOptions(func(context.Context, activities.CallEndpointInput) (activities.CallEndpointOutput, error) {
		called = true
		return activities.CallEndpointOutput{Status: 200, Succeeded: true}, nil
	}, activities.RegisterOptions("CallEndpoint"))
	env.RegisterActivityWithOptions(stub.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	registerAdmitAlways(env)
	env.RegisterActivityWithOptions(func(_ context.Context, in activities.PersistOutcomeInput) error {
		rows = append(rows, in)
		return nil
	}, activities.RegisterOptions("PersistOutcome"))
	env.RegisterActivityWithOptions(stub.PublishProgress, activities.RegisterOptions("PublishProgress"))
	registerJobFinish(env)
	env.ExecuteWorkflow(MigrationWorkflow, MigrationWorkflowInput{OrgID: 1, JobID: 42, RuleTemplateID: 3, RuleTemplateVersion: 1, SourceRef: map[string]any{"type": "csv"}})
	require.NoError(t, env.GetWorkflowError())
	require.False(t, called, "nothing is sent")
	require.Len(t, rows, 1)
	require.Equal(t, "failed", rows[0].Status)
	require.Contains(t, rows[0].LastError, "reserved text")
}

// Crypto never runs in a preview, and the Python tier never receives a
// $crypto step: earlier pipeline steps still run and trace.
func TestPreviewShowsCryptoPlaceholders(t *testing.T) {
	ts := &testsuite.WorkflowTestSuite{}
	env := ts.NewTestWorkflowEnvironment()
	env.SetTestTimeout(10 * time.Second)
	var sawCrypto bool
	render := func(_ context.Context, in map[string]any) ([]map[string]any, error) {
		raw, _ := json.Marshal(in)
		sawCrypto = sawCrypto || strings.Contains(string(raw), "$crypto")
		items := in["items"].([]any)
		out := make([]map[string]any, len(items))
		for i, it := range items {
			payload := it.(map[string]any)["payload"].(map[string]any)
			rendered := map[string]any{}
			var traces []map[string]any
			for k, v := range payload {
				node, ok := v.(map[string]any)
				if !ok || node[template.StepsKey] == nil {
					rendered[k] = v
					continue
				}
				value, steps, errMsg := applyFakeSteps(node)
				rendered[k] = value
				traces = append(traces, map[string]any{"location": k, "input": node[template.ValueKey], "steps": steps, "output": value, "error": errMsg})
			}
			out[i] = map[string]any{"payload": rendered, "errors": []any{}, "traces": traces}
		}
		return out, nil
	}
	env.RegisterActivityWithOptions(render, activity.RegisterOptions{Name: "preview_render_batch"})

	tpl := cryptoChainTemplate()
	p := tpl.Steps[0].Mapping["payload"].(map[string]any)
	p["mrn"] = map[string]any{"$from": "mrn", "$steps": []any{
		map[string]any{"fn": "builtin.trim"},
		map[string]any{"$crypto": map[string]any{"op": "tokenize", "keyRef": "mrn-vault"}},
	}}
	env.ExecuteWorkflow(PreviewWorkflow, PreviewInput{OrgID: 5, Template: tpl,
		Rows: []map[string]any{{"id": "p1", "aadhaar": testAadhaar, "mrn": " m-1 "}}})
	require.NoError(t, env.GetWorkflowError())
	var res PreviewResult
	require.NoError(t, env.GetWorkflowResult(&res))
	require.False(t, sawCrypto, "the Python tier must never receive a $crypto step")

	reg, link := res.Rows[0].Steps[0], res.Rows[0].Steps[1]
	require.Equal(t, "<encrypted with pii-field-key>", reg.Payload["aadhaar"])
	require.Equal(t, "<tokenized with mrn-vault>", reg.Payload["mrn"])
	require.Equal(t, "p1", reg.Payload["id"])
	require.Len(t, reg.Traces, 1)
	require.Equal(t, []StepTraceItem{{Value: "m-1"}}, reg.Traces[0].Steps, "steps before the crypto step still trace")
	texts := map[string]string{}
	for _, ph := range append(reg.Placeholders, link.Placeholders...) {
		texts[ph.Location] = ph.Text
	}
	require.Equal(t, "<encrypted with pii-field-key>", texts["aadhaar"])
	require.Equal(t, "<tokenized with mrn-vault>", texts["mrn"])
	require.Equal(t, "<decrypted with partner-wrap>", texts["destination.pathParams.accountId"])
	require.Empty(t, reg.Errors)
	require.Empty(t, link.Errors)
	require.NotContains(t, link.URL, template.MarkerPrefix)
	// (rows[].input echoes the sample row the designer sent.)
	raw, _ := json.Marshal([]any{reg.Payload, link.Payload, link.URL, reg.Placeholders, link.Placeholders})
	require.NotContains(t, string(raw), testAadhaar, "the protected value is not shown as sent")
	require.NotContains(t, string(raw), template.MarkerPrefix)
}
