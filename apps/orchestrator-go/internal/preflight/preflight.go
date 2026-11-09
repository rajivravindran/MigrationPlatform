// Package preflight holds the pure checks and the summary model used by the
// preview and full-source preflight workflows. Nothing here performs IO, so
// the same code runs inside activities (structural scan) and workflow code
// (aggregating mapping/Python evaluation) deterministically.
package preflight

import (
	"fmt"
	"math"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/migration-platform/orchestrator/internal/template"
)

// Issue kinds. Keep in sync with docs/sampling.md#preflight.
const (
	KindParseError       = "parse_error"
	KindMissingColumn    = "missing_column"
	KindExtraColumn      = "extra_column"
	KindRaggedRow        = "ragged_row"
	KindRequiredEmpty    = "required_empty"
	KindTypeMismatch     = "type_mismatch"
	KindPreprocessError  = "preprocess_error"
	KindPythonError      = "python_error"
	KindMappingError     = "mapping_error"
	KindDestinationError = "destination_error"
	KindIngestStopped    = "ingest_stopped"
	KindEmptySource      = "empty_source"

	SeverityError   = "error"
	SeverityWarning = "warning"
)

// MaxIssues bounds the issue list stored in a summary; counts stay exact.
const MaxIssues = 500

// Issue is one actionable finding. Row is the 1-based data record number
// (0 for file-level findings); Line is the 1-based physical line where the
// record starts, when the format has lines (CSV).
type Issue struct {
	Kind     string `json:"kind"`
	Severity string `json:"severity"`
	Row      int64  `json:"row,omitempty"`
	Line     int64  `json:"line,omitempty"`
	Field    string `json:"field,omitempty"`
	Step     string `json:"step,omitempty"`
	Message  string `json:"message"`
}

// Field is a declared source column.
type Field struct {
	Name string `json:"name"`
	Type string `json:"type"`
}

// Spec is what the structural checks need from a template.
type Spec struct {
	SourceType string  `json:"source_type"`
	Fields     []Field `json:"fields"`
	// Required columns must be present and non-empty in every record
	// (template source.options.required).
	Required []string `json:"required,omitempty"`
	// Referenced columns are read by $from bindings that preprocessing does
	// not produce; a file without them cannot render the mapping.
	Referenced []string `json:"referenced,omitempty"`
}

// SpecFromTemplate derives the check specification from a rule template.
func SpecFromTemplate(tpl template.RuleTemplate) Spec {
	spec := Spec{SourceType: tpl.Source.Type}
	for _, f := range tpl.Source.Schema {
		spec.Fields = append(spec.Fields, Field{Name: f.Name, Type: f.Type})
	}
	if req, ok := tpl.Source.Options["required"].([]any); ok {
		for _, r := range req {
			if s, ok := r.(string); ok && s != "" {
				spec.Required = append(spec.Required, s)
			}
		}
	}
	produced := map[string]bool{}
	for _, p := range tpl.Preprocess {
		produced[p.Field] = true
	}
	refs := map[string]bool{}
	for _, step := range tpl.ExecutionSteps() {
		collectFromRefs(step.PayloadTemplate(), refs)
		d := step.Destination
		collectFromRefs(d.PathParams, refs)
		collectFromRefs(d.QueryParams, refs)
		collectFromRefs(d.Headers, refs)
	}
	for name := range refs {
		if !produced[name] {
			spec.Referenced = append(spec.Referenced, name)
		}
	}
	sort.Strings(spec.Referenced)
	return spec
}

func collectFromRefs(v any, out map[string]bool) {
	switch x := v.(type) {
	case map[string]any:
		if f, ok := x["$from"].(string); ok {
			out[f] = true
			return
		}
		for _, vv := range x {
			collectFromRefs(vv, out)
		}
	case []any:
		for _, vv := range x {
			collectFromRefs(vv, out)
		}
	}
}

// ColumnReport compares the columns present in the source with the template.
type ColumnReport struct {
	Declared []string `json:"declared"`
	Present  []string `json:"present"`
	Missing  []string `json:"missing"`
	Extra    []string `json:"extra"`
}

// Checker runs the per-record structural checks of a full-source scan.
type Checker struct {
	spec     Spec
	types    map[string]string
	required map[string]bool
	header   []string
	seen     map[string]bool
}

func NewChecker(spec Spec) *Checker {
	c := &Checker{spec: spec, types: map[string]string{}, required: map[string]bool{}, seen: map[string]bool{}}
	for _, f := range spec.Fields {
		c.types[f.Name] = f.Type
	}
	for _, r := range spec.Required {
		c.required[r] = true
	}
	return c
}

// Header records a CSV header row.
func (c *Checker) Header(cols []string) {
	c.header = append([]string(nil), cols...)
	for _, col := range cols {
		c.seen[col] = true
	}
}

