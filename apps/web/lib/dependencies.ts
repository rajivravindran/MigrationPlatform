/**
 * Cross-package dependencies (product plan P4, ADR 0008): the coordinator's
 * campaign graph and the history behind each dependency.
 *
 * A node is a dependency key at a version (`customers@1`). An edge
 * `customers@1 → orders@1` means some package file or plan step requires the
 * first and provides the second. Status always comes with text and an icon,
 * never colour alone.
 */
import type { StageState } from "./package-graph";

export type DepStatus = "satisfied" | "in_progress" | "waiting" | "blocked" | "not_started";

export type DepNode = {
  id: string;
  key: string;
  version: string;
  status: DepStatus;
  /** dependency_resolve outcome under the execution policy. */
  outcome: string;
  reason: string;
  selected_completion_id?: number | null;
  selected_job_id?: number | null;
  reconciled: boolean;
  providers: string[];
  completions: number;
  required_by: string[];
  provided_by: string[];
  affected: number;
  in_flight: boolean;
};

export type DepEdge = { from: string; to: string; via: string[] };

export type DepGraph = {
  campaign: { id: number; name: string };
  environment?: string | null;
  nodes: DepNode[];
  edges: DepEdge[];
};

export type Resolution = {
  outcome: string;
  completion_id?: number | null;
  evidence_revision?: number | null;
  job_id?: number | null;
  provider_key?: string | null;
  reason: string;
};

export type Completion = {
  id: number;
  provider_kind: "batch_stage" | "plan_run";
  provider_key: string;
  batch_id?: number | null;
  batch_key?: string | null;
  batch_stage_id?: number | null;
  stage_key?: string | null;
  plan_id?: number | null;
  plan_key?: string | null;
  plan_name?: string | null;
  plan_version?: number | null;
  plan_run_id?: number | null;
  job_id?: number | null;
  job_status?: string | null;
  clean: boolean;
  execution_status: "succeeded" | "reopened" | "outcome_changed";
  reconciliation_status: "none" | "clean" | "discrepancies";
  reconciliation_run_id?: number | null;
  evidence_revision: number;
  completed_at: string;
  invalidated_at?: string | null;
  invalidation_reason?: string | null;
  invalidated_by?: string | null;
  qualifies: boolean;
  disqualification?: string | null;
  claims: number;
  affected: number;
};

export type Attempt = {
  kind: "batch_stage" | "plan_run";
  batch_id?: number | null;
  batch_key?: string | null;
  batch_stage_id?: number | null;
  stage_key?: string | null;
  plan_id?: number | null;
  plan_key?: string | null;
  plan_name?: string | null;
  plan_version?: number | null;
  plan_run_id?: number | null;
  status: string;
  reason?: string | null;
  job_id?: number | null;
  job_status?: string | null;
  job_totals?: { processed?: number; failed?: number; unresolved?: number; total?: number } | null;
  completion_id?: number | null;
  created_at: string;
  finished_at?: string | null;
};

export type Dependent = {
  kind: "batch_stage" | "plan_run";
  batch_id?: number | null;
  batch_key?: string | null;
  batch_stage_id?: number | null;
  stage_key?: string | null;
  plan_id?: number | null;
  plan_key?: string | null;
  plan_name?: string | null;
  plan_version?: number | null;
  plan_run_id?: number | null;
  status?: string | null;
  reason?: string | null;
  job_id?: number | null;
  claim_id?: number | null;
  claim_state?: ClaimState | null;
  claim_source?: "package" | "history" | null;
  completion_id?: number | null;
  provider_job_id?: number | null;
  evidence_revision?: number | null;
  completion_policy?: string | null;
  affected_reason?: string | null;
  claimed_at?: string | null;
  acknowledged_by?: string | null;
  acknowledgement?: string | null;
};

export type ClaimState = "satisfied" | "affected" | "acknowledged" | "released";

export type NodeDetail = {
  campaign: { id: number; name: string };
  environment?: string | null;
  key: string;
  version: string;
  resolution: Resolution;
  reconciled_resolution: Resolution;
  selected?: Completion | null;
  completions: Completion[];
  attempts: Attempt[];
  dependents: Dependent[];
  planned_dependents: { plan_id: number; plan_key: string; plan_name: string; plan_version: number; step_key: string }[];
  other_versions: string[];
  errors: { kind: "attempt" | "evidence" | "affected"; message?: string | null; job_id?: number | null; batch_id?: number | null; plan_run_id?: number | null; completion_id?: number | null; claim_id?: number | null }[];
};

