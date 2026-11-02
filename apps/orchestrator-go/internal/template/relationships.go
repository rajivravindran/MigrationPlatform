package template

import (
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"

	"github.com/ohler55/ojg/jp"
	"github.com/ohler55/ojg/oj"
)

// Business-key relationships (roadmap R10, ADR 0009).
//
// A template may declare the *identity* of the records it creates: an
// entity name and the source business key that names each record. When the
// identity step's call is confirmed by the operation ledger, the platform
// stores (entity, key) → destination id in the organization's and
// campaign's business-key map. Another template (or a later row) refers to
// that record with a {"$lookup"} expression, which resolves to the parent's
// confirmed destination id. $fromResponse stays the way to chain calls of
// one row; $lookup is the way to reach a record migrated by another row or
// another job.

// Duplicate-key policies (Identity.OnDuplicate).
const (
	// DuplicateFail (default): a second row claiming a key that another row
	// already confirmed is refused before anything is sent; the row fails.
	DuplicateFail = "fail"
	// DuplicateFirstWins: the second row is not sent; its identity step
	// replays the first record's receipt, so it resolves to the same record.
	DuplicateFirstWins = "first_wins"
	// DuplicateLatestWins: the second row is sent and its confirmed record
	// replaces the mapping; later lookups resolve to the latest record.
	DuplicateLatestWins = "latest_wins"
)

// Messages of duplicate-key outcomes. Reconciliation and the exception
// queue recognise them in a row's error.
const (
	// DuplicateKeyMessage starts every duplicate-key error.
	DuplicateKeyMessage = "duplicate business key"
	// DuplicateFirstWinsMessage starts the reason a first_wins duplicate
	// was skipped (nothing sent).
	DuplicateFirstWinsMessage = "duplicate business key (first wins)"
	// DuplicateRecordMarker ends the error of a row whose call created a
	// second record for a key another row holds (the record exists).
	DuplicateRecordMarker = "which is a duplicate"
)

// Identity declares which step's confirmed receipt identifies the record a
// row creates (or updates), under which entity name and source business
// key, and what happens when two rows claim one key.
type Identity struct {
	Entity string `json:"entity"`
	// Key is a value expression over the source row: a field reference, a
	// literal, or a list of these (joined with "|") for composite keys.
	Key any `json:"key"`
	// Step names the identity step; empty means reconciliation.step, or the
	// last step.
	Step string `json:"step,omitempty"`
	// IDPath is the JSONPath of the destination id in that step's receipt;
	// empty means reconciliation.idPath.
	IDPath      string `json:"idPath,omitempty"`
	OnDuplicate string `json:"onDuplicate,omitempty"`
}

// Policy is the declared duplicate policy, DuplicateFail by default.
func (i Identity) Policy() string {
	if i.OnDuplicate == "" {
		return DuplicateFail
	}
	return i.OnDuplicate
}

// ResolvedIdentity is the template's identity declaration with its defaults
// filled in: the step and id path it actually uses.
type ResolvedIdentity struct {
	Entity    string
	Key       any
	StepName  string
	StepIndex int
	IDPath    string
	Policy    string
}

var entityNameRe = regexp.MustCompile(`^[A-Za-z][A-Za-z0-9_.-]{0,63}$`)

// ValidEntityName reports whether s may name an entity.
func ValidEntityName(s string) bool { return entityNameRe.MatchString(s) }

