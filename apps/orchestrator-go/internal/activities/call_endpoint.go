package activities

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptrace"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"github.com/ohler55/ojg/jp"
	"github.com/ohler55/ojg/oj"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/oauth2cc"
	"github.com/migration-platform/orchestrator/internal/security"
	"github.com/migration-platform/orchestrator/internal/template"
)

// CallEndpointInput carries the per-row, fully-rendered HTTP request. URL,
// Headers and IdempotencyKey are computed by the workflow (see
// template.RenderDestination). Credentials are never part of it: Auth names
// a secret that the activity resolves for the job's organization.
type CallEndpointInput struct {
	JobID             int64             `json:"jobId"`
	RowIndex          int64             `json:"rowIndex"`
	StepIndex         int               `json:"stepIndex,omitempty"`
	StepName          string            `json:"stepName,omitempty"`
	Method            string            `json:"method"`
	URL               string            `json:"url"`
	Headers           map[string]string `json:"headers,omitempty"`
	Payload           map[string]any    `json:"payload"`
	HasBody           bool              `json:"hasBody,omitempty"`
	IdempotencyKey    string            `json:"idempotencyKey,omitempty"`
	IdempotencyHeader string            `json:"idempotencyHeader,omitempty"`
	RetryAttempts     int               `json:"retryAttempts,omitempty"`

	// DeliveryMode is the destination's policy for unknown outcomes; empty
	// uses the default for Method (ADR 0003).
	DeliveryMode   string           `json:"deliveryMode,omitempty"`
	RetentionHours int              `json:"retentionHours,omitempty"`
	Lookup         *RenderedLookup  `json:"lookup,omitempty"`
	Auth           *DestinationAuth `json:"auth,omitempty"`
	// Resend re-applies an operation that already succeeded (from-start
	// retry); ConfirmNotApplied lets an unresolved operation be sent.
	Resend            bool `json:"resend,omitempty"`
	ConfirmNotApplied bool `json:"confirmNotApplied,omitempty"`
	// DecisionGeneration scopes Resend/ConfirmNotApplied to one operator
	// decision (the retry workflow's first run id): consumed on the first
	// send, replayed on redelivery (principal review F1).
	DecisionGeneration string `json:"decisionGeneration,omitempty"`
	// Quota is the destination's declared shared quota; nil uses the
	// deployment default (see destination_quota.go).
	Quota *QuotaRef `json:"quota,omitempty"`
	// Identity is set on the template's identity step: the attempt claims
	// the row's business key and a confirmed receipt maps it (ADR 0009).
	Identity *RowIdentity `json:"identity,omitempty"`
	// Crypto lists the request's $crypto values (BL-005): Payload, URL and
	// Headers carry a marker for each; the activity resolves the key and
	// computes the result (see crypto.go). Never a key or a decrypted value.
	Crypto []template.CryptoSlot `json:"crypto,omitempty"`

	// intentKey is set in-process (never serialized) when $crypto values
	// were resolved: the idempotency key that includes their keyed
	// fingerprint, which also enters the ledger's payload digest.
	intentKey string
}

// intentDigest is the ledger's digest of what this operation sends.
func intentDigest(in CallEndpointInput) string {
	d := payloadDigest(in.Payload, in.HasBody)
	if in.intentKey == "" {
		return d
	}
	sum := sha256.Sum256([]byte(d + ":" + in.intentKey))
	return hex.EncodeToString(sum[:])
}

// DestinationAuth references an organization secret; it never holds one.
// For oauth2_client, SecretRef names the client secret and the other
// fields (none of them a credential) describe the token request.
type DestinationAuth struct {
	Type       string `json:"type"`
	SecretRef  string `json:"secretRef,omitempty"`
	HeaderName string `json:"headerName,omitempty"`
	TokenURL   string `json:"tokenUrl,omitempty"`
	ClientID   string `json:"clientId,omitempty"`
	Scope      string `json:"scope,omitempty"`
	Audience   string `json:"audience,omitempty"`
	ClientAuth string `json:"clientAuth,omitempty"`
}

