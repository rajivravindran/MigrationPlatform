"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useMemo, useState } from "react";
import { toast } from "sonner";

import { FitPage, Panel } from "@/components/layout";
import { Chip, Tabs } from "@/components/ops";
import { Button, Card, EmptyState, ErrorState, FormField, Input, LoadingState, PageHeader, Select, Textarea, formatDateTime } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { canEdit, useMe } from "@/lib/auth";
import {
  ENVIRONMENT_LABEL,
  STATUS_LABEL,
  bundleFileName,
  saveJson,
  shortDigest,
  statusTone,
  type Binding,
  type Installation,
  type Preview,
  type Release,
  type ReleaseExport
} from "@/lib/releases";

type Template = { id: number; template_key: string; name: string; version: number };
type PlanItem = { id: number; plan_key: string; name: string; version: number; status: string };

export default function ReleasesPage() {
  const me = useMe();
  const role = me.data?.role;
  const { data, isLoading, error, refetch } = useQuery({
    queryKey: ["releases"],
    queryFn: () => apiFetch<{ installation: Installation; items: Release[]; exports: ReleaseExport[] }>("/releases")
  });
  const inst = data?.installation;
  const canPromote = canEdit(role) || role === "admin";
  // DEF-021: the page fits the window (no page scroll at 1440x900 / 1280x800);
  // each part is a tab that scrolls inside its panel.
  const [tab, setTab] = useState<ReleasesTab>("history");
  const tabs: { id: ReleasesTab; label: string; count?: number }[] = [
    { id: "history", label: "Releases", count: data?.items.length },
    ...(canPromote ? [{ id: "promote" as const, label: role === "admin" ? "Export and import" : "Export" }] : []),
    { id: "bindings", label: "Bindings" },
    ...(data?.exports.length ? [{ id: "exports" as const, label: "Exports", count: data.exports.length }] : [])
  ];
  return (
    <FitPage
      header={
        <PageHeader
          eyebrow={inst ? <EnvironmentTag installation={inst} /> : null}
          title="Releases"
          description="Promote published templates and plans between separate Development, UAT and Production installations as immutable, digest-addressed bundles. A bundle carries definitions, transformation code and synthetic fixtures — never credentials, customer data or execution history."
        />
      }
    >
      {isLoading ? <LoadingState label="Loading releases" /> : null}
      {error ? <ErrorState error={error} retry={() => refetch()} /> : null}
      {data && inst ? (
        <Panel className="flex-1" bodyClassName="flex flex-col">
          <div className="shrink-0 px-4 pt-2">
            <Tabs idBase="releases" value={tab} onChange={setTab} tabs={tabs} />
          </div>
          <div className="min-h-0 flex-1 overflow-y-auto p-4" data-testid={`releases-tab-${tab}`}>
            {tab === "history" ? <History items={data.items} /> : null}
            {tab === "promote" && canPromote ? (
              <div className="grid gap-6 lg:grid-cols-2">
                {canEdit(role) ? <ExportCard /> : null}
                {role === "admin" ? <ImportCard installation={inst} /> : null}
              </div>
            ) : null}
            {tab === "bindings" ? <BindingsCard admin={role === "admin"} /> : null}
            {tab === "exports" && data.exports.length ? <Exports items={data.exports} /> : null}
          </div>
        </Panel>
      ) : null}
    </FitPage>
  );
}

type ReleasesTab = "history" | "promote" | "bindings" | "exports";

function EnvironmentTag({ installation }: { installation: Installation }) {
  return (
    <span className="inline-flex flex-wrap items-center gap-2">
      <Chip tone={installation.environment === "production" ? "fail" : installation.environment === "uat" ? "warn" : "neutral"}>
        {ENVIRONMENT_LABEL[installation.environment] ?? installation.environment}
      </Chip>
      <span>
        Installation {installation.installation_id} ·{" "}
        {installation.approval_required ? "an admin approval is required before activation" : "no approval required"}
      </span>
    </span>
  );
}

