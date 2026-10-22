package activities

import (
	"context"
	"encoding/json"
	"fmt"

	"go.temporal.io/sdk/activity"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/preflight"
)

// ---------------- PreflightScan ----------------

// PreflightScanInput names the source exactly like IngestInput; it is
// re-authorized for the organization before anything is read.
type PreflightScanInput struct {
	OrgID           int64          `json:"orgId"`
	PreflightID     int64          `json:"preflightId"`
	ConnectorKind   string         `json:"connectorKind"`
	ConnectorConfig map[string]any `json:"connectorConfig"`
	SourceID        int64          `json:"sourceId,omitempty"`
	Spec            preflight.Spec `json:"spec"`
}

type PreflightScanOutput struct {
	Summary       preflight.Summary `json:"summary"`
	SourceVersion string            `json:"sourceVersion,omitempty"`
}

// PreflightScan streams the whole source once and runs the structural checks
// (parse errors, columns, required values, declared types). It never calls a
// destination. Being read-only, a retry simply rescans from the start.
func (a *Activities) PreflightScan(ctx context.Context, in PreflightScanInput) (PreflightScanOutput, error) {
	cfg, err := a.sources.authorize(ctx, IngestInput{
		OrgID: in.OrgID, ConnectorKind: in.ConnectorKind, ConnectorConfig: in.ConnectorConfig, SourceID: in.SourceID,
	})
	if err != nil {
		activity.GetLogger(ctx).Warn("preflight source refused", "preflightId", in.PreflightID, "orgId", in.OrgID, "error", err)
		return PreflightScanOutput{}, err
	}
	cfg.HTTP = a.d.HTTP
	summary, err := ScanSource(ctx, cfg, in.Spec, func(records int64) { activity.RecordHeartbeat(ctx, records) })
	if err != nil {
		return PreflightScanOutput{}, err
	}
	summary.SourceVersion = cfg.Version
	return PreflightScanOutput{Summary: summary, SourceVersion: cfg.Version}, nil
}

// ScanSource runs the structural checks over a whole source. beat is called
// periodically with the number of records read.
func ScanSource(ctx context.Context, cfg connectors.Config, spec preflight.Spec, beat func(int64)) (preflight.Summary, error) {
	checker := preflight.NewChecker(spec)
	rows := preflight.NewSummary()
	var records, parseErrors, withErrors, stopsAt int64
	stopped := false
	err := connectors.Scan(ctx, cfg, checker.Header, func(r connectors.ScanRecord) error {
		if r.Record > records {
			records = r.Record
		}
		if beat != nil && records%1000 == 0 {
			beat(records)
		}
		if r.Err != nil {
			parseErrors++
			if r.Record > 0 {
				withErrors++
			}
			if stopsAt == 0 {
				stopsAt = max(r.Record, 1)
			}
			msg := r.Err.Error()
			if r.Fatal {
				stopped = true
				msg += "; the file cannot be read past this point"
			}
			rows.Add(preflight.Issue{Kind: preflight.KindParseError, Severity: preflight.SeverityError,
				Row: r.Record, Line: r.Line, Message: msg})
			return nil
		}
		issues := checker.Record(r.Record, r.Line, r.Data, r.Fields)
		if preflight.HasErrors(issues) {
			withErrors++
		}
		rows.Add(issues...)
		return nil
	})
	if err != nil {
		return preflight.Summary{}, fmt.Errorf("scan source: %w", err)
	}

	out := preflight.NewSummary()
	cols, colIssues := checker.Columns()
	out.Columns = &cols
	out.Add(colIssues...)
	if records == 0 && parseErrors == 0 {
		out.Add(preflight.Issue{Kind: preflight.KindEmptySource, Severity: preflight.SeverityWarning,
			Message: "the source contains no data records"})
	}
	out.Merge(rows)
	out.Records = records
	out.ParseErrors = parseErrors
	out.ParseStopped = stopped
	out.IngestStopsAtRow = stopsAt
	out.RowsWithErrors = withErrors
	if stopped {
		out.Coverage.Structural = fmt.Sprintf("stopped at record %d: the file could not be parsed past that point", records)
	} else {
		out.Coverage.Structural = fmt.Sprintf("all %d records", records)
	}
	return out, nil
}

// ---------------- RecordPreflight ----------------

type RecordPreflightInput struct {
	OrgID       int64              `json:"orgId"`
	PreflightID int64              `json:"preflightId"`
	Status      string             `json:"status"`
	Summary     *preflight.Summary `json:"summary,omitempty"`
	Error       string             `json:"error,omitempty"`
}

// RecordPreflight writes progress or the terminal state of a preflight run.
// A terminal run is never rewritten, so a late retry cannot regress it.
func (a *Activities) RecordPreflight(ctx context.Context, in RecordPreflightInput) error {
	var summary any
	if in.Summary != nil {
		raw, err := json.Marshal(in.Summary)
		if err != nil {
			return err
		}
		summary = raw
	}
	_, err := a.d.DB.Exec(ctx, `
        UPDATE preflight_runs SET
          status = $3,
          summary = COALESCE($4::jsonb, summary),
          last_error = $5,
          updated_at = now(),
          finished_at = CASE WHEN $3 IN ('completed', 'failed') THEN now() ELSE finished_at END
        WHERE id = $1 AND org_id = $2 AND status NOT IN ('completed', 'failed')`,
		in.PreflightID, in.OrgID, in.Status, summary, nullIf(in.Error))
	return err
}
