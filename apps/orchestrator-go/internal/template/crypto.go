package template

// $crypto values (BL-005). The workflow never runs crypto: it renders each
// $crypto value as a slot — the operation, the key name and the resolved
// input — and leaves a reserved marker where the result belongs. The
// CallEndpoint activity resolves the key inside the activity, computes the
// results, substitutes them into the request it sends and discards them.
// Neither the key nor a decrypted value ever enters workflow history.
//
// Where a $crypto value can appear:
//
//   - payload: {"$crypto": {..., "$from" | "$fromResponse"+"path"}}, or as
//     the last step of a field pipeline (its input is the value after the
//     earlier steps, which run in the Python tier first);
//   - pathParams / queryParams / headers: the standalone form.
//
// Not in delivery.lookup or reconciliation.verify (refused on save and when
// rendering).

import (
	"errors"
	"fmt"
	"strconv"
	"strings"

	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
)

// CryptoKey marks a $crypto node or pipeline step.
const CryptoKey = "$crypto"

// MarkerPrefix starts every crypto marker. Rendered requests whose other
// values contain it are refused (see CheckCryptoMarkers).
const MarkerPrefix = "__mpcrypto_"

// Crypto slot targets.
const (
	TargetBody   = "body"
	TargetPath   = "path"
	TargetQuery  = "query"
	TargetHeader = "header"
)

// CryptoSlot is one $crypto value of a rendered request. Value is the input
// (the source value for encrypt/tokenize, the ciphertext or token for
// decrypt/detokenize); the result is computed only inside CallEndpoint.
type CryptoSlot struct {
	Marker string `json:"marker"`
	Target string `json:"target"`
	// Name is the path/query parameter or header name.
	Name string `json:"name,omitempty"`
	// Location names the value for people: "aadhaar", "pathParams.accountId".
	Location         string `json:"location"`
	Op               string `json:"op"`
	KeyRef           string `json:"keyRef"`
	PersistDecrypted bool   `json:"persistDecrypted,omitempty"`
	Value            any    `json:"value"`

	// path locates a body slot in the payload; pending means its value is
	// still the Python tier's to compute (see Context.SealCrypto).
	path    []any
	pending bool
}

// Placeholder is what records and previews show instead of the value.
func (s CryptoSlot) Placeholder() string { return fieldcrypto.Placeholder(s.Op, s.KeyRef) }

// Marker is the reserved text that stands for slot n.
func Marker(n int) string { return MarkerPrefix + strconv.Itoa(n) + "__" }

// TakeCrypto returns the slots rendered since the last call and clears them.
func (c *Context) TakeCrypto() []CryptoSlot {
	out := c.crypto
	c.crypto = nil
	return out
}

func (c *Context) addSlot(s CryptoSlot) string {
	s.Marker = Marker(len(c.crypto))
	c.crypto = append(c.crypto, s)
	return s.Marker
}

func isCryptoStep(step any) (map[string]any, bool) {
	m, ok := step.(map[string]any)
	if !ok {
		return nil, false
	}
	spec, ok := m[CryptoKey].(map[string]any)
	return spec, ok
}

// pipelineHasCrypto reports whether a $steps list holds a $crypto step.
func pipelineHasCrypto(steps any) bool {
	list, _ := steps.([]any)
	for _, s := range list {
		if _, ok := isCryptoStep(s); ok {
			return true
		}
	}
	return false
}

func specSlot(spec map[string]any, target, name, location string) (CryptoSlot, error) {
	op, _ := spec["op"].(string)
	if !fieldcrypto.IsOp(op) {
		return CryptoSlot{}, fmt.Errorf("$crypto op %q is not supported", op)
	}
	key, _ := spec["keyRef"].(string)
	if key == "" {
		return CryptoSlot{}, errors.New("$crypto requires keyRef")
	}
	persist, _ := spec["persistDecrypted"].(bool)
	return CryptoSlot{Target: target, Name: name, Location: location, Op: op, KeyRef: key, PersistDecrypted: persist}, nil
}

// cryptoInput resolves a standalone spec's input: a row field (nil when
// absent) or a JSONPath into an earlier step's response.
func cryptoInput(spec map[string]any, ctx *Context) (any, error) {
	if from, ok := spec["$from"].(string); ok {
		return ctx.Row[from], nil
	}
	if step, ok := spec["$fromResponse"].(string); ok {
		path, _ := spec["path"].(string)
		return ctx.ResolveResponsePath(step, path)
	}
	return nil, errors.New("$crypto needs $from or $fromResponse as its input")
}

