package workflows

import (
	"errors"
	"fmt"
	"path"
	"sort"
	"strings"
	"time"

	"go.temporal.io/api/enums/v1"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/workflow"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/batch"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/priority"
)

// WatchPrefixWorkflowInput is fired by Temporal Schedules bound to a
// watched_prefix or watched_sftp connector. It lists new objects and starts one
// MigrationWorkflow child per plain file, or one BatchWorkflow child per archive.
type WatchPrefixWorkflowInput struct {
	OrgID               int64     `json:"orgId"`
	ScheduleID          int64     `json:"scheduleId"`
	RuleTemplateID      int64     `json:"ruleTemplateId"`
	RuleTemplateVersion int32     `json:"ruleTemplateVersion"`
	ConnectorID         int64     `json:"connectorId"`
	ScheduledTime       time.Time `json:"scheduledTime,omitempty"`
	// PlanID routes arrivals into a migration plan: archives become plan
	// intakes and files matching a step's pattern become plan runs. Files no
	// step matches keep the schedule's single-template behaviour.
	PlanID int64 `json:"planId,omitempty"`
}

// watchActiveTemplateChange gates, via workflow.GetVersion, starting a
// watched file's MigrationWorkflow with the template binding the job was
// created with (the template's active version, DEF-016) instead of the
// schedule's own. Histories recorded before it keep the schedule's binding.
const watchActiveTemplateChange = "watch-active-template-version"

// watchIntakePriorityChange gates, via workflow.GetVersion, intake
// priorities (BL-007): loading the schedule's and connector's priority
// policy, deciding each new object's band, starting a fire's new objects
// highest band first and recording the band on the job or package.
// Histories recorded before it start in list order at the default band.
const watchIntakePriorityChange = "watch-intake-priority"

type WatchPrefixWorkflowResult struct {
	Listed  int `json:"listed"`
	Started int `json:"started"`
	Skipped int `json:"skipped"`
	Failed  int `json:"failed"`
}

