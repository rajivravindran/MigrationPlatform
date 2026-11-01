package bridge

import (
	"context"
	"encoding/json"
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

func TestDestinationTestRoute(t *testing.T) {
	var gotOrg int64
	var gotDest string
	srv := NewServer(nil, "tok", slog.Default(), nil).WithDestinationTest(
		func(_ context.Context, org int64, dest json.RawMessage) (any, error) {
			gotOrg, gotDest = org, string(dest)
			return map[string]any{"ok": false, "status": 401, "message": "Credentials rejected (status 401)"}, nil
		}).Handler()
	call := func(body string, token string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodPost, "/v1/destinations/test", strings.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+token)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		return rec
	}
	require.Equal(t, http.StatusUnauthorized, call(`{"orgId":1,"destination":{}}`, "wrong").Code)
	require.Equal(t, http.StatusBadRequest, call(`{"destination":{"url":"https://x"}}`, "tok").Code)
	rec := call(`{"orgId":7,"destination":{"url":"https://x"}}`, "tok")
	require.Equal(t, http.StatusOK, rec.Code)
	require.Equal(t, int64(7), gotOrg)
	require.JSONEq(t, `{"url":"https://x"}`, gotDest)
	require.JSONEq(t, `{"ok":false,"status":401,"message":"Credentials rejected (status 401)"}`, rec.Body.String())
}
