package activities

import (
	"context"
	"fmt"
	"sync"

	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/template"
)

// chunkRelations carries a chunk's business-key state (ADR 0009): the
// template's identity and one batch of parent lookups for every row the
// chunk still has to run. A nil *chunkRelations means the template neither
// declares an identity nor uses $lookup.
type chunkRelations struct {
	fx           chunkEffects
	identity     *template.ResolvedIdentity
	lookups      bool
	withReceipts bool

	mu    sync.Mutex
	cache map[template.LookupRef]template.LookupValue
}

func newChunkRelations(ctx context.Context, fx chunkEffects, in ProcessRowChunkInput, settled map[int64]string) (*chunkRelations, error) {
	tpl := &in.Template
	identity, err := tpl.ResolveIdentity()
	if err != nil {
		// The API validates identity on save; a template that still fails
		// here cannot map keys, and saying so beats migrating unmapped.
		return nil, temporal.NewNonRetryableApplicationError("template identity: "+err.Error(), ErrTypeRowChunkFailed, err)
	}
	uses := tpl.UsesLookups()
	if identity == nil && !uses {
		return nil, nil
	}
	rel := &chunkRelations{fx: fx, identity: identity, lookups: uses, withReceipts: tpl.WantsReceipts()}
	if !uses {
		return rel, nil
	}
	data := make([]map[string]any, 0, len(in.Rows))
	for _, r := range in.Rows {
		if _, done := settled[r.Index]; !done {
			data = append(data, r.Data)
		}
	}
	refs := tpl.CollectLookupRefsForRows(data)
	values, err := fx.lookups(ctx, in.JobID, refs, rel.withReceipts)
	if err != nil {
		return nil, fmt.Errorf("resolve parent records: %w", err)
	}
	metrics.BusinessKeyLookups.WithLabelValues("batch").Add(float64(len(refs)))
	rel.cache = lookupMap(values)
	return rel, nil
}

func (r *chunkRelations) enabled() bool { return r != nil && r.lookups }

func (r *chunkRelations) isIdentityStep(i int) bool {
	return r != nil && r.identity != nil && r.identity.StepIndex == i
}

func (r *chunkRelations) identityFor(row map[string]any) *RowIdentity {
	if r == nil {
		return nil
	}
	return IdentityForRow(r.identity, row)
}

// forRow returns the row's parent references from the chunk's batch. A
// reference to the template's own entity that the batch did not find
// confirmed is read again: an earlier row of this run may have confirmed it
// since (a hierarchy within one file, in source order). Other misses are
// not re-read; the row is blocked and retried after the run.
func (r *chunkRelations) forRow(ctx context.Context, jobID int64, tpl *template.RuleTemplate, row map[string]any) (map[template.LookupRef]template.LookupValue, error) {
	refs := tpl.CollectLookupRefs(row)
	out := make(map[template.LookupRef]template.LookupValue, len(refs))
	var reread []template.LookupRef
	r.mu.Lock()
	for _, ref := range refs {
		v, ok := r.cache[ref]
		if ok {
			out[ref] = v
		}
		if (!ok || v.State != template.LookupConfirmed) && r.identity != nil && ref.Entity == r.identity.Entity {
			reread = append(reread, ref)
		}
	}
	r.mu.Unlock()
	if len(reread) == 0 {
		return out, nil
	}
	values, err := r.fx.lookups(ctx, jobID, reread, r.withReceipts)
	if err != nil {
		return nil, err
	}
	metrics.BusinessKeyLookups.WithLabelValues("reread").Add(float64(len(reread)))
	fresh := lookupMap(values)
	r.mu.Lock()
	for ref, v := range fresh {
		r.cache[ref] = v
		out[ref] = v
	}
	r.mu.Unlock()
	return out, nil
}
