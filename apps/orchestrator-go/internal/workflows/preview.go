package workflows

import (
	"encoding/json"
	"fmt"
	"sort"
	"strings"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
	"github.com/migration-platform/orchestrator/internal/template"
)

// MaxPreviewRows bounds a synchronous preview.
const MaxPreviewRows = 50

// PreviewInput asks for the rendered requests of a few rows. Responses are
// fixtures standing in for each step's destination reply (applied to every
// row); RowResponses overrides them per row. Nothing is sent anywhere.
type PreviewInput struct {
	// OrgID scopes the Python library modules used by field pipelines.
	OrgID        int64                        `json:"orgId,omitempty"`
	Template     template.RuleTemplate        `json:"template"`
	Rows         []map[string]any             `json:"rows"`
	Responses    map[string]json.RawMessage   `json:"responses,omitempty"`
	RowResponses []map[string]json.RawMessage `json:"rowResponses,omitempty"`
}

// PreviewResult is returned verbatim by the API's dry-run endpoint.
type PreviewResult struct {
	Engine          string       `json:"engine"`
	PythonEvaluated bool         `json:"python_evaluated"`
	Rows            []RowPreview `json:"rows"`
}

// RowPreview is one input row as a job would process it.
type RowPreview struct {
	Index        int64          `json:"index"`
	Input        map[string]any `json:"input"`
	Preprocessed map[string]any `json:"preprocessed,omitempty"`
	// Error is a preprocessing failure; a job would fail the row before any
	// step runs.
	Error string        `json:"error,omitempty"`
	Steps []StepPreview `json:"steps"`
}

// StepPreview is the request one step would send.
type StepPreview struct {
	Step    string            `json:"step"`
	Method  string            `json:"method"`
	URL     string            `json:"url,omitempty"`
	Headers map[string]string `json:"headers,omitempty"`
	// Payload is nil for steps without a body mapping.
	Payload      map[string]any `json:"payload"`
	Placeholders []Placeholder  `json:"placeholders,omitempty"`
	Errors       []FieldError   `json:"errors,omitempty"`
	// Traces show each field pipeline's value after every step.
	Traces []FieldTrace `json:"traces,omitempty"`
	// Response is the fixture used as this step's reply for later steps.
	Response       json.RawMessage `json:"response,omitempty"`
	ResponseSource string          `json:"response_source"`
	// NotReached is set when an earlier step failed and stops the chain, so
	// a job would never send this request.
	NotReached string `json:"not_reached,omitempty"`

	// pendingCrypto are pipeline $crypto steps whose placeholder is written
	// once the Python tier has evaluated the payload.
	pendingCrypto []template.CryptoSlot
}

// Placeholder marks a value that could not be computed because the step it
// reads from has no fixture response. The payload holds PlaceholderText.
type Placeholder struct {
	Location string `json:"location"`
	Step     string `json:"step"`
	Path     string `json:"path"`
	Text     string `json:"text"`
}

// FieldTrace is one field pipeline evaluated for a row: its input, the value
// (or error) after each step in order, and the final output. Steps after a
// failing step are not run and not listed.
type FieldTrace struct {
	Location string          `json:"location"`
	Input    any             `json:"input"`
	Steps    []StepTraceItem `json:"steps"`
	Output   any             `json:"output"`
	Error    string          `json:"error,omitempty"`
}

// StepTraceItem is the outcome of one pipeline step: Value, or Error.
type StepTraceItem struct {
	Value any    `json:"value"`
	Error string `json:"error,omitempty"`
}

// FieldError is one failed value. Kind is python, mapping or destination.
type FieldError struct {
	Kind     string `json:"kind"`
	Location string `json:"location"`
	Error    string `json:"error"`
}

// PreviewWorkflow renders rows through the same preprocessing, template
// rendering and Python sandbox tier as MigrationWorkflow, substituting
// fixtures for destination responses. It never calls CallEndpoint.
func PreviewWorkflow(ctx workflow.Context, in PreviewInput) (*PreviewResult, error) {
	if len(in.Rows) > MaxPreviewRows {
		return nil, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("preview accepts at most %d rows", MaxPreviewRows), "InvalidPreview", nil)
	}
	rows := make([]evalRow, len(in.Rows))
	for i, r := range in.Rows {
		rows[i] = evalRow{Index: int64(i), Data: r, Responses: fixturesFor(in.Responses, in.RowResponses, i)}
	}
	out, usedPy, err := evaluateRows(ctx, in.Template, rows, previewActivityOptions(time.Minute, 5*time.Minute), in.OrgID)
	if err != nil {
		return nil, err
	}
	return &PreviewResult{Engine: "transform-worker", PythonEvaluated: usedPy, Rows: out}, nil
}