// AuthFromTemplate copies a template's destination auth into the activity
// input. Fields that are unset stay empty, so inputs of templates without
// OAuth2 are unchanged.
func AuthFromTemplate(a *template.Auth) *DestinationAuth {
	if a == nil {
		return nil
	}
	return &DestinationAuth{
		Type: a.Type, SecretRef: a.SecretRef, HeaderName: a.HeaderName,
		TokenURL: a.TokenURL, ClientID: a.ClientID, Scope: a.Scope, Audience: a.Audience, ClientAuth: a.ClientAuth,
	}
}

func (d *DestinationAuth) isOAuth2() bool { return d != nil && d.Type == AuthOAuth2Client }

// RenderedLookup is the per-row request that finds an applied effect.
type RenderedLookup struct {
	Method    string            `json:"method,omitempty"`
	URL       string            `json:"url"`
	Headers   map[string]string `json:"headers,omitempty"`
	FoundPath string            `json:"foundPath"`
}

// Call outcomes reported to the workflow.
const (
	CallSucceeded  = "succeeded"
	CallFailed     = "failed"
	CallUnresolved = "unresolved"
	// CallSkipped: the business key is already migrated and the template's
	// duplicate policy is first_wins; nothing was sent.
	CallSkipped = "skipped"
)

type CallEndpointOutput struct {
	Status    int             `json:"status"`
	Body      json.RawMessage `json:"body"`
	Succeeded bool            `json:"succeeded"`
	Error     string          `json:"error,omitempty"`
	LatencyMs int64           `json:"latencyMs"`
	// Outcome is CallSucceeded, CallFailed or CallUnresolved. Replayed means
	// the receipt came from the ledger or a lookup and nothing was sent.
	Outcome  string `json:"outcome,omitempty"`
	Replayed bool   `json:"replayed,omitempty"`
	// KeyConflict: the call succeeded and its receipt is recorded, but the
	// business key is held by another row's record under the duplicate
	// policy. The record this call created is a duplicate; the row fails.
	KeyConflict string `json:"keyConflict,omitempty"`
}

func (a *Activities) CallEndpoint(ctx context.Context, in CallEndpointInput) (CallEndpointOutput, error) {
	info := activity.GetInfo(ctx)
	return a.callEndpoint(ctx, in, fmt.Sprintf("%s:%s:%d", info.WorkflowExecution.RunID, info.ActivityID, info.Attempt))
}

// callEndpoint is one attempt at one operation. attemptID names the attempt
// in the ledger: CallEndpoint uses its activity attempt, a row chunk
// (chunk.go) one id per call attempt inside the chunk activity.
func (a *Activities) callEndpoint(ctx context.Context, in CallEndpointInput, attemptID string) (CallEndpointOutput, error) {
	// $crypto values are resolved before the ledger opens an attempt: a
	// missing key or bad ciphertext fails the call with nothing sent.
	send, scrub, err := a.applyCrypto(ctx, in)
	if err != nil {
		return CallEndpointOutput{Error: err.Error()}, err
	}
	ledgerIn := in
	if send.intentKey != "" {
		ledgerIn.IdempotencyKey, ledgerIn.intentKey = send.intentKey, send.intentKey
	}
	out, err := a.callOperation(ctx, ledgerIn, send, attemptID, scrub)
	return scrub.output(out), scrub.err(err)
}

