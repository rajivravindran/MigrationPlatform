"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";

import { Chip, Panel, PanelHeader, Stat, StatRow, relativeTime, type ChipTone } from "@/components/ops";
import { Button, formatDateTime } from "@/components/ui";
import { apiDownload, apiFetch } from "@/lib/api";

/** Business reconciliation of one job (R11, ADR 0006). */

export type Verdict = "matched" | "missing" | "mismatched" | "unverifiable";

export type ReconciliationRun = {
  id: number;
  revision: number;
  outcome_revision: number;
  mode: "receipt" | "readback";
  status: "pending" | "running" | "completed" | "stale" | "failed";
  verdict?: "clean" | "discrepancies" | null;
  counts_json: {
    expected?: number;
    matched?: number;
    missing?: number;
    mismatched?: number;
    unverifiable?: number;
    duplicateIds?: number;
    byBasis?: Record<string, number>;
    sourceComplete?: boolean;
    sourceNote?: string;
  };
  error?: string | null;
  evidence_sha256?: string | null;
  requested_by?: string | null;
  created_at: string;
  finished_at?: string | null;
  freshness?: "current" | "outdated" | "superseded" | null;
  current?: boolean;
};

type RunList = {
  items: ReconciliationRun[];
  current_revision: number;
  outcome_revision: number;
  job_status: string;
  verify_available: boolean;
  identity_step?: string | null;
};

type RecRow = {
  row_index: number;
  row_status: string;
  verdict: Verdict;
  basis: "receipt" | "readback" | "outcome" | "relationship";
  destination_id?: string | null;
  http_status?: number | null;
  reason?: string | null;
  checked_at: string;
};

export function verdictTone(v?: string | null): ChipTone {
  switch (v) {
    case "matched":
    case "clean":
      return "ok";
    case "missing":
    case "mismatched":
    case "failed":
    case "discrepancies":
      return "fail";
    case "unverifiable":
    case "unresolved":
      return "warn";
    default:
      return "neutral";
  }
}

const BASIS_LABEL: Record<RecRow["basis"], string> = {
  receipt: "Receipt only",
  readback: "Read back",
  outcome: "Recorded outcome",
  relationship: "Parent link"
};

const VERDICTS: Verdict[] = ["missing", "mismatched", "unverifiable", "matched"];

function runLabel(run: ReconciliationRun) {
  if (run.status === "pending" || run.status === "running") return { tone: "info" as const, text: run.status === "pending" ? "Queued" : "Reconciling" };
  if (run.status === "failed") return { tone: "fail" as const, text: "Failed" };
  if (run.status === "stale") return { tone: "warn" as const, text: "Stale" };
  if (run.verdict === "clean") return { tone: "ok" as const, text: "Clean" };
  return { tone: "fail" as const, text: "Discrepancies" };
}

