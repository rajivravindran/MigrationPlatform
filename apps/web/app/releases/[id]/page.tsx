"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useParams } from "next/navigation";
import { useState } from "react";
import { toast } from "sonner";

import { ActivityFeed } from "@/components/activity";
import { Chip } from "@/components/ops";
import { Breadcrumbs, Button, Card, ErrorState, FormField, Input, LoadingState, PageHeader, Textarea, formatDateTime } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useMe } from "@/lib/auth";
import {
  ENVIRONMENT_LABEL,
  STATUS_LABEL,
  bundleFileName,
  saveJson,
  shortDigest,
  statusTone,
  type ReleaseDetail
} from "@/lib/releases";

export default function ReleasePage() {
  const { id } = useParams<{ id: string }>();
  const me = useMe();
  const admin = me.data?.role === "admin";
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["releases", id],
    queryFn: () => apiFetch<ReleaseDetail>(`/releases/${id}`)
  });

  if (isLoading) return <LoadingState label="Loading release" />;
  if (error || !data) return <ErrorState error={error} retry={() => refetch()} />;
  const r = data.release;
  const c = data.contents;
  const templateKeys = Object.keys(c.templates).sort();

  return (
    <div className="space-y-6">
      <Breadcrumbs items={[{ label: "Releases", href: "/releases" }, { label: r.label || `Release ${r.id}` }]} />
      <PageHeader
        eyebrow={
          <span className="inline-flex items-center gap-2">
            <Chip tone={statusTone(r.status)}>{STATUS_LABEL[r.status] ?? r.status}</Chip>
            <span>
              In {ENVIRONMENT_LABEL[r.environment] ?? r.environment}
              {r.last_activated_at ? ` · last activated ${formatDateTime(r.last_activated_at)}` : " · never activated"}
            </span>
          </span>
        }
        title={r.label || `Release ${r.id}`}
        description={`Digest ${r.digest}`}
        actions={
          <Button
            variant="secondary"
            onClick={async () => {
              try {
                saveJson(await apiFetch(`/releases/${r.id}/bundle`), bundleFileName(r.digest));
              } catch (e) {
                toast.error((e as Error).message);
              }
            }}
          >
            Download bundle
          </Button>
        }
      />

      {admin ? <Decisions detail={data} /> : null}

      <div className="grid gap-6 lg:grid-cols-2">
        <Card>
          <h2 className="text-base font-semibold text-slate-950">Provenance</h2>
          <dl className="mt-3 grid grid-cols-[150px_1fr] gap-x-4 gap-y-2 text-sm">
            <Row label="Author">{r.author ?? "—"}</Row>
            <Row label="Commit"><code className="font-mono text-xs">{r.commit_sha ?? "—"}</code></Row>
            <Row label="From">
              {ENVIRONMENT_LABEL[r.source_environment ?? ""] ?? r.source_environment ?? "—"}
              {r.source_installation ? ` · ${r.source_installation}` : ""}
            </Row>
            <Row label="Imported">{formatDateTime(r.imported_at)} by {r.imported_by_email ?? "—"}</Row>
            <Row label="Source versions">
              {Object.entries(data.provenance.templateVersions ?? {})
                .map(([k, v]) => `${k} v${v}`)
                .concat(Object.entries(data.provenance.planVersions ?? {}).map(([k, v]) => `${k} v${v}`))
                .join(", ") || "—"}
            </Row>
            <Row label="Runtime">API {c.runtime.api} · {c.runtime.transformRuntime}</Row>
            <Row label="Import checks">
              {r.import_result.verification?.ok ? "digest, schema, checksums, fixtures and compatibility passed" : "—"}
              {r.import_result.verification?.warnings?.length ? (
                <ul className="mt-1 list-disc pl-5 text-amber-800">
                  {r.import_result.verification.warnings.map((w) => <li key={w}>{w}</li>)}
                </ul>
              ) : null}
            </Row>
          </dl>
        </Card>

        <Card>
          <h2 className="text-base font-semibold text-slate-950">Contents</h2>
          <dl className="mt-3 grid grid-cols-[150px_1fr] gap-x-4 gap-y-2 text-sm">
            <Row label="Templates">
              <ul className="space-y-0.5">
                {templateKeys.map((k) => (
                  <li key={k}>
                    {c.templates[k].name} <span className="font-mono text-xs text-slate-500">{k} · {shortDigest(c.templates[k].sha256)}</span>
                  </li>
                ))}
              </ul>
            </Row>
            <Row label="Plans">
              {c.plans.length ? (
                <ul className="space-y-0.5">
                  {c.plans.map((p) => (
                    <li key={p.key}>
                      {p.name} <span className="text-xs text-slate-500">{p.steps} step(s)</span>
                    </li>
                  ))}
                </ul>
              ) : "—"}
            </Row>
            <Row label="Python transforms">{c.transforms.length}</Row>
            <Row label="Fixtures">
              {c.fixtures.length ? c.fixtures.map((f) => `${f.name} (${f.rows} rows)`).join(", ") : "none"}
            </Row>
            <Row label="Needs bindings">
              {[...c.bindings.destinations.map((d) => `destination ${d}`), ...c.bindings.secrets.map((s) => `secret ${s}`), ...c.bindings.connectors.map((n) => `connector ${n}`)].join(", ") || "none"}
            </Row>
            <Row label="Capabilities">{c.capabilities.join(", ")}</Row>
          </dl>
        </Card>
      </div>

      <Card>
        <h2 className="text-base font-semibold text-slate-950">Approvals</h2>
        {data.approvals.length === 0 ? (
          <p className="mt-2 text-sm text-slate-500">{r.approval_required ? "No decision yet. An admin must approve before activation." : "Not required in this installation."}</p>
        ) : (
          <ul className="mt-3 divide-y divide-slate-100 text-sm">
            {data.approvals.map((a) => (
              <li key={a.id} className="py-2">
                <div className="flex flex-wrap items-center gap-2">
                  <Chip tone={a.decision === "approved" ? "ok" : "fail"}>{a.decision}</Chip>
                  <span>{a.approver_email ?? "—"}</span>
                  <span className="text-slate-500">{formatDateTime(a.created_at)}</span>
                </div>
                {a.note ? <p className="mt-1 text-slate-700">{a.note}</p> : null}
                {a.evidence ? <p className="mt-1 text-slate-600">Evidence: {a.evidence}</p> : null}
              </li>
            ))}
          </ul>
        )}
      </Card>

      <Card>
        <h2 className="text-base font-semibold text-slate-950">Activations</h2>
        {data.activations.length === 0 ? (
          <p className="mt-2 text-sm text-slate-500">Never activated.</p>
        ) : (
          <ul className="mt-3 divide-y divide-slate-100 text-sm">
            {data.activations.map((a) => (
              <li key={a.id} className="py-2">
                <div className="text-slate-700">
                  {formatDateTime(a.created_at)} by {a.activated_by_email ?? "—"}
                </div>
                <div className="mt-1 text-xs text-slate-600">
                  {[...a.items.templates.map((t) => `template ${t.key} v${t.version}${t.created ? " (new)" : ""}`), ...a.items.plans.map((p) => `plan ${p.key} v${p.version}${p.created ? " (new)" : ""}`)].join(" · ")}
                </div>
              </li>
            ))}
          </ul>
        )}
      </Card>

      <Card>
        <h2 className="text-base font-semibold text-slate-950">Activity</h2>
        <p className="mt-1 text-sm text-slate-500">Who imported, approved, rejected or activated this release, and when.</p>
        <div className="mt-3 h-[360px]">
          <ActivityFeed entity="release" entityId={r.id} />
        </div>
      </Card>
    </div>
  );
}