function ExportCard() {
  const qc = useQueryClient();
  const templates = useQuery({
    queryKey: ["templates", "published"],
    queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates?published=true")
  });
  const plans = useQuery({ queryKey: ["plans"], queryFn: () => apiFetch<{ items: PlanItem[] }>("/plans") });
  const [selTemplates, setSelTemplates] = useState<string[]>([]);
  const [selPlans, setSelPlans] = useState<string[]>([]);
  const [label, setLabel] = useState("");
  const [commit, setCommit] = useState("");
  const [fixtures, setFixtures] = useState("");
  const [lastDigest, setLastDigest] = useState<string | null>(null);

  const fixturesError = useMemo(() => {
    if (!fixtures.trim()) return undefined;
    try {
      const v = JSON.parse(fixtures);
      return Array.isArray(v) ? undefined : "Fixtures must be a JSON array.";
    } catch {
      return "Not valid JSON.";
    }
  }, [fixtures]);

  const exportMut = useMutation({
    mutationFn: () =>
      apiFetch<{ digest: string }>("/releases/export", {
        method: "POST",
        body: JSON.stringify({
          templates: selTemplates,
          plans: selPlans,
          label: label || null,
          commit: commit || null,
          fixtures: fixtures.trim() ? JSON.parse(fixtures) : []
        })
      }),
    onSuccess: (bundle) => {
      saveJson(bundle, bundleFileName(bundle.digest));
      setLastDigest(bundle.digest);
      toast.success(`Exported ${shortDigest(bundle.digest)}`);
      qc.invalidateQueries({ queryKey: ["releases"] });
    },
    onError: (e: Error) => toast.error(e.message)
  });

  const toggle = (list: string[], set: (v: string[]) => void, key: string) =>
    set(list.includes(key) ? list.filter((k) => k !== key) : [...list, key]);
  const nothing = selTemplates.length === 0 && selPlans.length === 0;

  return (
    <Card>
      <h2 className="text-base font-semibold text-slate-950">Export a release</h2>
      <p className="mt-1 text-sm text-slate-600">
        The latest published version of each selection. A plan brings the templates its steps use. Destination URLs must have a binding below so the target supplies its own.
      </p>
      <div className="mt-4 grid gap-4 sm:grid-cols-2">
        <fieldset>
          <legend className="text-sm font-medium text-slate-700">Templates</legend>
          <ul className="mt-1.5 max-h-48 space-y-1 overflow-auto rounded-md border border-slate-200 p-2 text-sm">
            {templates.data?.items.map((t) => (
              <li key={t.template_key}>
                <label className="flex items-center gap-2">
                  <input type="checkbox" checked={selTemplates.includes(t.template_key)} onChange={() => toggle(selTemplates, setSelTemplates, t.template_key)} />
                  <span className="truncate">{t.name}</span>
                  <span className="ml-auto text-xs text-slate-500">v{t.version}</span>
                </label>
              </li>
            ))}
            {templates.data && templates.data.items.length === 0 ? <li className="text-slate-500">No published templates</li> : null}
          </ul>
        </fieldset>
        <fieldset>
          <legend className="text-sm font-medium text-slate-700">Plans</legend>
          <ul className="mt-1.5 max-h-48 space-y-1 overflow-auto rounded-md border border-slate-200 p-2 text-sm">
            {plans.data?.items.map((p) => (
              <li key={p.plan_key}>
                <label className="flex items-center gap-2">
                  <input type="checkbox" checked={selPlans.includes(p.plan_key)} onChange={() => toggle(selPlans, setSelPlans, p.plan_key)} />
                  <span className="truncate">{p.name}</span>
                  <span className="ml-auto text-xs text-slate-500">{p.status === "draft" ? "draft; exports last published" : `v${p.version}`}</span>
                </label>
              </li>
            ))}
            {plans.data && plans.data.items.length === 0 ? <li className="text-slate-500">No plans</li> : null}
          </ul>
        </fieldset>
        <FormField label="Label" hint="Shown in history; not part of the digest.">
          <Input value={label} onChange={(e) => setLabel(e.target.value)} placeholder="Wave 1 customers" />
        </FormField>
        <FormField label="Commit" hint="Source commit, when known.">
          <Input value={commit} onChange={(e) => setCommit(e.target.value)} placeholder="abc1234" />
        </FormField>
      </div>
      <div className="mt-4">
        <FormField
          label="Synthetic test fixtures (optional)"
          hint='JSON array: [{"template": "<key>", "name": "…", "rows": [{…}], "expected": [{…}]}]. Never paste real customer records.'
          error={fixturesError}
        >
          <Textarea rows={4} value={fixtures} onChange={(e) => setFixtures(e.target.value)} className="font-mono text-xs" />
        </FormField>
      </div>
      <div className="mt-4 flex flex-wrap items-center gap-3">
        <Button disabled={nothing || !!fixturesError || exportMut.isPending} onClick={() => exportMut.mutate()}>
          {exportMut.isPending ? "Exporting…" : "Export and download"}
        </Button>
        {lastDigest ? (
          <span className="text-sm text-slate-600">
            Digest <code className="font-mono text-xs">{lastDigest}</code>
          </span>
        ) : null}
      </div>
    </Card>
  );
}

