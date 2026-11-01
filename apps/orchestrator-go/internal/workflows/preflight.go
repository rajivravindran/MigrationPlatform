package workflows

import (
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"time"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/preflight"
	"github.com/migration-platform/orchestrator/internal/template"
)

// preflightBatchSize keeps each evaluation batch (rows in, payloads out)
// well inside Temporal payload limits.
const preflightBatchSize = 200

// PreflightInput validates one file source against one template version
// without calling any destination. EvaluateRows bounds how many rows go
// through preprocessing and mapping (0 = every row a job would read).
type PreflightInput struct {
	OrgID               int64                      `json:"orgId"`
	PreflightID         int64                      `json:"preflightId"`
	RuleTemplateID      int64                      `json:"ruleTemplateId"`
	RuleTemplateVersion int32                      `json:"ruleTemplateVersion"`
	SourceRef           map[string]any             `json:"sourceRef"`
	Responses           map[string]json.RawMessage `json:"responses,omitempty"`
	EvaluateRows        int64                      `json:"evaluateRows,omitempty"`
	// State is set by continue-as-new.
	State *PreflightState `json:"state,omitempty"`
}

// PreflightState carries a preflight across continue-as-new.
type PreflightState struct {
	Summary       preflight.Summary `json:"summary"`
	Offset        connectors.Offset `json:"offset"`
	NextRowIndex  int64             `json:"nextRowIndex"`
	SourceVersion string            `json:"sourceVersion,omitempty"`
	Placeholders  []string          `json:"placeholders,omitempty"`
}

// PreflightWorkflow scans the whole source (structural checks), then
// evaluates rows exactly as a job would render them — same ingest connector,
// preprocessing, rendering and Python sandbox — and records an actionable
// summary on preflight_runs. It never runs CallEndpoint.
func PreflightWorkflow(ctx workflow.Context, in PreflightInput) (*preflight.Summary, error) {
	ctx = workflow.WithActivityOptions(ctx, defaultActivityOptions(nil))
	summary, err := runPreflight(ctx, in)
	var continued *workflow.ContinueAsNewError
	if errors.As(err, &continued) {
		return nil, err
	}
	record := activities.RecordPreflightInput{OrgID: in.OrgID, PreflightID: in.PreflightID, Status: "completed", Summary: summary}
	if err != nil {
		record.Status, record.Error = "failed", err.Error()
	}
	// Record on a disconnected context so a cancelled run still settles.
	dctx, cancel := workflow.NewDisconnectedContext(ctx)
	defer cancel()
	if rerr := workflow.ExecuteActivity(dctx, "RecordPreflight", record).Get(dctx, nil); rerr != nil {
		return summary, errors.Join(err, fmt.Errorf("record preflight: %w", rerr))
	}
	return summary, err
}