// callOperation is one attempt at one operation. in is the request as the
// workflow rendered it (what the ledger identifies and hashes); send is the
// request that goes on the wire (in with $crypto results substituted).
func (a *Activities) callOperation(ctx context.Context, in, send CallEndpointInput, attemptID string, scrub *cryptoScrubber) (CallEndpointOutput, error) {
	started := time.Now()
	mode := in.DeliveryMode
	if mode == "" {
		mode = template.Destination{Method: in.Method}.EffectiveDeliveryMode()
	}
	retention := in.RetentionHours
	if retention <= 0 {
		retention = template.Delivery{}.RetentionHours()
	}
	if mode == template.DeliveryLookup && in.Lookup == nil {
		return CallEndpointOutput{Error: "delivery mode lookup requires delivery.lookup"},
			temporal.NewNonRetryableApplicationError("delivery mode lookup requires delivery.lookup", "InvalidDelivery", nil)
	}

	authHeaders, err := a.resolveAuth(ctx, in)
	if err != nil {
		return CallEndpointOutput{Error: err.Error()}, err
	}
	// Destination admission happens before the ledger opens an attempt: a
	// long quota wait never holds an operation in "sending".
	admitted, err := a.admitDestination(ctx, in)
	if err != nil {
		return CallEndpointOutput{Error: err.Error()}, err
	}

	op := operationRef{JobID: in.JobID, RowIndex: in.RowIndex, StepIndex: in.StepIndex, StepName: in.StepName}
	begun, err := a.ledger.begin(ctx, beginInput{
		Op: op, AttemptID: attemptID, OperationKey: in.IdempotencyKey,
		Intent: attemptIntent{
			PayloadSHA256: intentDigest(in), Mode: mode, RetentionHours: retention,
			Resend: in.Resend, ConfirmNotApplied: in.ConfirmNotApplied, Generation: in.DecisionGeneration,
		},
		Identity: in.Identity,
	})
	if err != nil {
		return CallEndpointOutput{Error: "open operation attempt: " + err.Error()}, fmt.Errorf("open operation attempt: %w", err)
	}
	var keyConflict string
	finish := func(f finishInput) error {
		f.Op, f.AttemptID, f.Identity = op, attemptID, in.Identity
		// Decrypted values never reach the ledger: the receipt that
		// confirms a business key (and is served to $lookup field
		// "receipt") is the scrubbed one.
		f.Error = scrub.text(f.Error)
		if len(f.Receipt) > 0 {
			f.Receipt = json.RawMessage(scrub.json(f.Receipt))
		}
		conflict, err := a.finishWithRetry(ctx, f)
		if conflict != "" {
			keyConflict = conflict
		}
		return err
	}

	switch begun.Decision.Kind {
	case decideBusy:
		return CallEndpointOutput{Error: begun.Decision.Reason},
			temporal.NewApplicationError(begun.Decision.Reason, ErrTypeOperationBusy)
	case decideKeyBusy:
		return CallEndpointOutput{Error: begun.Decision.Reason},
			temporal.NewApplicationError(begun.Decision.Reason, ErrTypeKeyBusy)
	case decideKeyRefused:
		return CallEndpointOutput{Outcome: CallFailed, Error: begun.Decision.Reason}, nil
	case decideKeySkipped:
		return CallEndpointOutput{Outcome: CallSkipped, Error: begun.Decision.Reason}, nil
	case decideReplay:
		return CallEndpointOutput{Status: begun.Snapshot.ReceiptStatus, Body: safeJSON(begun.Snapshot.Receipt),
			Succeeded: true, Outcome: CallSucceeded, Replayed: true, KeyConflict: begun.Decision.KeyConflict}, nil
	case decideUnresolved:
		activity.GetLogger(ctx).Warn("operation unresolved", "jobId", in.JobID, "rowIndex", in.RowIndex,
			"step", in.StepName, "reason", begun.Decision.Reason)
		return CallEndpointOutput{Outcome: CallUnresolved, Error: begun.Decision.Reason}, nil
	case decideLookupThenSend:
		found, status, body, err := a.lookupEffect(ctx, in.Lookup, authHeaders)
		if err != nil {
			if status == http.StatusUnauthorized {
				// The next attempt fetches a new OAuth2 token.
				a.invalidateToken(ctx, secretScope{JobID: in.JobID}, in.Auth, authHeaders)
			}
			msg := "lookup before re-send failed: " + redactAuth(err.Error(), authHeaders)
			if ferr := finish(finishInput{Outcome: outcomeUnknown, State: opUnknown, Error: msg}); ferr != nil {
				return CallEndpointOutput{Error: msg}, ferr
			}
			return CallEndpointOutput{Error: msg}, temporal.NewApplicationError(msg, ErrTypeOutcomeUnknown)
		}
		if found {
			if err := finish(finishInput{Outcome: outcomeFoundByLookup, State: opSucceeded, HTTPStatus: status, Receipt: body}); err != nil {
				return CallEndpointOutput{Error: err.Error()}, err
			}
			return CallEndpointOutput{Status: status, Body: body, Succeeded: true, Outcome: CallSucceeded, Replayed: true,
				LatencyMs: time.Since(started).Milliseconds(), KeyConflict: keyConflict}, nil
		}
		// The lookup used the admitted token; the send needs another. If none
		// comes in time the operation stays unknown, so the next attempt
		// looks up again before sending.
		if admitted != nil {
			if err := a.admit(ctx, *admitted); err != nil {
				msg := "lookup found no effect; " + err.Error()
				if ferr := finish(finishInput{Outcome: outcomeNotSent, State: opUnknown, Error: msg}); ferr != nil {
					return CallEndpointOutput{Error: msg}, ferr
				}
				return CallEndpointOutput{Error: msg}, err
			}
		}
	}

	res := a.send(ctx, send, authHeaders)
	res.scrub(authHeaders)
	scrub.result(&res)
	if res.err == nil && res.status == http.StatusUnauthorized && in.Auth.isOAuth2() {
		// The token expired or was revoked early. A 401 is a refusal, so
		// nothing was applied: refresh the token once and send once more.
		fresh, err := a.refreshAuth(ctx, secretScope{JobID: in.JobID}, in.Auth, authHeaders)
		if err == nil && admitted != nil {
			err = a.admit(ctx, *admitted)
		}
		if err != nil {
			out := CallEndpointOutput{Status: res.status, Body: res.body, Error: err.Error(), LatencyMs: time.Since(started).Milliseconds()}
			var appErr *temporal.ApplicationError
			if errors.As(err, &appErr) && appErr.NonRetryable() {
				out.Outcome = CallFailed
				if ferr := finish(finishInput{Outcome: outcomeResponded, State: opFailed, HTTPStatus: res.status, Error: out.Error}); ferr != nil {
					return out, ferr
				}
				return out, nil
			}
			if ferr := finish(finishInput{Outcome: outcomeNotSent, State: opPending, HTTPStatus: res.status, Error: out.Error}); ferr != nil {
				return out, ferr
			}
			return out, err
		}
		authHeaders = fresh
		res = a.send(ctx, send, authHeaders)
		res.scrub(authHeaders)
		scrub.result(&res)
	}
	out := CallEndpointOutput{Status: res.status, Body: res.body, LatencyMs: time.Since(started).Milliseconds()}
	switch {
	case res.err != nil && !res.wrote, res.err == nil && res.status == http.StatusTooManyRequests:
		out.Error = redactAuth(res.describe(), authHeaders)
		if err := finish(finishInput{Outcome: outcomeNotSent, State: opPending, HTTPStatus: res.status, Error: out.Error}); err != nil {
			return out, err
		}
		if res.err == nil {
			return out, a.throttledError(ctx, admitted, res.header, out.Error)
		}
		return out, errors.New(out.Error)
	case res.err == nil && res.status >= 200 && res.status < 300:
		out.Succeeded, out.Outcome = true, CallSucceeded
		if err := finish(finishInput{Outcome: outcomeResponded, State: opSucceeded, HTTPStatus: res.status, Receipt: res.body}); err != nil {
			// The effect exists but its receipt is not recorded. Failing the
			// activity stops dependent steps; the next attempt finds the
			// operation in flight and resolves it under the delivery policy.
			// The error is typed as an unknown outcome so an exhausted retry
			// budget records the row as unresolved, never as failed (F6).
			return CallEndpointOutput{Status: res.status, Body: res.body, Error: "record receipt: " + err.Error()},
				effectMayExistError("record receipt: "+err.Error(), err)
		}
		out.KeyConflict = keyConflict
		return out, nil
	case res.err == nil && res.status >= 400 && res.status < 500 && res.status != http.StatusRequestTimeout:
		out.Outcome, out.Error = CallFailed, redactAuth(res.describe(), authHeaders)
		if err := finish(finishInput{Outcome: outcomeResponded, State: opFailed, HTTPStatus: res.status, Error: out.Error}); err != nil {
			return out, err
		}
		return out, nil
	}

	// The destination may have applied the request.
	out.Error = "outcome unknown: " + redactAuth(res.describe(), authHeaders)
	if mode == template.DeliveryManual {
		msg := out.Error + "; the destination has no deduplication or lookup policy, so it is not re-sent"
		if err := finish(finishInput{Outcome: outcomeUnknown, State: opUnresolved, HTTPStatus: res.status, Error: msg}); err != nil {
			return out, effectMayExistError("record unknown outcome: "+err.Error(), err)
		}
		out.Outcome, out.Error = CallUnresolved, msg
		return out, nil
	}
	if err := finish(finishInput{Outcome: outcomeUnknown, State: opUnknown, HTTPStatus: res.status, Error: out.Error}); err != nil {
		return out, effectMayExistError("record unknown outcome: "+err.Error(), err)
	}
	return out, temporal.NewApplicationError(out.Error, ErrTypeOutcomeUnknown)
}

