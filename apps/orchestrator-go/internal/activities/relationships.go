package activities

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/activity"

	"github.com/migration-platform/orchestrator/internal/template"
)

// Business-key relationships (roadmap R10, ADR 0009).
//
// The business-key map (table business_keys) is scoped by the organization
// and campaign of the job that writes or reads it; the environment is the
// installation's. Every statement joins through jobs, so a job can neither
// read nor claim another organization's or campaign's keys.
//
//   - The identity step's attempt claims the row's key ("pending") in the
//     ledger transaction that opens the attempt, under the template's
//     duplicate policy (decideKeyClaim).
//   - A confirmed mapping is written only by the ledger, in the transaction
//     that records the identity step's succeeded receipt.
//   - Failed, unresolved and blocked outcomes leave a claim with their
//     reason, so a child can say why its parent is missing. A claim never
//     replaces a confirmed mapping or another row's live pending claim.

// ErrTypeKeyBusy: another row is sending a record with the same business
// key. Retryable: once it settles the duplicate policy decides.
const ErrTypeKeyBusy = "BusinessKeyBusy"

// Key claim states (business_keys.state).
const (
	keyPending   = "pending"
	keyConfirmed = template.LookupConfirmed
)

// RowIdentity is a row's own business key under the template's identity
// declaration. On CallEndpointInput it is set for the identity step only;
// on PersistOutcomeInput it names the key a row that did not succeed claims.
type RowIdentity struct {
	Entity      string `json:"entity"`
	Key         string `json:"key"`
	IDPath      string `json:"idPath,omitempty"`
	OnDuplicate string `json:"onDuplicate,omitempty"`
}

func (r *RowIdentity) policy() string {
	if r == nil || r.OnDuplicate == "" {
		return template.DuplicateFail
	}
	return r.OnDuplicate
}

// IdentityForRow renders the row's identity, or nil when the template
// declares none or the row has no key (such a row is not mapped).
func IdentityForRow(id *template.ResolvedIdentity, row map[string]any) *RowIdentity {
	if id == nil {
		return nil
	}
	key, ok, err := id.IdentityKey(row)
	if err != nil || !ok {
		return nil
	}
	return &RowIdentity{Entity: id.Entity, Key: key, IDPath: id.IDPath, OnDuplicate: id.Policy}
}

// ------------------------------------------------------------ lookups

// ResolveLookupsInput asks for the parent records a batch of rows refers to.
// Refs are rendered keys (template.CollectLookupRefsForRows), so one call
// serves a whole ingest batch or chunk.
type ResolveLookupsInput struct {
	JobID int64                `json:"jobId"`
	Refs  []template.LookupRef `json:"refs"`
	// WithReceipts loads the confirmed receipts too (field "receipt" lookups).
	WithReceipts bool `json:"withReceipts,omitempty"`
}

// ResolvedLookup is the map's current entry for one reference. Absent
// references are not returned.
type ResolvedLookup struct {
	Entity        string          `json:"entity"`
	Key           string          `json:"key"`
	State         string          `json:"state"`
	DestinationID string          `json:"destinationId,omitempty"`
	Receipt       json.RawMessage `json:"receipt,omitempty"`
	JobID         int64           `json:"jobId"`
	RowIndex      int64           `json:"rowIndex"`
	Reason        string          `json:"reason,omitempty"`
}

type ResolveLookupsOutput struct {
	Values []ResolvedLookup `json:"values"`
}

// LookupMap turns resolved values into the renderer's map.
func (o ResolveLookupsOutput) LookupMap() map[template.LookupRef]template.LookupValue {
	return lookupMap(o.Values)
}

func lookupMap(values []ResolvedLookup) map[template.LookupRef]template.LookupValue {
	out := make(map[template.LookupRef]template.LookupValue, len(values))
	mergeLookups(out, values)
	return out
}

