package preflight

import (
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/template"
)

func TestTypeProblemUsesStrictSamplingRules(t *testing.T) {
	ok := map[string][]any{
		"integer":  {"42", "-7", float64(3)},
		"number":   {"4.5", "1e3", float64(2.5)},
		"boolean":  {"true", "FALSE", "0", "1", true},
		"datetime": {"2024-01-31", "2024-01-31T10:00:00Z"},
		"string":   {"anything", float64(1)},
	}
	for typ, values := range ok {
		for _, v := range values {
			require.Empty(t, TypeProblem(typ, v), "%s %v", typ, v)
		}
	}
	bad := map[string][]any{
		"integer":  {"4.5", "N/A", float64(2.5), true},
		"number":   {"abc", true},
		"boolean":  {"yes", "y", float64(1)},
		"datetime": {"31/01/2024", "2024-13-01", float64(1)},
	}
	for typ, values := range bad {
		for _, v := range values {
			require.NotEmpty(t, TypeProblem(typ, v), "%s %v", typ, v)
		}
	}
}

func TestSpecFromTemplateCollectsRequiredAndReferencedFields(t *testing.T) {
	tpl := template.RuleTemplate{
		Source: template.Source{
			Type:    "csv",
			Schema:  []template.SourceField{{Name: "id", Type: "integer"}, {Name: "email", Type: "string"}},
			Options: map[string]any{"required": []any{"id"}},
		},
		Preprocess: []template.PreprocessStep{{ID: "p", Field: "full_name", Fn: "python"}},
		Steps: []template.Step{
			{Name: "a", Mapping: map[string]any{"payload": map[string]any{
				"email": map[string]any{"$from": "email"},
				"name":  map[string]any{"$from": "full_name"},
			}}, Destination: template.Destination{URL: "https://x/{region}", PathParams: map[string]any{"region": map[string]any{"$from": "region"}}}},
		},
	}
	spec := SpecFromTemplate(tpl)
	require.Equal(t, []string{"id"}, spec.Required)
	// full_name is produced by preprocessing, so it is not a source column.
	require.Equal(t, []string{"email", "region"}, spec.Referenced)
}

func TestCheckerReportsRowAndColumnProblems(t *testing.T) {
	c := NewChecker(Spec{
		Fields:     []Field{{Name: "id", Type: "integer"}, {Name: "email", Type: "string"}, {Name: "joined", Type: "datetime"}},
		Required:   []string{"id"},
		Referenced: []string{"email", "region"},
	})
	c.Header([]string{"id", "email", "joined", "notes"})

	require.Empty(t, c.Record(1, 2, map[string]any{"id": "1", "email": "a@x", "joined": "2024-01-01", "notes": ""}, 4))

	issues := c.Record(2, 3, map[string]any{"id": "", "email": "b@x", "joined": "yesterday"}, 3)
	kinds := map[string]Issue{}
	for _, is := range issues {
		kinds[is.Kind] = is
		require.EqualValues(t, 2, is.Row)
		require.EqualValues(t, 3, is.Line)
	}
	require.Contains(t, kinds, KindRaggedRow)
	require.Equal(t, "id", kinds[KindRequiredEmpty].Field)
	require.Equal(t, "joined", kinds[KindTypeMismatch].Field)

	rep, colIssues := c.Columns()
	require.Equal(t, []string{"region"}, rep.Missing)
	require.Equal(t, []string{"notes"}, rep.Extra)
	require.Len(t, colIssues, 2)
	require.Equal(t, SeverityError, colIssues[0].Severity, "a mapped column that is absent is an error")
	require.Equal(t, SeverityWarning, colIssues[1].Severity)
}

func TestCheckerInfersColumnsForRecordFormats(t *testing.T) {
	c := NewChecker(Spec{Fields: []Field{{Name: "id", Type: "integer"}, {Name: "name", Type: "string"}}})
	require.Empty(t, c.Record(1, 0, map[string]any{"id": float64(1)}, -1))
	require.Empty(t, c.Record(2, 0, map[string]any{"id": float64(2), "extra": true}, -1))
	rep, issues := c.Columns()
	require.Equal(t, []string{"extra", "id"}, rep.Present)
	require.Equal(t, []string{"name"}, rep.Missing)
	require.Len(t, issues, 2)
	require.Equal(t, SeverityWarning, issues[0].Severity, "declared-only column is a warning")
}

func TestSummaryBoundsIssuesButKeepsCounts(t *testing.T) {
	s := NewSummary()
	for i := 0; i < MaxIssues+10; i++ {
		s.Add(Issue{Kind: KindTypeMismatch, Severity: SeverityError, Row: int64(i + 1)})
	}
	s.Add(Issue{Kind: KindExtraColumn, Severity: SeverityWarning})
	require.Len(t, s.Issues, MaxIssues)
	require.True(t, s.IssuesTruncated)
	require.EqualValues(t, MaxIssues+10, s.IssueCounts[KindTypeMismatch])
	require.EqualValues(t, 1, s.Warnings)
	s.Finalize()
	require.Equal(t, "failed", s.Verdict)

	clean := NewSummary()
	clean.Finalize()
	require.Equal(t, "passed", clean.Verdict)
}