// effectMayExistError types an error raised after the request reached the
// destination (a receipt or unknown-outcome write that failed) as an unknown
// outcome, so the workflow classifies the row as unresolved rather than failed
// once retries are exhausted (principal review F6, roadmap §9). A lost lease
// is kept retryable the same way: another attempt owns the operation and the
// ledger will resolve it.
func effectMayExistError(msg string, cause error) error {
	return temporal.NewApplicationErrorWithCause(msg, ErrTypeOutcomeUnknown, cause)
}

// finishWithRetry absorbs short database blips before giving up on
// recording an attempt.
func (a *Activities) finishWithRetry(ctx context.Context, f finishInput) (string, error) {
	var err error
	var conflict string
	for i, wait := range []time.Duration{0, 200 * time.Millisecond, time.Second, 2 * time.Second} {
		if wait > 0 {
			select {
			case <-time.After(wait):
			case <-ctx.Done():
				return "", errors.Join(err, ctx.Err())
			}
		}
		if conflict, err = a.ledger.finish(ctx, f); err == nil || errors.Is(err, errLeaseLost) {
			return conflict, err
		}
		activity.GetLogger(ctx).Warn("record operation attempt failed", "attempt", i+1, "error", err)
	}
	return "", err
}

type sendResult struct {
	status int
	header http.Header
	body   json.RawMessage
	raw    []byte
	// wrote is true once request headers reached the connection; after
	// that the destination may have acted on the request.
	wrote bool
	err   error
}