function Row({ label, children }: React.PropsWithChildren<{ label: string }>) {
  return (
    <>
      <dt className="text-slate-500">{label}</dt>
      <dd className="min-w-0 break-words text-slate-900">{children}</dd>
    </>
  );
}

function Decisions({ detail }: { detail: ReleaseDetail }) {
  const qc = useQueryClient();
  const r = detail.release;
  const production = r.environment === "production";
  const [note, setNote] = useState("");
  const [evidence, setEvidence] = useState("");
  const done = (msg: string) => () => {
    toast.success(msg);
    setNote("");
    setEvidence("");
    qc.invalidateQueries({ queryKey: ["releases"] });
  };
  const approve = useMutation({
    mutationFn: () =>
      apiFetch(`/releases/${r.id}/approve`, { method: "POST", body: JSON.stringify({ note: note || null, evidence: evidence || null }) }),
    onSuccess: done("Release approved"),
    onError: (e: Error) => toast.error(e.message)
  });
  const reject = useMutation({
    mutationFn: () => apiFetch(`/releases/${r.id}/reject`, { method: "POST", body: JSON.stringify({ note }) }),
    onSuccess: done("Release rejected"),
    onError: (e: Error) => toast.error(e.message)
  });
  const activate = useMutation({
    mutationFn: () => apiFetch(`/releases/${r.id}/activate`, { method: "POST" }),
    onSuccess: done("Release activated for future executions"),
    onError: (e: Error) => toast.error(e.message)
  });
  const awaiting = r.status === "pending_approval" || (r.status === "ready" && r.approval_required);
  const activatable = r.status === "approved" || (r.status === "ready" && !r.approval_required);

  return (
    <Card>
      <h2 className="text-base font-semibold text-slate-950">Decision</h2>
      {awaiting ? (
        <div className="mt-3 grid gap-3 sm:grid-cols-2">
          <FormField label="Note" hint="Why it is approved or rejected.">
            <Textarea rows={2} value={note} onChange={(e) => setNote(e.target.value)} />
          </FormField>
          <FormField
            label={production ? "UAT evidence (required)" : "Evidence"}
            hint={production ? "Reference the UAT release and executions that validated this digest. You cannot approve a release you imported." : "Optional: what was checked."}
          >
            <Input value={evidence} onChange={(e) => setEvidence(e.target.value)} />
          </FormField>
          <div className="flex gap-2 sm:col-span-2">
            <Button disabled={approve.isPending || (production && !evidence.trim())} onClick={() => approve.mutate()}>Approve</Button>
            <Button variant="danger" disabled={reject.isPending || !note.trim()} onClick={() => reject.mutate()}>Reject</Button>
          </div>
        </div>
      ) : null}
      {activatable ? (
        <div className="mt-3 space-y-3">
          <p className="text-sm text-slate-600">
            Activating makes this release&apos;s templates and plans the published versions used by future executions. Running and past executions keep the versions they pinned, and data already sent to destinations is not rolled back. Activating an earlier release again is how you revert.
          </p>
          <div className="flex gap-2">
            <Button disabled={activate.isPending} onClick={() => activate.mutate()}>
              {r.last_activated_at ? "Activate again" : "Activate"}
            </Button>
            {r.status === "approved" ? (
              <Button variant="secondary" disabled={reject.isPending || !note.trim()} onClick={() => reject.mutate()}>Withdraw approval</Button>
            ) : null}
          </div>
          {r.status === "approved" ? (
            <FormField label="Reason (to withdraw)">
              <Input value={note} onChange={(e) => setNote(e.target.value)} />
            </FormField>
          ) : null}
        </div>
      ) : null}
      {r.status === "rejected" ? <p className="mt-2 text-sm text-slate-600">Rejected releases cannot be activated. Import a new bundle to continue.</p> : null}
    </Card>
  );
}
