/** Server-computed throughput, ETA and SLA state for a job (GET /jobs/:id → progress). */
export type Throughput = {
  status: "measured" | "measuring" | "stale" | "not_running";
  window_seconds: number;
  measured_seconds?: number;
  committed_rows_per_sec: number | null;
  settled_rows_per_sec: number | null;
  reason?: string;
};

export type Eta = {
  status: "available" | "uncertain" | "unavailable";
  seconds: number | null;
  completes_at: string | null;
  reason?: string;
  expected_rows: number | null;
  expected_rows_basis: "source_count" | "ingest_complete" | null;
  remaining_rows: number | null;
};

export type SlaState = "on_track" | "unknown" | "at_risk" | "breached" | "met" | "missed";

export type Sla = { target_seconds: number; deadline: string; state: SlaState; reason: string };

export type JobProgress = {
  throughput: Throughput;
  eta: Eta;
  sla: Sla | null;
  stalled: { since: string; threshold_minutes: number } | null;
  last_progress_at: string | null;
};

/** Rounded so the display never claims more precision than the estimate has. */
export function formatDuration(seconds: number): string {
  if (seconds < 90) return "about a minute";
  const minutes = seconds / 60;
  if (minutes < 60) return `about ${Math.round(minutes)} min`;
  const hours = minutes / 60;
  if (hours < 10) return `about ${Math.round(hours * 2) / 2} h`;
  return `about ${Math.round(hours)} h`;
}

export function formatRate(rate: number | null | undefined): string {
  if (rate === null || rate === undefined) return "—";
  if (rate >= 100) return Math.round(rate).toLocaleString();
  return rate.toFixed(rate >= 10 ? 1 : 2);
}

export function etaLabel(eta: Eta): string {
  if (eta.status === "available" && eta.seconds !== null) return formatDuration(eta.seconds);
  return eta.status === "uncertain" ? "Uncertain" : "Unavailable";
}

export const SLA_LABEL: Record<SlaState, string> = {
  on_track: "On track",
  unknown: "No estimate",
  at_risk: "At risk",
  breached: "Breached",
  met: "Met",
  missed: "Missed"
};

export function slaTone(state: SlaState): "ok" | "warn" | "fail" | "neutral" {
  if (state === "on_track" || state === "met") return "ok";
  if (state === "at_risk") return "warn";
  if (state === "breached" || state === "missed") return "fail";
  return "neutral";
}

/* ----- Live job views (GET /jobs/running, /jobs/:id/progress) ----- */

export type RowMode = {
  rows: "sequential" | "independent";
  max_parallel_rows: number;
  /** `run`: reported by the orchestrator for this run; `template`: declared. */
  source?: "run" | "template";
  chunks?: { total?: number; active?: number; done?: number };
};

export type DestinationRef = { destination: string; limit_rps: number; declared_limit: boolean; calls_per_record: number };

export type LiveJob = {
  id: number;
  template_id: number;
  template_key?: string | null;
  template_name?: string | null;
  template_version?: number | null;
  file: string;
  batch_id?: number | null;
  status: "pending" | "running" | "paused" | "succeeded" | "failed" | "cancelled";
  execution_mode?: "standard" | "test";
  /** Total source records; null until known (older jobs never report it). */
  expected: number | null;
  expected_basis?: string | null;
  processed: number;
  failed: number;
  unresolved: number;
  /** processed + failed + unresolved. */
  done: number;
  read: number;
  in_flight: number;
  remaining: number | null;
  rate_rps: number | null;
  throughput?: Throughput;
  eta_seconds: number | null;
  eta_status: "available" | "estimated" | "uncertain" | "unavailable";
  eta_reason?: string | null;
  completes_at?: string | null;
  created_at?: string;
  started_at?: string | null;
  finished_at?: string | null;
  elapsed_seconds: number | null;
  destination?: string | null;
  destinations: DestinationRef[];
  mode: RowMode;
  created_by_email?: string | null;
  campaign_name?: string | null;
  last_error?: string | null;
  source_size?: number | null;
} & IntakeFields;

/** Intake priority band (BL-007): P0 starts first, P1 is the default. */
export type Band = "P0" | "P1" | "P2";