/** A claim as the package and plan pages show it. */
export type Prerequisite = {
  id: number;
  batch_stage_id?: number | null;
  plan_run_id?: number | null;
  dependency_key: string;
  dependency_version: string;
  source: "package" | "history";
  completion_id: number;
  provider_key: string;
  provider_batch_id?: number | null;
  provider_plan_run_id?: number | null;
  provider_plan_id?: number | null;
  provider_job_id?: number | null;
  evidence_revision: number;
  current_evidence_revision: number;
  completion_policy: string;
  state: ClaimState;
  affected_reason?: string | null;
  claimed_at: string;
  acknowledged_by?: string | null;
  acknowledgement?: string | null;
};

export const DEP_STATUSES: { status: DepStatus; label: string; hint: string }[] = [
  { status: "satisfied", label: "Satisfied", hint: "A qualified completion is selected" },
  { status: "in_progress", label: "In progress", hint: "A provider is running or queued" },
  { status: "waiting", label: "Waiting", hint: "Required, not provided yet (or only at another version)" },
  { status: "blocked", label: "Blocked", hint: "Evidence withdrawn or ambiguous: a person must act" },
  { status: "not_started", label: "Not started", hint: "Provided by planned work that has not run" }
];

export const DEP_LABEL = Object.fromEntries(DEP_STATUSES.map((s) => [s.status, s.label])) as Record<DepStatus, string>;

/** Graph node state (shared icon and colour set) for a dependency status. */
export function depStageState(s: DepStatus): StageState {
  switch (s) {
    case "satisfied":
      return "completed";
    case "in_progress":
      return "running";
    case "waiting":
      return "waiting";
    case "blocked":
      return "blocked";
    default:
      return "pending";
  }
}

/** Plain words for a resolution outcome. */
export function outcomeText(outcome: string): string {
  switch (outcome) {
    case "selected":
      return "Satisfied by a qualified completion";
    case "ambiguous":
      return "Ambiguous: more than one provider qualifies";
    case "invalidated":
      return "Evidence withdrawn";
    case "awaiting_reconciliation":
      return "Completed, awaiting a clean reconciliation";
    case "version_mismatch":
      return "Complete only at another version";
    case "missing":
      return "Nothing has provided it yet";
    default:
      return outcome;
  }
}

export const CLAIM_LABEL: Record<ClaimState, string> = {
  satisfied: "Started on valid evidence",
  affected: "Affected: investigate",
  acknowledged: "Investigated",
  released: "Not started (evidence withdrawn first)"
};

/** "package wave-1/customers" or "plan billing/accounts" from a provider key. */
export function providerLabel(providerKey: string): string {
  const [kind, rest] = providerKey.split(":", 2);
  return `${kind === "plan" ? "plan" : "package"} ${rest ?? providerKey}`;
}

/** Ancestors and descendants of `id` (the focused dependency path). */
export function pathOf(id: string, edges: DepEdge[]): Set<string> {
  const keep = new Set([id]);
  const walk = (start: string, next: (e: DepEdge) => [string, string]) => {
    const queue = [start];
    while (queue.length) {
      const cur = queue.shift()!;
      for (const e of edges) {
        const [from, to] = next(e);
        if (from === cur && !keep.has(to)) {
          keep.add(to);
          queue.push(to);
        }
      }
    }
  };
  walk(id, (e) => [e.from, e.to]);
  walk(id, (e) => [e.to, e.from]);
  return keep;
}

/** Search across the key, providers and what requires or provides it. */
export function matchesSearch(n: DepNode, q: string): boolean {
  const s = q.trim().toLowerCase();
  if (!s) return true;
  return [n.id, n.reason, ...n.providers, ...n.required_by, ...n.provided_by].some((v) => v.toLowerCase().includes(s));
}

/** Link to the dependencies page with a node's side panel open. */
export function nodeHref(key: string, version: string): string {
  return `/dependencies?node=${encodeURIComponent(`${key}@${version}`)}`;
}