// scrub removes credential values a destination echoed back, so they never
// reach the receipt, the row error or workflow history.
func (r *sendResult) scrub(authHeaders map[string]string) {
	if len(authHeaders) == 0 || len(r.raw) == 0 {
		return
	}
	if s := redactAuth(string(r.raw), authHeaders); s != string(r.raw) {
		r.raw = []byte(s)
		r.body = safeJSON(r.raw)
	}
}

func (r sendResult) describe() string {
	if r.err != nil {
		return r.err.Error()
	}
	return fmt.Sprintf("status %d: %s", r.status, excerpt(r.raw, 300))
}

func (a *Activities) send(ctx context.Context, in CallEndpointInput, authHeaders map[string]string) sendResult {
	var res sendResult
	var bodyReader io.Reader
	// GET/DELETE steps typically carry no body; sending "{}" to strict APIs
	// causes spurious 400s, so only attach a body when the step mapped one.
	sendBody := in.HasBody || len(in.Payload) > 0
	if sendBody {
		body, err := json.Marshal(in.Payload)
		if err != nil {
			res.err = err
			return res
		}
		bodyReader = strings.NewReader(string(body))
	}
	trace := &httptrace.ClientTrace{WroteHeaders: func() { res.wrote = true }}
	req, err := http.NewRequestWithContext(httptrace.WithClientTrace(ctx, trace), in.Method, in.URL, bodyReader)
	if err != nil {
		res.err = err
		return res
	}
	if sendBody {
		req.Header.Set("Content-Type", "application/json")
	}
	for k, v := range in.Headers {
		req.Header.Set(k, v)
	}
	if in.IdempotencyHeader != "" && in.IdempotencyKey != "" {
		req.Header.Set(in.IdempotencyHeader, in.IdempotencyKey)
	}
	for k, v := range authHeaders {
		req.Header.Set(k, v)
	}
	preventTransparentResend(req)
	if a.d.RateLimiter != nil {
		if err := a.d.RateLimiter.Wait(ctx, req.URL.Host); err != nil {
			res.err = err
			return res
		}
	}

	started := time.Now()
	resp, err := a.d.HTTP.Do(req)
	latency := time.Since(started).Seconds()
	if err != nil {
		metrics.EndpointLatency.WithLabelValues("error").Observe(latency)
		metrics.DestinationRequests.WithLabelValues("send", "transport").Inc()
		res.err = err
		return res
	}
	defer resp.Body.Close()
	metrics.DestinationRequests.WithLabelValues("send", metrics.StatusClass(resp.StatusCode)).Inc()
	res.header = resp.Header
	res.wrote = true
	maxBytes := a.d.MaxResponseBytes
	if maxBytes <= 0 {
		maxBytes = 1 << 20
	}
	res.raw, _ = io.ReadAll(io.LimitReader(resp.Body, maxBytes))
	res.status, res.body = resp.StatusCode, safeJSON(res.raw)
	metrics.EndpointLatency.WithLabelValues(fmt.Sprintf("%d", resp.StatusCode/100*100)).Observe(latency)
	return res
}