// ResolveIdentity returns the identity declaration with defaults applied, or
// nil when the template declares none. An error means the declaration is
// unusable (unknown step, no id path, bad policy or key).
func (rt *RuleTemplate) ResolveIdentity() (*ResolvedIdentity, error) {
	id := rt.Identity
	if id == nil {
		return nil, nil
	}
	if !ValidEntityName(id.Entity) {
		return nil, fmt.Errorf("identity.entity %q is not a valid entity name", id.Entity)
	}
	if err := checkKeyExpr(id.Key); err != nil {
		return nil, fmt.Errorf("identity.key: %w", err)
	}
	switch id.Policy() {
	case DuplicateFail, DuplicateFirstWins, DuplicateLatestWins:
	default:
		return nil, fmt.Errorf("identity.onDuplicate %q is not fail, first_wins or latest_wins", id.OnDuplicate)
	}
	steps := rt.ExecutionSteps()
	if len(steps) == 0 {
		return nil, errors.New("template has no steps")
	}
	name := id.Step
	if name == "" && rt.Reconciliation != nil {
		name = rt.Reconciliation.Step
	}
	index := len(steps) - 1
	if name != "" {
		index = -1
		for i := range steps {
			if steps[i].Name == name {
				index = i
			}
		}
		if index < 0 {
			return nil, fmt.Errorf("identity.step %q is not a step of this template", name)
		}
	}
	path := id.IDPath
	if path == "" && rt.Reconciliation != nil {
		path = rt.Reconciliation.IDPath
	}
	if path == "" {
		return nil, errors.New("identity needs idPath (or reconciliation.idPath) to read the destination id from the receipt")
	}
	if _, err := jp.ParseString(path); err != nil {
		return nil, fmt.Errorf("identity.idPath %q: %w", path, err)
	}
	return &ResolvedIdentity{
		Entity: id.Entity, Key: id.Key, StepName: steps[index].Name, StepIndex: index, IDPath: path, Policy: id.Policy(),
	}, nil
}

// checkKeyExpr accepts the key expressions the platform can batch before a
// row runs: values of the source row only (no step response, no Python).
func checkKeyExpr(expr any) error {
	switch v := expr.(type) {
	case string:
		if v == "" {
			return errors.New("a key cannot be an empty string")
		}
		return nil
	case map[string]any:
		if f, ok := v["$from"].(string); ok && f != "" {
			return nil
		}
		if _, ok := v["$literal"]; ok {
			return nil
		}
		if _, ok := v["$fromResponse"]; ok {
			return errors.New("a key must come from the source row ($from or $literal), not a step response")
		}
		return errors.New("a key is a field name ({\"$from\": ...}), a literal or a list of these")
	case []any:
		if len(v) == 0 {
			return errors.New("a composite key lists at least one part")
		}
		for _, part := range v {
			if _, nested := part.([]any); nested {
				return errors.New("a composite key cannot nest lists")
			}
			if err := checkKeyExpr(part); err != nil {
				return err
			}
		}
		return nil
	}
	return errors.New("a key is a field name ({\"$from\": ...}), a literal or a list of these")
}

// KeySeparator joins the parts of a composite business key.
const KeySeparator = "|"

// RenderKey renders a business-key expression against the source row. ok is
// false when a referenced field is absent or empty: such a row has no key.
func RenderKey(expr any, row map[string]any) (string, bool, error) {
	if err := checkKeyExpr(expr); err != nil {
		return "", false, err
	}
	ctx := &Context{Row: row}
	parts, ok := expr.([]any)
	if !ok {
		parts = []any{expr}
	}
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		s, present, err := resolveValueExpr(p, ctx)
		if err != nil {
			return "", false, err
		}
		if !present || strings.TrimSpace(s) == "" {
			return "", false, nil
		}
		out = append(out, s)
	}
	return strings.Join(out, KeySeparator), true, nil
}

// KeyFields lists the source fields a key expression reads.
func KeyFields(expr any) []string {
	var out []string
	parts, ok := expr.([]any)
	if !ok {
		parts = []any{expr}
	}
	for _, p := range parts {
		if m, ok := p.(map[string]any); ok {
			if f, ok := m["$from"].(string); ok {
				out = append(out, f)
			}
		}
	}
	return out
}

// LookupKey marks a {"$lookup": {...}} expression.
const LookupKey = "$lookup"

// Lookup fields.
const (
	LookupFieldID      = "id"
	LookupFieldReceipt = "receipt"
)

// LookupSpec is a parsed {"$lookup": {entity, key, field, path, optional}}
// expression.
type LookupSpec struct {
	Entity string
	Key    any
	// Field is "id" (the confirmed destination id, default) or "receipt"
	// (the confirmed receipt, optionally narrowed by Path).
	Field string
	Path  string
	// Optional: a row without a value for the key has no parent (the root
	// of a hierarchy); the value is null in a body and omitted in a path,
	// query or header. A key that is present must still resolve.
	Optional bool
}