/** A job's band, why it has it, and its place in the admission queue. */
export type IntakeFields = {
  priority?: Band;
  priority_source?: string | null;
  priority_reason?: string | null;
  queue_state?: "queued" | "admitted" | null;
  queued_at?: string | null;
  admitted_at?: string | null;
  /** Waiting for a running-job slot now. */
  queued?: boolean;
  queue_wait_seconds?: number | null;
  /** 1 = starts next (queue order: band, then arrival). */
  queue_position?: number | null;
};

/** The installation's admission queue as the orchestrator last reported it. */
export type QueueInfo = {
  max_running: number;
  fair_share_every: number;
  capped: boolean;
  reported_at?: string | null;
  total_queued: number;
  items?: LiveJob[];
};

export const PRIORITY_SOURCE_LABEL: Record<string, string> = {
  schedule: "schedule setting",
  connector: "connector setting",
  pattern: "filename rule",
  metadata: "object metadata",
  package: "its package",
  request: "chosen at submission",
  rerun: "kept from the job it repeats",
  default: "default"
};

/** "No. 3 of 7 waiting · at most 4 jobs run at once". */
export function queueText(position: number | null | undefined, q?: QueueInfo | null): string {
  const parts = [position ? `No. ${position}${q?.total_queued ? ` of ${q.total_queued}` : ""} waiting` : "waiting to start"];
  if (q?.capped) parts.push(`at most ${q.max_running} job${q.max_running === 1 ? "" : "s"} run at once`);
  return parts.join(" · ");
}

/** How the queue chooses, in words. */
export function fairShareText(q?: QueueInfo | null): string {
  if (!q) return "";
  const order = "Higher bands start first, oldest first within a band";
  return q.fair_share_every > 0
    ? `${order}; after ${q.fair_share_every} start${q.fair_share_every === 1 ? "" : "s"} in a row that pass over lower-band work, the longest-waiting lower-band job starts next.`
    : `${order} (strict priority: lower bands wait until higher bands are empty).`;
}

export type Capacity = {
  destination: string;
  limit_rps: number;
  declared_limit?: boolean;
  used_rps: number;
  used_pct?: number;
  jobs: { job_id: number; name?: string | null; rps: number }[];
};

export type JobLiveProgress = LiveJob & {
  series: { at: string; rps: number }[];
  window_seconds: number;
  capacity: Capacity[];
};

export function fmt(n: number | null | undefined): string {
  return n === null || n === undefined ? "—" : Math.round(n).toLocaleString();
}

/** "2m 35s", "49m", "5h 44m", "2d 3h". */
export function shortDuration(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "—";
  const s = Math.max(0, Math.round(seconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 10) return `${m}m ${String(s % 60).padStart(2, "0")}s`;
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${String(m % 60).padStart(2, "0")}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}

/** "sequential" or "parallel ×16". */
export function modeLabel(mode?: RowMode | null): string {
  if (!mode || mode.rows !== "independent") return "sequential";
  return `parallel ×${mode.max_parallel_rows}`;
}

/** "12,480 of 20,000 · 62.4%", or "12,480 processed" while the total is unknown. */
export function progressText(done: number, expected: number | null): string {
  if (!expected) return `${fmt(done)} processed`;
  const pct = Math.min(100, (done / expected) * 100);
  return `${fmt(done)} of ${fmt(expected)} · ${pct.toFixed(pct >= 99.95 || pct === 0 ? 0 : 1)}%`;
}

export function percent(done: number, expected: number | null): number | null {
  if (!expected) return null;
  return Math.max(0, Math.min(100, (done / expected) * 100));
}

/** ETA for display: a duration, or why there is none. */
export function etaText(job: Pick<LiveJob, "eta_seconds" | "eta_status" | "status" | "expected">): string {
  if (job.status === "paused") return "paused";
  if (job.status === "pending") return "starting";
  if (job.eta_seconds !== null && job.eta_seconds !== undefined) {
    return `${job.eta_status === "estimated" ? "~" : ""}${shortDuration(job.eta_seconds)}`;
  }
  if (!job.expected) return "total not known yet";
  return "measuring";
}

/** The rate with its unit, or a dash. */
export function rateText(rate: number | null | undefined): string {
  return rate === null || rate === undefined ? "—" : `${formatRate(rate)}/s`;
}
