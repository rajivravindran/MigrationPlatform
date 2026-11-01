"use client";

import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { KeyRound, Plus, RotateCw, Search, ShieldOff } from "lucide-react";
import Link from "next/link";
import { useDeferredValue, useEffect, useState } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip, relativeTime } from "@/components/ops";
import { Breadcrumbs, Button, ErrorState, FormField, Input, PageHeader, Select, formatDateTime } from "@/components/ui";
import { ApiError, apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

/** One destination secret as `GET /secrets` lists it. Values are never returned. */
type UsedBy = { template_id: number; name: string; version: number };
type Credential = {
  name: string;
  kind: string;
  label?: string;
  created_at: string;
  updated_at: string;
  updated_by_email?: string;
  revoked_at?: string | null;
  used_by: UsedBy[];
};
type CredentialList = { items: Credential[]; total: number };

type AuthType = "bearer" | "basic" | "api_key" | "oauth2_client";
type DestinationAuth = {
  type: AuthType;
  secretRef: string;
  headerName?: string;
  tokenUrl?: string;
  clientId?: string;
  scope?: string;
  audience?: string;
  clientAuth?: "basic" | "post";
};
type TestDestination = { url: string; method?: string; auth?: DestinationAuth; headers?: Record<string, unknown> };
type TestResult = { ok: boolean; status: number; message: string; details?: Record<string, unknown> | null };

const ROW_HEIGHT = 56;
const NAME_PATTERN = /^[A-Za-z0-9_.-]{1,128}$/;
const AUTH_LABEL: Record<AuthType, string> = {
  bearer: "Bearer token",
  basic: "Basic (user:password)",
  api_key: "API key header",
  oauth2_client: "OAuth2 client credentials"
};

function errorText(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

export default function CredentialsPage() {
  const canManage = useCan("manage_credentials");
  const canTest = useCan("edit_template");
  const client = useQueryClient();
  const [search, setSearch] = useState("");
  const query = useDeferredValue(search.trim());
  const [showRevoked, setShowRevoked] = useState(true);
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(ROW_HEIGHT, 8);
  const [selectedName, setSelectedName] = useState<string | null>(null);
  const [mode, setMode] = useState<"view" | "add" | "rotate">("view");

  useEffect(() => setPage(1), [query, showRevoked, size]);

  const params = new URLSearchParams({ limit: String(size), offset: String((page - 1) * size), include_revoked: String(showRevoked) });
  if (query) params.set("q", query);
  const list = useQuery({
    queryKey: ["secrets", "page", params.toString()],
    queryFn: () => apiFetch<CredentialList>(`/secrets?${params}`),
    placeholderData: keepPreviousData
  });
  const items = list.data?.items ?? [];
  const selected = items.find((c) => c.name === selectedName) ?? null;

  const refresh = () => client.invalidateQueries({ queryKey: ["secrets"] });
  const revoke = useMutation({
    mutationFn: (name: string) => apiFetch<Credential>(`/secrets/${encodeURIComponent(name)}`, { method: "DELETE" }),
    onSuccess: (c) => {
      toast.success(`Revoked ${c.name}. Calls that use it now fail without sending.`);
      refresh();
    },
    onError: (err) => toast.error(errorText(err))
  });

  const confirmRevoke = (c: Credential) => {
    const uses = c.used_by.length
      ? `${c.used_by.length} template${c.used_by.length === 1 ? "" : "s"} use it; their next calls will fail with “not available”.`
      : "No template uses it.";
    if (window.confirm(`Revoke “${c.name}”? The stored value is erased. ${uses} Rotate in a new value to use the name again.`)) {
      revoke.mutate(c.name);
    }
  };

  const forbidden = list.error instanceof ApiError && list.error.status === 403;

  return (
    <FitPage
      header={
        <div className="space-y-2">
          <Breadcrumbs items={[{ label: "Settings", href: "/settings" }, { label: "Destination credentials" }]} />
          <PageHeader
            title="Destination credentials"
            description="Tokens, API keys and OAuth2 client secrets that templates use to call destinations. Values are encrypted and write-only: nobody can read them back."
            actions={
              canManage ? (
                <Button onClick={() => { setMode("add"); setSelectedName(null); }}>
                  <Plus className="h-4 w-4" aria-hidden /> Add credential
                </Button>
              ) : null
            }
          />
        </div>
      }
    >
      {forbidden ? (
        <ErrorState title="Only administrators and editors can see destination credentials" error="Ask an administrator to add or rotate a credential." />
      ) : (
        <div className="grid min-h-0 flex-1 gap-3 md:grid-cols-[minmax(0,1fr)_380px]">
          <Panel
            title="Credentials"
            actions={
              <>
                <label className="relative">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-slate-400" aria-hidden />
                  <Input
                    aria-label="Search credentials"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    placeholder="Search name or type"
                    className="min-h-8 w-56 py-1 pl-8"
                  />
                </label>
                <label className="flex items-center gap-1.5 text-[13px] text-slate-600">
                  <input type="checkbox" checked={showRevoked} onChange={(e) => setShowRevoked(e.target.checked)} />
                  Show revoked
                </label>
              </>
            }
            bodyClassName="flex flex-col"
          >
            {list.error && !forbidden ? (
              <div className="p-3"><ErrorState title="Couldn’t load credentials" error={list.error} retry={() => list.refetch()} /></div>
            ) : null}
            <div className="grid shrink-0 grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_minmax(0,1.2fr)_96px] gap-3 border-b border-slate-200 bg-slate-50 px-4 py-2 text-[12px] font-semibold uppercase tracking-wide text-slate-500">
              <span>Name · type</span>
              <span>Last rotated</span>
              <span>Used by</span>
              <span>Status</span>
            </div>
            <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
              {list.isLoading ? (
                <div className="p-4 text-sm text-slate-500">Loading…</div>
              ) : items.length === 0 ? (
                <div className="p-6 text-center text-sm text-slate-500">
                  {query ? "No credential matches this search." : "No destination credentials yet."}
                  {canManage && !query ? <div className="mt-1">Use <b>Add credential</b> to store a token for a destination.</div> : null}
                </div>
              ) : (
                <ul>
                  {items.map((c) => (
                    <li key={c.name}>
                      <button
                        type="button"
                        onClick={() => { setSelectedName(c.name); setMode("view"); }}
                        className={clsx(
                          "grid w-full grid-cols-[minmax(0,1.3fr)_minmax(0,1fr)_minmax(0,1.2fr)_96px] items-center gap-3 border-b border-slate-100 px-4 text-left text-sm hover:bg-slate-50",
                          selectedName === c.name && "bg-brand-50 hover:bg-brand-50"
                        )}
                        style={{ height: ROW_HEIGHT }}
                      >
                        <span className="min-w-0">
                          <span className="block truncate font-mono text-[13px] font-semibold text-slate-900">{c.name}</span>
                          <span className="block truncate text-[12.5px] text-slate-500">{c.label || "No type hint"}</span>
                        </span>
                        <span className="min-w-0 text-[13px] text-slate-700">
                          <span className="block truncate" title={formatDateTime(c.updated_at)}>{relativeTime(c.updated_at)}</span>
                          <span className="block truncate text-[12.5px] text-slate-500">{c.updated_by_email ?? "—"}</span>
                        </span>
                        <span className="min-w-0 truncate text-[13px] text-slate-700">
                          {c.used_by.length === 0
                            ? <span className="text-slate-400">Not used</span>
                            : `${c.used_by[0].name}${c.used_by.length > 1 ? ` +${c.used_by.length - 1} more` : ""}`}
                        </span>
                        <span>{c.revoked_at ? <Chip tone="fail">Revoked</Chip> : <Chip tone="ok">Active</Chip>}</span>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <Pager page={page} pageSize={size} total={list.data?.total ?? 0} onPage={setPage} />
          </Panel>

          <Panel
            title={mode === "add" ? "Add credential" : mode === "rotate" && selected ? `Rotate ${selected.name}` : selected ? selected.name : "Details"}
            bodyClassName="overflow-y-auto"
          >
            {mode === "add" && canManage ? (
              <CredentialForm
                onCancel={() => setMode("view")}
                onSaved={(c) => { refresh(); setSelectedName(c.name); setMode("view"); }}
              />
            ) : mode === "rotate" && selected && canManage ? (
              <CredentialForm
                existing={selected}
                onCancel={() => setMode("view")}
                onSaved={() => { refresh(); setMode("view"); }}
              />
            ) : selected ? (
              <CredentialDetails
                credential={selected}
                canManage={canManage}
                canTest={canTest}
                onRotate={() => setMode("rotate")}
                onRevoke={() => confirmRevoke(selected)}
                revoking={revoke.isPending}
              />
            ) : (
              <div className="space-y-3 p-4 text-sm text-slate-600">
                <p>Select a credential to see which templates use it, rotate it, or test a destination with it.</p>
                <p>
                  A template names a credential in its destination’s authentication: <b>Bearer token</b>, <b>Basic</b>
                  {" "}(value <code className="rounded bg-slate-100 px-1">user:password</code>), <b>API key</b> (sent in a header you name) or
                  {" "}<b>OAuth2 client credentials</b> (the value is the client secret; the platform fetches and refreshes tokens).
                </p>
                <p>Rotating applies to the next call, even in a running job. Revoking stops every call that uses it before anything is sent.</p>
              </div>
            )}
          </Panel>
        </div>
      )}
    </FitPage>
  );
}

function CredentialForm({ existing, onCancel, onSaved }: { existing?: Credential; onCancel: () => void; onSaved: (c: Credential) => void }) {
  const [name, setName] = useState(existing?.name ?? "");
  const [label, setLabel] = useState(existing?.label ?? "");
  const [value, setValue] = useState("");
  const nameError = !existing && name && !NAME_PATTERN.test(name) ? "Use letters, digits, '_', '.' or '-' (up to 128)." : undefined;

  const save = useMutation({
    mutationFn: () =>
      apiFetch<Credential>(`/secrets/${encodeURIComponent(name)}`, {
        method: "PUT",
        body: JSON.stringify({ value, label: label.trim() })
      }),
    onSuccess: (c) => {
      toast.success(existing ? `Rotated ${c.name}. The next call uses the new value.` : `Stored ${c.name}.`);
      setValue("");
      onSaved(c);
    },
    onError: (err) => toast.error(errorText(err))
  });

  return (
    <form
      className="space-y-3 p-4"
      onSubmit={(e) => {
        e.preventDefault();
        save.mutate();
      }}
    >
      {existing ? (
        <p className="text-sm text-slate-600">
          Enter the new value. It replaces the stored one for every template that uses <span className="font-mono">{existing.name}</span>
          {existing.revoked_at ? " and makes the credential active again." : "; calls already in flight finish with the old value."}
        </p>
      ) : (
        <FormField label="Name" required hint="Templates refer to this name in auth.secretRef." error={nameError}>
          <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="crm_token" autoComplete="off" />
        </FormField>
      )}
      <FormField label="Type hint" hint="Optional, e.g. “CRM bearer token” or “OHIP OAuth2 client secret”.">
        <Input value={label} onChange={(e) => setLabel(e.target.value)} maxLength={120} placeholder="What this credential is" />
      </FormField>
      <FormField
        label={existing ? "New value" : "Value"}
        required
        hint="Write-only. For Basic auth enter user:password; for OAuth2 enter the client secret."
      >
        <Input type="password" value={value} onChange={(e) => setValue(e.target.value)} autoComplete="new-password" placeholder="••••••••" />
      </FormField>
      <div className="flex gap-2">
        <Button type="submit" disabled={save.isPending || !value || !name || Boolean(nameError)}>
          {save.isPending ? "Saving…" : existing ? "Rotate" : "Save credential"}
        </Button>
        <Button type="button" variant="secondary" onClick={onCancel}>Cancel</Button>
      </div>
    </form>
  );
}

function CredentialDetails({
  credential: c,
  canManage,
  canTest,
  onRotate,
  onRevoke,
  revoking
}: {
  credential: Credential;
  canManage: boolean;
  canTest: boolean;
  onRotate: () => void;
  onRevoke: () => void;
  revoking: boolean;
}) {
  const [result, setResult] = useState<{ label: string; result: TestResult } | null>(null);
  useEffect(() => setResult(null), [c.name]);

  const test = useMutation({
    mutationFn: async ({ label, destination }: { label: string; destination: Promise<TestDestination> | TestDestination }) => ({
      label,
      result: await apiFetch<TestResult>("/destinations/test", { method: "POST", body: JSON.stringify({ destination: await destination }) })
    }),
    onSuccess: setResult,
    onError: (err) => toast.error(errorText(err))
  });

  return (
    <div className="space-y-4 p-4 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        {c.revoked_at ? <Chip tone="fail">Revoked {relativeTime(c.revoked_at)}</Chip> : <Chip tone="ok">Active</Chip>}
        {c.label ? <span className="text-slate-600">{c.label}</span> : null}
      </div>
      <dl className="grid grid-cols-[110px_minmax(0,1fr)] gap-y-1">
        <dt className="text-slate-500">Created</dt>
        <dd>{formatDateTime(c.created_at)}</dd>
        <dt className="text-slate-500">{c.revoked_at ? "Revoked" : "Last rotated"}</dt>
        <dd>{formatDateTime(c.updated_at)}{c.updated_by_email ? ` by ${c.updated_by_email}` : ""}</dd>
        <dt className="text-slate-500">Value</dt>
        <dd className="text-slate-500">Hidden (write-only)</dd>
      </dl>
      {canManage ? (
        <div className="flex gap-2">
          <Button size="sm" onClick={onRotate}>
            <RotateCw className="h-3.5 w-3.5" aria-hidden /> {c.revoked_at ? "Store a new value" : "Rotate"}
          </Button>
          {!c.revoked_at ? (
            <Button size="sm" variant="danger" onClick={onRevoke} disabled={revoking}>
              <ShieldOff className="h-3.5 w-3.5" aria-hidden /> Revoke
            </Button>
          ) : null}
        </div>
      ) : null}

      <section>
        <h3 className="mb-1.5 text-[13px] font-semibold uppercase tracking-wide text-slate-500">Used by</h3>
        {c.used_by.length === 0 ? (
          <p className="text-slate-500">No template uses this credential.</p>
        ) : (
          <ul className="divide-y divide-slate-100 rounded-md border border-slate-200">
            {c.used_by.map((t) => (
              <li key={t.template_id} className="flex items-center gap-2 px-3 py-1.5">
                <Link href={`/templates/${t.template_id}`} className="min-w-0 flex-1 truncate text-brand-700 hover:underline">
                  {t.name}
                </Link>
                <span className="text-[12.5px] text-slate-500">v{t.version}</span>
                {canTest && !c.revoked_at ? (
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={test.isPending}
                    onClick={() => test.mutate({ label: t.name, destination: destinationFromTemplate(t.template_id, c.name) })}
                  >
                    Test
                  </Button>
                ) : null}
              </li>
            ))}
          </ul>
        )}
      </section>

      {canTest && !c.revoked_at ? <ManualTest secretRef={c.name} pending={test.isPending} onTest={(d) => test.mutate({ label: d.url, destination: d })} /> : null}

      {test.isPending ? <p className="text-slate-500">Testing…</p> : null}
      {result ? (
        <div className={clsx("rounded-md border p-3", result.result.ok ? "border-emerald-200 bg-emerald-50" : "border-rose-200 bg-rose-50")} role="status">
          <div className="flex items-center gap-2">
            <Chip tone={result.result.ok ? "ok" : "fail"}>{result.result.ok ? "Passed" : "Failed"}</Chip>
            <span className="truncate text-[12.5px] text-slate-600">{result.label}</span>
          </div>
          <p className={clsx("mt-1.5", result.result.ok ? "text-emerald-800" : "text-rose-800")}>{result.result.message}</p>
          <p className="mt-1 text-[12px] text-slate-500">Nothing was created at the destination.</p>
        </div>
      ) : null}
    </div>
  );
}

/** The first destination of a template whose auth names `secretRef`. */
async function destinationFromTemplate(templateId: number, secretRef: string): Promise<TestDestination> {
  const tpl = await apiFetch<{ schema_json: { destination?: TestDestination; steps?: { destination: TestDestination }[] } }>(
    `/rule-templates/${templateId}`
  );
  const candidates = [...(tpl.schema_json.steps ?? []).map((s) => s.destination), tpl.schema_json.destination].filter(Boolean) as TestDestination[];
  const d = candidates.find((x) => x.auth?.secretRef === secretRef);
  if (!d) throw new Error("This template no longer uses the credential.");
  return { url: d.url, method: d.method, auth: d.auth, headers: d.headers };
}

function ManualTest({ secretRef, pending, onTest }: { secretRef: string; pending: boolean; onTest: (d: TestDestination) => void }) {
  const [url, setUrl] = useState("");
  const [type, setType] = useState<AuthType>("bearer");
  const [headerName, setHeaderName] = useState("X-API-Key");
  const [tokenUrl, setTokenUrl] = useState("");
  const [clientId, setClientId] = useState("");
  const [scope, setScope] = useState("");
  const oauth = type === "oauth2_client";
  const ready = oauth ? Boolean(tokenUrl && clientId) : Boolean(url);

  const submit = () => {
    const auth: DestinationAuth = { type, secretRef };
    if (type === "api_key") auth.headerName = headerName || undefined;
    if (oauth) Object.assign(auth, { tokenUrl, clientId, scope: scope || undefined });
    onTest({ url: url || tokenUrl, auth });
  };

  return (
    <details className="rounded-md border border-slate-200">
      <summary className="cursor-pointer px-3 py-2 font-medium text-slate-700">
        <KeyRound className="mr-1.5 inline h-3.5 w-3.5 align-[-2px]" aria-hidden />Test with a destination
      </summary>
      <div className="space-y-2.5 border-t border-slate-200 p-3">
        <FormField label="Authentication">
          <Select value={type} onChange={(e) => setType(e.target.value as AuthType)}>
            {(Object.keys(AUTH_LABEL) as AuthType[]).map((t) => (
              <option key={t} value={t}>{AUTH_LABEL[t]}</option>
            ))}
          </Select>
        </FormField>
        {oauth ? (
          <>
            <FormField label="Token URL" required>
              <Input value={tokenUrl} onChange={(e) => setTokenUrl(e.target.value)} placeholder="https://login.example.com/oauth/token" />
            </FormField>
            <FormField label="Client ID" required>
              <Input value={clientId} onChange={(e) => setClientId(e.target.value)} />
            </FormField>
            <FormField label="Scope">
              <Input value={scope} onChange={(e) => setScope(e.target.value)} placeholder="optional" />
            </FormField>
          </>
        ) : (
          <>
            <FormField label="Destination URL" required hint="Sent as HEAD (or GET); nothing is created.">
              <Input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://api.example.com/v1/contacts" />
            </FormField>
            {type === "api_key" ? (
              <FormField label="Header name">
                <Input value={headerName} onChange={(e) => setHeaderName(e.target.value)} />
              </FormField>
            ) : null}
          </>
        )}
        <Button size="sm" variant="secondary" disabled={!ready || pending} onClick={submit}>
          Test connection
        </Button>
      </div>
    </details>
  );
}
