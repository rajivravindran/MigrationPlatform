// Package template defines the Go representation of a rule template.
// The single source of truth is packages/rule-schema/schema/rule-template.schema.json;
// this file is kept in lockstep via the golden fixture round-trip test.
package template

import "encoding/json"

type SourceField struct {
	Name string `json:"name"`
	Type string `json:"type"`
}

type Source struct {
	Type        string         `json:"type"`
	Schema      []SourceField  `json:"schema,omitempty"`
	Options     map[string]any `json:"options,omitempty"`
	ConnectorID *int64         `json:"connectorId,omitempty"`
}

type PreprocessStep struct {
	ID    string         `json:"id"`
	Field string         `json:"field"`
	Fn    string         `json:"fn"`
	Args  map[string]any `json:"args,omitempty"`
	Code  string         `json:"code,omitempty"`
}

// Auth names how a destination authenticates. SecretRef names an
// organization destination secret (for oauth2_client: the client secret).
// TokenURL, ClientID, Scope, Audience and ClientAuth ("basic" | "post",
// default basic) configure the OAuth2 client-credentials token request.
type Auth struct {
	Type       string `json:"type"`
	SecretRef  string `json:"secretRef,omitempty"`
	HeaderName string `json:"headerName,omitempty"`
	TokenURL   string `json:"tokenUrl,omitempty"`
	ClientID   string `json:"clientId,omitempty"`
	Scope      string `json:"scope,omitempty"`
	Audience   string `json:"audience,omitempty"`
	ClientAuth string `json:"clientAuth,omitempty"`
}

// Destination is the HTTP target for each row. URL/path/query/headers may be
// templated per row using the same `{"$from":"field"}` / `{"$literal":"..."}`
// sigils as the JSON body mapping.
type Destination struct {
	Type              string          `json:"type"`
	Method            string          `json:"method"`
	URL               string          `json:"url"`
	PathParams        map[string]any  `json:"pathParams,omitempty"`
	QueryParams       map[string]any  `json:"queryParams,omitempty"`
	Headers           map[string]any  `json:"headers,omitempty"`
	Auth              *Auth           `json:"auth,omitempty"`
	IdempotencyKey    json.RawMessage `json:"idempotencyKey,omitempty"`
	IdempotencyHeader string          `json:"idempotencyHeader,omitempty"`
	Delivery          *Delivery       `json:"delivery,omitempty"`
	// Quota declares the destination account/contract rate shared by every
	// worker (architecture review A6). Optional; see Quota.
	Quota *Quota `json:"quota,omitempty"`
}

// Delivery modes decide what happens when a call's outcome is unknown
// (ADR 0003).
const (
	DeliveryIdempotent = "idempotent"
	DeliveryLookup     = "lookup"
	DeliveryManual     = "manual"
)

// Delivery declares how the destination can be re-tried safely.
type Delivery struct {
	Mode string `json:"mode"`
	// IdempotencyRetentionHours is how long the destination keeps idempotency
	// keys; re-sending after it is not safe. Defaults to 24.
	IdempotencyRetentionHours int     `json:"idempotencyRetentionHours,omitempty"`
	Lookup                    *Lookup `json:"lookup,omitempty"`
}

// Lookup finds an already-applied effect by business key. URL, path, query
// and headers render like a destination.
type Lookup struct {
	Method      string         `json:"method,omitempty"`
	URL         string         `json:"url"`
	PathParams  map[string]any `json:"pathParams,omitempty"`
	QueryParams map[string]any `json:"queryParams,omitempty"`
	Headers     map[string]any `json:"headers,omitempty"`
	FoundPath   string         `json:"foundPath"`
}

// EffectiveDeliveryMode is the declared mode, or the default for the HTTP
// method: methods idempotent by definition re-send, creates stop.
func (d Destination) EffectiveDeliveryMode() string {
	if d.Delivery != nil && d.Delivery.Mode != "" {
		return d.Delivery.Mode
	}
	switch d.Method {
	case "GET", "HEAD", "PUT", "DELETE", "OPTIONS":
		return DeliveryIdempotent
	}
	return DeliveryManual
}

// RetentionHours is the declared idempotency retention, defaulting to 24.
func (d Delivery) RetentionHours() int {
	if d.IdempotencyRetentionHours > 0 {
		return d.IdempotencyRetentionHours
	}
	return 24
}

type Retry struct {
	MaxAttempts       int    `json:"maxAttempts,omitempty"`
	Backoff           string `json:"backoff,omitempty"`
	InitialIntervalMs int    `json:"initialIntervalMs,omitempty"`
}

// Step is one HTTP call in a multi-step chain. Later steps may reference
// earlier responses via {"$fromResponse":"stepName","path":"$.jsonpath"}.
type Step struct {
	Name        string         `json:"name"`
	Description string         `json:"description,omitempty"`
	Mapping     map[string]any `json:"mapping,omitempty"`
	Destination Destination    `json:"destination"`
	// OnFailure controls chain behavior after this step definitively fails
	// (4xx or retries exhausted). "" or "stop" (default) ends the chain;
	// "continue" runs later steps. The row is still marked failed if any
	// step failed.
	OnFailure string `json:"onFailure,omitempty"`
}

