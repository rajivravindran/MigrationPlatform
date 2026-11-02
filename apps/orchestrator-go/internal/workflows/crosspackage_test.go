package workflows

import (
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/batch"
)

// Cross-package gating in the workflows (P4, ADR 0008).

func externalStages() []activities.StagedFile {
	return []activities.StagedFile{
		{StageKey: "orders", File: "o.csv", TemplateKey: "t", OnFailure: "stop", Bucket: "b", Key: "ko", Filename: "o.csv", Size: 1,
			Requires: []batch.DependencyRef{{Key: "customers", Version: "1"}}},
		{StageKey: "invoices", File: "i.csv", TemplateKey: "t", OnFailure: "stop", DependsOn: []string{"orders"},
			Bucket: "b", Key: "ki", Filename: "i.csv", Size: 1},
	}
}

func TestStageWaitsForAnEarlierPackageThenStarts(t *testing.T) {
	stub := &batchStub{stages: externalStages(), gates: map[string][]activities.ClaimStagePrerequisitesOutput{
		"orders": {
			{Reason: "waiting: nothing has completed customers@1 in this campaign and environment yet"},
			{Reason: "waiting: customers@1 completed but awaits a clean reconciliation"},
			{Ready: true},
		},
	}}
	result, err := runBatchTest(t, stub, nil)
	require.NoError(t, err)
	require.Equal(t, "succeeded", result.Status)
	require.Equal(t, 3, stub.gateCalls["orders"], "the stage re-claimed until its prerequisite qualified")
	require.Zero(t, stub.gateCalls["invoices"], "a stage without declared requirements is never gated")
	require.Equal(t, 2, stub.startedJobs)
}

func TestStageWhosePrerequisiteNeverQualifiesFailsWithTheReason(t *testing.T) {
	defer func(n int) { BatchGateMaxPolls = n }(BatchGateMaxPolls)
	BatchGateMaxPolls = 2
	blocked := "blocked: customers@1 has no qualified completion: package wave-1/customers (job 4): its reconciliation (run 9) found discrepancies"
	stub := &batchStub{stages: externalStages(), gates: map[string][]activities.ClaimStagePrerequisitesOutput{
		"orders": {{Blocked: true, Reason: blocked}},
	}}
	result, err := runBatchTest(t, stub, nil)
	require.NoError(t, err)
	require.Equal(t, "failed", result.Status)
	require.Zero(t, stub.startedJobs, "nothing starts on withdrawn evidence")
	require.Equal(t, 3, stub.gateCalls["orders"])
	require.Contains(t, stub.stageOutcomes["orders"].Error, blocked)
	require.Contains(t, stub.stageOutcomes["orders"].Error, "not satisfied after waiting")
	require.Contains(t, stub.stageOutcomes["invoices"].Error, "skipped", "the in-package dependent is skipped")
}

func TestSequentialStageIsGatedToo(t *testing.T) {
	stages := externalStages()
	stages[1].DependsOn = nil // no in-package edges: sequential mode
	stub := &batchStub{stages: stages, gates: map[string][]activities.ClaimStagePrerequisitesOutput{
		"orders": {{Reason: "waiting"}, {Ready: true}},
	}}
	result, err := runBatchTest(t, stub, nil)
	require.NoError(t, err)
	require.Equal(t, "succeeded", result.Status)
	require.Equal(t, 2, stub.gateCalls["orders"])
}

func TestPlanRunKeepsWaitingWhenItsClaimIsRefused(t *testing.T) {
	stub := &planStub{gates: []activities.CheckPlanRunGateOutput{{Ready: true}}, notReadyStarts: 2, childStatus: "succeeded"}
	env := newPlanEnv(t, stub)
	env.ExecuteWorkflow(PlanRunWorkflow, PlanRunWorkflowInput{OrgID: 1, PlanRunID: 1})
	require.True(t, env.IsWorkflowCompleted())
	require.NoError(t, env.GetWorkflowError())
	require.Equal(t, 2, stub.refusedStarts)
	require.Equal(t, 1, stub.started, "the job starts once, after a claim succeeds")
	require.Equal(t, 3, stub.gateCalls, "each refusal goes back to the gate")
	require.Len(t, stub.finalized, 1)
}