// ParseLookup validates one $lookup expression body.
func ParseLookup(v any) (LookupSpec, error) {
	m, ok := v.(map[string]any)
	if !ok {
		return LookupSpec{}, errors.New("$lookup takes an object {entity, key, field?, path?, optional?}")
	}
	spec := LookupSpec{Field: LookupFieldID}
	spec.Entity, _ = m["entity"].(string)
	if !ValidEntityName(spec.Entity) {
		return spec, fmt.Errorf("$lookup.entity %q is not a valid entity name", spec.Entity)
	}
	key, ok := m["key"]
	if !ok {
		return spec, errors.New("$lookup needs key: the parent's business key from this row")
	}
	if err := checkKeyExpr(key); err != nil {
		return spec, fmt.Errorf("$lookup.key: %w", err)
	}
	spec.Key = key
	if f, ok := m["field"]; ok {
		s, _ := f.(string)
		switch s {
		case LookupFieldID, LookupFieldReceipt:
			spec.Field = s
		default:
			return spec, fmt.Errorf("$lookup.field %q is not id or receipt", s)
		}
	}
	if p, ok := m["path"]; ok {
		s, _ := p.(string)
		if spec.Field != LookupFieldReceipt {
			return spec, errors.New("$lookup.path is only used with field \"receipt\"")
		}
		if !strings.HasPrefix(s, "$") {
			return spec, fmt.Errorf("$lookup.path %q must be a JSONPath starting with $", s)
		}
		if _, err := jp.ParseString(s); err != nil {
			return spec, fmt.Errorf("$lookup.path %q: %w", s, err)
		}
		spec.Path = s
	}
	if o, ok := m["optional"]; ok {
		b, isBool := o.(bool)
		if !isBool {
			return spec, errors.New("$lookup.optional is true or false")
		}
		spec.Optional = b
	}
	for k := range m {
		switch k {
		case "entity", "key", "field", "path", "optional":
		default:
			return spec, fmt.Errorf("$lookup has no option %q", k)
		}
	}
	return spec, nil
}

// LookupRef identifies one parent record: an entity and a rendered key.
type LookupRef struct {
	Entity string `json:"entity"`
	Key    string `json:"key"`
}

// LookupValue is what the business-key map holds for one reference.
type LookupValue struct {
	// State is "confirmed", or the state of the latest claim on the key
	// (failed, unresolved, blocked). Empty: nothing claimed the key.
	State         string
	DestinationID string
	// Receipt is the parsed confirmed receipt (nil unless loaded).
	Receipt  any
	JobID    int64
	RowIndex int64
	// Reason explains a non-confirmed state (the parent row's error).
	Reason string
}

// LookupStates.
const (
	LookupConfirmed  = "confirmed"
	LookupFailed     = "failed"
	LookupUnresolved = "unresolved"
	LookupBlocked    = "blocked"
)

// Link is a parent reference a row resolved: what it used, for the
// relationship check at reconciliation.
type Link struct {
	Entity        string `json:"entity"`
	Key           string `json:"key"`
	DestinationID string `json:"destinationId"`
	// ParentJobID and ParentRowIndex say which row confirmed the parent.
	ParentJobID    int64 `json:"parentJobId,omitempty"`
	ParentRowIndex int64 `json:"parentRowIndex,omitempty"`
}

// BlockedError is returned when a $lookup cannot resolve: the parent record
// is absent, failed, unresolved or itself blocked. The row that needs it is
// recorded as blocked and retried once the parent resolves.
type BlockedError struct {
	Entity string
	Key    string
	// State is the parent's state ("" when nothing claimed the key).
	State  string
	Reason string
}

func (e *BlockedError) Error() string {
	where := fmt.Sprintf("parent %s %q", e.Entity, e.Key)
	switch e.State {
	case "":
		return where + " has not been migrated in this campaign (absent)"
	case LookupConfirmed:
		return where + " is confirmed but " + e.Reason
	}
	msg := fmt.Sprintf("%s is %s", where, e.State)
	if e.Reason != "" {
		msg += ": " + e.Reason
	}
	return msg
}

// IsBlocked reports whether err (possibly wrapped) is a BlockedError.
func IsBlocked(err error) bool {
	var b *BlockedError
	return errors.As(err, &b)
}