// renderCryptoBody renders a standalone $crypto payload value.
func renderCryptoBody(spec map[string]any, ctx *Context, at []any) (any, error) {
	slot, err := specSlot(spec, TargetBody, "", locationOf(at))
	if err != nil {
		return nil, err
	}
	input, err := cryptoInput(spec, ctx)
	if err != nil {
		return nil, err
	}
	slot.Value, slot.path = input, at
	return ctx.addSlot(slot), nil
}

// renderCryptoPipeline renders a pipeline whose last step is $crypto: the
// earlier steps are left for the Python tier, and the slot takes their
// result once it is known (pending).
func renderCryptoPipeline(node map[string]any, steps []any, ctx *Context, at []any) (any, error) {
	last := len(steps) - 1
	spec, _ := isCryptoStep(steps[last])
	for i := 0; i < last; i++ {
		if _, ok := isCryptoStep(steps[i]); ok {
			return nil, fmt.Errorf("a $crypto step must be the last step of the pipeline (step %d of %d)", i+1, len(steps))
		}
	}
	slot, err := specSlot(spec, TargetBody, "", locationOf(at))
	if err != nil {
		return nil, err
	}
	slot.path = at
	before, err := renderPipeline(node, steps[:last], ctx)
	if err != nil {
		return nil, err
	}
	if last == 0 {
		// Nothing for Python to do: the input is the value.
		slot.Value = before.(map[string]any)[ValueKey]
		return ctx.addSlot(slot), nil
	}
	slot.pending = true
	ctx.addSlot(slot)
	return before, nil
}

// renderCryptoParam renders a standalone $crypto in a path/query/header
// value. ok is false when the input is absent (a missing path parameter
// fails the row; a missing query or header value is omitted, as for $from).
func renderCryptoParam(spec map[string]any, ctx *Context, target, name string) (string, bool, error) {
	if target == "" {
		return "", false, errors.New("$crypto is not supported here")
	}
	prefix := map[string]string{TargetPath: "pathParams.", TargetQuery: "queryParams.", TargetHeader: "headers."}[target]
	slot, err := specSlot(spec, target, name, prefix+name)
	if err != nil {
		return "", false, err
	}
	input, err := cryptoInput(spec, ctx)
	if err != nil {
		return "", false, err
	}
	if input == nil {
		return "", false, nil
	}
	slot.Value = input
	return ctx.addSlot(slot), true, nil
}

// SealCrypto completes pending body slots once the Python tier has
// evaluated the payload: the value at each slot's location becomes its
// input and the marker takes its place.
func (c *Context) SealCrypto(payload map[string]any) error {
	for i := range c.crypto {
		s := &c.crypto[i]
		if !s.pending {
			continue
		}
		v, ok := getPath(payload, s.path)
		if !ok {
			return fmt.Errorf("payload has no value at %s for its $crypto step", s.Location)
		}
		s.Value = v
		if !setPath(payload, s.path, s.Marker) {
			return fmt.Errorf("payload has no value at %s for its $crypto step", s.Location)
		}
		s.pending = false
	}
	return nil
}

// PendingCrypto reports slots still waiting for the Python tier.
func PendingCrypto(slots []CryptoSlot) []CryptoSlot {
	var out []CryptoSlot
	for _, s := range slots {
		if s.pending {
			out = append(out, s)
		}
	}
	return out
}

// HasCrypto reports whether a template value holds a $crypto node or step.
// $literal values are data and are not searched.
func HasCrypto(v any) bool {
	switch x := v.(type) {
	case map[string]any:
		if _, ok := x[CryptoKey]; ok {
			return true
		}
		if _, ok := x["$literal"]; ok {
			return false
		}
		for _, vv := range x {
			if HasCrypto(vv) {
				return true
			}
		}
	case []any:
		for _, vv := range x {
			if HasCrypto(vv) {
				return true
			}
		}
	}
	return false
}

// StepHasCrypto reports whether a step's mapping or destination uses $crypto.
func StepHasCrypto(s Step) bool {
	return HasCrypto(s.PayloadTemplate()) || HasCrypto(s.Destination.PathParams) ||
		HasCrypto(s.Destination.QueryParams) || HasCrypto(s.Destination.Headers)
}

