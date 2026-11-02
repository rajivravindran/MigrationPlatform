// Package main is the entrypoint for the Go Temporal worker that runs all
// migration-platform workflows and IO activities.
package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/worker"

	"github.com/migration-platform/orchestrator/internal/activities"
	"github.com/migration-platform/orchestrator/internal/bridge"
	"github.com/migration-platform/orchestrator/internal/config"
	"github.com/migration-platform/orchestrator/internal/connectors"
	"github.com/migration-platform/orchestrator/internal/db"
	"github.com/migration-platform/orchestrator/internal/lifecycle"
	"github.com/migration-platform/orchestrator/internal/metrics"
	"github.com/migration-platform/orchestrator/internal/redisbus"
	"github.com/migration-platform/orchestrator/internal/security"
	"github.com/migration-platform/orchestrator/internal/telemetry"
	"github.com/migration-platform/orchestrator/internal/workflows"
)

const (
	taskQueueMigration = "migration"
)

func main() {
	logger := slog.New(slog.NewJSONHandler(os.Stdout, &slog.HandlerOptions{Level: slog.LevelInfo}))
	slog.SetDefault(logger)

	cfg, err := config.Load()
	if err != nil {
		logger.Error("config load failed", "err", err)
		os.Exit(1)
	}

	shutdownOtel, err := telemetry.Init(context.Background(), "migration-orchestrator", cfg.OTLPEndpoint)
	if err != nil {
		logger.Warn("otel init failed", "err", err)
	}
	defer func() {
		if shutdownOtel != nil {
			_ = shutdownOtel(context.Background())
		}
	}()

	metricsSrv := metrics.ServeHTTP(cfg.MetricsAddr)
	defer func() { _ = metricsSrv.Shutdown(context.Background()) }()

	pg, err := db.NewPool(context.Background(), cfg.DatabaseURL)
	if err != nil {
		logger.Error("postgres connect failed", "err", err)
		os.Exit(1)
	}
	defer pg.Close()

	rds := redisbus.NewClient(cfg.RedisURL)
	defer func() { _ = rds.Close() }()

	if err := connectors.InitObjectStore(); err != nil {
		logger.Error("minio init failed", "err", err)
		os.Exit(1)
	}

	c, err := client.Dial(client.Options{HostPort: cfg.TemporalHostPort, Namespace: cfg.TemporalNamespace})
	if err != nil {
		logger.Error("temporal dial failed", "err", err)
		os.Exit(1)
	}
	defer c.Close()

	destQuota, closeQuota, err := newDestinationQuota(logger)
	if err != nil {
		logger.Error("destination quota config invalid", "err", err)
		os.Exit(1)
	}
	defer closeQuota()

	// The interim per-process share of DESTINATION_RPS (A6) applies only
	// when the coordinated quota is off. With the quota on, its fallback
	// enforces the same rate / DESTINATION_RATE_WORKERS share per process
	// during a Redis outage, and dividing again here would cap every worker
	// at a fraction of the destination budget.
	var hostLimiter *security.HostLimiter
	if destQuota == nil {
		shareRPS, shareBurst := cfg.WorkerRateShare()
		hostLimiter = security.NewHostLimiter(shareRPS, shareBurst)
		if cfg.DestinationRPS > 0 {
			logger.Info("destination rate budget per host",
				"deploymentRPS", cfg.DestinationRPS, "deploymentBurst", cfg.DestinationBurst,
				"rateWorkers", cfg.DestinationRateWorkers, "thisWorkerRPS", shareRPS, "thisWorkerBurst", shareBurst,
				"note", "per-process limiter; aggregate holds only while at most rateWorkers orchestrator processes run")
		}
	}
	deps := activities.Deps{
		Quota:                destQuota,
		DB:                   pg,
		Redis:                rds,
		HTTP:                 security.NewEgressHTTPClient(30*time.Second, cfg.AllowPrivateDestinations),
		LicenseHTTP:          &http.Client{Timeout: 10 * time.Second},
		SecretsMasterKey:     cfg.SecretsMasterKey,
		SecretsMasterKeyPrev: cfg.SecretsMasterKeyPrev,
		RateLimiter:          hostLimiter,
		MaxResponseBytes:     cfg.MaxResponseBytes,
		LicenseCheckURL:      cfg.APIInternalURL + "/internal/license/authorize",
		BridgeToken:          cfg.BridgeToken,
		ChunkRowSlots:        cfg.RowChunkRowSlots,

		AllowPrivateDestinations: cfg.AllowPrivateDestinations,
		Admission: &activities.AdmissionConfig{
			MaxRunning: cfg.AdmissionMaxRunning, FairShareEvery: cfg.AdmissionFairShareEvery,
			PollInterval: cfg.AdmissionPollInterval,
		},
	}
	logger.Info("intake admission", "maxRunning", cfg.AdmissionMaxRunning, "fairShareEvery", cfg.AdmissionFairShareEvery,
		"pollInterval", cfg.AdmissionPollInterval, "note", "maxRunning 0 admits every job at once")
	if cfg.RowChunks {
		deps.Chunking = &activities.RowChunking{Enabled: true, MaxActiveChunks: cfg.RowChunksMaxActive}
	}
	logger.Info("row chunks", "enabled", cfg.RowChunks, "maxActiveChunks", cfg.RowChunksMaxActive,
		"chunksPerWorker", cfg.RowChunksPerWorker, "rowSlots", cfg.RowChunkRowSlots)
	acts := activities.NewActivities(deps)
	if cfg.AllowPrivateDestinations {
		logger.Warn("ALLOW_PRIVATE_DESTINATIONS is enabled; SSRF egress guard is OFF (dev only)")
	}

	w := worker.New(c, taskQueueMigration, worker.Options{
		MaxConcurrentActivityExecutionSize: cfg.ActivityConcurrency,
		WorkerStopTimeout:                  30 * time.Second,
		// Activities always go through the shared task queue, so a job's
		// row chunks are picked up by every worker, not handed back to the
		// worker that holds the workflow (eager dispatch, when a server
		// enables it). DEF-012.
		DisableEagerActivities: true,
	})

	w.RegisterWorkflow(workflows.MigrationWorkflow)
	w.RegisterWorkflow(workflows.ProcessShardWorkflow)
	w.RegisterWorkflow(workflows.RetryRowWorkflow)
	w.RegisterWorkflow(workflows.RetryFailedRowsWorkflow)
	w.RegisterWorkflow(workflows.WatchPrefixWorkflow)
	w.RegisterWorkflow(workflows.BatchWorkflow)
	w.RegisterWorkflow(workflows.ExportResultsWorkflow)
	w.RegisterWorkflow(workflows.ReconcileJobWorkflow)
	w.RegisterWorkflow(workflows.PlanRunWorkflow)
	w.RegisterWorkflow(workflows.PlanArchiveWorkflow)
	w.RegisterWorkflow(workflows.PreviewWorkflow)
	w.RegisterWorkflow(workflows.PreflightWorkflow)
	w.RegisterWorkflow(workflows.LoadPythonModulesWorkflow)
	w.RegisterWorkflow(workflows.InspectPythonModuleWorkflow)
	w.RegisterActivityWithOptions(acts.LoadPythonModules, activities.RegisterOptions("LoadPythonModules"))

	w.RegisterActivityWithOptions(acts.LoadTemplate, activities.RegisterOptions("LoadTemplate"))
	w.RegisterActivityWithOptions(acts.RequireLicensed, activities.RegisterOptions("RequireLicensed"))
	w.RegisterActivityWithOptions(acts.Ingest, activities.RegisterOptions("Ingest"))
	w.RegisterActivityWithOptions(acts.BootstrapScheduledJob, activities.RegisterOptions("BootstrapScheduledJob"))
	w.RegisterActivityWithOptions(acts.LoadConnector, activities.RegisterOptions("LoadConnector"))
	w.RegisterActivityWithOptions(acts.ListPrefixObjects, activities.RegisterOptions("ListPrefixObjects"))
	w.RegisterActivityWithOptions(acts.ListSftpObjects, activities.RegisterOptions("ListSftpObjects"))
	w.RegisterActivityWithOptions(acts.StageSftpObject, activities.RegisterOptions("StageSftpObject"))
	w.RegisterActivityWithOptions(acts.AdvanceConnectorCursor, activities.RegisterOptions("AdvanceConnectorCursor"))
	w.RegisterActivityWithOptions(acts.StartWatchObjectJob, activities.RegisterOptions("StartWatchObjectJob"))
	w.RegisterActivityWithOptions(acts.LoadIntakePolicy, activities.RegisterOptions("LoadIntakePolicy"))
	w.RegisterActivityWithOptions(acts.AdmitJob, activities.RegisterOptions("AdmitJob"))
	w.RegisterActivityWithOptions(acts.MarkJobRunning, activities.RegisterOptions("MarkJobRunning"))
	w.RegisterActivityWithOptions(acts.StartBatch, activities.RegisterOptions("StartBatch"))
	w.RegisterActivityWithOptions(acts.MarkBatchRunning, activities.RegisterOptions("MarkBatchRunning"))
	w.RegisterActivityWithOptions(acts.UnpackAndStageArchive, activities.RegisterOptions("UnpackAndStageArchive"))
	w.RegisterActivityWithOptions(acts.QuarantineArchive, activities.RegisterOptions("QuarantineArchive"))
	w.RegisterActivityWithOptions(acts.MaterializeBatchStages, activities.RegisterOptions("MaterializeBatchStages"))
	w.RegisterActivityWithOptions(acts.StartBatchStageJob, activities.RegisterOptions("StartBatchStageJob"))
	w.RegisterActivityWithOptions(acts.FinalizeBatchStage, activities.RegisterOptions("FinalizeBatchStage"))
	w.RegisterActivityWithOptions(acts.FinalizeBatch, activities.RegisterOptions("FinalizeBatch"))
	w.RegisterActivityWithOptions(acts.CallEndpoint, activities.RegisterOptions("CallEndpoint"))
	w.RegisterActivityWithOptions(acts.PersistOutcome, activities.RegisterOptions("PersistOutcome"))
	w.RegisterActivityWithOptions(acts.PersistStepOutcome, activities.RegisterOptions("PersistStepOutcome"))
	w.RegisterActivityWithOptions(acts.LoadRowState, activities.RegisterOptions("LoadRowState"))
	w.RegisterActivityWithOptions(acts.ListFailedRows, activities.RegisterOptions("ListFailedRows"))
	// Business-key relationships (R10, ADR 0009).
	w.RegisterActivityWithOptions(acts.ResolveLookups, activities.RegisterOptions("ResolveLookups"))
	w.RegisterActivityWithOptions(acts.ListResolvableBlockedRows, activities.RegisterOptions("ListResolvableBlockedRows"))
	w.RegisterActivityWithOptions(acts.PublishProgress, activities.RegisterOptions("PublishProgress"))
	w.RegisterActivityWithOptions(acts.FinalizeJob, activities.RegisterOptions("FinalizeJob"))
	w.RegisterActivityWithOptions(acts.ExportJobResults, activities.RegisterOptions("ExportJobResults"))
	w.RegisterActivityWithOptions(acts.RecordExportStarted, activities.RegisterOptions("RecordExportStarted"))
	w.RegisterActivityWithOptions(acts.RecordExportFailure, activities.RegisterOptions("RecordExportFailure"))
	for name, fn := range map[string]any{
		"CheckPlanRunGate":     acts.CheckPlanRunGate,
		"StartPlanRunJob":      acts.StartPlanRunJob,
		"FinalizePlanRun":      acts.FinalizePlanRun,
		"CancelPlanRun":        acts.CancelPlanRun,
		"StagePlanArchive":     acts.StagePlanArchive,
		"CreatePlanIntakeRuns": acts.CreatePlanIntakeRuns,
		"FailPlanIntake":       acts.FailPlanIntake,
		"CreatePlanIntake":     acts.CreatePlanIntake,
		"RoutePlanFile":        acts.RoutePlanFile,
		// Cross-package prerequisites (P4, ADR 0008).
		"ClaimStagePrerequisites": acts.ClaimStagePrerequisites,
		// Reconciliation (R11, ADR 0006).
		"StartReconciliation":    acts.StartReconciliation,
		"ReconcilePage":          acts.ReconcilePage,
		"FinalizeReconciliation": acts.FinalizeReconciliation,
		"FailReconciliation":     acts.FailReconciliation,
	} {
		w.RegisterActivityWithOptions(fn, activities.RegisterOptions(name))
	}
	w.RegisterActivityWithOptions(acts.PreflightScan, activities.RegisterOptions("PreflightScan"))
	w.RegisterActivityWithOptions(acts.RecordPreflight, activities.RegisterOptions("RecordPreflight"))

	// Internal Temporal bridge for the Rust API (start/signal/cancel/schedules).
	bridgeSrv := &http.Server{
		Addr: cfg.BridgeAddr,
		Handler: bridge.NewServer(c, cfg.BridgeToken, logger, func(ctx context.Context, orgID, connectorID int64) error {
			return acts.TestSFTPConnector(ctx, orgID, connectorID)
		}).WithDestinationTest(func(ctx context.Context, orgID int64, raw json.RawMessage) (any, error) {
			var probe activities.DestinationProbe
			if err := json.Unmarshal(raw, &probe); err != nil {
				return nil, fmt.Errorf("destination: %w", err)
			}
			return acts.TestDestination(ctx, orgID, probe)
		}).Handler(),
		ReadHeaderTimeout: 5 * time.Second,
	}
	go func() {
		logger.Info("temporal bridge listening", "addr", cfg.BridgeAddr)
		if err := bridgeSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			logger.Error("bridge server failed", "err", err)
		}
	}()
	defer func() { _ = bridgeSrv.Shutdown(context.Background()) }()

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	reconciler := &lifecycle.Reconciler{
		DB: pg, Temporal: c, Interval: cfg.ReconcileInterval, StaleAfter: cfg.ReconcileStaleAfter,
		Log: logger.With("component", "job-reconciler"),
	}
	go reconciler.Run(ctx)

	// Row chunks run on their own task queue with their own slots, so a
	// job's chunks spread over every replica and never crowd out the
	// control-plane activities above (DEF-012). The queue is polled even
	// with ROW_CHUNKS=off: runs started while chunks were on finish the
	// way they started.
	wc := worker.New(c, activities.TaskQueueRowChunks, worker.Options{
		MaxConcurrentActivityExecutionSize: cfg.RowChunksPerWorker,
		WorkerStopTimeout:                  30 * time.Second,
		DisableWorkflowWorker:              true,
	})
	wc.RegisterActivityWithOptions(acts.ProcessRowChunk, activities.RegisterOptions("ProcessRowChunk"))
	if err := wc.Start(); err != nil {
		logger.Error("row chunk worker failed to start", "err", err)
		os.Exit(1)
	}

	go func() {
		<-ctx.Done()
		logger.Info("shutdown signal received; stopping worker")
		w.Stop()
	}()

	logger.Info("worker starting", "taskQueue", taskQueueMigration, "chunkTaskQueue", activities.TaskQueueRowChunks)
	if err := w.Run(worker.InterruptCh()); err != nil && !errors.Is(err, context.Canceled) {
		wc.Stop()
		logger.Error("worker exited with error", "err", err)
		os.Exit(1)
	}
	wc.Stop()
	logger.Info("worker stopped cleanly")
}