func fixturesFor(all map[string]json.RawMessage, perRow []map[string]json.RawMessage, i int) map[string]json.RawMessage {
	merged := make(map[string]json.RawMessage, len(all))
	for k, v := range all {
		merged[k] = v
	}
	if i < len(perRow) {
		for k, v := range perRow[i] {
			merged[k] = v
		}
	}
	return merged
}

// previewActivityOptions are used for the sandbox-tier calls of previews
// and preflights. Python failures come back as data, so retries only cover
// infrastructure faults; a missing transform worker fails fast.
func previewActivityOptions(scheduleToStart, startToClose time.Duration) workflow.ActivityOptions {
	return workflow.ActivityOptions{
		TaskQueue:              TaskQueueTransforms,
		ScheduleToStartTimeout: scheduleToStart,
		StartToCloseTimeout:    startToClose,
		HeartbeatTimeout:       30 * time.Second,
		RetryPolicy:            &temporal.RetryPolicy{MaximumAttempts: 2, InitialInterval: time.Second},
	}
}

type evalRow struct {
	Index     int64
	Data      map[string]any
	Responses map[string]json.RawMessage
}

type previewPreprocessResult struct {
	Row   map[string]any `json:"row"`
	Error string         `json:"error"`
}

type previewRenderResult struct {
	Payload map[string]any `json:"payload"`
	Errors  []struct {
		Location string `json:"location"`
		Error    string `json:"error"`
	} `json:"errors"`
	Traces []FieldTrace `json:"traces"`
}

// evaluateRows runs rows through preprocessing (sandbox tier), Go rendering of
// every step with fixture responses, and $py evaluation (sandbox tier). It
// reports failures per value instead of stopping. The bool reports whether
// the Python tier was called.
func evaluateRows(ctx workflow.Context, tpl template.RuleTemplate, rows []evalRow, ao workflow.ActivityOptions, orgID int64) ([]RowPreview, bool, error) {
	out := make([]RowPreview, len(rows))
	usedPy := false
	pyCtx := workflow.WithActivityOptions(ctx, ao)
	fieldSteps := false
	for _, step := range tpl.ExecutionSteps() {
		if p := step.PayloadTemplate(); p != nil && template.HasFieldSteps(p) {
			fieldSteps = workflow.GetVersion(ctx, fieldStepsChange, workflow.DefaultVersion, fieldStepsVersion) >= fieldStepsVersion
			break
		}
	}

	pre := make([]map[string]any, len(rows))
	for i, r := range rows {
		out[i] = RowPreview{Index: r.Index, Input: r.Data, Steps: []StepPreview{}}
		pre[i] = r.Data
	}
	if len(tpl.Preprocess) > 0 && len(rows) > 0 {
		data := make([]map[string]any, len(rows))
		for i, r := range rows {
			data[i] = r.Data
		}
		var res []previewPreprocessResult
		if err := workflow.ExecuteActivity(pyCtx, "preview_preprocess_batch", map[string]any{
			"rows": data, "steps": tpl.Preprocess,
		}).Get(ctx, &res); err != nil {
			return nil, true, fmt.Errorf("python preprocess: %w", err)
		}
		if len(res) != len(rows) {
			return nil, true, fmt.Errorf("preprocess returned %d rows for %d inputs", len(res), len(rows))
		}
		usedPy = true
		for i := range rows {
			if res[i].Error != "" {
				out[i].Error = res[i].Error
				pre[i] = nil
				continue
			}
			pre[i] = res[i].Row
			out[i].Preprocessed = res[i].Row
		}
	}

	type pyRef struct{ row, step int }
	var items []map[string]any
	var refs []pyRef
	steps := tpl.ExecutionSteps()
	for i, r := range rows {
		if pre[i] == nil {
			continue
		}
		rctx := template.NewContext(pre[i])
		rctx.FieldSteps = fieldSteps
		for _, step := range steps {
			sp := renderPreviewStep(step, rctx, r.Responses)
			out[i].Steps = append(out[i].Steps, sp)
			if sp.Payload != nil && needsPythonTier(sp.Payload, fieldSteps) {
				items = append(items, map[string]any{"row": pre[i], "payload": sp.Payload})
				refs = append(refs, pyRef{row: i, step: len(out[i].Steps) - 1})
			}
			if raw, ok := r.Responses[step.Name]; ok {
				rctx.AddResponseJSON(step.Name, raw)
			}
		}
	}

	if len(items) > 0 {
		input := map[string]any{"items": items}
		if fieldSteps {
			input["orgId"] = orgID
		}
		var res []previewRenderResult
		if err := workflow.ExecuteActivity(pyCtx, "preview_render_batch", input).Get(ctx, &res); err != nil {
			return nil, true, fmt.Errorf("python payload eval: %w", err)
		}
		if len(res) != len(items) {
			return nil, true, fmt.Errorf("python payload eval returned %d results for %d payloads", len(res), len(items))
		}
		usedPy = true
		for k, ref := range refs {
			sp := &out[ref.row].Steps[ref.step]
			sp.Payload = res[k].Payload
			template.ApplyPreviewCrypto(sp.Payload, sp.pendingCrypto)
			sp.Traces = res[k].Traces
			for _, e := range res[k].Errors {
				sp.Errors = append(sp.Errors, FieldError{Kind: "python", Location: e.Location, Error: e.Error})
			}
		}
	}

	for i := range out {
		markUnreachedSteps(steps, out[i].Steps)
	}
	return out, usedPy, nil
}

