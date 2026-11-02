// Package reconcile classifies each admitted source row of a job against what
// the destination is observed to hold (roadmap R11, ADR 0006).
//
// A row has exactly one disposition per reconciliation run, however many
// attempts it took, so retries never count as extra records. The first pass
// reads only what the job recorded (row status and the identity step's
// receipt). An optional read-back pass then runs the template's read-only
// verification call for rows whose destination effect exists or may exist.
package reconcile

import (
	"encoding/json"
	"fmt"
	"strings"

	"github.com/ohler55/ojg/jp"
	"github.com/ohler55/ojg/oj"

	"github.com/migration-platform/orchestrator/internal/template"
)

// Verdicts: the expected record is at the destination as expected, is not
// there, is there but differs (or shares its id with another row), or
// cannot be established.
const (
	VerdictMatched      = "matched"
	VerdictMissing      = "missing"
	VerdictMismatched   = "mismatched"
	VerdictUnverifiable = "unverifiable"
)

// Bases: what a verdict rests on.
const (
	// BasisReceipt: the destination's recorded response; nothing was read back.
	BasisReceipt = "receipt"
	// BasisReadback: the verification call read the destination.
	BasisReadback = "readback"
	// BasisOutcome: the row's recorded outcome alone (rejected, unknown or
	// never processed); no receipt identifies a record.
	BasisOutcome = "outcome"
	// BasisRelationship: the business-key map (ADR 0009). A parent link the
	// record was written with no longer matches the confirmed parent, or a
	// first_wins duplicate is represented by the record that won.
	BasisRelationship = "relationship"
)

// Run modes.
const (
	ModeReceipt  = "receipt"
	ModeReadback = "readback"
)

// Plan is what a run needs from the template, frozen when the run starts.
type Plan struct {
	IdentityStep string                    `json:"identityStep"`
	IDPath       string                    `json:"idPath,omitempty"`
	Verify       *template.ReconcileVerify `json:"verify,omitempty"`
	// Auth is the identity step's destination auth, reused by the
	// verification call. It names a secret; it never holds one.
	Auth *template.Auth `json:"auth,omitempty"`
}

// PlanFor derives the plan from a template.
func PlanFor(tpl *template.RuleTemplate) (Plan, error) {
	step := tpl.IdentityStep()
	if step == nil {
		if tpl.Reconciliation != nil && tpl.Reconciliation.Step != "" {
			return Plan{}, fmt.Errorf("reconciliation.step %q is not a step of this template", tpl.Reconciliation.Step)
		}
		return Plan{}, fmt.Errorf("template has no steps")
	}
	p := Plan{IdentityStep: step.Name, Auth: step.Destination.Auth}
	if r := tpl.Reconciliation; r != nil {
		p.IDPath = r.IDPath
		p.Verify = r.Verify
	}
	return p, nil
}

// StepOutcome is the persisted outcome of one step of a row.
type StepOutcome struct {
	Status   string
	Response json.RawMessage
}

// Row is one admitted source row with its recorded outcome.
type Row struct {
	Index  int64
	Status string
	Error  string
	Source map[string]any
	// Response is job_rows.response_json (the last call's body).
	Response json.RawMessage
	// Steps holds per-step outcomes, keyed by step name, when recorded.
	Steps map[string]StepOutcome
	// Links are the parent records the row's $lookup expressions resolved
	// when it was written (job_rows.links_json).
	Links []template.Link
	// Parents is the business-key map's current state for the row's links
	// and for $lookup expressions of the verification call.
	Parents map[template.LookupRef]template.LookupValue
}

// receipt returns the identity step's recorded response and whether that step
// is known to have succeeded.
func (r Row) receipt(step string) (json.RawMessage, bool) {
	if s, ok := r.Steps[step]; ok {
		return s.Response, s.Status == "succeeded"
	}
	// Single-step runs may record only the row: a succeeded row means every
	// step succeeded, and its response is the step's receipt.
	return r.Response, r.Status == "succeeded"
}

// Context is the render context for value expressions: the source record
// plus every recorded step response.
func (r Row) Context() *template.Context {
	ctx := template.NewContext(r.Source)
	if r.Parents != nil {
		// {"$lookup"} in verify/compare resolves to the parent's current
		// confirmed id, so a read-back can compare the record's parent link.
		ctx.SetLookups(r.Parents)
	}
	if len(r.Response) > 0 {
		ctx.AddResponseJSON("main", r.Response)
	}
	for name, s := range r.Steps {
		if len(s.Response) > 0 {
			ctx.AddResponseJSON(name, s.Response)
		}
	}
	return ctx
}