export function ReconciliationPanel({
  jobId,
  terminal,
  canOperate,
  onOpenRow
}: {
  jobId: string;
  terminal: boolean;
  canOperate: boolean;
  onOpenRow: (rowIndex: number) => void;
}) {
  const client = useQueryClient();
  const runsQ = useQuery({
    queryKey: ["reconciliations", jobId],
    queryFn: () => apiFetch<RunList>(`/jobs/${jobId}/reconciliations`),
    refetchInterval: (q) => ((q.state.data?.items ?? []).some((r) => r.status === "pending" || r.status === "running") ? 3000 : 15000)
  });
  const runs = useMemo(() => runsQ.data?.items ?? [], [runsQ.data]);
  const [revision, setRevision] = useState<number | null>(null);
  const [verdict, setVerdict] = useState<Verdict | "all">("all");
  useEffect(() => {
    if (revision === null && runs.length) setRevision(runs[0].revision);
  }, [runs, revision]);
  const run = runs.find((r) => r.revision === revision) ?? runs[0];

  const rowsQ = useQuery({
    enabled: !!run && (run.status === "completed" || run.status === "stale"),
    queryKey: ["reconciliation-rows", jobId, run?.revision, verdict],
    queryFn: () =>
      apiFetch<{ items: RecRow[]; next_cursor?: number | null }>(
        `/jobs/${jobId}/reconciliations/${run!.revision}/rows?limit=500${verdict === "all" ? "" : `&verdict=${verdict}`}`
      )
  });

  const start = useMutation({
    mutationFn: (verify: boolean) => apiFetch<{ revision: number }>(`/jobs/${jobId}/reconciliations`, { method: "POST", body: JSON.stringify({ verify }) }),
    onSuccess: (res) => {
      toast.success(`Reconciliation revision ${res.revision} started`);
      setRevision(res.revision);
      client.invalidateQueries({ queryKey: ["reconciliations", jobId] });
    },
    onError: (err) => toast.error(err instanceof Error ? err.message : String(err))
  });

  const download = (format: "json" | "csv") => {
    if (!run) return;
    apiDownload(`/jobs/${jobId}/reconciliations/${run.revision}/evidence?format=${format}`, `migration-${jobId}-reconciliation-r${run.revision}.${format}`).catch((err) =>
      toast.error(err instanceof Error ? err.message : String(err))
    );
  };

  const c = run?.counts_json ?? {};
  const label = run ? runLabel(run) : null;
  const active = runs.some((r) => r.status === "pending" || r.status === "running");

  return (
    <div className="space-y-4" data-testid="reconciliation-panel">
      <Panel>
        <PanelHeader>
          <h2 className="text-lg text-slate-950">Reconciliation</h2>
          {label ? <Chip tone={label.tone}>{label.text}</Chip> : null}
          {run?.freshness && run.freshness !== "current" ? (
            <Chip tone="warn">{run.freshness === "superseded" ? "Superseded" : "Outdated: rows changed since"}</Chip>
          ) : null}
          <div className="ml-auto flex flex-wrap items-center gap-2">
            {runs.length > 1 ? (
              <select
                aria-label="Reconciliation revision"
                className="rounded-md border border-slate-300 bg-white px-2 py-1 text-[13px]"
                value={run?.revision}
                onChange={(e) => setRevision(Number(e.target.value))}
              >
                {runs.map((r) => (
                  <option key={r.revision} value={r.revision}>
                    Revision {r.revision} · {r.mode === "readback" ? "read-back" : "receipts"} · {r.status}
                  </option>
                ))}
              </select>
            ) : null}
            {canOperate ? (
              <>
                <Button size="sm" variant="secondary" disabled={!terminal || active || start.isPending} onClick={() => start.mutate(false)} title="Compare admitted records with the destination receipts recorded by this run. Sends nothing.">
                  Reconcile receipts
                </Button>
                <Button
                  size="sm"
                  disabled={!terminal || active || start.isPending || !runsQ.data?.verify_available}
                  onClick={() => start.mutate(true)}
                  title={
                    runsQ.data?.verify_available
                      ? "Also read each record back with the template's read-only verification call, rate limited."
                      : "The template version this run used declares no reconciliation.verify call."
                  }
                >
                  Reconcile with read-back
                </Button>
              </>
            ) : null}
          </div>
        </PanelHeader>
        <div className="px-5 py-3 text-[13px] text-slate-600">
          {!terminal ? (
            "Reconciliation is available once the migration finishes."
          ) : !run ? (
            <>
              No reconciliation yet. A reconciliation compares every admitted source record with what the destination is known to hold. Each record is counted once,
              however many attempts it took. Read-back sends only read requests (GET or HEAD) and never changes the destination.
            </>
          ) : (
            <span>
              Revision {run.revision} · {run.mode === "readback" ? "verified by read-back" : "receipts only, not read back"} · requested {relativeTime(run.created_at)}
              {run.finished_at ? ` · finished ${formatDateTime(run.finished_at)}` : ""}
              {runsQ.data?.identity_step ? ` · records identified by step “${runsQ.data.identity_step}”` : ""}
            </span>
          )}
          {run?.error ? <div className="mt-1 text-rose-700">{run.error}</div> : null}
          {c.sourceNote ? <div className="mt-1 text-amber-700">{c.sourceNote}</div> : null}
        </div>
      </Panel>

      {run && (run.status === "completed" || run.status === "stale") ? (
        <>
          <StatRow>
            <Stat label="Expected" value={(c.expected ?? 0).toLocaleString()} note="Admitted source records" />
            <Stat label="Matched" value={(c.matched ?? 0).toLocaleString()} tone="ok" note={run.mode === "readback" ? "Verified or receipt" : "By receipt only"} />
            <Stat
              label="Missing / mismatched"
              value={`${(c.missing ?? 0).toLocaleString()} / ${(c.mismatched ?? 0).toLocaleString()}`}
              tone={(c.missing ?? 0) + (c.mismatched ?? 0) ? "fail" : "neutral"}
              note={c.duplicateIds ? `${c.duplicateIds} rows share a destination id` : "Expected but not as expected"}
            />
            <Stat label="Unverifiable" value={(c.unverifiable ?? 0).toLocaleString()} tone={c.unverifiable ? "warn" : "neutral"} note="Unknown outcomes block a clean sign-off" />
          </StatRow>

          <Panel>
            <PanelHeader>
              <div className="flex items-center gap-1" role="group" aria-label="Filter by verdict">
                {(["all", ...VERDICTS] as const).map((v) => (
                  <button
                    key={v}
                    type="button"
                    aria-pressed={verdict === v}
                    onClick={() => setVerdict(v)}
                    className={clsx("rounded-md px-2.5 py-1 text-[13px] capitalize", verdict === v ? "bg-slate-100 text-slate-950 ring-1 ring-slate-300" : "text-slate-500 hover:text-slate-800")}
                  >
                    {v}
                  </button>
                ))}
              </div>
              <div className="ml-auto flex gap-2">
                <Button size="sm" variant="secondary" onClick={() => download("csv")}>Evidence CSV</Button>
                <Button size="sm" variant="secondary" onClick={() => download("json")}>Evidence bundle (JSON)</Button>
              </div>
            </PanelHeader>
            {run.evidence_sha256 ? (
              <div className="border-b border-slate-200 px-5 py-2 font-mono text-[11.5px] text-slate-500" title="SHA-256 of the CSV evidence, recorded when evidence was first generated">
                sealed sha256 {run.evidence_sha256}
              </div>
            ) : null}
            {rowsQ.isLoading ? <div className="px-5 py-4 text-sm text-slate-500">Loading results…</div> : null}
            {rowsQ.data && rowsQ.data.items.length === 0 ? <div className="px-5 py-4 text-sm text-slate-500">No rows with this verdict.</div> : null}
            {rowsQ.data?.items.length ? (
              <table className="w-full text-left text-[13px]">
                <thead className="text-[11.5px] uppercase tracking-wide text-slate-500">
                  <tr>
                    <th className="px-5 py-2 font-semibold">Row</th>
                    <th className="px-2 py-2 font-semibold">Verdict</th>
                    <th className="px-2 py-2 font-semibold">Basis</th>
                    <th className="px-2 py-2 font-semibold">Destination id</th>
                    <th className="px-2 py-2 font-semibold">Why</th>
                  </tr>
                </thead>
                <tbody>
                  {rowsQ.data.items.map((r) => (
                    <tr key={r.row_index} className="border-t border-slate-200 align-top">
                      <td className="px-5 py-2">
                        <button type="button" className="text-brand-700 hover:underline" onClick={() => onOpenRow(r.row_index)}>
                          Row {r.row_index}
                        </button>
                        <div className="text-xs text-slate-500">{r.row_status}</div>
                      </td>
                      <td className="px-2 py-2">
                        <Chip tone={verdictTone(r.verdict)}>{r.verdict}</Chip>
                      </td>
                      <td className="px-2 py-2 text-slate-600">
                        {BASIS_LABEL[r.basis]}
                        {r.http_status ? <span className="text-slate-500"> · HTTP {r.http_status}</span> : null}
                      </td>
                      <td className="px-2 py-2 font-mono text-xs text-slate-700">{r.destination_id ?? "—"}</td>
                      <td className="px-2 py-2 text-slate-700">{r.reason}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : null}
            {rowsQ.data?.next_cursor != null ? (
              <div className="border-t border-slate-200 px-5 py-2 text-xs text-slate-500">Showing the first 500 rows; download the evidence for all rows.</div>
            ) : null}
          </Panel>
        </>
      ) : null}
    </div>
  );
}