// preventTransparentResend stops net/http from re-sending a request on its
// own when a reused connection breaks before the response. The Transport
// does that for requests it deems replayable: a body with GetBody, or no
// body with a safe method or an Idempotency-Key / X-Idempotency-Key header
// (matched by canonical map key). Only the operation ledger may re-send.
func preventTransparentResend(req *http.Request) {
	req.GetBody = nil
	for _, k := range []string{"Idempotency-Key", "X-Idempotency-Key"} {
		if v, ok := req.Header[k]; ok {
			delete(req.Header, k)
			req.Header[strings.ToLower(k)] = v
		}
	}
}

// lookupEffect runs the destination's lookup request. found reports whether
// FoundPath matched a non-null value in a 2xx response; 404 means not found.
func (a *Activities) lookupEffect(ctx context.Context, l *RenderedLookup, authHeaders map[string]string) (bool, int, json.RawMessage, error) {
	path, err := jp.ParseString(l.FoundPath)
	if err != nil {
		return false, 0, nil, fmt.Errorf("invalid foundPath %q: %w", l.FoundPath, err)
	}
	method := l.Method
	if method == "" {
		method = http.MethodGet
	}
	req, err := http.NewRequestWithContext(ctx, method, l.URL, nil)
	if err != nil {
		return false, 0, nil, err
	}
	for k, v := range l.Headers {
		req.Header.Set(k, v)
	}
	for k, v := range authHeaders {
		req.Header.Set(k, v)
	}
	resp, err := a.d.HTTP.Do(req)
	if err != nil {
		metrics.DestinationRequests.WithLabelValues("lookup", "transport").Inc()
		return false, 0, nil, err
	}
	defer resp.Body.Close()
	metrics.DestinationRequests.WithLabelValues("lookup", metrics.StatusClass(resp.StatusCode)).Inc()
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	switch {
	case resp.StatusCode == http.StatusNotFound:
		return false, resp.StatusCode, nil, nil
	case resp.StatusCode < 200 || resp.StatusCode >= 300:
		return false, resp.StatusCode, nil, fmt.Errorf("lookup status %d: %s", resp.StatusCode, excerpt(raw, 200))
	}
	doc, err := oj.Parse(raw)
	if err != nil {
		return false, resp.StatusCode, nil, fmt.Errorf("lookup response is not JSON: %w", err)
	}
	for _, v := range path.Get(doc) {
		if v != nil {
			return true, resp.StatusCode, safeJSON(raw), nil
		}
	}
	return false, resp.StatusCode, nil, nil
}