// WatchPrefixWorkflow discovers new objects under a connector's source
// (MinIO/S3 prefix or SFTP path) and starts an idempotent child workflow per object.
func WatchPrefixWorkflow(ctx workflow.Context, in WatchPrefixWorkflowInput) (*WatchPrefixWorkflowResult, error) {
	log := workflow.GetLogger(ctx)
	log.Info("WatchPrefixWorkflow start",
		"scheduleId", in.ScheduleID, "connectorId", in.ConnectorID, "orgId", in.OrgID)

	ao := defaultActivityOptions(nil)
	ctx = workflow.WithActivityOptions(ctx, ao)
	if err := requireLicensed(ctx); err != nil {
		return nil, err
	}

	result := &WatchPrefixWorkflowResult{}
	scheduled := in.ScheduledTime
	if scheduled.IsZero() {
		scheduled = workflow.Now(ctx)
	}

	var conn activities.LoadConnectorOutput
	if err := workflow.ExecuteActivity(ctx, "LoadConnector", activities.LoadConnectorInput{
		OrgID: in.OrgID, ConnectorID: in.ConnectorID,
	}).Get(ctx, &conn); err != nil {
		return result, fmt.Errorf("load connector: %w", err)
	}

	kind := strings.ToLower(conn.Kind)
	var listedObjs []connectors.ObjectInfo
	var workBucket string
	stageFromSFTP := false

	switch kind {
	case "watched_prefix", "watched-prefix":
		bucket, _ := conn.Config["bucket"].(string)
		prefix, _ := conn.Config["prefix"].(string)
		glob, _ := conn.Config["glob"].(string)
		sortBy, _ := conn.Config["sort"].(string)
		if bucket == "" {
			if def, ok := conn.Config["s3_bucket"].(string); ok {
				bucket = def
			}
		}
		if glob == "" {
			glob = "*"
		}
		if sortBy == "" {
			sortBy = "lexical"
		}
		var listed activities.ListPrefixObjectsOutput
		if err := workflow.ExecuteActivity(ctx, "ListPrefixObjects", activities.ListPrefixObjectsInput{
			OrgID: in.OrgID, Bucket: bucket, Prefix: prefix, Glob: glob, Sort: sortBy,
		}).Get(ctx, &listed); err != nil {
			return result, fmt.Errorf("list objects: %w", err)
		}
		listedObjs = listed.Objects
		workBucket = bucket

	case "watched_sftp", "sftp":
		var listed activities.ListSftpObjectsOutput
		if err := workflow.ExecuteActivity(ctx, "ListSftpObjects", activities.ListSftpObjectsInput{
			OrgID: in.OrgID, ConnectorID: in.ConnectorID,
		}).Get(ctx, &listed); err != nil {
			return result, fmt.Errorf("list sftp objects: %w", err)
		}
		listedObjs = listed.Objects
		workBucket = listed.StagingBucket
		stageFromSFTP = true

	default:
		return result, fmt.Errorf("connector %d kind %q is not a watched arrival connector", in.ConnectorID, conn.Kind)
	}

	result.Listed = len(listedObjs)

	// Discovery progress is scoped to this schedule (the execution intent);
	// the legacy connector-wide cursor still counts as seen. See
	// activities.SeenObjects for the policy.
	seen := activities.SeenObjects(conn.Config, in.ScheduleID)

	// Intake priority (BL-007): the schedule's and connector's settings
	// decide a band here; objects they leave undecided get their band from
	// their metadata (object store only) or the default, in the start
	// activity. SFTP files are staged copies without metadata.
	intakePriority := workflow.GetVersion(ctx, watchIntakePriorityChange, workflow.DefaultVersion, 1) >= 1
	var policy *priority.Policy
	hasObjectMetadata := !stageFromSFTP
	if intakePriority {
		var pol activities.LoadIntakePolicyOutput
		if err := workflow.ExecuteActivity(ctx, "LoadIntakePolicy", activities.LoadIntakePolicyInput{
			OrgID: in.OrgID, ScheduleID: in.ScheduleID, ConnectorID: in.ConnectorID,
		}).Get(ctx, &pol); err != nil {
			return result, fmt.Errorf("load intake policy: %w", err)
		}
		if pol.Warning != "" {
			log.Warn("connector priority settings ignored", "connectorId", in.ConnectorID, "reason", pol.Warning)
		}
		policy = &pol.Policy
	}

	type workItem struct {
		remoteKey string // cursor key (remote path or object key)
		bucket    string
		key       string // object-store key used by child workflows
		etag      string // discovery version (object ETag, or SFTP fingerprint)
		size      int64
		// contentETag is the staged object's own ETag when etag is a
		// fingerprint; empty when etag already is the content version.
		contentETag string
		// decided is the band the settings chose (nil: metadata or the
		// default decides); band orders this fire's starts.
		decided *priority.Decision
		band    priority.Band
	}

	var newObjs []workItem
	var newArchives []workItem
	for _, obj := range listedObjs {
		// Quarantine copies live under .../failed/yyyy/mm/dd/ — never re-ingest them.
		if strings.Contains(obj.Key, "/failed/") || strings.HasPrefix(obj.Key, "failed/") {
			result.Skipped++
			continue
		}
		if etag, ok := seen[obj.Key]; ok && etag == obj.ETag {
			result.Skipped++
			continue
		}
		item := workItem{
			remoteKey: obj.Key,
			bucket:    workBucket,
			key:       obj.Key,
			etag:      obj.ETag,
			size:      obj.Size,
			band:      priority.Default,
		}
		if policy != nil {
			if d, ok := priority.Decide(*policy, path.Base(obj.Key), obj.Key); ok {
				d := d
				item.decided, item.band = &d, d.Band
			}
		}
		if stageFromSFTP {
			var staged activities.StageSftpObjectOutput
			err := workflow.ExecuteActivity(ctx, "StageSftpObject", activities.StageSftpObjectInput{
				OrgID: in.OrgID, ConnectorID: in.ConnectorID,
				RemoteKey: obj.Key, ETag: obj.ETag, Size: obj.Size,
			}).Get(ctx, &staged)
			if err != nil {
				log.Error("StageSftpObject failed", "key", obj.Key, "err", err)
				result.Failed++
				continue
			}
			item.bucket = staged.Bucket
			item.key = staged.Key
			item.etag = staged.ETag
			item.size = staged.Size
			item.contentETag = staged.ObjectETag
		}
		if batch.IsArchive(obj.Key) {
			newArchives = append(newArchives, item)
			continue
		}
		newObjs = append(newObjs, item)
	}
	if intakePriority {
		// Within one fire, start the highest band first; list order
		// (lexical or mtime) holds within a band. Objects whose band only
		// their metadata decides sort at the default band here; the
		// admission gate orders them by their recorded band afterwards.
		byBand := func(items []workItem) {
			sort.SliceStable(items, func(i, j int) bool { return items[i].band < items[j].band })
		}
		byBand(newArchives)
		byBand(newObjs)
	}

	advanced := map[string]string{}
	for _, obj := range newArchives {
		if in.PlanID != 0 {
			if err := startPlanIntake(ctx, in, obj.bucket, obj.key, obj.etag, obj.size); err != nil {
				log.Error("plan intake failed", "key", obj.remoteKey, "err", err)
				result.Failed++
				continue
			}
			result.Started++
			advanced[obj.remoteKey] = obj.etag
			continue
		}
		var started activities.StartBatchOutput
		err := workflow.ExecuteActivity(ctx, "StartBatch", activities.StartBatchInput{
			OrgID: in.OrgID, ScheduleID: in.ScheduleID, ConnectorID: in.ConnectorID,
			Bucket: obj.bucket, Key: obj.key, ETag: obj.etag, Size: obj.size, ScheduledTime: scheduled,
			Priority: obj.decided, HasObjectMetadata: hasObjectMetadata && intakePriority,
		}).Get(ctx, &started)
		if err != nil {
			log.Error("StartBatch failed", "key", obj.remoteKey, "err", err)
			result.Failed++
			continue
		}

		cwo := workflow.ChildWorkflowOptions{
			WorkflowID:               started.WorkflowID,
			TaskQueue:                "migration",
			WorkflowExecutionTimeout: 48 * time.Hour,
			WorkflowIDReusePolicy:    enums.WORKFLOW_ID_REUSE_POLICY_ALLOW_DUPLICATE_FAILED_ONLY,
			// WatchPrefix only waits for child *start*, then completes. Default
			// ParentClosePolicy TERMINATE would kill BatchWorkflow mid-unpack.
			ParentClosePolicy: enums.PARENT_CLOSE_POLICY_ABANDON,
			RetryPolicy:       &temporal.RetryPolicy{MaximumAttempts: 1},
		}
		childCtx := workflow.WithChildOptions(ctx, cwo)
		child := workflow.ExecuteChildWorkflow(childCtx, BatchWorkflow, BatchWorkflowInput{
			OrgID: in.OrgID, BatchID: started.BatchID, ScheduleID: in.ScheduleID,
			ConnectorID: in.ConnectorID, Bucket: obj.bucket, Key: obj.key, ETag: obj.etag,
			Size: obj.size, ScheduledTime: scheduled,
		})
		var exec workflow.Execution
		if err := child.GetChildWorkflowExecution().Get(ctx, &exec); err != nil {
			var already *temporal.ChildWorkflowExecutionAlreadyStartedError
			if temporal.IsWorkflowExecutionAlreadyStartedError(err) || errors.As(err, &already) ||
				strings.Contains(err.Error(), "already started") || strings.Contains(err.Error(), "AlreadyStarted") {
				result.Skipped++
				advanced[obj.remoteKey] = obj.etag
				continue
			}
			log.Error("batch child start failed", "key", obj.remoteKey, "err", err)
			result.Failed++
			continue
		}
		if err := workflow.ExecuteActivity(ctx, "MarkBatchRunning", activities.MarkBatchRunningInput{
			BatchID: started.BatchID, RunID: exec.RunID,
		}).Get(ctx, nil); err != nil {
			return result, fmt.Errorf("mark batch running: %w", err)
		}
		result.Started++
		advanced[obj.remoteKey] = obj.etag
	}

	for _, obj := range newObjs {
		if in.PlanID != 0 {
			var routed activities.RoutePlanFileOutput
			if err := workflow.ExecuteActivity(ctx, "RoutePlanFile", activities.RoutePlanFileInput{
				OrgID: in.OrgID, PlanID: in.PlanID, ScheduleID: in.ScheduleID,
				Bucket: obj.bucket, Key: obj.key, Filename: path.Base(obj.remoteKey), ETag: obj.etag, Size: obj.size,
				FallbackTemplateID: in.RuleTemplateID, FallbackTemplateVersion: in.RuleTemplateVersion,
			}).Get(ctx, &routed); err != nil {
				log.Error("RoutePlanFile failed", "key", obj.remoteKey, "err", err)
				result.Failed++
				continue
			}
			if routed.Matched {
				if routed.WorkflowID != "" {
					if err := startPlanRunChild(ctx, in.OrgID, activities.PlanRunRef{PlanRunID: routed.PlanRunID, WorkflowID: routed.WorkflowID}); err != nil {
						log.Error("plan run start failed", "key", obj.remoteKey, "err", err)
						result.Failed++
						continue
					}
					result.Started++
				} else {
					result.Failed++
				}
				advanced[obj.remoteKey] = obj.etag
				continue
			}
		}
		var started activities.StartWatchObjectJobOutput
		err := workflow.ExecuteActivity(ctx, "StartWatchObjectJob", activities.StartWatchObjectJobInput{
			OrgID: in.OrgID, ScheduleID: in.ScheduleID,
			RuleTemplateID: in.RuleTemplateID, RuleTemplateVersion: in.RuleTemplateVersion,
			ConnectorID: in.ConnectorID, Bucket: obj.bucket,
			Key: obj.key, ETag: obj.etag, Size: obj.size, ScheduledTime: scheduled,
			ContentETag: obj.contentETag,
			Priority:    obj.decided, HasObjectMetadata: hasObjectMetadata && intakePriority,
		}).Get(ctx, &started)
		if err != nil {
			log.Error("StartWatchObjectJob failed", "key", obj.remoteKey, "err", err)
			result.Failed++
			continue
		}

		cwo := workflow.ChildWorkflowOptions{
			WorkflowID:               started.WorkflowID,
			TaskQueue:                "migration",
			WorkflowExecutionTimeout: 24 * time.Hour,
			WorkflowIDReusePolicy:    enums.WORKFLOW_ID_REUSE_POLICY_ALLOW_DUPLICATE_FAILED_ONLY,
			// Same as batch children: parent returns after start; must not terminate.
			ParentClosePolicy: enums.PARENT_CLOSE_POLICY_ABANDON,
			RetryPolicy: &temporal.RetryPolicy{
				MaximumAttempts: 1,
			},
		}
		childCtx := workflow.WithChildOptions(ctx, cwo)

		// The job row carries the binding StartWatchObjectJob chose (the
		// template's active version, DEF-016); the child must run the same
		// one. Histories recorded before this change keep the schedule's
		// own binding.
		tplID, tplVer := in.RuleTemplateID, in.RuleTemplateVersion
		if workflow.GetVersion(ctx, watchActiveTemplateChange, workflow.DefaultVersion, 1) >= 1 && started.RuleTemplateID != 0 {
			tplID, tplVer = started.RuleTemplateID, started.RuleTemplateVersion
		}
		child := workflow.ExecuteChildWorkflow(childCtx, MigrationWorkflow, MigrationWorkflowInput{
			OrgID:               in.OrgID,
			JobID:               started.JobID,
			RuleTemplateID:      tplID,
			RuleTemplateVersion: tplVer,
			ScheduleID:          in.ScheduleID,
			ScheduledTime:       scheduled,
			SourceRef: map[string]any{
				"type":      "minio",
				"source_id": started.SourceID,
				"bucket":    obj.bucket,
				"key":       obj.key,
				"filename":  path.Base(obj.remoteKey),
				"size":      obj.size,
				"etag":      obj.etag,
			},
		})

		var exec workflow.Execution
		if err := child.GetChildWorkflowExecution().Get(ctx, &exec); err != nil {
			var already *temporal.ChildWorkflowExecutionAlreadyStartedError
			if temporal.IsWorkflowExecutionAlreadyStartedError(err) || errors.As(err, &already) {
				result.Skipped++
				advanced[obj.remoteKey] = obj.etag
				continue
			}
			// Fallback string match — SDK error types vary by version.
			if strings.Contains(err.Error(), "already started") || strings.Contains(err.Error(), "AlreadyStarted") {
				result.Skipped++
				advanced[obj.remoteKey] = obj.etag
				continue
			}
			log.Error("child start failed", "key", obj.remoteKey, "err", err)
			result.Failed++
			continue
		}
		if err := workflow.ExecuteActivity(ctx, "MarkJobRunning", activities.MarkJobRunningInput{
			JobID: started.JobID, RunID: exec.RunID,
		}).Get(ctx, nil); err != nil {
			return result, fmt.Errorf("mark watch job running: %w", err)
		}

		result.Started++
		advanced[obj.remoteKey] = obj.etag
	}

	if len(advanced) > 0 {
		if err := workflow.ExecuteActivity(ctx, "AdvanceConnectorCursor", activities.AdvanceConnectorCursorInput{
			OrgID: in.OrgID, ConnectorID: in.ConnectorID, ScheduleID: in.ScheduleID, Seen: advanced,
		}).Get(ctx, nil); err != nil {
			return result, fmt.Errorf("advance cursor: %w", err)
		}
	}

	log.Info("WatchPrefixWorkflow done",
		"listed", result.Listed, "started", result.Started, "skipped", result.Skipped, "failed", result.Failed)
	return result, nil
}

