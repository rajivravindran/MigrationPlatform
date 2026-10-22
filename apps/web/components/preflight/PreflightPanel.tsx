"use client";

import { useMutation, useQuery } from "@tanstack/react-query";
import { ClipboardCheck } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";

import { Badge, Button, Card, FormField, Select, type StatusTone } from "@/components/ui";
import { apiFetch } from "@/lib/api";

export type PreflightIssue = {
  kind: string;
  severity: "error" | "warning";
  row?: number;
  line?: number;
  field?: string;
  step?: string;
  message: string;
};

export type PreflightSummary = {
  verdict: "passed" | "warnings" | "failed";
  records: number;
  parse_errors: number;
  parse_stopped: boolean;
  ingest_stops_at_row?: number;
  rows_with_errors: number;
  evaluated: number;
  evaluated_with_errors: number;
  evaluation_limit?: number;
  errors: number;
  warnings: number;
  issue_counts: Record<string, number>;
  issues: PreflightIssue[];
  issues_truncated: boolean;
  columns?: { declared: string[]; present: string[]; missing: string[]; extra: string[] };
  source_version?: string;
  coverage: { structural: string; evaluation: string; unvalidated: string[] };
};

export type Preflight = {
  id: number;
  rule_template_id: number;
  rule_template_version: number;
  status: "pending" | "running" | "completed" | "failed";
  summary: PreflightSummary | null;
  last_error: string | null;
  created_at: string;
};

/** What to do about each kind of finding. */
const ADVICE: Record<string, string> = {
  parse_error: "Fix the quoting or structure at that line; a job stops reading the file at the first parse error.",
  missing_column: "Rename the column in the file, or update the template mapping/source schema.",
  extra_column: "Map the column if it is needed, or ignore it.",
  ragged_row: "The record has a different number of fields than the header; check delimiters and quoting.",
  required_empty: "Fill in the value, or remove the field from source.options.required.",
  type_mismatch: "Correct the value, or change the declared source field type.",
  preprocess_error: "Fix the preprocessing step’s Python, or the input value it fails on.",
  python_error: "Fix the $py expression, or guard it against this row’s values.",
  mapping_error: "A mapped value could not be rendered; check $fromResponse paths against the fixture response.",
  destination_error: "The request URL/headers could not be built; check path parameters for empty values.",
  ingest_stopped: "A job would stop reading the source here.",
  empty_source: "The file has no data records."
};

const VERDICT_TONE: Record<string, StatusTone> = { passed: "ok", warnings: "warn", failed: "fail" };

type Props = {
  templateId: number | null;
  /** Uploads the chosen file if needed and returns its source_ref. */
  getSourceRef: () => Promise<Record<string, unknown>>;
  /** Changes whenever the template or file changes, discarding old results. */
  inputKey: string;
  onResult?: (p: Preflight | null) => void;
};

/**
 * Full-file preflight for the run/upload flow: validates every record of the
 * uploaded file against the selected template version without calling the
 * destination, then shows a summary with actionable, located errors.
 */