// AsBlocked returns the BlockedError in err, if any.
func AsBlocked(err error) *BlockedError {
	var b *BlockedError
	if errors.As(err, &b) {
		return b
	}
	return nil
}

// ErrLookupsNotResolved is returned when a template uses $lookup but the
// render context carries no resolved lookups (an execution path that did
// not resolve them).
var ErrLookupsNotResolved = errors.New("$lookup values were not resolved before rendering")

// SetLookups gives the context the resolved parent references. Used is
// reset.
func (c *Context) SetLookups(values map[LookupRef]LookupValue) {
	c.Lookups = values
	c.Used = nil
}

// resolveLookup renders a $lookup expression against the resolved values.
func (c *Context) resolveLookup(body any) (any, error) {
	spec, err := ParseLookup(body)
	if err != nil {
		return nil, err
	}
	key, ok, err := RenderKey(spec.Key, c.Row)
	if err != nil {
		return nil, fmt.Errorf("$lookup %s: key: %w", spec.Entity, err)
	}
	if !ok {
		if spec.Optional {
			return nil, nil
		}
		return nil, fmt.Errorf("$lookup %s: the row has no value for the parent key (%s); mark the lookup optional if the record may have no parent", spec.Entity, strings.Join(KeyFields(spec.Key), ", "))
	}
	if c.Lookups == nil {
		return nil, ErrLookupsNotResolved
	}
	ref := LookupRef{Entity: spec.Entity, Key: key}
	val, found := c.Lookups[ref]
	if !found || val.State != LookupConfirmed {
		return nil, &BlockedError{Entity: spec.Entity, Key: key, State: val.State, Reason: val.Reason}
	}
	c.noteLink(Link{Entity: ref.Entity, Key: ref.Key, DestinationID: val.DestinationID, ParentJobID: val.JobID, ParentRowIndex: val.RowIndex})
	if spec.Field == LookupFieldID {
		return val.DestinationID, nil
	}
	if val.Receipt == nil {
		return nil, &BlockedError{Entity: spec.Entity, Key: key, State: LookupConfirmed, Reason: "its receipt was not loaded for this lookup"}
	}
	if spec.Path == "" {
		return val.Receipt, nil
	}
	expr, err := jp.ParseString(spec.Path)
	if err != nil {
		return nil, fmt.Errorf("$lookup %s: invalid path %q: %w", spec.Entity, spec.Path, err)
	}
	results := expr.Get(val.Receipt)
	if len(results) == 0 {
		return nil, fmt.Errorf("$lookup %s %q: JSONPath %q matched nothing in the parent's receipt", spec.Entity, key, spec.Path)
	}
	if len(results) == 1 {
		return results[0], nil
	}
	return results, nil
}

func (c *Context) noteLink(l Link) {
	for _, have := range c.Used {
		if have == l {
			return
		}
	}
	c.Used = append(c.Used, l)
}

// ParseReceipt parses a stored receipt for $lookup field "receipt".
func ParseReceipt(raw []byte) any {
	if len(raw) == 0 {
		return nil
	}
	v, err := oj.Parse(raw)
	if err != nil {
		return nil
	}
	return v
}

// lookupsIn walks a template value and reports every $lookup body in it,
// in a stable order (sorted object keys). $literal values are data and are
// not searched.
func lookupsIn(v any, visit func(body any)) {
	switch x := v.(type) {
	case map[string]any:
		if body, ok := x[LookupKey]; ok {
			visit(body)
			return
		}
		if _, ok := x["$literal"]; ok {
			return
		}
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			lookupsIn(x[k], visit)
		}
	case []any:
		for _, vv := range x {
			lookupsIn(vv, visit)
		}
	}
}

// stepLookupSources are the parts of a step that may hold $lookup.
func stepLookupSources(s Step) []any {
	d := s.Destination
	out := []any{s.Mapping, d.PathParams, d.QueryParams, d.Headers}
	if d.Delivery != nil && d.Delivery.Lookup != nil {
		l := d.Delivery.Lookup
		out = append(out, l.PathParams, l.QueryParams, l.Headers)
	}
	return out
}

// UsesLookups reports whether any step of the template reads a parent
// record through $lookup.
func (rt *RuleTemplate) UsesLookups() bool {
	found := false
	for _, s := range rt.ExecutionSteps() {
		for _, src := range stepLookupSources(s) {
			lookupsIn(src, func(any) { found = true })
		}
	}
	return found
}