// ContinuesOnFailure reports whether later steps should run after this step fails.
func (s *Step) ContinuesOnFailure() bool {
	return s.OnFailure == "continue"
}

// PayloadTemplate returns the step's payload mapping (may be nil for
// payload-less calls such as GET).
func (s *Step) PayloadTemplate() map[string]any {
	if s.Mapping == nil {
		return nil
	}
	if m, ok := s.Mapping["payload"].(map[string]any); ok {
		return m
	}
	return nil
}

type RuleTemplate struct {
	ID          string           `json:"id"`
	Version     int              `json:"version"`
	Name        string           `json:"name"`
	Source      Source           `json:"source"`
	Preprocess  []PreprocessStep `json:"preprocess"`
	Mapping     map[string]any   `json:"mapping,omitempty"`
	Destination Destination      `json:"destination,omitempty"`
	Steps       []Step           `json:"steps,omitempty"`
	Retry       *Retry           `json:"retry,omitempty"`
	// Concurrency is accepted for compatibility and not enforced; row
	// parallelism is declared explicitly by Execution.
	Concurrency int         `json:"concurrency,omitempty"`
	Execution   *Execution  `json:"execution,omitempty"`
	Export      *ExportSpec `json:"export,omitempty"`
	// Reconciliation identifies destination records and optionally declares
	// a read-only verification call (ADR 0006).
	Reconciliation *Reconciliation `json:"reconciliation,omitempty"`
	// Identity declares the entity and business key of the records this
	// template creates, so other rows and jobs can reach them with $lookup
	// (ADR 0009).
	Identity *Identity `json:"identity,omitempty"`
}

// Reconciliation is the template's reconciliation block.
type Reconciliation struct {
	// Step names the step whose receipt identifies the record; empty means
	// the last step.
	Step string `json:"step,omitempty"`
	// IDPath is the JSONPath of the destination id in that step's receipt.
	IDPath string           `json:"idPath,omitempty"`
	Verify *ReconcileVerify `json:"verify,omitempty"`
}

// ReconcileVerify is a read-only request rendered like a destination:
// {"$from"} reads the source record, {"$fromResponse"} a step's receipt.
type ReconcileVerify struct {
	Method        string             `json:"method,omitempty"`
	URL           string             `json:"url"`
	PathParams    map[string]any     `json:"pathParams,omitempty"`
	QueryParams   map[string]any     `json:"queryParams,omitempty"`
	Headers       map[string]any     `json:"headers,omitempty"`
	FoundPath     string             `json:"foundPath,omitempty"`
	Compare       []ReconcileCompare `json:"compare,omitempty"`
	RatePerSecond float64            `json:"ratePerSecond,omitempty"`
}

// ReconcileCompare is one field the read-back must carry.
type ReconcileCompare struct {
	Path   string `json:"path"`
	Expect any    `json:"expect"`
}

// EffectiveMethod is the declared method, GET by default.
func (v ReconcileVerify) EffectiveMethod() string {
	if v.Method == "" {
		return "GET"
	}
	return v.Method
}

// IdentityStep is the step whose receipt identifies the destination record:
// the declared reconciliation step, otherwise the last step.
func (rt *RuleTemplate) IdentityStep() *Step {
	steps := rt.ExecutionSteps()
	if len(steps) == 0 {
		return nil
	}
	if rt.Reconciliation != nil && rt.Reconciliation.Step != "" {
		for i := range steps {
			if steps[i].Name == rt.Reconciliation.Step {
				return &steps[i]
			}
		}
		return nil
	}
	return &steps[len(steps)-1]
}

// RenderVerify resolves a verification request like a destination.
func RenderVerify(v ReconcileVerify, ctx *Context) (Rendered, error) {
	return renderWithoutCrypto(Destination{
		URL: v.URL, PathParams: v.PathParams, QueryParams: v.QueryParams, Headers: v.Headers,
	}, ctx, "reconciliation.verify")
}

// ResolveValue resolves a value expression to a string. ok is false when a
// {"$from"} field is absent or null.
func ResolveValue(expr any, ctx *Context) (string, bool, error) {
	return resolveValueExpr(expr, ctx)
}

// ExportSpec is the optional results-CSV column projector.
type ExportSpec struct {
	Columns []ExportColumn `json:"columns,omitempty"`
}

// ExportColumn maps a source field or response JSONPath onto a CSV header.
type ExportColumn struct {
	Name         string `json:"name"`
	From         string `json:"$from,omitempty"`
	FromResponse string `json:"$fromResponse,omitempty"`
	Path         string `json:"path,omitempty"`
}

func (rt *RuleTemplate) PayloadTemplate() map[string]any {
	if m, ok := rt.Mapping["payload"].(map[string]any); ok {
		return m
	}
	return nil
}

// ExecutionSteps normalizes either template shape into an ordered step list.
// Single-destination templates become a one-step chain named "main".
func (rt *RuleTemplate) ExecutionSteps() []Step {
	if len(rt.Steps) > 0 {
		return rt.Steps
	}
	return []Step{{Name: "main", Mapping: rt.Mapping, Destination: rt.Destination}}
}