// Destination auth types.
const (
	AuthBearer       = "bearer"
	AuthBasic        = "basic"
	AuthAPIKey       = "api_key"
	AuthOAuth2Client = "oauth2_client"
)

// secretScope names whose secret is wanted: a job's organization (calls)
// or an organization directly (Test connection).
type secretScope struct {
	JobID int64
	OrgID int64
}

// resolvedSecret is a decrypted destination secret and its organization.
type resolvedSecret struct {
	Value string
	OrgID int64
}

// secretResolver returns a destination secret owned by the scope's
// organization.
type secretResolver interface {
	destinationSecret(ctx context.Context, scope secretScope, name string) (resolvedSecret, error)
}

type pgSecretResolver struct {
	db        *pgxpool.Pool
	masterKey string
}

func (r pgSecretResolver) destinationSecret(ctx context.Context, scope secretScope, name string) (resolvedSecret, error) {
	var ct, nonce []byte
	var org int64
	var err error
	if scope.OrgID > 0 {
		err = r.db.QueryRow(ctx, `
        SELECT ciphertext, nonce, org_id FROM secrets
        WHERE org_id = $1 AND name = $2 AND kind = 'destination' AND revoked_at IS NULL`,
			scope.OrgID, name).Scan(&ct, &nonce, &org)
	} else {
		err = r.db.QueryRow(ctx, `
        SELECT s.ciphertext, s.nonce, s.org_id FROM secrets s JOIN jobs j ON j.org_id = s.org_id
        WHERE j.id = $1 AND s.name = $2 AND s.kind = 'destination' AND s.revoked_at IS NULL`,
			scope.JobID, name).Scan(&ct, &nonce, &org)
	}
	if errors.Is(err, pgx.ErrNoRows) {
		return resolvedSecret{}, secretUnavailable("secret %q is not available to this job's organization (missing, revoked, or not a destination secret)", name)
	}
	if err != nil {
		return resolvedSecret{}, fmt.Errorf("load destination secret: %w", err)
	}
	plain, err := security.DecryptSecret(r.masterKey, ct, nonce)
	if err != nil {
		return resolvedSecret{}, secretUnavailable("secret %q cannot be decrypted with the configured master key", name)
	}
	return resolvedSecret{Value: string(plain), OrgID: org}, nil
}

func secretUnavailable(format string, args ...any) error {
	return temporal.NewNonRetryableApplicationError(fmt.Sprintf(format, args...), ErrTypeSecretUnavailable, nil)
}

// resolveAuth turns Auth into request headers. The values exist only here
// and in the outgoing request.
func (a *Activities) resolveAuth(ctx context.Context, in CallEndpointInput) (map[string]string, error) {
	return a.authHeaders(ctx, secretScope{JobID: in.JobID}, in.Auth)
}

// checkAuth rejects an auth block the runtime cannot use, before any
// secret is read.
func checkAuth(auth *DestinationAuth) error {
	if auth.SecretRef == "" {
		return secretUnavailable("auth type %q requires secretRef", auth.Type)
	}
	switch auth.Type {
	case AuthBearer, AuthBasic, AuthAPIKey:
	case AuthOAuth2Client:
		if auth.TokenURL == "" || auth.ClientID == "" {
			return secretUnavailable("auth type oauth2_client requires tokenUrl and clientId")
		}
	default:
		return secretUnavailable("auth type %q is not supported (use bearer, basic, api_key or oauth2_client)", auth.Type)
	}
	return nil
}