// LookupSpecs returns every $lookup expression of the template, validated.
func (rt *RuleTemplate) LookupSpecs() ([]LookupSpec, error) {
	var specs []LookupSpec
	var firstErr error
	for _, s := range rt.ExecutionSteps() {
		for _, src := range stepLookupSources(s) {
			lookupsIn(src, func(body any) {
				spec, err := ParseLookup(body)
				if err != nil && firstErr == nil {
					firstErr = fmt.Errorf("step %q: %w", s.Name, err)
				}
				specs = append(specs, spec)
			})
		}
	}
	return specs, firstErr
}

// WantsReceipts reports whether any lookup needs the parent's receipt, not
// just its id.
func (rt *RuleTemplate) WantsReceipts() bool {
	specs, _ := rt.LookupSpecs()
	for _, s := range specs {
		if s.Field == LookupFieldReceipt {
			return true
		}
	}
	return false
}

// CollectLookupRefs renders the parent references the template needs for one
// source row, de-duplicated. Rows without a value for a key are skipped here;
// rendering reports them as a row failure.
func (rt *RuleTemplate) CollectLookupRefs(row map[string]any) []LookupRef {
	specs, _ := rt.LookupSpecs()
	seen := map[LookupRef]bool{}
	var refs []LookupRef
	for _, s := range specs {
		if s.Entity == "" {
			continue
		}
		key, ok, err := RenderKey(s.Key, row)
		if err != nil || !ok {
			continue
		}
		ref := LookupRef{Entity: s.Entity, Key: key}
		if !seen[ref] {
			seen[ref] = true
			refs = append(refs, ref)
		}
	}
	return refs
}

// CollectLookupRefsForRows is CollectLookupRefs over a batch, de-duplicated
// across rows, sorted by entity and key (a stable activity input).
func (rt *RuleTemplate) CollectLookupRefsForRows(rows []map[string]any) []LookupRef {
	if !rt.UsesLookups() {
		return nil
	}
	seen := map[LookupRef]bool{}
	var refs []LookupRef
	for _, row := range rows {
		for _, ref := range rt.CollectLookupRefs(row) {
			if !seen[ref] {
				seen[ref] = true
				refs = append(refs, ref)
			}
		}
	}
	SortRefs(refs)
	return refs
}

// SortRefs orders references by entity, then key.
func SortRefs(refs []LookupRef) {
	sort.Slice(refs, func(i, j int) bool {
		if refs[i].Entity != refs[j].Entity {
			return refs[i].Entity < refs[j].Entity
		}
		return refs[i].Key < refs[j].Key
	})
}

// SortLinks returns the links ordered by entity, then key (render order
// follows map iteration, which is not stable).
func SortLinks(links []Link) []Link {
	if len(links) == 0 {
		return nil
	}
	out := append([]Link(nil), links...)
	sort.Slice(out, func(i, j int) bool {
		if out[i].Entity != out[j].Entity {
			return out[i].Entity < out[j].Entity
		}
		return out[i].Key < out[j].Key
	})
	return out
}

// CollectLookupRefsIn renders the parent references of every $lookup found
// in values (for example a reconciliation verify block) for one row.
func CollectLookupRefsIn(row map[string]any, values ...any) []LookupRef {
	seen := map[LookupRef]bool{}
	var refs []LookupRef
	for _, v := range values {
		lookupsIn(v, func(body any) {
			spec, err := ParseLookup(body)
			if err != nil {
				return
			}
			key, ok, err := RenderKey(spec.Key, row)
			if err != nil || !ok {
				return
			}
			ref := LookupRef{Entity: spec.Entity, Key: key}
			if !seen[ref] {
				seen[ref] = true
				refs = append(refs, ref)
			}
		})
	}
	SortRefs(refs)
	return refs
}

// IdentityKey renders the row's own business key under the resolved
// identity. ok is false when the row has no key.
func (id *ResolvedIdentity) IdentityKey(row map[string]any) (string, bool, error) {
	if id == nil {
		return "", false, nil
	}
	return RenderKey(id.Key, row)
}