func mergeLookups(into map[template.LookupRef]template.LookupValue, values []ResolvedLookup) {
	for _, v := range values {
		reason := v.Reason
		if v.State == keyPending && reason == "" {
			reason = fmt.Sprintf("job %d row %d is sending it", v.JobID, v.RowIndex)
		}
		into[template.LookupRef{Entity: v.Entity, Key: v.Key}] = template.LookupValue{
			State: v.State, DestinationID: v.DestinationID, Receipt: template.ParseReceipt(v.Receipt),
			JobID: v.JobID, RowIndex: v.RowIndex, Reason: reason,
		}
	}
}

// maxLookupBatch bounds one statement's array parameters.
const maxLookupBatch = 5000

// ResolveLookups reads the business-key map for the job's organization and
// campaign: one indexed query per 5,000 references, never one per row.
func (a *Activities) ResolveLookups(ctx context.Context, in ResolveLookupsInput) (ResolveLookupsOutput, error) {
	values, err := a.keys.lookup(ctx, in.JobID, in.Refs, in.WithReceipts)
	if err != nil {
		return ResolveLookupsOutput{}, fmt.Errorf("resolve lookups: %w", err)
	}
	return ResolveLookupsOutput{Values: values}, nil
}

// ListResolvableBlockedRowsInput asks which blocked rows of a job can run
// now: every parent record they reference is confirmed.
type ListResolvableBlockedRowsInput struct {
	JobID    int64                 `json:"jobId"`
	Template template.RuleTemplate `json:"template"`
	Limit    int                   `json:"limit"`
}

type ListResolvableBlockedRowsOutput struct {
	RowIndexes []int64 `json:"rowIndexes"`
}

// blockedScanPage is how many blocked rows one query reads.
const blockedScanPage = 1000

// ListResolvableBlockedRows pages through the job's blocked rows (index
// job_rows_status_row_idx) and checks their parents with one batched lookup
// per page. It returns up to Limit rows, in row order.
func (a *Activities) ListResolvableBlockedRows(ctx context.Context, in ListResolvableBlockedRowsInput) (ListResolvableBlockedRowsOutput, error) {
	out := ListResolvableBlockedRowsOutput{}
	limit := in.Limit
	if limit <= 0 {
		limit = 250
	}
	tpl := &in.Template
	after := int64(-1)
	for len(out.RowIndexes) < limit {
		rows, err := a.d.DB.Query(ctx, `
            SELECT row_index, row_json FROM job_rows
            WHERE job_id = $1 AND status = 'blocked'::row_status AND row_index > $2
            ORDER BY row_index ASC LIMIT $3`, in.JobID, after, blockedScanPage)
		if err != nil {
			return out, err
		}
		type blockedRow struct {
			index int64
			data  map[string]any
		}
		var page []blockedRow
		for rows.Next() {
			var r blockedRow
			var raw []byte
			if err := rows.Scan(&r.index, &raw); err != nil {
				rows.Close()
				return out, err
			}
			if len(raw) > 0 {
				_ = json.Unmarshal(raw, &r.data)
			}
			page = append(page, r)
		}
		rows.Close()
		if err := rows.Err(); err != nil {
			return out, err
		}
		if len(page) == 0 {
			break
		}
		data := make([]map[string]any, len(page))
		for i, r := range page {
			data[i] = r.data
		}
		values, err := a.keys.lookup(ctx, in.JobID, tpl.CollectLookupRefsForRows(data), false)
		if err != nil {
			return out, err
		}
		found := lookupMap(values)
		for _, r := range page {
			refs := tpl.CollectLookupRefs(r.data)
			ready := len(refs) > 0
			for _, ref := range refs {
				if found[ref].State != template.LookupConfirmed {
					ready = false
					break
				}
			}
			if ready && len(out.RowIndexes) < limit {
				out.RowIndexes = append(out.RowIndexes, r.index)
			}
		}
		after = page[len(page)-1].index
		if activity.IsActivity(ctx) {
			activity.RecordHeartbeat(ctx, after)
		}
		if len(page) < blockedScanPage {
			break
		}
	}
	return out, nil
}