// startPlanIntake records a watched archive for the schedule's plan and
// starts a detached PlanArchiveWorkflow for it.
func startPlanIntake(ctx workflow.Context, in WatchPrefixWorkflowInput, bucket, key, etag string, size int64) error {
	var intake activities.CreatePlanIntakeOutput
	if err := workflow.ExecuteActivity(ctx, "CreatePlanIntake", activities.CreatePlanIntakeInput{
		OrgID: in.OrgID, PlanID: in.PlanID, ScheduleID: in.ScheduleID, Bucket: bucket, Key: key, ETag: etag, Size: size,
	}).Get(ctx, &intake); err != nil {
		return err
	}
	childCtx := workflow.WithChildOptions(ctx, workflow.ChildWorkflowOptions{
		WorkflowID:            intake.WorkflowID,
		TaskQueue:             "migration",
		ParentClosePolicy:     enums.PARENT_CLOSE_POLICY_ABANDON,
		WorkflowIDReusePolicy: enums.WORKFLOW_ID_REUSE_POLICY_ALLOW_DUPLICATE_FAILED_ONLY,
		RetryPolicy:           &temporal.RetryPolicy{MaximumAttempts: 1},
	})
	child := workflow.ExecuteChildWorkflow(childCtx, PlanArchiveWorkflow, PlanArchiveWorkflowInput{
		OrgID: in.OrgID, IntakeID: intake.IntakeID, Bucket: bucket, Key: key, Filename: intake.Filename,
	})
	if err := child.GetChildWorkflowExecution().Get(ctx, nil); err != nil {
		var already *temporal.ChildWorkflowExecutionAlreadyStartedError
		if temporal.IsWorkflowExecutionAlreadyStartedError(err) || errors.As(err, &already) ||
			strings.Contains(err.Error(), "already started") {
			return nil
		}
		return err
	}
	return nil
}