// Result is one row's disposition.
type Result struct {
	RowIndex      int64          `json:"rowIndex"`
	RowStatus     string         `json:"rowStatus"`
	Verdict       string         `json:"verdict"`
	Basis         string         `json:"basis"`
	DestinationID string         `json:"destinationId,omitempty"`
	HTTPStatus    int            `json:"httpStatus,omitempty"`
	Reason        string         `json:"reason"`
	Detail        map[string]any `json:"detail,omitempty"`
}

// FromReceipt classifies a row from its recorded outcome and receipt.
func FromReceipt(row Row, p Plan) Result {
	res := Result{RowIndex: row.Index, RowStatus: row.Status}
	receipt, stepOK := row.receipt(p.IdentityStep)
	id, idErr := extractID(receipt, p.IDPath)
	switch row.Status {
	case "succeeded":
		switch {
		case p.IDPath == "":
			res.Verdict, res.Basis = VerdictMatched, BasisReceipt
			res.Reason = "destination accepted the record (receipt only; not read back)"
		case idErr != nil:
			res.Verdict, res.Basis = VerdictUnverifiable, BasisReceipt
			res.Reason = fmt.Sprintf("receipt of step %q has no destination id: %v", p.IdentityStep, idErr)
		default:
			res.Verdict, res.Basis, res.DestinationID = VerdictMatched, BasisReceipt, id
			res.Reason = "destination returned id " + id + " (receipt only; not read back)"
		}
	case "failed":
		if !stepOK && strings.Contains(row.Error, template.DuplicateRecordMarker) && len(receipt) > 0 {
			// The call created a record for a business key another row
			// holds: a duplicate exists at the destination.
			stepOK = true
		}
		if stepOK {
			// The record was created, but a later step of its chain failed.
			res.Verdict, res.Basis = VerdictMismatched, BasisReceipt
			if idErr == nil {
				res.DestinationID = id
			}
			res.Reason = fmt.Sprintf("step %q created the record but the row failed: %s", p.IdentityStep, excerpt(row.Error))
		} else if strings.Contains(row.Error, template.DuplicateKeyMessage) {
			res.Verdict, res.Basis = VerdictMissing, BasisOutcome
			res.Reason = "not sent: " + excerpt(row.Error)
		} else {
			res.Verdict, res.Basis = VerdictMissing, BasisOutcome
			res.Reason = "destination rejected the record: " + excerpt(row.Error)
		}
	case "blocked":
		res.Verdict, res.Basis = VerdictMissing, BasisOutcome
		res.Reason = "not sent: its parent record is not available: " + excerpt(row.Error)
	case "unresolved":
		res.Verdict, res.Basis = VerdictUnverifiable, BasisOutcome
		res.Reason = "destination outcome is unknown: " + excerpt(row.Error)
	case "pending", "running":
		res.Verdict, res.Basis = VerdictMissing, BasisOutcome
		res.Reason = "the record was never processed"
	case "skipped":
		if strings.HasPrefix(row.Error, template.DuplicateFirstWinsMessage) {
			// identity.onDuplicate first_wins: the business key is held by an
			// earlier record, which represents this source record.
			res.Verdict, res.Basis = VerdictMatched, BasisRelationship
			res.Reason = "already migrated under the same business key (first wins): " + excerpt(row.Error)
			break
		}
		res.Verdict, res.Basis = VerdictUnverifiable, BasisOutcome
		res.Reason = "the record was skipped; no destination outcome is recorded"
	default:
		res.Verdict, res.Basis = VerdictUnverifiable, BasisOutcome
		res.Reason = "unknown row status " + row.Status
	}
	return res
}

// WantsReadback reports whether the verification call applies to a row:
// rows whose effect exists (succeeded) or may exist (unresolved). Rejected
// and unprocessed rows have no effect to read.
func WantsReadback(row Row) bool {
	return row.Status == "succeeded" || row.Status == "unresolved"
}

// Observation is what one verification call saw.
type Observation struct {
	Method string
	URL    string
	// RenderErr: the request could not be built for this row (for example a
	// receipt without the id the URL needs). Nothing was sent.
	RenderErr error
	// Err: the call failed without an HTTP response.
	Err    error
	Status int
	Body   []byte
}