// Record checks one parsed record. fieldCount is the number of raw CSV
// fields (ignored for other formats when negative).
func (c *Checker) Record(row, line int64, data map[string]any, fieldCount int) []Issue {
	var issues []Issue
	if c.header != nil && fieldCount >= 0 && fieldCount != len(c.header) {
		issues = append(issues, Issue{
			Kind: KindRaggedRow, Severity: SeverityError, Row: row, Line: line,
			Message: fmt.Sprintf("record has %d fields but the header has %d; values will be misaligned or land in generated colN keys", fieldCount, len(c.header)),
		})
	}
	if c.header == nil {
		for k := range data {
			c.seen[k] = true
		}
	}
	for _, name := range c.spec.Required {
		if isEmpty(data[name]) {
			issues = append(issues, Issue{
				Kind: KindRequiredEmpty, Severity: SeverityError, Row: row, Line: line, Field: name,
				Message: fmt.Sprintf("required field %q is empty", name),
			})
		}
	}
	// Deterministic order for stable summaries.
	for _, f := range c.spec.Fields {
		v, ok := data[f.Name]
		if !ok || isEmpty(v) {
			continue
		}
		if msg := TypeProblem(f.Type, v); msg != "" {
			issues = append(issues, Issue{
				Kind: KindTypeMismatch, Severity: SeverityError, Row: row, Line: line, Field: f.Name,
				Message: msg,
			})
		}
	}
	return issues
}

// Columns returns the column comparison and file-level issues once the scan
// is complete (or as far as it got). Declared or required columns that never
// appear are warnings; columns the mapping reads are errors.
func (c *Checker) Columns() (ColumnReport, []Issue) {
	rep := ColumnReport{Declared: []string{}, Present: []string{}, Missing: []string{}, Extra: []string{}}
	declared := map[string]bool{}
	for _, f := range c.spec.Fields {
		rep.Declared = append(rep.Declared, f.Name)
		declared[f.Name] = true
	}
	if c.header != nil {
		rep.Present = append(rep.Present, c.header...)
	} else {
		for k := range c.seen {
			rep.Present = append(rep.Present, k)
		}
		sort.Strings(rep.Present)
	}
	referenced := map[string]bool{}
	for _, r := range c.spec.Referenced {
		referenced[r] = true
	}
	wanted := map[string]bool{}
	var names []string
	for _, n := range append(append(append([]string{}, rep.Declared...), c.spec.Referenced...), c.spec.Required...) {
		if !wanted[n] {
			wanted[n] = true
			names = append(names, n)
		}
	}
	var issues []Issue
	for _, n := range names {
		if c.seen[n] {
			continue
		}
		rep.Missing = append(rep.Missing, n)
		sev, why := SeverityWarning, "is declared in the template source schema"
		switch {
		case referenced[n]:
			sev, why = SeverityError, "is read by the mapping ($from)"
		case c.required[n]:
			sev, why = SeverityError, "is required"
		}
		issues = append(issues, Issue{Kind: KindMissingColumn, Severity: sev, Field: n,
			Message: fmt.Sprintf("column %q %s but is not in the source", n, why)})
	}
	for _, p := range rep.Present {
		if !wanted[p] {
			rep.Extra = append(rep.Extra, p)
		}
	}
	if len(rep.Extra) > 0 {
		issues = append(issues, Issue{Kind: KindExtraColumn, Severity: SeverityWarning,
			Message: fmt.Sprintf("source has %d column(s) the template does not declare or map: %s", len(rep.Extra), joinLimited(rep.Extra, 20))})
	}
	return rep, issues
}

func joinLimited(items []string, n int) string {
	if len(items) <= n {
		return strings.Join(items, ", ")
	}
	return strings.Join(items[:n], ", ") + fmt.Sprintf(", … (%d more)", len(items)-n)
}

func isEmpty(v any) bool {
	switch x := v.(type) {
	case nil:
		return true
	case string:
		return strings.TrimSpace(x) == ""
	}
	return false
}

var dateOnly = regexp.MustCompile(`^\d{4}-\d{2}-\d{2}$`)