// relationshipStore reads and claims business keys. The production store is
// Postgres; tests substitute an in-memory one.
type relationshipStore interface {
	lookup(ctx context.Context, jobID int64, refs []template.LookupRef, withReceipts bool) ([]ResolvedLookup, error)
	// claim records a failed, unresolved or blocked outcome for the row's own
	// key, unless the key is confirmed or another row's claim is live.
	claim(ctx context.Context, jobID, rowIndex int64, id RowIdentity, state, reason string) error
}

type pgRelationships struct{ db *pgxpool.Pool }

func (s pgRelationships) lookup(ctx context.Context, jobID int64, refs []template.LookupRef, withReceipts bool) ([]ResolvedLookup, error) {
	if s.db == nil || len(refs) == 0 {
		return nil, nil
	}
	var out []ResolvedLookup
	for start := 0; start < len(refs); start += maxLookupBatch {
		end := min(start+maxLookupBatch, len(refs))
		entities := make([]string, 0, end-start)
		keys := make([]string, 0, end-start)
		for _, r := range refs[start:end] {
			entities = append(entities, r.Entity)
			keys = append(keys, r.Key)
		}
		rows, err := s.db.Query(ctx, `
            SELECT k.entity, k.business_key, k.state, COALESCE(k.destination_id, ''),
                   CASE WHEN $4 THEN k.receipt_json END, k.job_id, k.row_index, COALESCE(k.reason, '')
            FROM jobs j
            CROSS JOIN unnest($2::text[], $3::text[]) AS r(entity, business_key)
            JOIN business_keys k ON k.org_id = j.org_id AND k.campaign_id = j.campaign_id
                 AND k.entity = r.entity AND k.business_key = r.business_key
            WHERE j.id = $1`, jobID, entities, keys, withReceipts)
		if err != nil {
			return nil, err
		}
		for rows.Next() {
			var v ResolvedLookup
			var receipt []byte
			if err := rows.Scan(&v.Entity, &v.Key, &v.State, &v.DestinationID, &receipt, &v.JobID, &v.RowIndex, &v.Reason); err != nil {
				rows.Close()
				return nil, err
			}
			if len(receipt) > 0 {
				v.Receipt = json.RawMessage(receipt)
			}
			out = append(out, v)
		}
		rows.Close()
		if err := rows.Err(); err != nil {
			return nil, err
		}
	}
	return out, nil
}

func (s pgRelationships) claim(ctx context.Context, jobID, rowIndex int64, id RowIdentity, state, reason string) error {
	if s.db == nil {
		return nil
	}
	return claimKey(ctx, s.db, jobID, rowIndex, id, state, reason)
}

type execer interface {
	Exec(ctx context.Context, sql string, args ...any) (pgconn.CommandTag, error)
}

// keyClaimStale is how long a pending claim protects a key without its
// attempt finishing: past the operation lease the claim's attempt has been
// cancelled, and its outcome is unknown.
const keyClaimStale = operationLease

// claimKey upserts a failed, unresolved or blocked claim. It replaces only
// the row's own claim, or another row's failed or blocked one (no record
// exists for those). A confirmed mapping, and another row's pending or
// unresolved claim (its record may exist), are kept.
func claimKey(ctx context.Context, db execer, jobID, rowIndex int64, id RowIdentity, state, reason string) error {
	_, err := db.Exec(ctx, `
        INSERT INTO business_keys (org_id, campaign_id, entity, business_key, state, reason, job_id, row_index, environment, updated_at)
        SELECT j.org_id, j.campaign_id, $3, $4, $5, NULLIF($6, ''), j.id, $2, j.environment, now()
        FROM jobs j WHERE j.id = $1
        ON CONFLICT (org_id, campaign_id, entity, business_key) DO UPDATE SET
            state = EXCLUDED.state, reason = EXCLUDED.reason, job_id = EXCLUDED.job_id, row_index = EXCLUDED.row_index,
            destination_id = NULL, receipt_status = NULL, receipt_json = NULL, confirmed_at = NULL,
            step_name = NULL, attempt_id = NULL, updated_at = now()
        WHERE business_keys.state <> 'confirmed'
          AND (business_keys.state IN ('failed', 'blocked')
               OR (business_keys.job_id = EXCLUDED.job_id AND business_keys.row_index = EXCLUDED.row_index))`,
		jobID, rowIndex, id.Entity, id.Key, state, excerptReason(reason))
	return err
}