// FromReadback combines the receipt classification with a verification call.
func FromReadback(prior Result, row Row, p Plan, obs Observation) Result {
	res := prior
	res.Detail = map[string]any{"receiptVerdict": prior.Verdict, "receiptReason": prior.Reason}
	if obs.URL != "" {
		res.Detail["verify"] = map[string]any{"method": obs.Method, "url": obs.URL}
	}
	unknown := row.Status == "unresolved"
	switch {
	case obs.RenderErr != nil:
		if unknown {
			res.Reason = prior.Reason + "; verification could not be built: " + obs.RenderErr.Error()
			return res
		}
		res.Verdict, res.Basis = VerdictUnverifiable, BasisReadback
		res.Reason = "verification request could not be built: " + obs.RenderErr.Error()
		return res
	case obs.Err != nil:
		res.Verdict, res.Basis = VerdictUnverifiable, BasisReadback
		res.Reason = "verification call failed: " + obs.Err.Error()
		return res
	}
	res.HTTPStatus = obs.Status
	res.Basis = BasisReadback
	switch {
	case obs.Status == 404 || obs.Status == 410:
		res.Verdict = VerdictMissing
		res.Reason = fmt.Sprintf("not found at the destination (HTTP %d)", obs.Status)
		if unknown {
			res.Reason += "; the unknown outcome appears not applied"
		}
		return res
	case obs.Status < 200 || obs.Status >= 300:
		res.Verdict = VerdictUnverifiable
		res.Reason = fmt.Sprintf("verification returned HTTP %d", obs.Status)
		return res
	}

	v := p.Verify
	var doc any
	if v != nil && (v.FoundPath != "" || len(v.Compare) > 0) {
		parsed, err := oj.Parse(obs.Body)
		if err != nil {
			res.Verdict = VerdictUnverifiable
			res.Reason = "verification response is not JSON: " + err.Error()
			return res
		}
		doc = parsed
	}
	if v != nil && v.FoundPath != "" {
		found, ok := firstValue(doc, v.FoundPath)
		if !ok {
			res.Verdict = VerdictMissing
			res.Reason = fmt.Sprintf("verification response has no value at %s", v.FoundPath)
			if unknown {
				res.Reason += "; the unknown outcome appears not applied"
			}
			return res
		}
		if res.DestinationID == "" {
			res.DestinationID = stringify(found)
		}
	}

	var diffs []map[string]any
	if v != nil && len(v.Compare) > 0 {
		ctx := row.Context()
		checks := make([]map[string]any, 0, len(v.Compare))
		for _, c := range v.Compare {
			observed, hasObserved := firstValue(doc, c.Path)
			expected, hasExpected, err := template.ResolveValue(c.Expect, ctx)
			check := map[string]any{"path": c.Path}
			if hasObserved {
				check["observed"] = stringify(observed)
			}
			if err != nil {
				check["error"] = err.Error()
			} else if hasExpected {
				check["expected"] = expected
			}
			ok := err == nil && hasExpected == hasObserved && (!hasExpected || expected == stringify(observed))
			check["ok"] = ok
			checks = append(checks, check)
			if !ok {
				diffs = append(diffs, check)
			}
		}
		res.Detail["compare"] = checks
	}
	if len(diffs) > 0 {
		res.Verdict = VerdictMismatched
		paths := make([]string, len(diffs))
		for i, d := range diffs {
			paths[i] = d["path"].(string)
		}
		res.Reason = "destination record differs at " + strings.Join(paths, ", ")
		return res
	}
	if prior.Verdict == VerdictMismatched {
		// A failed later step stays a discrepancy even when the record reads back.
		res.Reason = prior.Reason + "; the record reads back"
		return res
	}
	res.Verdict = VerdictMatched
	if unknown {
		res.Reason = "outcome was unknown; verification found the record"
	} else {
		res.Reason = "verified at the destination"
	}
	return res
}

