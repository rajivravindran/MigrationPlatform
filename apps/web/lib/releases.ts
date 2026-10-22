/** Types for release promotion (docs/promotion.md, API `/releases`). */

export type Installation = {
  environment: "development" | "uat" | "production";
  installation_id: string;
  approval_required: boolean;
  format_version: number;
  api_version: string;
  transform_runtime: string;
  rule_schema_sha256: string;
  capabilities: string[];
};

export type VerifyReport = {
  ok: boolean;
  digest?: string | null;
  computed_digest?: string | null;
  format_version?: number | null;
  problems: string[];
  warnings: string[];
  summary: {
    templates: string[];
    plans: string[];
    fixtures: number;
    transforms: number;
    capabilities: string[];
    bindings: Record<string, string[]>;
  };
};

export type ReleaseStatus = "pending_approval" | "approved" | "rejected" | "ready";

export type Release = {
  id: number;
  digest: string;
  format_version: number;
  label?: string | null;
  author?: string | null;
  commit_sha?: string | null;
  source_environment?: string | null;
  source_installation?: string | null;
  environment: string;
  approval_required: boolean;
  status: ReleaseStatus;
  import_result: { verification?: VerifyReport; bindings?: Record<string, unknown> };
  imported_by?: number | null;
  imported_by_email?: string | null;
  imported_at: string;
  last_activated_at?: string | null;
};

export type ReleaseExport = {
  id: number;
  digest: string;
  label?: string | null;
  author?: string | null;
  commit_sha?: string | null;
  summary: { templates?: string[]; plans?: string[]; fixtures?: number };
  created_at: string;
};

export type Approval = {
  id: number;
  decision: "approved" | "rejected";
  environment: string;
  approver_email?: string | null;
  note?: string | null;
  evidence?: string | null;
  created_at: string;
};

export type ActivationItem = { key: string; id: number; version: number; created: boolean };

export type Activation = {
  id: number;
  activated_by_email?: string | null;
  items: { templates: ActivationItem[]; plans: ActivationItem[] };
  created_at: string;
};

export type ReleaseDetail = {
  release: Release;
  approvals: Approval[];
  activations: Activation[];
  contents: {
    templates: Record<string, { name: string; sha256: string; connector?: string | null }>;
    plans: { key: string; name: string; steps: number; sha256: string }[];
    fixtures: { template: string; name: string; rows: number }[];
    transforms: { template: string; pointer: string; language: string; sha256: string }[];
    dependencies: { plan: string; step: string; template: string; templateSha256: string }[];
    bindings: { secrets: string[]; connectors: string[]; destinations: string[] };
    capabilities: string[];
    runtime: { api: string; transformRuntime: string };
  };
  provenance: {
    label?: string | null;
    author?: string | null;
    commit?: string | null;
    sourceEnvironment?: string | null;
    sourceInstallation?: string | null;
    templateVersions?: Record<string, number>;
    planVersions?: Record<string, number>;
  };
};

export type Preview = {
  ok: boolean;
  verification: VerifyReport;
  missing_bindings: string[];
  problems: string[];
  already_imported?: number | null;
};

export type Binding = {
  id: number;
  kind: "destination" | "secret" | "connector";
  logical_name: string;
  local_value: string;
  updated_at: string;
};

export function shortDigest(digest?: string | null) {
  if (!digest) return "—";
  return digest.replace(/^sha256:/, "").slice(0, 12);
}

export function bundleFileName(digest: string) {
  return `${digest.replace(":", "-")}.json`;
}

export const ENVIRONMENT_LABEL: Record<string, string> = {
  development: "Development",
  uat: "UAT",
  production: "Production"
};

export const STATUS_LABEL: Record<ReleaseStatus, string> = {
  pending_approval: "awaiting approval",
  approved: "approved",
  rejected: "rejected",
  ready: "ready"
};

export function statusTone(status: ReleaseStatus): "ok" | "warn" | "fail" | "neutral" {
  switch (status) {
    case "approved":
    case "ready":
      return "ok";
    case "pending_approval":
      return "warn";
    case "rejected":
      return "fail";
    default:
      return "neutral";
  }
}

/** Saves JSON as a file in the browser. */
export function saveJson(value: unknown, filename: string) {
  const blob = new Blob([JSON.stringify(value, null, 2) + "\n"], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  URL.revokeObjectURL(url);
}
