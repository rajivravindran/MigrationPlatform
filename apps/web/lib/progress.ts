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