function ImportCard({ installation }: { installation: Installation }) {
  const router = useRouter();
  const qc = useQueryClient();
  const [bundle, setBundle] = useState<unknown>(null);
  const [fileName, setFileName] = useState<string>("");
  const [commit, setCommit] = useState("");
  const [preview, setPreview] = useState<Preview | null>(null);
  const [readError, setReadError] = useState<string | null>(null);

  const verify = useMutation({
    mutationFn: (b: unknown) => apiFetch<Preview>("/releases/verify", { method: "POST", body: JSON.stringify({ bundle: b }) }),
    onSuccess: setPreview,
    onError: (e: Error) => toast.error(e.message)
  });
  const importMut = useMutation({
    mutationFn: () =>
      apiFetch<{ release: Release; already_imported: boolean }>("/releases/import", {
        method: "POST",
        body: JSON.stringify({ bundle, commit: commit || null })
      }),
    onSuccess: (r) => {
      toast.success(r.already_imported ? "Already imported — nothing changed" : "Release imported");
      qc.invalidateQueries({ queryKey: ["releases"] });
      router.push(`/releases/${r.release.id}`);
    },
    onError: (e: Error) => toast.error(e.message)
  });

  async function onFile(file?: File) {
    setPreview(null);
    setReadError(null);
    setBundle(null);
    if (!file) return;
    setFileName(file.name);
    try {
      const parsed = JSON.parse(await file.text());
      setBundle(parsed);
      verify.mutate(parsed);
    } catch {
      setReadError(`${file.name} is not a JSON release bundle.`);
    }
  }

  const v = preview?.verification;
  return (
    <Card>
      <h2 className="text-base font-semibold text-slate-950">Import a release</h2>
      <p className="mt-1 text-sm text-slate-600">
        Use the bundle file published by CI. It is verified before anything is stored; importing the same digest again changes nothing.
        {installation.approval_required ? " Nothing runs until an admin approves and activates it." : null}
      </p>
      <div className="mt-4 space-y-4">
        <FormField label="Bundle file" error={readError ?? undefined}>
          <input
            type="file"
            accept="application/json,.json"
            onChange={(e) => onFile(e.target.files?.[0])}
            className="block w-full text-sm text-slate-700 file:mr-3 file:rounded-md file:border file:border-slate-300 file:bg-white file:px-3 file:py-1.5 file:text-sm"
          />
        </FormField>
        {verify.isPending ? <LoadingState label={`Verifying ${fileName}`} /> : null}
        {preview && v ? (
          <div className="space-y-2 rounded-md border border-slate-200 p-3 text-sm" aria-live="polite">
            <div className="flex flex-wrap items-center gap-2">
              <Chip tone={preview.ok ? "ok" : "fail"}>{preview.ok ? "ready to import" : "cannot import"}</Chip>
              <code className="break-all font-mono text-xs text-slate-600">{v.computed_digest ?? v.digest}</code>
            </div>
            {v.summary.templates.length || v.summary.plans.length ? (
              <div className="text-slate-600">
                {v.summary.templates.length} template(s), {v.summary.plans.length} plan(s), {v.summary.fixtures} fixture(s), {v.summary.transforms} Python transform(s)
              </div>
            ) : null}
            {preview.already_imported ? (
              <div className="text-slate-600">
                Already imported as <Link className="text-brand-700 underline" href={`/releases/${preview.already_imported}`}>release {preview.already_imported}</Link>.
              </div>
            ) : null}
            <Problems title="Verification problems" items={v.problems} />
            <Problems title="Missing local bindings" items={preview.missing_bindings} />
            <Problems title="Incompatible with this installation" items={preview.problems} />
            {v.warnings.length ? <Problems title="Warnings" items={v.warnings} tone="warn" /> : null}
          </div>
        ) : null}
        <FormField label="Commit" hint="The repository commit that carries this bundle (recorded as provenance).">
          <Input value={commit} onChange={(e) => setCommit(e.target.value)} placeholder="optional" />
        </FormField>
        <Button disabled={!preview?.ok || importMut.isPending} onClick={() => importMut.mutate()}>
          {importMut.isPending ? "Importing…" : "Import"}
        </Button>
      </div>
    </Card>
  );
}