// CheckLinks compares the parent links a row was written with against the
// business-key map now (R10 + R11). A record linked to a parent whose
// confirmed destination id has since changed (latest_wins), or whose parent
// is no longer confirmed, is mismatched with basis "relationship". Only
// records that otherwise matched are checked; every result records the
// checked links in its detail.
func CheckLinks(res Result, row Row) Result {
	if len(row.Links) == 0 {
		return res
	}
	checks := make([]map[string]any, 0, len(row.Links))
	var bad []string
	for _, l := range row.Links {
		cur, ok := row.Parents[template.LookupRef{Entity: l.Entity, Key: l.Key}]
		check := map[string]any{"entity": l.Entity, "key": l.Key, "linked": l.DestinationID}
		switch {
		case !ok || cur.State == "":
			check["ok"] = false
			bad = append(bad, fmt.Sprintf("parent %s %q is no longer in the business-key map (linked %s)", l.Entity, l.Key, l.DestinationID))
		case cur.State != template.LookupConfirmed:
			check["ok"], check["state"] = false, cur.State
			bad = append(bad, fmt.Sprintf("parent %s %q is %s now (linked %s)", l.Entity, l.Key, cur.State, l.DestinationID))
		case cur.DestinationID != l.DestinationID:
			check["ok"], check["confirmed"] = false, cur.DestinationID
			bad = append(bad, fmt.Sprintf("parent %s %q links %s but the confirmed parent is now %s (job %d row %d)",
				l.Entity, l.Key, l.DestinationID, cur.DestinationID, cur.JobID, cur.RowIndex))
		default:
			check["ok"] = true
		}
		checks = append(checks, check)
	}
	if res.Detail == nil {
		res.Detail = map[string]any{}
	}
	res.Detail["links"] = checks
	if res.Verdict != VerdictMatched {
		return res
	}
	if len(bad) > 0 {
		res.Detail["priorVerdict"], res.Detail["priorReason"] = res.Verdict, res.Reason
		res.Verdict, res.Basis = VerdictMismatched, BasisRelationship
		res.Reason = strings.Join(bad, "; ")
		return res
	}
	res.Reason += fmt.Sprintf("; %d parent link(s) match the business-key map", len(row.Links))
	return res
}

// Counts summarizes a run.
type Counts struct {
	Expected     int64            `json:"expected"`
	Matched      int64            `json:"matched"`
	Missing      int64            `json:"missing"`
	Mismatched   int64            `json:"mismatched"`
	Unverifiable int64            `json:"unverifiable"`
	ByBasis      map[string]int64 `json:"byBasis"`
	Duplicates   int64            `json:"duplicateIds"`
	// SourceComplete is false when the job stopped before reading every
	// source record: records never admitted cannot be reconciled.
	SourceComplete bool   `json:"sourceComplete"`
	SourceNote     string `json:"sourceNote,omitempty"`
}

// Verdicts for a run.
const (
	RunClean         = "clean"
	RunDiscrepancies = "discrepancies"
)

// RunVerdict is clean only when every admitted record matched and the source
// was read in full. Unresolved or unverifiable rows prevent a clean sign-off.
func RunVerdict(c Counts) string {
	if c.Expected > 0 && c.SourceComplete && c.Matched == c.Expected &&
		c.Missing == 0 && c.Mismatched == 0 && c.Unverifiable == 0 {
		return RunClean
	}
	return RunDiscrepancies
}

func extractID(receipt json.RawMessage, path string) (string, error) {
	if path == "" {
		return "", fmt.Errorf("no idPath declared")
	}
	if len(receipt) == 0 {
		return "", fmt.Errorf("no receipt recorded")
	}
	doc, err := oj.Parse(receipt)
	if err != nil {
		return "", fmt.Errorf("receipt is not JSON")
	}
	v, ok := firstValue(doc, path)
	if !ok {
		return "", fmt.Errorf("nothing at %s", path)
	}
	s := stringify(v)
	if s == "" {
		return "", fmt.Errorf("empty value at %s", path)
	}
	return s, nil
}

// firstValue returns the first non-null match of a JSONPath.
func firstValue(doc any, path string) (any, bool) {
	if doc == nil {
		return nil, false
	}
	expr, err := jp.ParseString(path)
	if err != nil {
		return nil, false
	}
	for _, v := range expr.Get(doc) {
		if v != nil {
			return v, true
		}
	}
	return nil, false
}

func stringify(v any) string {
	switch t := v.(type) {
	case nil:
		return ""
	case string:
		return t
	case float64, int64, int, bool:
		return fmt.Sprint(t)
	default:
		b, err := json.Marshal(t)
		if err != nil {
			return fmt.Sprint(t)
		}
		return string(b)
	}
}

func excerpt(s string) string {
	s = strings.TrimSpace(s)
	if s == "" {
		return "no error recorded"
	}
	if len(s) > 300 {
		return s[:300] + "…"
	}
	return s
}