// TypeProblem returns a message when v does not conform to the declared
// source type, using the same strict rules as the API's sample inference
// (docs/sampling.md#type-inference-rules). Empty values are not checked.
func TypeProblem(declared string, v any) string {
	bad := func() string {
		return fmt.Sprintf("value %s is not a valid %s", quoteValue(v), declared)
	}
	switch declared {
	case "", "string", "object":
		return ""
	case "integer":
		switch x := v.(type) {
		case float64:
			if x != math.Trunc(x) {
				return bad()
			}
			return ""
		case string:
			if _, err := strconv.ParseInt(strings.TrimSpace(x), 10, 64); err != nil {
				return bad()
			}
			return ""
		}
		return bad()
	case "number":
		switch x := v.(type) {
		case float64:
			return ""
		case string:
			if _, err := strconv.ParseFloat(strings.TrimSpace(x), 64); err != nil {
				return bad()
			}
			return ""
		}
		return bad()
	case "boolean":
		switch x := v.(type) {
		case bool:
			return ""
		case string:
			switch strings.ToLower(strings.TrimSpace(x)) {
			case "true", "false", "0", "1":
				return ""
			}
		}
		return bad()
	case "datetime":
		s, ok := v.(string)
		if !ok {
			return bad()
		}
		s = strings.TrimSpace(s)
		if _, err := time.Parse(time.RFC3339, s); err == nil {
			return ""
		}
		if dateOnly.MatchString(s) {
			if _, err := time.Parse("2006-01-02", s); err == nil {
				return ""
			}
		}
		return bad()
	}
	return ""
}

func quoteValue(v any) string {
	s := fmt.Sprint(v)
	if str, ok := v.(string); ok {
		s = str
	}
	if len(s) > 60 {
		s = s[:60] + "…"
	}
	return strconv.Quote(s)
}

// Summary is the persisted result of a preflight. Counts are exact; Issues
// keeps the first MaxIssues findings in scan order.
type Summary struct {
	Verdict string `json:"verdict"`
	// Records is every data record read by the structural scan, including
	// records that failed to parse.
	Records     int64 `json:"records"`
	ParseErrors int64 `json:"parse_errors"`
	// ParseStopped: a fatal parse error ended the structural scan early
	// (JSON/XML cannot resynchronise); later records were not checked.
	ParseStopped bool `json:"parse_stopped"`
	// IngestStopsAtRow is the 1-based record at which a real job would stop
	// reading the source (first parse error); 0 when it reads to the end.
	IngestStopsAtRow int64 `json:"ingest_stops_at_row,omitempty"`
	// RowsWithErrors counts records with structural errors.
	RowsWithErrors int64 `json:"rows_with_errors"`
	// Evaluated rows went through preprocessing and mapping exactly as a job
	// would render them; EvaluatedWithErrors of them produced an error.
	Evaluated           int64            `json:"evaluated"`
	EvaluatedWithErrors int64            `json:"evaluated_with_errors"`
	EvaluationLimit     int64            `json:"evaluation_limit,omitempty"`
	Errors              int64            `json:"errors"`
	Warnings            int64            `json:"warnings"`
	IssueCounts         map[string]int64 `json:"issue_counts"`
	Issues              []Issue          `json:"issues"`
	IssuesTruncated     bool             `json:"issues_truncated"`
	Columns             *ColumnReport    `json:"columns,omitempty"`
	SourceVersion       string           `json:"source_version,omitempty"`
	Coverage            Coverage         `json:"coverage"`
}

// Coverage states what was and was not validated, so a partial check is
// never mistaken for a whole-file pass.
type Coverage struct {
	Structural  string   `json:"structural"`
	Evaluation  string   `json:"evaluation"`
	Unvalidated []string `json:"unvalidated"`
}

func NewSummary() Summary {
	return Summary{IssueCounts: map[string]int64{}, Issues: []Issue{}, Coverage: Coverage{Unvalidated: []string{}}}
}

// Add records issues, updating counts and the bounded list.
func (s *Summary) Add(issues ...Issue) {
	if s.IssueCounts == nil {
		s.IssueCounts = map[string]int64{}
	}
	for _, is := range issues {
		s.IssueCounts[is.Kind]++
		if is.Severity == SeverityError {
			s.Errors++
		} else {
			s.Warnings++
		}
		if len(s.Issues) < MaxIssues {
			s.Issues = append(s.Issues, is)
		} else {
			s.IssuesTruncated = true
		}
	}
}

// Merge folds another summary's issues and counts into s (issues after s's
// own, still bounded).
func (s *Summary) Merge(o Summary) {
	if s.IssueCounts == nil {
		s.IssueCounts = map[string]int64{}
	}
	for k, v := range o.IssueCounts {
		s.IssueCounts[k] += v
	}
	s.Errors += o.Errors
	s.Warnings += o.Warnings
	for _, is := range o.Issues {
		if len(s.Issues) < MaxIssues {
			s.Issues = append(s.Issues, is)
		} else {
			s.IssuesTruncated = true
		}
	}
	if o.IssuesTruncated {
		s.IssuesTruncated = true
	}
}

// Finalize sets the verdict.
func (s *Summary) Finalize() {
	switch {
	case s.Errors > 0:
		s.Verdict = "failed"
	case s.Warnings > 0:
		s.Verdict = "warnings"
	default:
		s.Verdict = "passed"
	}
}

// HasErrors reports whether any issue in the slice is an error.
func HasErrors(issues []Issue) bool {
	for _, i := range issues {
		if i.Severity == SeverityError {
			return true
		}
	}
	return false
}