func (a *Activities) authHeaders(ctx context.Context, scope secretScope, auth *DestinationAuth) (map[string]string, error) {
	if auth == nil || auth.Type == "" {
		return nil, nil
	}
	if err := checkAuth(auth); err != nil {
		return nil, err
	}
	sec, err := a.secrets.destinationSecret(ctx, scope, auth.SecretRef)
	if err != nil {
		return nil, err
	}
	value := sec.Value
	switch auth.Type {
	case AuthBearer:
		return map[string]string{"Authorization": "Bearer " + value}, nil
	case AuthBasic:
		if !strings.Contains(value, ":") {
			return nil, secretUnavailable("secret %q for basic auth must be user:password", auth.SecretRef)
		}
		return map[string]string{"Authorization": "Basic " + base64.StdEncoding.EncodeToString([]byte(value))}, nil
	case AuthOAuth2Client:
		tok, err := a.oauth().Token(ctx, sec.OrgID, oauthConfig(auth, value))
		if err != nil {
			return nil, oauthFailure(err)
		}
		return map[string]string{"Authorization": "Bearer " + tok.AccessToken}, nil
	default:
		header := auth.HeaderName
		if header == "" {
			header = "X-API-Key"
		}
		return map[string]string{header: value}, nil
	}
}

// refreshAuth handles a 401 from an OAuth2 destination: it drops the token
// that was refused (unless another call already replaced it) and returns
// headers with a current token.
func (a *Activities) refreshAuth(ctx context.Context, scope secretScope, auth *DestinationAuth, used map[string]string) (map[string]string, error) {
	a.invalidateToken(ctx, scope, auth, used)
	return a.authHeaders(ctx, scope, auth)
}

// invalidateToken drops the cached OAuth2 token carried by used.
func (a *Activities) invalidateToken(ctx context.Context, scope secretScope, auth *DestinationAuth, used map[string]string) {
	if !auth.isOAuth2() {
		return
	}
	sec, err := a.secrets.destinationSecret(ctx, scope, auth.SecretRef)
	if err != nil {
		return
	}
	a.oauth().Invalidate(ctx, sec.OrgID, oauthConfig(auth, sec.Value), strings.TrimPrefix(used["Authorization"], "Bearer "))
}

func oauthConfig(auth *DestinationAuth, clientSecret string) oauth2cc.Config {
	return oauth2cc.Config{
		TokenURL: auth.TokenURL, ClientID: auth.ClientID, ClientSecret: clientSecret,
		Scope: auth.Scope, Audience: auth.Audience, ClientAuth: auth.ClientAuth,
	}
}

// oauthFailure types a token request failure: retryable for transport
// errors, 408, 429 and 5xx; otherwise the row fails with the message.
// Either way nothing was sent to the destination.
func oauthFailure(err error) error {
	var oerr *oauth2cc.Error
	if !errors.As(err, &oerr) {
		return err
	}
	if oerr.Retryable {
		return temporal.NewApplicationError(oerr.Error(), ErrTypeOAuthToken)
	}
	return temporal.NewNonRetryableApplicationError(oerr.Error(), ErrTypeOAuthToken, nil)
}

// oauth returns the worker's shared OAuth2 token cache.
func (a *Activities) oauth() *oauth2cc.Client {
	a.tokensOnce.Do(func() {
		if a.tokens == nil {
			a.tokens = &oauth2cc.Client{
				HTTP: a.d.HTTP, AllowHTTP: a.d.AllowPrivateDestinations,
				OnRequest: func(status int, err error) {
					class := "transport"
					if err == nil {
						class = metrics.StatusClass(status)
					}
					metrics.DestinationRequests.WithLabelValues("oauth_token", class).Inc()
				},
			}
		}
	})
	return a.tokens
}

// redactAuth removes credential values from a message that may quote a
// destination response.
func redactAuth(msg string, headers map[string]string) string {
	for _, v := range headers {
		for _, part := range []string{v, strings.TrimPrefix(v, "Bearer "), strings.TrimPrefix(v, "Basic ")} {
			if len(part) >= 6 {
				msg = strings.ReplaceAll(msg, part, "[redacted]")
			}
		}
	}
	return msg
}
