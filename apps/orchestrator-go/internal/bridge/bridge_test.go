package bridge

import (
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/stretchr/testify/require"
	enums "go.temporal.io/api/enums/v1"
	"go.temporal.io/sdk/temporal"
)

func TestExecuteOnlyRunsReadOnlyWorkflows(t *testing.T) {
	srv := NewServer(nil, "tok", slog.Default(), nil).Handler()
	for _, body := range []string{
		`{"workflowId":"x","workflowType":"MigrationWorkflow","input":{}}`,
		`{"workflowId":"x","workflowType":"PreflightWorkflow","input":{}}`,
		`{"workflowType":"PreviewWorkflow","input":{}}`,
	} {
		req := httptest.NewRequest(http.MethodPost, "/v1/workflows/execute", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer tok")
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		require.Equal(t, http.StatusBadRequest, rec.Code, body)
	}

	req := httptest.NewRequest(http.MethodPost, "/v1/workflows/execute", strings.NewReader(`{}`))
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	require.Equal(t, http.StatusUnauthorized, rec.Code)
}

func TestRootCauseExplainsMissingTransformWorker(t *testing.T) {
	err := fmt.Errorf("python payload eval: %w",
		temporal.NewTimeoutError(enums.TIMEOUT_TYPE_SCHEDULE_TO_START, nil))
	require.Contains(t, rootCause(err), "transform worker unavailable")
	require.Equal(t, "boom", rootCause(errors.New("boom")))
	require.False(t, isTimeout(errors.New("boom")))
}