// markUnreachedSteps applies the chain's stop-on-failure rule: after a step
// with errors, later steps would not run unless that step continues on
// failure.
func markUnreachedSteps(steps []template.Step, previews []StepPreview) {
	stoppedBy := ""
	for j := range previews {
		if stoppedBy != "" {
			previews[j].NotReached = fmt.Sprintf("step %q fails for this row, so a job would stop before this step", stoppedBy)
			continue
		}
		if len(previews[j].Errors) > 0 && j < len(steps) && !steps[j].ContinuesOnFailure() {
			stoppedBy = previews[j].Step
		}
	}
}

// renderPreviewStep renders one step against the row context. References to
// earlier steps without a fixture become labelled placeholders; every other
// value renders exactly as in a job, including hard errors for JSONPaths that
// match nothing in a supplied fixture.
func renderPreviewStep(step template.Step, rctx *template.Context, fixtures map[string]json.RawMessage) StepPreview {
	sp := StepPreview{Step: step.Name, Method: step.Destination.Method, ResponseSource: "none"}
	if raw, ok := fixtures[step.Name]; ok {
		sp.Response = raw
		sp.ResponseSource = "fixture"
	}
	missing := func(name string) bool {
		_, executed := rctx.Responses[name]
		if executed {
			return false
		}
		_, hasFixture := fixtures[name]
		// A step that has a fixture but has not "run" yet is a forward
		// reference: leave it so rendering fails like a job would.
		return !hasFixture
	}

	rctx.TakeCrypto()
	if tplPayload := step.PayloadTemplate(); tplPayload != nil {
		subst, ph := substituteMissing(tplPayload, "", missing)
		sp.Placeholders = append(sp.Placeholders, ph...)
		payload := make(map[string]any, len(tplPayload))
		for _, k := range sortedKeys(subst.(map[string]any)) {
			v := subst.(map[string]any)[k]
			rendered, err := template.RenderPayload(map[string]any{k: v}, rctx)
			if err != nil {
				sp.Errors = append(sp.Errors, FieldError{Kind: "mapping", Location: k, Error: err.Error()})
				payload[k] = nil
				continue
			}
			payload[k] = rendered[k]
		}
		// A pipeline ending in $crypto: its earlier steps still run (and
		// trace) in the Python tier; the value it sends is a placeholder.
		// Crypto never runs in a preview.
		slots := rctx.TakeCrypto()
		for _, s := range slots {
			sp.Placeholders = append(sp.Placeholders, Placeholder{Location: s.Location, Text: s.Placeholder()})
		}
		sp.Payload = template.DisplayPayload(payload, slots)
		sp.pendingCrypto = template.PendingCrypto(slots)
	}

	dest := step.Destination
	var ph []Placeholder
	dest.PathParams, ph = substituteMap(dest.PathParams, "destination.pathParams", missing)
	sp.Placeholders = append(sp.Placeholders, ph...)
	dest.QueryParams, ph = substituteMap(dest.QueryParams, "destination.queryParams", missing)
	sp.Placeholders = append(sp.Placeholders, ph...)
	dest.Headers, ph = substituteMap(dest.Headers, "destination.headers", missing)
	sp.Placeholders = append(sp.Placeholders, ph...)
	rendered, err := template.RenderDestination(dest, rctx)
	if err != nil {
		sp.Errors = append(sp.Errors, FieldError{Kind: "destination", Location: "destination", Error: err.Error()})
	} else {
		sp.URL = rendered.URL
		if len(rendered.Headers) > 0 {
			sp.Headers = rendered.Headers
		}
	}
	return sp
}