export function PreflightPanel({ templateId, getSourceRef, inputKey, onResult }: Props) {
  const [preflightId, setPreflightId] = useState<number | null>(null);
  const [evaluateRows, setEvaluateRows] = useState("");
  const [kindFilter, setKindFilter] = useState("");

  useEffect(() => {
    setPreflightId(null);
    setKindFilter("");
    onResult?.(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [inputKey]);

  const start = useMutation({
    mutationFn: async () => {
      if (!templateId) throw new Error("Select a template first.");
      const sourceRef = await getSourceRef();
      return apiFetch<Preflight>("/preflight", {
        method: "POST",
        body: JSON.stringify({
          rule_template_id: templateId,
          source_ref: sourceRef,
          evaluate_rows: evaluateRows ? Number(evaluateRows) : null
        })
      });
    },
    onSuccess: (p) => setPreflightId(p.id),
    onError: (err) => toast.error(err instanceof Error ? err.message : String(err))
  });

  const run = useQuery({
    queryKey: ["preflight", preflightId],
    queryFn: () => apiFetch<Preflight>(`/preflight/${preflightId}`),
    enabled: preflightId !== null,
    refetchInterval: (q) => {
      const s = q.state.data?.status;
      return s === "completed" || s === "failed" ? false : 1500;
    }
  });

  const data = run.data;
  useEffect(() => {
    if (data && (data.status === "completed" || data.status === "failed")) onResult?.(data);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [data?.status, data?.id]);

  const busy = start.isPending || (data !== undefined && (data.status === "pending" || data.status === "running"));

  return (
    <Card>
      <h2 className="mb-1 text-lg font-semibold">Preflight (optional)</h2>
      <p className="mb-4 text-sm text-slate-500">
        Checks the whole file against the template — parse errors, columns, required values, types, Python and mapping
        errors — without sending anything to the destination.
      </p>
      <div className="flex flex-wrap items-end gap-3">
        <div className="w-56">
          <FormField label="Evaluate mappings on">
            <Select value={evaluateRows} onChange={(e) => setEvaluateRows(e.target.value)}>
              <option value="">All rows</option>
              <option value="1000">First 1,000 rows</option>
              <option value="100">First 100 rows</option>
            </Select>
          </FormField>
        </div>
        <Button variant="secondary" onClick={() => start.mutate()} disabled={busy || !templateId}>
          <ClipboardCheck className="h-4 w-4" aria-hidden />
          {start.isPending ? "Uploading…" : busy ? "Preflight running…" : "Run preflight"}
        </Button>
      </div>

      {data ? <PreflightResult preflight={data} kindFilter={kindFilter} onKindFilter={setKindFilter} /> : null}
    </Card>
  );
}

export function PreflightResult({
  preflight,
  kindFilter,
  onKindFilter
}: {
  preflight: Preflight;
  kindFilter: string;
  onKindFilter: (k: string) => void;
}) {
  const s = preflight.summary;
  const issues = useMemo(
    () => (s?.issues ?? []).filter((i) => !kindFilter || i.kind === kindFilter),
    [s, kindFilter]
  );

  if (preflight.status === "failed") {
    return (
      <div role="alert" className="mt-4 rounded border border-rose-200 bg-rose-50 p-3 text-sm text-rose-800">
        Preflight could not finish: {preflight.last_error ?? "unknown error"}
      </div>
    );
  }
  if (!s || preflight.status !== "completed") {
    return (
      <div role="status" className="mt-4 text-sm text-slate-600">
        {preflight.status === "running" && s ? `Scanned ${s.records.toLocaleString()} records; evaluating rows (${s.evaluated.toLocaleString()} so far)…` : "Preflight queued…"}
      </div>
    );
  }

  const stats: [string, string][] = [
    ["Records", s.records.toLocaleString()],
    ["Parse errors", s.parse_errors.toLocaleString()],
    ["Rows with errors", s.rows_with_errors.toLocaleString()],
    ["Rows evaluated", s.evaluated.toLocaleString()],
    ["Evaluated with errors", s.evaluated_with_errors.toLocaleString()],
    ["Errors / warnings", `${s.errors.toLocaleString()} / ${s.warnings.toLocaleString()}`]
  ];

  return (
    <div className="mt-4 space-y-4" data-testid="preflight-result">
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <Badge tone={VERDICT_TONE[s.verdict] ?? "neutral"}>{s.verdict}</Badge>
        <span className="text-slate-600">
          Template v{preflight.rule_template_version} · no destination calls were made
        </span>
      </div>

      <dl className="grid grid-cols-2 gap-3 sm:grid-cols-3">
        {stats.map(([label, value]) => (
          <div key={label} className="rounded border border-slate-200 p-2">
            <dt className="text-xs text-slate-500">{label}</dt>
            <dd className="text-base font-semibold text-slate-900">{value}</dd>
          </div>
        ))}
      </dl>

      <div className="rounded border border-slate-200 p-3 text-xs text-slate-700">
        <div><span className="font-medium">Structural checks:</span> {s.coverage.structural}</div>
        <div><span className="font-medium">Mapping and Python evaluated:</span> {s.coverage.evaluation}</div>
        {s.coverage.unvalidated.length ? (
          <>
            <div className="mt-1.5 font-medium">Not validated</div>
            <ul className="ml-4 list-disc">{s.coverage.unvalidated.map((u) => <li key={u}>{u}</li>)}</ul>
          </>
        ) : null}
      </div>

      {s.columns && (s.columns.missing.length || s.columns.extra.length) ? (
        <div className="text-xs text-slate-700">
          {s.columns.missing.length ? <div><span className="font-medium">Missing columns:</span> {s.columns.missing.join(", ")}</div> : null}
          {s.columns.extra.length ? <div><span className="font-medium">Unmapped columns:</span> {s.columns.extra.join(", ")}</div> : null}
        </div>
      ) : null}

      {Object.keys(s.issue_counts).length ? (
        <div>
          <div className="mb-1.5 flex flex-wrap gap-1.5" role="group" aria-label="Filter issues by kind">
            <Button size="sm" variant={kindFilter ? "ghost" : "secondary"} onClick={() => onKindFilter("")}>All</Button>
            {Object.entries(s.issue_counts).map(([kind, n]) => (
              <Button key={kind} size="sm" variant={kindFilter === kind ? "secondary" : "ghost"} onClick={() => onKindFilter(kind)}>
                {kind.replaceAll("_", " ")} ({n.toLocaleString()})
              </Button>
            ))}
          </div>
          {kindFilter && ADVICE[kindFilter] ? <p className="mb-1.5 text-xs text-slate-600">{ADVICE[kindFilter]}</p> : null}
          <div className="max-h-80 overflow-auto rounded border border-slate-200">
            <table className="w-full text-left text-xs">
              <thead className="sticky top-0 bg-slate-50 text-slate-600">
                <tr>
                  <th scope="col" className="px-2 py-1.5">Row</th>
                  <th scope="col" className="px-2 py-1.5">Line</th>
                  <th scope="col" className="px-2 py-1.5">Kind</th>
                  <th scope="col" className="px-2 py-1.5">Where</th>
                  <th scope="col" className="px-2 py-1.5">Problem</th>
                </tr>
              </thead>
              <tbody>
                {issues.map((i, n) => (
                  <tr key={n} className="border-t border-slate-100 align-top">
                    <td className="px-2 py-1">{i.row ? i.row.toLocaleString() : "file"}</td>
                    <td className="px-2 py-1">{i.line ?? ""}</td>
                    <td className="px-2 py-1"><Badge tone={i.severity === "error" ? "fail" : "warn"}>{i.kind.replaceAll("_", " ")}</Badge></td>
                    <td className="px-2 py-1"><code>{[i.step, i.field].filter(Boolean).join(" · ")}</code></td>
                    <td className="px-2 py-1">{i.message}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {s.issues_truncated ? (
            <p className="mt-1 text-xs text-slate-500">Only the first {s.issues.length} issues are listed; the counts above are exact.</p>
          ) : null}
        </div>
      ) : (
        <p className="text-sm text-emerald-700">No issues found.</p>
      )}
    </div>
  );
}