// -------------------------------------------------- claim at send time

// keyHolder is the map's row for a key, read under lock when an identity
// attempt starts.
type keyHolder struct {
	State         string
	JobID         int64
	RowIndex      int64
	DestinationID string
	Reason        string
	UpdatedAt     time.Time
}

type keyClaimKind int

const (
	// keyProceed: send; claim the key "pending" unless it is confirmed.
	keyProceed keyClaimKind = iota
	// keyRefuse: send nothing; the row fails with the reason.
	keyRefuse
	// keySkip: send nothing; the row is skipped (first wins).
	keySkip
	// keyBusy: another row's send is in flight; retry.
	keyBusy
)

type keyClaimDecision struct {
	Kind   keyClaimKind
	Reason string
	// Pending: write the pending claim (no confirmed mapping to keep).
	Pending bool
}

// Duplicate-key messages (the markers live in the template package).
const (
	DuplicateKeyPrefix  = template.DuplicateKeyMessage
	DuplicateFirstWins  = template.DuplicateFirstWinsMessage
	duplicatePolicyHint = "declare identity.onDuplicate first_wins to skip records already migrated, or latest_wins to update them"
)

// decideKeyClaim applies the duplicate policy when a row's identity step is
// about to be sent. h is the key's current holder (nil: unclaimed).
//
//	holder              fail                 first_wins           latest_wins
//	none / same row     send                 send                 send
//	confirmed (other)   refuse               skip                 send
//	pending, live       busy                 busy                 send
//	pending, stale      refuse               refuse               send
//	unresolved          refuse               refuse               send
//	failed / blocked    send (take over)     send (take over)     send
//
// A stale pending claim and an unresolved one mean another row's record
// may exist; only latest_wins accepts that.
func decideKeyClaim(h *keyHolder, me RowIdentity, jobID, rowIndex int64, now time.Time) keyClaimDecision {
	if h == nil {
		return keyClaimDecision{Kind: keyProceed, Pending: true}
	}
	if h.JobID == jobID && h.RowIndex == rowIndex {
		return keyClaimDecision{Kind: keyProceed, Pending: h.State != keyConfirmed}
	}
	who := fmt.Sprintf("job %d row %d", h.JobID, h.RowIndex)
	policy := me.policy()
	state := h.State
	if state == keyPending && now.Sub(h.UpdatedAt) > keyClaimStale {
		state = template.LookupUnresolved
	}
	switch state {
	case keyConfirmed:
		switch policy {
		case template.DuplicateLatestWins:
			return keyClaimDecision{Kind: keyProceed}
		case template.DuplicateFirstWins:
			return keyClaimDecision{Kind: keySkip, Reason: fmt.Sprintf("%s: %s %q was already migrated as destination record %s by %s; this record was not sent",
				DuplicateFirstWins, me.Entity, me.Key, h.DestinationID, who)}
		}
		return keyClaimDecision{Kind: keyRefuse, Reason: fmt.Sprintf("%s: %s %q is already migrated as destination record %s by %s; nothing was sent (%s)",
			DuplicateKeyPrefix, me.Entity, me.Key, h.DestinationID, who, duplicatePolicyHint)}
	case keyPending:
		if policy == template.DuplicateLatestWins {
			return keyClaimDecision{Kind: keyProceed, Pending: true}
		}
		return keyClaimDecision{Kind: keyBusy, Reason: fmt.Sprintf("%s %q is being sent by %s; waiting for it to settle", me.Entity, me.Key, who)}
	case template.LookupUnresolved:
		if policy == template.DuplicateLatestWins {
			return keyClaimDecision{Kind: keyProceed, Pending: true}
		}
		return keyClaimDecision{Kind: keyRefuse, Reason: fmt.Sprintf("%s: %s %q was sent by %s and its outcome is unknown, so this record may duplicate it; resolve that row first (nothing was sent)",
			DuplicateKeyPrefix, me.Entity, me.Key, who)}
	}
	// failed or blocked: nothing exists for the key; this row takes it over.
	return keyClaimDecision{Kind: keyProceed, Pending: true}
}