// PlaceholderText is the visible marker that replaces an unresolvable
// response reference.
func PlaceholderText(step, path string) string {
	return fmt.Sprintf("<placeholder: response of %s at %s>", step, path)
}

// LookupPlaceholderText marks a $lookup value in a preview.
func LookupPlaceholderText(entity string) string {
	return fmt.Sprintf("<placeholder: destination id of the migrated %s record>", entity)
}

func substituteMap(m map[string]any, prefix string, missing func(string) bool) (map[string]any, []Placeholder) {
	if m == nil {
		return nil, nil
	}
	v, ph := substituteMissing(m, prefix, missing)
	return v.(map[string]any), ph
}

// substituteMissing returns a copy of v where {"$fromResponse": s, "path": p}
// nodes naming a step for which missing(s) is true become $literal markers.
func substituteMissing(v any, loc string, missing func(string) bool) (any, []Placeholder) {
	var out []Placeholder
	var walk func(any, string) any
	walk = func(node any, at string) any {
		switch x := node.(type) {
		case map[string]any:
			if body, ok := x[template.LookupKey]; ok {
				// A preview never reads the business-key map: a parent
				// reference (with any steps on it, a trailing $crypto step
				// included) is a labelled placeholder (ADR 0009).
				entity := ""
				if m, ok := body.(map[string]any); ok {
					entity, _ = m["entity"].(string)
				}
				text := LookupPlaceholderText(entity)
				out = append(out, Placeholder{Location: at, Step: template.LookupKey, Path: entity, Text: text})
				return map[string]any{"$literal": text}
			}
			if spec, ok := x[template.CryptoKey].(map[string]any); ok {
				// Crypto never runs in a preview: a labelled placeholder.
				op, _ := spec["op"].(string)
				key, _ := spec["keyRef"].(string)
				text := fieldcrypto.Placeholder(op, key)
				out = append(out, Placeholder{Location: at, Text: text})
				return map[string]any{"$literal": text}
			}
			if step, ok := x["$fromResponse"].(string); ok {
				if !missing(step) {
					return x
				}
				path, _ := x["path"].(string)
				text := PlaceholderText(step, path)
				out = append(out, Placeholder{Location: at, Step: step, Path: path, Text: text})
				return map[string]any{"$literal": text}
			}
			if _, ok := x["$py"]; ok {
				return x
			}
			if _, ok := x[template.StepsKey]; ok {
				// Pipeline steps are not value expressions (a trailing
				// $crypto step is the renderer's to handle).
				return x
			}
			cp := make(map[string]any, len(x))
			for _, k := range sortedKeys(x) {
				cp[k] = walk(x[k], joinLoc(at, k))
			}
			return cp
		case []any:
			cp := make([]any, len(x))
			for i, vv := range x {
				cp[i] = walk(vv, fmt.Sprintf("%s[%d]", at, i))
			}
			return cp
		}
		return node
	}
	return walk(v, loc), out
}

func joinLoc(at, k string) string {
	if at == "" {
		return k
	}
	return at + "." + k
}

func sortedKeys(m map[string]any) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}

func trimMessage(s string, n int) string {
	s = strings.TrimSpace(s)
	if len(s) > n {
		return s[:n] + "…"
	}
	return s
}