// CheckCryptoMarkers verifies that a rendered request carries each slot's
// marker exactly once and no other marker text: a source value that
// contains the reserved prefix could otherwise move a crypto result to
// another place in the request.
func CheckCryptoMarkers(payload map[string]any, url string, headers map[string]string, slots []CryptoSlot) error {
	if len(slots) == 0 {
		return nil
	}
	var texts []string
	collectStrings(payload, &texts)
	texts = append(texts, url)
	for k, v := range headers {
		texts = append(texts, k, v)
	}
	total := 0
	for _, t := range texts {
		total += strings.Count(t, MarkerPrefix)
	}
	for _, s := range slots {
		n := 0
		for _, t := range texts {
			n += strings.Count(t, s.Marker)
		}
		if n != 1 {
			return fmt.Errorf("the request for %s cannot be built: a source value contains the reserved text %q", s.Location, MarkerPrefix)
		}
	}
	if total != len(slots) {
		return fmt.Errorf("the request cannot be built: a source value contains the reserved text %q", MarkerPrefix)
	}
	return nil
}

// DisplayPayload is a copy of payload with every marker replaced by its
// slot's placeholder: what job records and viewers see.
func DisplayPayload(payload map[string]any, slots []CryptoSlot) map[string]any {
	if len(slots) == 0 || payload == nil {
		return payload
	}
	out, _ := replaceMarkers(payload, slots, func(s CryptoSlot) any { return s.Placeholder() }).(map[string]any)
	return out
}

// DisplayString replaces markers in a rendered URL or header value.
func DisplayString(s string, slots []CryptoSlot) string {
	for _, slot := range slots {
		s = strings.ReplaceAll(s, slot.Marker, slot.Placeholder())
	}
	return s
}

// ReplaceMarkers returns a copy of v where a string equal to a slot's
// marker becomes value(slot) and a string containing one has it replaced
// by the text of value(slot).
func ReplaceMarkers(v any, slots []CryptoSlot, value func(CryptoSlot) any) any {
	return replaceMarkers(v, slots, value)
}

func replaceMarkers(v any, slots []CryptoSlot, value func(CryptoSlot) any) any {
	switch x := v.(type) {
	case map[string]any:
		out := make(map[string]any, len(x))
		for k, vv := range x {
			out[k] = replaceMarkers(vv, slots, value)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, vv := range x {
			out[i] = replaceMarkers(vv, slots, value)
		}
		return out
	case string:
		if !strings.Contains(x, MarkerPrefix) {
			return x
		}
		for _, s := range slots {
			if x == s.Marker {
				return value(s)
			}
		}
		for _, s := range slots {
			if strings.Contains(x, s.Marker) {
				x = strings.ReplaceAll(x, s.Marker, fmt.Sprint(value(s)))
			}
		}
		return x
	}
	return v
}

// ApplyPreviewCrypto writes placeholders for pending body slots after the
// Python tier evaluated a preview payload.
func ApplyPreviewCrypto(payload map[string]any, slots []CryptoSlot) {
	for _, s := range slots {
		if s.pending {
			setPath(payload, s.path, s.Placeholder())
		}
	}
}

func collectStrings(v any, out *[]string) {
	switch x := v.(type) {
	case map[string]any:
		for k, vv := range x {
			*out = append(*out, k)
			collectStrings(vv, out)
		}
	case []any:
		for _, vv := range x {
			collectStrings(vv, out)
		}
	case string:
		*out = append(*out, x)
	}
}

func locationOf(path []any) string {
	var b strings.Builder
	for _, p := range path {
		switch x := p.(type) {
		case int:
			fmt.Fprintf(&b, "[%d]", x)
		default:
			if b.Len() > 0 {
				b.WriteByte('.')
			}
			fmt.Fprint(&b, x)
		}
	}
	return b.String()
}

func extend(path []any, p any) []any {
	out := make([]any, len(path)+1)
	copy(out, path)
	out[len(path)] = p
	return out
}

func getPath(root any, path []any) (any, bool) {
	cur := root
	for _, p := range path {
		switch k := p.(type) {
		case string:
			m, ok := cur.(map[string]any)
			if !ok {
				return nil, false
			}
			if cur, ok = m[k]; !ok {
				return nil, false
			}
		case int:
			l, ok := cur.([]any)
			if !ok || k < 0 || k >= len(l) {
				return nil, false
			}
			cur = l[k]
		}
	}
	return cur, true
}

func setPath(root any, path []any, v any) bool {
	if len(path) == 0 {
		return false
	}
	parent, ok := getPath(root, path[:len(path)-1])
	if !ok {
		return false
	}
	switch k := path[len(path)-1].(type) {
	case string:
		m, ok := parent.(map[string]any)
		if !ok {
			return false
		}
		if _, exists := m[k]; !exists {
			return false
		}
		m[k] = v
	case int:
		l, ok := parent.([]any)
		if !ok || k < 0 || k >= len(l) {
			return false
		}
		l[k] = v
	}
	return true
}