// readKeyHolderTx reads and locks the key's row for this job's scope.
func readKeyHolderTx(ctx context.Context, tx pgx.Tx, jobID int64, id RowIdentity) (*keyHolder, error) {
	var h keyHolder
	var dest, reason *string
	err := tx.QueryRow(ctx, `
        SELECT k.state, k.job_id, k.row_index, k.destination_id, k.reason, k.updated_at
        FROM business_keys k JOIN jobs j ON j.org_id = k.org_id AND j.campaign_id = k.campaign_id
        WHERE j.id = $1 AND k.entity = $2 AND k.business_key = $3
        FOR UPDATE OF k`, jobID, id.Entity, id.Key).Scan(&h.State, &h.JobID, &h.RowIndex, &dest, &reason, &h.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	if dest != nil {
		h.DestinationID = *dest
	}
	if reason != nil {
		h.Reason = *reason
	}
	return &h, nil
}

// claimPendingTx takes (or refreshes) the row's pending claim.
func claimPendingTx(ctx context.Context, tx pgx.Tx, op operationRef, attemptID string, id RowIdentity) error {
	_, err := tx.Exec(ctx, `
        INSERT INTO business_keys (org_id, campaign_id, entity, business_key, state, job_id, row_index, step_name, attempt_id, environment, updated_at)
        SELECT j.org_id, j.campaign_id, $3, $4, 'pending', j.id, $2, $5, $6, j.environment, now()
        FROM jobs j WHERE j.id = $1
        ON CONFLICT (org_id, campaign_id, entity, business_key) DO UPDATE SET
            state = 'pending', reason = NULL, job_id = EXCLUDED.job_id, row_index = EXCLUDED.row_index,
            destination_id = NULL, receipt_status = NULL, receipt_json = NULL, confirmed_at = NULL,
            step_name = EXCLUDED.step_name, attempt_id = EXCLUDED.attempt_id, updated_at = now()
        WHERE business_keys.state <> 'confirmed'`,
		op.JobID, op.RowIndex, id.Entity, id.Key, op.StepName, attemptID)
	return err
}

// ------------------------------------------------- confirm at receipt

// confirmKeyTx writes the confirmed mapping for a succeeded identity step,
// in the transaction that records the receipt. It returns a conflict
// instead of an error when the policy refuses this row's record (the key
// was confirmed by another row while this one was sending): the caller has
// recorded the receipt and must commit it, because the record exists.
func confirmKeyTx(ctx context.Context, tx pgx.Tx, op operationRef, attemptID string, id RowIdentity, status int, receipt json.RawMessage) (string, error) {
	destID, err := destinationIDFromReceipt(receipt, id.IDPath)
	if err != nil {
		reason := fmt.Sprintf("the identity step succeeded but its receipt has no destination id: %v", err)
		if cerr := claimKeyTx(ctx, tx, op, id, template.LookupFailed, reason); cerr != nil {
			return "", cerr
		}
		return "", nil
	}
	h, err := readKeyHolderTx(ctx, tx, op.JobID, id)
	if err != nil {
		return "", err
	}
	if h != nil && h.State == keyConfirmed && !(h.JobID == op.JobID && h.RowIndex == op.RowIndex) && h.DestinationID != destID {
		switch id.policy() {
		case template.DuplicateLatestWins:
		case template.DuplicateFirstWins:
			return fmt.Sprintf("%s: %s %q was confirmed as destination record %s by job %d row %d while this row was sending; this row created record %s, %s",
				DuplicateFirstWins, id.Entity, id.Key, h.DestinationID, h.JobID, h.RowIndex, destID, template.DuplicateRecordMarker), nil
		default:
			return fmt.Sprintf("%s: %s %q is confirmed as destination record %s by job %d row %d; this row created record %s, %s",
				DuplicateKeyPrefix, id.Entity, id.Key, h.DestinationID, h.JobID, h.RowIndex, destID, template.DuplicateRecordMarker), nil
		}
	}
	_, err = tx.Exec(ctx, `
        INSERT INTO business_keys (org_id, campaign_id, entity, business_key, state, destination_id, receipt_status, receipt_json, reason,
                                   job_id, row_index, step_name, attempt_id, environment, confirmed_at, updated_at)
        SELECT j.org_id, j.campaign_id, $3, $4, 'confirmed', $5, $6, $7, NULL, j.id, $2, $8, $9, j.environment, now(), now()
        FROM jobs j WHERE j.id = $1
        ON CONFLICT (org_id, campaign_id, entity, business_key) DO UPDATE SET
            state = 'confirmed', destination_id = EXCLUDED.destination_id, receipt_status = EXCLUDED.receipt_status,
            receipt_json = EXCLUDED.receipt_json, reason = NULL, job_id = EXCLUDED.job_id, row_index = EXCLUDED.row_index,
            step_name = EXCLUDED.step_name, attempt_id = EXCLUDED.attempt_id, confirmed_at = now(), updated_at = now()`,
		op.JobID, op.RowIndex, id.Entity, id.Key, destID, zeroToNil(status), nullIfJSON(receipt),
		nullIf(op.StepName), nullIf(attemptID))
	return "", err
}

// claimKeyTx is claimKey inside the ledger transaction.
func claimKeyTx(ctx context.Context, tx pgx.Tx, op operationRef, id RowIdentity, state, reason string) error {
	return claimKey(ctx, tx, op.JobID, op.RowIndex, id, state, reason)
}

// replayConflict re-derives a conflict for a replayed identity receipt: the
// earlier attempt's confirmation may have been refused under the policy.
func replayConflictTx(ctx context.Context, tx pgx.Tx, op operationRef, id RowIdentity, receipt json.RawMessage) (string, error) {
	destID, err := destinationIDFromReceipt(receipt, id.IDPath)
	if err != nil {
		return "", nil
	}
	h, err := readKeyHolderTx(ctx, tx, op.JobID, id)
	if err != nil || h == nil {
		return "", err
	}
	if h.State == keyConfirmed && !(h.JobID == op.JobID && h.RowIndex == op.RowIndex) && h.DestinationID != destID &&
		id.policy() != template.DuplicateLatestWins {
		return fmt.Sprintf("%s: %s %q is confirmed as destination record %s by job %d row %d; this row created record %s, %s",
			DuplicateKeyPrefix, id.Entity, id.Key, h.DestinationID, h.JobID, h.RowIndex, destID, template.DuplicateRecordMarker), nil
	}
	return "", nil
}

// destinationIDFromReceipt extracts the identity step's destination id.
func destinationIDFromReceipt(receipt json.RawMessage, idPath string) (string, error) {
	if template.ParseReceipt(receipt) == nil {
		return "", errors.New("the receipt is empty or not JSON")
	}
	ctx := template.NewContext(nil)
	ctx.AddResponseJSON("receipt", receipt)
	v, err := ctx.ResolveResponsePath("receipt", idPath)
	if err != nil {
		return "", fmt.Errorf("JSONPath %q matched nothing", idPath)
	}
	switch x := v.(type) {
	case nil:
		return "", fmt.Errorf("JSONPath %q is null", idPath)
	case string:
		if x == "" {
			return "", fmt.Errorf("JSONPath %q is empty", idPath)
		}
		return x, nil
	case []any, map[string]any:
		return "", fmt.Errorf("JSONPath %q is not a single scalar", idPath)
	case float64:
		if x == float64(int64(x)) {
			return fmt.Sprintf("%d", int64(x)), nil
		}
		return fmt.Sprint(x), nil
	default:
		return fmt.Sprint(x), nil
	}
}

func excerptReason(s string) string {
	if len(s) > 500 {
		return s[:500] + "…"
	}
	return s
}
