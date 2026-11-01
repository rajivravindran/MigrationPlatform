package activities

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"

	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/oauth2cc"
)

// DestinationProbe is a "Test connection" request (POST /destinations/test):
// the destination as a designer has it, before any job runs.
type DestinationProbe struct {
	URL     string            `json:"url"`
	Method  string            `json:"method,omitempty"`
	Headers map[string]string `json:"headers,omitempty"`
	Auth    *DestinationAuth  `json:"auth,omitempty"`
}

// ProbeResult is what Test connection reports. It never carries a secret
// or a token.
type ProbeResult struct {
	OK      bool           `json:"ok"`
	Status  int            `json:"status"`
	Message string         `json:"message"`
	Details map[string]any `json:"details,omitempty"`
}

const probeTimeout = 15 * time.Second

// TestDestination checks that a destination is reachable and accepts its
// credentials without creating anything there. OAuth2 destinations run the
// token request only. Other destinations get a HEAD (GET when HEAD is not
// allowed) with their auth header, through the same egress-guarded client
// as real calls.
func (a *Activities) TestDestination(ctx context.Context, orgID int64, p DestinationProbe) (ProbeResult, error) {
	if orgID <= 0 {
		return ProbeResult{}, errors.New("orgId is required")
	}
	u, err := url.Parse(p.URL)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" {
		return ProbeResult{Message: "url must be an absolute http(s) URL"}, nil
	}
	if u.User != nil {
		return ProbeResult{Message: "url must not embed credentials; use auth with a destination secret"}, nil
	}
	ctx, cancel := context.WithTimeout(ctx, probeTimeout)
	defer cancel()
	scope := secretScope{OrgID: orgID}

	if p.Auth.isOAuth2() {
		return a.probeToken(ctx, scope, p.Auth), nil
	}
	var authHeaders map[string]string
	if p.Auth != nil && p.Auth.Type != "" {
		authHeaders, err = a.authHeaders(ctx, scope, p.Auth)
		if err != nil {
			return ProbeResult{Message: probeError(err)}, nil
		}
	}

	client := *a.d.HTTP
	client.Timeout = probeTimeout
	// Report a redirect as it is instead of following it.
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }

	status, method, err := a.probeRequest(ctx, &client, http.MethodHead, p, authHeaders)
	if err == nil && (status == http.StatusMethodNotAllowed || status == http.StatusNotImplemented) {
		status, method, err = a.probeRequest(ctx, &client, http.MethodGet, p, authHeaders)
	}
	details := map[string]any{"method": method, "host": u.Host}
	if err != nil {
		return ProbeResult{Message: "could not reach the destination: " + redactAuth(transportError(err), authHeaders), Details: details}, nil
	}
	res := ProbeResult{Status: status, Details: details}
	switch {
	case status >= 200 && status < 400, status == http.StatusNotFound, status == http.StatusMethodNotAllowed:
		res.OK = true
		res.Message = fmt.Sprintf("Reachable, credentials accepted (status %d)", status)
		if p.Auth == nil || p.Auth.Type == "" {
			res.Message = fmt.Sprintf("Reachable (status %d); no authentication configured", status)
		}
	case status == http.StatusUnauthorized, status == http.StatusForbidden:
		res.Message = fmt.Sprintf("Credentials rejected (status %d)", status)
	default:
		res.Message = fmt.Sprintf("Destination responded with status %d", status)
	}
	return res, nil
}

func (a *Activities) probeRequest(ctx context.Context, client *http.Client, method string, p DestinationProbe, authHeaders map[string]string) (int, string, error) {
	req, err := http.NewRequestWithContext(ctx, method, p.URL, nil)
	if err != nil {
		return 0, method, err
	}
	for k, v := range p.Headers {
		req.Header.Set(k, v)
	}
	for k, v := range authHeaders {
		req.Header.Set(k, v)
	}
	resp, err := client.Do(req)
	if err != nil {
		metrics.DestinationRequests.WithLabelValues("probe", "transport").Inc()
		return 0, method, err
	}
	defer resp.Body.Close()
	metrics.DestinationRequests.WithLabelValues("probe", metrics.StatusClass(resp.StatusCode)).Inc()
	_, _ = io.Copy(io.Discard, io.LimitReader(resp.Body, 64<<10))
	return resp.StatusCode, method, nil
}

// probeToken runs one uncached token request and reports its result.
func (a *Activities) probeToken(ctx context.Context, scope secretScope, auth *DestinationAuth) ProbeResult {
	details := map[string]any{"tokenRequest": true}
	if u, err := url.Parse(auth.TokenURL); err == nil {
		details["host"] = u.Host
	}
	if err := checkAuth(auth); err != nil {
		return ProbeResult{Message: probeError(err), Details: details}
	}
	sec, err := a.secrets.destinationSecret(ctx, scope, auth.SecretRef)
	if err != nil {
		return ProbeResult{Message: probeError(err), Details: details}
	}
	tok, err := a.oauth().Fetch(ctx, oauthConfig(auth, sec.Value))
	if err != nil {
		res := ProbeResult{Message: err.Error(), Details: details}
		var oerr *oauth2cc.Error
		if errors.As(err, &oerr) {
			res.Status = oerr.Status
			if oerr.Code != "" {
				details["error"] = oerr.Code
			}
		}
		return res
	}
	details["tokenType"] = tok.TokenType
	if tok.ExpiresIn > 0 {
		details["expiresIn"] = tok.ExpiresIn
	}
	if tok.Scope != "" {
		details["scope"] = tok.Scope
	}
	msg := fmt.Sprintf("OAuth2 token request succeeded (status %d)", tok.Status)
	if tok.ExpiresIn > 0 {
		msg += fmt.Sprintf("; token valid for %d s", tok.ExpiresIn)
	}
	return ProbeResult{OK: true, Status: tok.Status, Message: msg, Details: details}
}

// probeError is the user-facing text of an auth resolution error.
func probeError(err error) string {
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		return strings.Replace(appErr.Message(), "this job's organization", "this organization", 1)
	}
	return err.Error()
}

// transportError describes a failed request without repeating the URL.
func transportError(err error) string {
	var uerr *url.Error
	if errors.As(err, &uerr) {
		err = uerr.Err
	}
	if errors.Is(err, context.DeadlineExceeded) {
		return "timed out"
	}
	return err.Error()
}
