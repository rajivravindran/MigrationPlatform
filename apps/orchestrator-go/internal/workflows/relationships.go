package workflows

import (
	"fmt"

	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/template"
)

// businessKeysVersion gates business-key relationships in the workflow
// (R10, ADR 0009): resolving $lookup parents (ResolveLookups activities),
// claiming the row's identity and sweeping blocked rows after the run. It is
// consulted only for templates that declare an identity or use $lookup, so
// every history recorded before the change replays unchanged.
const (
	businessKeysChange  = "business-key-relationships"
	businessKeysVersion = 1
)

// Blocked-row sweep bounds: rows whose parents resolved during the run are
// retried at the end of it, at most this many per pass and passes per run
// (each pass can unblock the next level of a hierarchy). Anything left is
// retried by retry-all.
const (
	sweepRowsPerPass = 250
	sweepPasses      = 2
)

// rowRelations is a run's business-key state on the workflow side.
type rowRelations struct {
	identity     *template.ResolvedIdentity
	lookups      bool
	withReceipts bool
}

// relationsFor returns the run's relations, or nil when the template
// declares no identity and no $lookup (or the history predates them).
func relationsFor(ctx workflow.Context, tpl template.RuleTemplate) (*rowRelations, error) {
	identity, err := tpl.ResolveIdentity()
	uses := tpl.UsesLookups()
	if identity == nil && !uses && err == nil {
		return nil, nil
	}
	if workflow.GetVersion(ctx, businessKeysChange, workflow.DefaultVersion, businessKeysVersion) < businessKeysVersion {
		return nil, nil
	}
	if err != nil {
		return nil, temporal.NewNonRetryableApplicationError("template identity: "+err.Error(), "InvalidTemplate", err)
	}
	return &rowRelations{identity: identity, lookups: uses, withReceipts: tpl.WantsReceipts()}, nil
}

func (r *rowRelations) usesLookups() bool { return r != nil && r.lookups }

func (r *rowRelations) identityFor(row map[string]any) *activities.RowIdentity {
	if r == nil {
		return nil
	}
	return activities.IdentityForRow(r.identity, row)
}

func (r *rowRelations) isIdentityStep(i int) bool {
	return r != nil && r.identity != nil && r.identity.StepIndex == i
}

// resolveBatch reads the parent references of a batch in one activity.
func (r *rowRelations) resolveBatch(ctx workflow.Context, jobID int64, tpl template.RuleTemplate, rows []connectors.Row) (map[template.LookupRef]template.LookupValue, error) {
	if !r.usesLookups() {
		return nil, nil
	}
	data := make([]map[string]any, len(rows))
	for i, row := range rows {
		data[i] = row.Data
	}
	return r.resolve(ctx, jobID, tpl.CollectLookupRefsForRows(data))
}

func (r *rowRelations) resolve(ctx workflow.Context, jobID int64, refs []template.LookupRef) (map[template.LookupRef]template.LookupValue, error) {
	out := map[template.LookupRef]template.LookupValue{}
	if len(refs) == 0 {
		return out, nil
	}
	var res activities.ResolveLookupsOutput
	if err := workflow.ExecuteActivity(ctx, "ResolveLookups", activities.ResolveLookupsInput{
		JobID: jobID, Refs: refs, WithReceipts: r.withReceipts,
	}).Get(ctx, &res); err != nil {
		return nil, fmt.Errorf("resolve parent records: %w", err)
	}
	return res.LookupMap(), nil
}

// forRow returns one row's parent references. With a batch the row reads
// from it and re-reads only misses of the template's own entity (an earlier
// row of this run may have confirmed that parent); without one (a retry)
// the row's references are read.
func (r *rowRelations) forRow(ctx workflow.Context, jobID int64, tpl template.RuleTemplate, row map[string]any,
	batch map[template.LookupRef]template.LookupValue) (map[template.LookupRef]template.LookupValue, error) {
	refs := tpl.CollectLookupRefs(row)
	template.SortRefs(refs)
	if batch == nil {
		return r.resolve(ctx, jobID, refs)
	}
	out := make(map[template.LookupRef]template.LookupValue, len(refs))
	var reread []template.LookupRef
	for _, ref := range refs {
		v, ok := batch[ref]
		if ok {
			out[ref] = v
		}
		if (!ok || v.State != template.LookupConfirmed) && r.identity != nil && ref.Entity == r.identity.Entity {
			reread = append(reread, ref)
		}
	}
	if len(reread) == 0 {
		return out, nil
	}
	fresh, err := r.resolve(ctx, jobID, reread)
	if err != nil {
		return nil, err
	}
	for ref, v := range fresh {
		out[ref] = v
		batch[ref] = v
	}
	return out, nil
}

// sweepBlockedRows retries, at the end of a run, the blocked rows whose
// parent records have been confirmed since they were blocked: parents that
// came later in the file, or in a concurrently running job. Each row goes
// through the ordinary retry path (resume at the blocked step).
func sweepBlockedRows(ctx workflow.Context, jobID int64, tpl template.RuleTemplate, rel *rowRelations, result *MigrationWorkflowResult) error {
	if !rel.usesLookups() {
		return nil
	}
	for pass := 0; pass < sweepPasses; pass++ {
		var page activities.ListResolvableBlockedRowsOutput
		if err := workflow.ExecuteActivity(ctx, "ListResolvableBlockedRows", activities.ListResolvableBlockedRowsInput{
			JobID: jobID, Template: tpl, Limit: sweepRowsPerPass,
		}).Get(ctx, &page); err != nil {
			return fmt.Errorf("list blocked rows: %w", err)
		}
		if len(page.RowIndexes) == 0 {
			return nil
		}
		for _, idx := range page.RowIndexes {
			if result.Blocked > 0 {
				result.Blocked--
			}
			if err := retryPersistedRow(ctx, jobID, tpl, rowRetry{rowIndex: idx}, rel, result); err != nil {
				return err
			}
		}
	}
	return nil
}