function Problems({ title, items, tone = "fail" }: { title: string; items: string[]; tone?: "fail" | "warn" }) {
  if (!items.length) return null;
  return (
    <div>
      <div className={tone === "fail" ? "font-medium text-rose-800" : "font-medium text-amber-800"}>{title}</div>
      <ul className="mt-1 list-disc space-y-0.5 pl-5 text-slate-700">
        {items.map((p) => (
          <li key={p} className="break-words">{p}</li>
        ))}
      </ul>
    </div>
  );
}

function BindingsCard({ admin }: { admin: boolean }) {
  const qc = useQueryClient();
  const { data, error } = useQuery({ queryKey: ["release-bindings"], queryFn: () => apiFetch<{ items: Binding[] }>("/release-bindings") });
  const [kind, setKind] = useState<Binding["kind"]>("destination");
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  const save = useMutation({
    mutationFn: () =>
      apiFetch(`/release-bindings/${kind}/${encodeURIComponent(name)}`, { method: "PUT", body: JSON.stringify({ local_value: value }) }),
    onSuccess: () => {
      toast.success("Binding saved");
      setName("");
      setValue("");
      qc.invalidateQueries({ queryKey: ["release-bindings"] });
    },
    onError: (e: Error) => toast.error(e.message)
  });
  const remove = useMutation({
    mutationFn: (b: Binding) => apiFetch(`/release-bindings/${b.kind}/${encodeURIComponent(b.logical_name)}`, { method: "DELETE" }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["release-bindings"] }),
    onError: (e: Error) => toast.error(e.message)
  });
  return (
    <Card>
      <h2 className="text-base font-semibold text-slate-950">Bindings</h2>
      <p className="mt-1 text-sm text-slate-600">
        How this installation names its own resources in a bundle. A destination binding maps a logical name to this installation&apos;s base URL. Secrets and connectors resolve to the same name unless bound here.
      </p>
      {error ? <ErrorState error={error} /> : null}
      <div className="mt-3 overflow-x-auto">
        <table className="w-full text-left text-sm">
          <thead className="text-xs uppercase tracking-wide text-slate-500">
            <tr>
              <th className="py-2 pr-4 font-medium">Kind</th>
              <th className="py-2 pr-4 font-medium">Logical name</th>
              <th className="py-2 pr-4 font-medium">This installation</th>
              {admin ? <th className="py-2 font-medium"><span className="sr-only">Actions</span></th> : null}
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100">
            {data?.items.map((b) => (
              <tr key={b.id}>
                <td className="py-2 pr-4 text-slate-600">{b.kind}</td>
                <td className="py-2 pr-4 font-mono text-xs">{b.logical_name}</td>
                <td className="break-all py-2 pr-4 font-mono text-xs">{b.local_value}</td>
                {admin ? (
                  <td className="py-2 text-right">
                    <Button variant="ghost" size="sm" onClick={() => remove.mutate(b)} aria-label={`Remove ${b.kind} binding ${b.logical_name}`}>
                      Remove
                    </Button>
                  </td>
                ) : null}
              </tr>
            ))}
            {data && data.items.length === 0 ? (
              <tr>
                <td colSpan={4} className="py-3 text-slate-500">No bindings yet.</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      {admin ? (
        <form
          className="mt-4 grid gap-3 sm:grid-cols-[140px_1fr_2fr_auto] sm:items-end"
          onSubmit={(e) => {
            e.preventDefault();
            save.mutate();
          }}
        >
          <FormField label="Kind">
            <Select value={kind} onChange={(e) => setKind(e.target.value as Binding["kind"])}>
              <option value="destination">destination</option>
              <option value="secret">secret</option>
              <option value="connector">connector</option>
            </Select>
          </FormField>
          <FormField label="Logical name">
            <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="crm" required />
          </FormField>
          <FormField label={kind === "destination" ? "Base URL" : `Local ${kind} name`}>
            <Input value={value} onChange={(e) => setValue(e.target.value)} placeholder={kind === "destination" ? "https://crm.uat.example.com" : "crm.key"} required />
          </FormField>
          <Button type="submit" disabled={!name || !value || save.isPending}>Save</Button>
        </form>
      ) : null}
    </Card>
  );
}

function History({ items }: { items: Release[] }) {
  return (
    <section aria-labelledby="release-history">
      <h2 id="release-history" className="mb-3 text-base font-semibold text-slate-950">Imported releases</h2>
      {items.length === 0 ? (
        <EmptyState title="No releases imported" hint="Import a bundle exported from another installation." />
      ) : (
        <div className="overflow-x-auto rounded-lg border border-slate-200 bg-white">
          <table className="w-full text-left text-sm">
            <thead className="border-b border-slate-200 text-xs uppercase tracking-wide text-slate-500">
              <tr>
                <th className="px-4 py-2 font-medium">Release</th>
                <th className="px-4 py-2 font-medium">Status</th>
                <th className="px-4 py-2 font-medium">From</th>
                <th className="px-4 py-2 font-medium">Author · commit</th>
                <th className="px-4 py-2 font-medium">Imported</th>
                <th className="px-4 py-2 font-medium">Last activated</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100">
              {items.map((r) => (
                <tr key={r.id} className="hover:bg-slate-50">
                  <td className="px-4 py-2">
                    <Link href={`/releases/${r.id}`} className="text-brand-700 hover:underline">
                      {r.label || `Release ${r.id}`}
                    </Link>
                    <div className="font-mono text-xs text-slate-500">{shortDigest(r.digest)}</div>
                  </td>
                  <td className="px-4 py-2">
                    <Chip tone={statusTone(r.status)}>{STATUS_LABEL[r.status] ?? r.status}</Chip>
                  </td>
                  <td className="px-4 py-2 text-slate-600">
                    {ENVIRONMENT_LABEL[r.source_environment ?? ""] ?? r.source_environment ?? "—"}
                    {r.source_installation ? <div className="text-xs text-slate-500">{r.source_installation}</div> : null}
                  </td>
                  <td className="px-4 py-2 text-slate-600">
                    {r.author ?? "—"}
                    <div className="font-mono text-xs text-slate-500">{r.commit_sha ?? "no commit"}</div>
                  </td>
                  <td className="px-4 py-2 text-slate-600">
                    {formatDateTime(r.imported_at)}
                    <div className="text-xs text-slate-500">{r.imported_by_email ?? ""}</div>
                  </td>
                  <td className="px-4 py-2 text-slate-600">{formatDateTime(r.last_activated_at)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}

function Exports({ items }: { items: ReleaseExport[] }) {
  return (
    <section aria-labelledby="release-exports">
      <h2 id="release-exports" className="mb-3 text-base font-semibold text-slate-950">Exported from this installation</h2>
      <div className="overflow-x-auto rounded-lg border border-slate-200 bg-white">
        <table className="w-full text-left text-sm">
          <thead className="border-b border-slate-200 text-xs uppercase tracking-wide text-slate-500">
            <tr>
              <th className="px-4 py-2 font-medium">Digest</th>
              <th className="px-4 py-2 font-medium">Label</th>
              <th className="px-4 py-2 font-medium">Contents</th>
              <th className="px-4 py-2 font-medium">By · commit</th>
              <th className="px-4 py-2 font-medium">When</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100">
            {items.map((e) => (
              <tr key={e.id}>
                <td className="px-4 py-2 font-mono text-xs" title={e.digest}>{shortDigest(e.digest)}</td>
                <td className="px-4 py-2">{e.label ?? "—"}</td>
                <td className="px-4 py-2 text-slate-600">
                  {(e.summary.templates ?? []).length} template(s), {(e.summary.plans ?? []).length} plan(s)
                </td>
                <td className="px-4 py-2 text-slate-600">
                  {e.author ?? "—"}
                  <div className="font-mono text-xs text-slate-500">{e.commit_sha ?? ""}</div>
                </td>
                <td className="px-4 py-2 text-slate-600">{formatDateTime(e.created_at)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}