func runPreflight(ctx workflow.Context, in PreflightInput) (*preflight.Summary, error) {
	var tplOut activities.LoadTemplateOutput
	if err := workflow.ExecuteActivity(ctx, "LoadTemplate", activities.LoadTemplateInput{
		OrgID: in.OrgID, RuleTemplateID: in.RuleTemplateID, TemplateVersion: in.RuleTemplateVersion,
	}).Get(ctx, &tplOut); err != nil {
		return nil, fmt.Errorf("load template: %w", err)
	}
	tpl := tplOut.Template
	source := extractConnector(in.SourceRef)
	// Parse the file exactly as a job of this template would.
	applyFileOptions(&source, tpl.Source)
	if source.Kind != "csv" && source.Kind != "json" && source.Kind != "xml" {
		return nil, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("preflight reads uploaded csv, json or xml files, not %q sources", source.Kind), "UnsupportedSource", nil)
	}

	st := in.State
	if st == nil {
		_ = workflow.ExecuteActivity(ctx, "RecordPreflight", activities.RecordPreflightInput{
			OrgID: in.OrgID, PreflightID: in.PreflightID, Status: "running",
		}).Get(ctx, nil)
		scanCtx := workflow.WithActivityOptions(ctx, workflow.ActivityOptions{
			StartToCloseTimeout: 6 * time.Hour,
			HeartbeatTimeout:    time.Minute,
			RetryPolicy:         &temporal.RetryPolicy{MaximumAttempts: 3, InitialInterval: 2 * time.Second},
		})
		var scan activities.PreflightScanOutput
		if err := workflow.ExecuteActivity(scanCtx, "PreflightScan", activities.PreflightScanInput{
			OrgID: in.OrgID, PreflightID: in.PreflightID, ConnectorKind: source.Kind,
			ConnectorConfig: source.Config, SourceID: source.SourceID, Spec: preflight.SpecFromTemplate(tpl),
		}).Get(ctx, &scan); err != nil {
			return nil, fmt.Errorf("scan source: %w", err)
		}
		st = &PreflightState{Summary: scan.Summary, SourceVersion: scan.SourceVersion}
		st.Summary.EvaluationLimit = in.EvaluateRows
		progress := st.Summary
		_ = workflow.ExecuteActivity(ctx, "RecordPreflight", activities.RecordPreflightInput{
			OrgID: in.OrgID, PreflightID: in.PreflightID, Status: "running", Summary: &progress,
		}).Get(ctx, nil)
	}

	evalAO := previewActivityOptions(10*time.Minute, 30*time.Minute)
	ingestCtx := workflow.WithActivityOptions(ctx, workflow.ActivityOptions{
		StartToCloseTimeout: 10 * time.Minute,
		HeartbeatTimeout:    time.Minute,
		RetryPolicy:         &temporal.RetryPolicy{MaximumAttempts: 2, InitialInterval: 2 * time.Second},
	})
	info := workflow.GetInfo(ctx)
	placeholders := map[string]bool{}
	for _, p := range st.Placeholders {
		placeholders[p] = true
	}
	batches := 0
	for {
		remaining := int64(preflightBatchSize)
		if in.EvaluateRows > 0 {
			remaining = min(remaining, in.EvaluateRows-st.NextRowIndex)
		}
		// A job stops reading at the first parse error; evaluate only the
		// rows before it (they are reported as parse errors already).
		if stop := st.Summary.IngestStopsAtRow; stop > 0 {
			remaining = min(remaining, stop-1-st.NextRowIndex)
		}
		if remaining <= 0 {
			break
		}
		startEvents, startBytes := info.GetCurrentHistoryLength(), info.GetCurrentHistorySize()

		offsetRaw, err := json.Marshal(st.Offset)
		if err != nil {
			return nil, err
		}
		var ingest activities.IngestOutput
		if err := workflow.ExecuteActivity(ingestCtx, "Ingest", activities.IngestInput{
			OrgID: in.OrgID, ConnectorKind: source.Kind, ConnectorConfig: source.Config,
			SourceID: source.SourceID, Offset: offsetRaw, BatchSize: int(remaining),
			ExpectedSourceVersion: st.SourceVersion,
		}).Get(ctx, &ingest); err != nil {
			st.Summary.Add(preflight.Issue{
				Kind: preflight.KindIngestStopped, Severity: preflight.SeverityError, Row: st.NextRowIndex + 1,
				Message: "a job would stop reading the source here: " + trimMessage(err.Error(), 400),
			})
			break
		}
		rows := make([]evalRow, len(ingest.Rows))
		for i, r := range ingest.Rows {
			rows[i] = evalRow{Index: r.Index, Data: r.Data, Responses: in.Responses}
		}
		evals, _, err := evaluateRows(ctx, tpl, rows, evalAO, in.OrgID)
		if err != nil {
			return nil, err
		}
		for _, ev := range evals {
			issues := rowIssues(ev, placeholders)
			if preflight.HasErrors(issues) {
				st.Summary.EvaluatedWithErrors++
			}
			st.Summary.Add(issues...)
		}
		st.Summary.Evaluated += int64(len(rows))
		st.Offset, st.NextRowIndex = ingest.NewOffset, ingest.NewOffset.Items
		if ingest.Done || len(ingest.Rows) == 0 {
			break
		}

		batches++
		if batches%10 == 0 {
			progress := st.Summary
			_ = workflow.ExecuteActivity(ctx, "RecordPreflight", activities.RecordPreflightInput{
				OrgID: in.OrgID, PreflightID: in.PreflightID, Status: "running", Summary: &progress,
			}).Get(ctx, nil)
		}
		if shouldContinueAsNew(historySnapshot{
			Events: info.GetCurrentHistoryLength(), Bytes: info.GetCurrentHistorySize(),
			Suggested:  info.GetContinueAsNewSuggested(),
			LastEvents: info.GetCurrentHistoryLength() - startEvents,
			LastBytes:  info.GetCurrentHistorySize() - startBytes,
		}) {
			next := in
			st.Placeholders = sortedSet(placeholders)
			next.State = st
			if next.RuleTemplateVersion == 0 {
				next.RuleTemplateVersion = tplOut.Version
			}
			return nil, workflow.NewContinueAsNewError(ctx, PreflightWorkflow, next)
		}
	}

	finishCoverage(&st.Summary, tpl, in, sortedSet(placeholders))
	st.Summary.Finalize()
	return &st.Summary, nil
}

