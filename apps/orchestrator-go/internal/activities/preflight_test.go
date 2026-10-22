package activities

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/preflight"
)

func writeSource(t *testing.T, name, body string) string {
	t.Helper()
	p := filepath.Join(t.TempDir(), name)
	require.NoError(t, os.WriteFile(p, []byte(body), 0o600))
	return p
}

func scan(t *testing.T, kind, name, body string, spec preflight.Spec) preflight.Summary {
	t.Helper()
	cfg := connectors.Config{Kind: kind, Config: map[string]any{"path": writeSource(t, name, body)}}
	s, err := ScanSource(context.Background(), cfg, spec, nil)
	require.NoError(t, err)
	return s
}

func kinds(s preflight.Summary) map[string][]preflight.Issue {
	out := map[string][]preflight.Issue{}
	for _, is := range s.Issues {
		out[is.Kind] = append(out[is.Kind], is)
	}
	return out
}

func TestScanSourceCSVReportsEveryProblemWithRowAndLine(t *testing.T) {
	csv := "id,email,amount\n" +
		"1,a@x.test,10.5\n" +
		"2,,abc\n" +
		"3,\"broken \"quote,1\n" +
		"4,d@x.test\n" +
		"5,e@x.test,7\n"
	s := scan(t, "csv", "in.csv", csv, preflight.Spec{
		Fields:     []preflight.Field{{Name: "id", Type: "integer"}, {Name: "email", Type: "string"}, {Name: "amount", Type: "number"}},
		Required:   []string{"email"},
		Referenced: []string{"email", "country"},
	})
	require.EqualValues(t, 5, s.Records)
	require.EqualValues(t, 1, s.ParseErrors)
	require.False(t, s.ParseStopped, "CSV keeps scanning after a bad quote")
	require.EqualValues(t, 3, s.IngestStopsAtRow, "a job stops at the first parse error")
	require.EqualValues(t, 3, s.RowsWithErrors)

	k := kinds(s)
	require.Len(t, k[preflight.KindParseError], 1)
	require.EqualValues(t, 3, k[preflight.KindParseError][0].Row)
	require.EqualValues(t, 4, k[preflight.KindParseError][0].Line)
	require.EqualValues(t, 2, k[preflight.KindRequiredEmpty][0].Row)
	require.EqualValues(t, 3, k[preflight.KindRequiredEmpty][0].Line)
	require.Equal(t, "amount", k[preflight.KindTypeMismatch][0].Field)
	require.EqualValues(t, 4, k[preflight.KindRaggedRow][0].Row)
	require.Equal(t, "country", k[preflight.KindMissingColumn][0].Field)
	require.Equal(t, []string{"country"}, s.Columns.Missing)
	require.Equal(t, "all 5 records", s.Coverage.Structural)
}

func TestScanSourceJSONStopsAtFatalError(t *testing.T) {
	s := scan(t, "json", "in.json", `[{"id":1},{"id":"x"},{"id":3,}]`, preflight.Spec{
		Fields: []preflight.Field{{Name: "id", Type: "integer"}},
	})
	require.EqualValues(t, 3, s.Records)
	require.True(t, s.ParseStopped)
	require.EqualValues(t, 3, s.IngestStopsAtRow)
	k := kinds(s)
	require.EqualValues(t, 2, k[preflight.KindTypeMismatch][0].Row)
	require.Contains(t, k[preflight.KindParseError][0].Message, "cannot be read past this point")
}

func TestScanSourceReadsJSONLinesLikeAJob(t *testing.T) {
	s := scan(t, "json", "in.jsonl", "{\"id\":1}\n{\"id\":\"x\"}\n", preflight.Spec{
		Fields: []preflight.Field{{Name: "id", Type: "integer"}},
	})
	require.False(t, s.ParseStopped)
	require.EqualValues(t, 2, s.Records)
	require.EqualValues(t, 2, kinds(s)[preflight.KindTypeMismatch][0].Row)

	bad := scan(t, "json", "in.json", `"just a string"`, preflight.Spec{})
	require.True(t, bad.ParseStopped)
	require.Contains(t, kinds(bad)[preflight.KindParseError][0].Message, "JSON Lines")
}

func TestScanSourceXMLRecordsHaveLines(t *testing.T) {
	xml := "<rows>\n<record><id>1</id></record>\n<record><id>two</id></record>\n</rows>\n"
	s := scan(t, "xml", "in.xml", xml, preflight.Spec{Fields: []preflight.Field{{Name: "id", Type: "integer"}}})
	require.EqualValues(t, 2, s.Records)
	mismatch := kinds(s)[preflight.KindTypeMismatch]
	require.Len(t, mismatch, 1)
	require.EqualValues(t, 2, mismatch[0].Row)
	require.EqualValues(t, 3, mismatch[0].Line)
}

func TestScanSourceEmptyFileIsAWarning(t *testing.T) {
	s := scan(t, "csv", "in.csv", "id\n", preflight.Spec{Fields: []preflight.Field{{Name: "id", Type: "string"}}})
	require.EqualValues(t, 0, s.Records)
	require.Len(t, kinds(s)[preflight.KindEmptySource], 1)
}