// rowIssues turns one evaluated row into issues; placeholder steps are
// collected for the coverage report rather than reported per row.
func rowIssues(ev RowPreview, placeholders map[string]bool) []preflight.Issue {
	row := ev.Index + 1
	if ev.Error != "" {
		return []preflight.Issue{{Kind: preflight.KindPreprocessError, Severity: preflight.SeverityError, Row: row,
			Message: trimMessage(ev.Error, 500)}}
	}
	var issues []preflight.Issue
	for _, sp := range ev.Steps {
		for _, p := range sp.Placeholders {
			placeholders[p.Step] = true
		}
		if sp.NotReached != "" {
			continue
		}
		for _, e := range sp.Errors {
			kind := preflight.KindMappingError
			switch e.Kind {
			case "python":
				kind = preflight.KindPythonError
			case "destination":
				kind = preflight.KindDestinationError
			}
			issues = append(issues, preflight.Issue{Kind: kind, Severity: preflight.SeverityError, Row: row,
				Step: sp.Step, Field: e.Location, Message: trimMessage(e.Error, 500)})
		}
	}
	return issues
}

func finishCoverage(s *preflight.Summary, tpl template.RuleTemplate, in PreflightInput, placeholderSteps []string) {
	switch {
	case s.Evaluated == 0:
		s.Coverage.Evaluation = "no rows were evaluated"
	case s.Evaluated >= s.Records && s.IngestStopsAtRow == 0:
		s.Coverage.Evaluation = fmt.Sprintf("all %d rows", s.Evaluated)
	default:
		s.Coverage.Evaluation = fmt.Sprintf("%d of %d rows", s.Evaluated, s.Records)
	}
	u := []string{"destination acceptance: preflight never calls the destination, so server-side validation, duplicate keys, quotas and authentication are not checked"}
	if in.EvaluateRows > 0 && s.Records > in.EvaluateRows {
		u = append(u, fmt.Sprintf("mapping, preprocessing and Python were evaluated on the first %d of %d rows only", in.EvaluateRows, s.Records))
	}
	if s.IngestStopsAtRow > 0 {
		u = append(u, fmt.Sprintf("a job stops reading at record %d (first parse error); later records were checked structurally but not evaluated", s.IngestStopsAtRow))
	}
	for _, step := range placeholderSteps {
		u = append(u, fmt.Sprintf("values read from the response of step %q used placeholders: no fixture response was supplied", step))
	}
	for _, step := range tpl.ExecutionSteps() {
		if d := step.Destination.Delivery; d != nil && d.Lookup != nil {
			u = append(u, fmt.Sprintf("step %q delivery lookup requests were not rendered", step.Name))
		}
	}
	s.Coverage.Unvalidated = u
}

func sortedSet(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}
