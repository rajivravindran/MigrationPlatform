"use client";

import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { Bot, Copy, KeyRound, Plus, Search, ShieldOff } from "lucide-react";
import { useDeferredValue, useEffect, useState } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip, relativeTime } from "@/components/ops";
import { Breadcrumbs, Button, ErrorState, FormField, Input, PageHeader, Select, Textarea, formatDateTime } from "@/components/ui";
import { ApiError, apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

/** One service account as `GET /service-accounts` lists it. */
type Account = {
  id: number;
  name: string;
  description?: string | null;
  role: "admin" | "editor" | "operator" | "viewer";
  disabled: boolean;
  created_at: string;
  updated_at: string;
  key_count: number;
  active_key_count: number;
  last_used_at?: string | null;
};
type AccountList = { items: Account[]; total: number };

/** A key as listed: prefix and metadata only; the key itself is shown once at creation. */
type ApiKey = {
  id: number;
  name: string;
  key_prefix: string;
  scopes: string[];
  expires_at?: string | null;
  last_used_at?: string | null;
  revoked_at?: string | null;
  created_at: string;
};
type AccountDetail = Account & { keys: ApiKey[] };
type IssuedKey = ApiKey & { key: string };
type Scope = { scope: string; description: string };

const ROW_HEIGHT = 56;
const ROLES: Account["role"][] = ["viewer", "operator", "editor", "admin"];
const NAME_PATTERN = /^[A-Za-z0-9 _.-]{1,64}$/;

function errorText(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

function keyState(k: ApiKey): { tone: "ok" | "fail" | "warn"; label: string } {
  if (k.revoked_at) return { tone: "fail", label: "Revoked" };
  if (k.expires_at && new Date(k.expires_at).getTime() <= Date.now()) return { tone: "fail", label: "Expired" };
  if (k.expires_at && new Date(k.expires_at).getTime() - Date.now() < 7 * 86_400_000) return { tone: "warn", label: "Expires soon" };
  return { tone: "ok", label: "Active" };
}

export default function ServiceAccountsPage() {
  const canManage = useCan("manage_service_accounts");
  const client = useQueryClient();
  const [search, setSearch] = useState("");
  const query = useDeferredValue(search.trim());
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(ROW_HEIGHT, 8);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [mode, setMode] = useState<"view" | "add" | "key">("view");
  const [issued, setIssued] = useState<IssuedKey | null>(null);

  useEffect(() => setPage(1), [query, size]);

  const params = new URLSearchParams({ limit: String(size), offset: String((page - 1) * size) });
  if (query) params.set("q", query);
  const list = useQuery({
    queryKey: ["service-accounts", "page", params.toString()],
    queryFn: () => apiFetch<AccountList>(`/service-accounts?${params}`),
    placeholderData: keepPreviousData,
    enabled: canManage
  });
  const items = list.data?.items ?? [];
  const detail = useQuery({
    queryKey: ["service-accounts", selectedId],
    queryFn: () => apiFetch<AccountDetail>(`/service-accounts/${selectedId}`),
    enabled: canManage && selectedId !== null
  });

  const refresh = () => client.invalidateQueries({ queryKey: ["service-accounts"] });
  const forbidden = list.error instanceof ApiError && list.error.status === 403;

  const select = (id: number | null) => {
    setSelectedId(id);
    setMode("view");
    setIssued(null);
  };

  return (
    <FitPage
      header={
        <div className="space-y-2">
          <Breadcrumbs items={[{ label: "Settings", href: "/settings" }, { label: "Service accounts" }]} />
          <PageHeader
            title="Service accounts"
            description="Machine identities for agents, the MCP server and CI. Each has a role like a person and long-lived API keys with scopes. Keys are hashed; the full key is shown once."
            actions={
              canManage ? (
                <Button onClick={() => { setMode("add"); setSelectedId(null); setIssued(null); }}>
                  <Plus className="h-4 w-4" aria-hidden /> New service account
                </Button>
              ) : null
            }
          />
        </div>
      }
    >
      {!canManage || forbidden ? (
        <ErrorState title="Only administrators manage service accounts" error="Ask an administrator to create a service account or issue a key." />
      ) : (
        <div className="grid min-h-0 flex-1 gap-3 md:grid-cols-[minmax(0,1fr)_420px]">
          <Panel
            title="Accounts"
            actions={
              <label className="relative">
                <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-slate-400" aria-hidden />
                <Input
                  aria-label="Search service accounts"
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  placeholder="Search name or description"
                  className="min-h-8 w-56 py-1 pl-8"
                />
              </label>
            }
            bodyClassName="flex flex-col"
          >
            {list.error && !forbidden ? (
              <div className="p-3"><ErrorState title="Couldn’t load service accounts" error={list.error} retry={() => list.refetch()} /></div>
            ) : null}
            <div className="grid shrink-0 grid-cols-[minmax(0,1.4fr)_90px_minmax(0,1fr)_110px] gap-3 border-b border-slate-200 bg-slate-50 px-4 py-2 text-[12px] font-semibold uppercase tracking-wide text-slate-500">
              <span>Name</span>
              <span>Role</span>
              <span>Keys · last used</span>
              <span>Status</span>
            </div>
            <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
              {list.isLoading ? (
                <div className="p-4 text-sm text-slate-500">Loading…</div>
              ) : items.length === 0 ? (
                <div className="p-6 text-center text-sm text-slate-500">
                  {query ? "No service account matches this search." : "No service accounts yet."}
                  {!query ? <div className="mt-1">Use <b>New service account</b> to create one for an agent or the MCP server.</div> : null}
                </div>
              ) : (
                <ul>
                  {items.map((a) => (
                    <li key={a.id}>
                      <button
                        type="button"
                        onClick={() => select(a.id)}
                        className={clsx(
                          "grid w-full grid-cols-[minmax(0,1.4fr)_90px_minmax(0,1fr)_110px] items-center gap-3 border-b border-slate-100 px-4 text-left text-sm hover:bg-slate-50",
                          selectedId === a.id && "bg-brand-50 hover:bg-brand-50"
                        )}
                        style={{ height: ROW_HEIGHT }}
                      >
                        <span className="flex min-w-0 items-center gap-2">
                          <Bot className="h-4 w-4 shrink-0 text-slate-400" aria-hidden />
                          <span className="min-w-0">
                            <span className="block truncate font-semibold text-slate-900">{a.name}</span>
                            <span className="block truncate text-[12.5px] text-slate-500">{a.description || "No description"}</span>
                          </span>
                        </span>
                        <span className="capitalize text-slate-700">{a.role}</span>
                        <span className="min-w-0 text-[13px] text-slate-700">
                          <span className="block truncate">{a.active_key_count} active of {a.key_count}</span>
                          <span className="block truncate text-[12.5px] text-slate-500" title={a.last_used_at ? formatDateTime(a.last_used_at) : undefined}>
                            {a.last_used_at ? relativeTime(a.last_used_at) : "Never used"}
                          </span>
                        </span>
                        <span>{a.disabled ? <Chip tone="fail">Disabled</Chip> : <Chip tone="ok">Enabled</Chip>}</span>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <Pager page={page} pageSize={size} total={list.data?.total ?? 0} onPage={setPage} />
          </Panel>

          <Panel
            title={mode === "add" ? "New service account" : mode === "key" && detail.data ? `New key for ${detail.data.name}` : detail.data ? detail.data.name : "Details"}
            bodyClassName="overflow-y-auto"
          >
            {mode === "add" ? (
              <AccountForm onCancel={() => setMode("view")} onSaved={(a) => { refresh(); select(a.id); }} />
            ) : mode === "key" && detail.data ? (
              <KeyForm
                account={detail.data}
                onCancel={() => setMode("view")}
                onIssued={(k) => { refresh(); detail.refetch(); setIssued(k); setMode("view"); }}
              />
            ) : selectedId !== null ? (
              detail.error ? (
                <div className="p-3"><ErrorState title="Couldn’t load the account" error={detail.error} retry={() => detail.refetch()} /></div>
              ) : detail.data ? (
                <AccountDetails
                  account={detail.data}
                  issued={issued}
                  onDismissIssued={() => setIssued(null)}
                  onNewKey={() => { setIssued(null); setMode("key"); }}
                  onChanged={() => { refresh(); detail.refetch(); }}
                />
              ) : (
                <div className="p-4 text-sm text-slate-500">Loading…</div>
              )
            ) : (
              <div className="space-y-3 p-4 text-sm text-slate-600">
                <p>Select a service account to see its keys, issue a new key, change its role or disable it.</p>
                <p>
                  A key is sent as <code className="rounded bg-slate-100 px-1">Authorization: Bearer mpk_…</code> on the same REST API people use. It acts
                  with the account’s role and only within its scopes. Revoking a key, or disabling the account, stops it on the next request.
                </p>
                <p>Everything here is recorded in Activity: who created or revoked which key, by prefix. The key itself is never stored or logged.</p>
                <p>
                  From a trusted shell: <code className="rounded bg-slate-100 px-1">migration-admin create-service-account --org 1 --name agent --role editor</code>.
                </p>
              </div>
            )}
          </Panel>
        </div>
      )}
    </FitPage>
  );
}

function AccountForm({ onCancel, onSaved }: { onCancel: () => void; onSaved: (a: Account) => void }) {
  const [name, setName] = useState("");
  const [role, setRole] = useState<Account["role"]>("editor");
  const [description, setDescription] = useState("");
  const nameError = name && !NAME_PATTERN.test(name) ? "Use letters, digits, spaces, '_', '.' or '-' (up to 64)." : undefined;

  const save = useMutation({
    mutationFn: () =>
      apiFetch<Account>("/service-accounts", {
        method: "POST",
        body: JSON.stringify({ name: name.trim(), role, description: description.trim() || null })
      }),
    onSuccess: (a) => {
      toast.success(`Created ${a.name}. Now issue a key for it.`);
      onSaved(a);
    },
    onError: (err) => toast.error(errorText(err))
  });

  return (
    <form className="space-y-3 p-4" onSubmit={(e) => { e.preventDefault(); save.mutate(); }}>
      <FormField label="Name" required hint="Shown in Activity as the actor of everything the account does." error={nameError}>
        <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="mcp-agent" autoComplete="off" />
      </FormField>
      <FormField label="Role" required hint="Same roles as people. Editor can design and publish templates; operator runs jobs; viewer reads.">
        <Select value={role} onChange={(e) => setRole(e.target.value as Account["role"])}>
          {ROLES.map((r) => <option key={r} value={r}>{r}</option>)}
        </Select>
      </FormField>
      <FormField label="Description" hint="Optional: what uses this account and who owns it.">
        <Textarea value={description} onChange={(e) => setDescription(e.target.value)} rows={2} maxLength={500} placeholder="Claude agent via the MCP server, owned by the data team" />
      </FormField>
      <div className="flex gap-2">
        <Button type="submit" disabled={save.isPending || !name.trim() || Boolean(nameError)}>
          {save.isPending ? "Creating…" : "Create account"}
        </Button>
        <Button type="button" variant="secondary" onClick={onCancel}>Cancel</Button>
      </div>
    </form>
  );
}

function KeyForm({ account, onCancel, onIssued }: { account: AccountDetail; onCancel: () => void; onIssued: (k: IssuedKey) => void }) {
  const scopesQ = useQuery({ queryKey: ["service-accounts", "scopes"], queryFn: () => apiFetch<{ items: Scope[] }>("/service-accounts/scopes"), staleTime: 600_000 });
  const [name, setName] = useState("default");
  const [scopes, setScopes] = useState<string[]>(["*"]);
  const [expires, setExpires] = useState<string>("365");
  const all = scopes.includes("*");
  const nameError = name && !NAME_PATTERN.test(name) ? "Use letters, digits, spaces, '_', '.' or '-' (up to 64)." : undefined;

  const toggle = (scope: string) => {
    if (scope === "*") {
      setScopes(all ? [] : ["*"]);
      return;
    }
    setScopes((prev) => (prev.includes(scope) ? prev.filter((s) => s !== scope) : [...prev.filter((s) => s !== "*"), scope]));
  };

  const issue = useMutation({
    mutationFn: () =>
      apiFetch<IssuedKey>(`/service-accounts/${account.id}/keys`, {
        method: "POST",
        body: JSON.stringify({ name: name.trim(), scopes, expires_in_days: expires === "never" ? null : Number(expires) })
      }),
    onSuccess: (k) => {
      toast.success(`Issued ${k.key_prefix}. Copy the key now; it will not be shown again.`);
      onIssued(k);
    },
    onError: (err) => toast.error(errorText(err))
  });

  return (
    <form className="space-y-3 p-4" onSubmit={(e) => { e.preventDefault(); issue.mutate(); }}>
      <FormField label="Key name" required hint="Where the key lives, e.g. “mcp server on ops-1”." error={nameError}>
        <Input value={name} onChange={(e) => setName(e.target.value)} autoComplete="off" />
      </FormField>
      <FormField label="Expires" hint="Keys should expire; rotate before the date. Activity records every issue and revoke.">
        <Select value={expires} onChange={(e) => setExpires(e.target.value)}>
          <option value="30">in 30 days</option>
          <option value="90">in 90 days</option>
          <option value="365">in 1 year</option>
          <option value="never">never</option>
        </Select>
      </FormField>
      <fieldset>
        <legend className="text-sm font-medium text-slate-700">Scopes <span className="text-rose-600">*</span></legend>
        <p className="mt-1 text-xs text-slate-500">What the key may call, on top of the account’s role. A write scope includes its read scope. Anything not covered is refused.</p>
        {scopesQ.isLoading ? <p className="mt-2 text-sm text-slate-500">Loading scopes…</p> : null}
        <ul className="mt-2 max-h-56 space-y-1 overflow-y-auto rounded-md border border-slate-200 p-2">
          {(scopesQ.data?.items ?? []).map((s) => (
            <li key={s.scope}>
              <label className={clsx("flex cursor-pointer items-start gap-2 rounded px-1 py-0.5 text-sm hover:bg-slate-50", all && s.scope !== "*" && "opacity-50")}>
                <input
                  type="checkbox"
                  className="mt-1"
                  checked={s.scope === "*" ? all : scopes.includes(s.scope)}
                  disabled={all && s.scope !== "*"}
                  onChange={() => toggle(s.scope)}
                />
                <span className="min-w-0">
                  <span className="block font-mono text-[13px] text-slate-900">{s.scope}</span>
                  <span className="block text-[12px] text-slate-500">{s.description}</span>
                </span>
              </label>
            </li>
          ))}
        </ul>
      </fieldset>
      <div className="flex gap-2">
        <Button type="submit" disabled={issue.isPending || scopes.length === 0 || !name.trim() || Boolean(nameError)}>
          <KeyRound className="h-4 w-4" aria-hidden /> {issue.isPending ? "Issuing…" : "Issue key"}
        </Button>
        <Button type="button" variant="secondary" onClick={onCancel}>Cancel</Button>
      </div>
    </form>
  );
}

function AccountDetails({ account: a, issued, onDismissIssued, onNewKey, onChanged }: {
  account: AccountDetail;
  issued: IssuedKey | null;
  onDismissIssued: () => void;
  onNewKey: () => void;
  onChanged: () => void;
}) {
  const [role, setRole] = useState<Account["role"]>(a.role);
  useEffect(() => setRole(a.role), [a.id, a.role]);

  const patch = useMutation({
    mutationFn: (body: Record<string, unknown>) => apiFetch<Account>(`/service-accounts/${a.id}`, { method: "PATCH", body: JSON.stringify(body) }),
    onSuccess: (updated) => {
      toast.success(updated.disabled === a.disabled ? `Updated ${updated.name}` : updated.disabled ? `Disabled ${updated.name}; its keys stop now.` : `Enabled ${updated.name}`);
      onChanged();
    },
    onError: (err) => toast.error(errorText(err))
  });
  const revoke = useMutation({
    mutationFn: (k: ApiKey) => apiFetch<ApiKey>(`/service-accounts/${a.id}/keys/${k.id}`, { method: "DELETE" }),
    onSuccess: (k) => { toast.success(`Revoked ${k.key_prefix}. It fails on its next request.`); onChanged(); },
    onError: (err) => toast.error(errorText(err))
  });

  const copy = (text: string) =>
    navigator.clipboard.writeText(text).then(() => toast.success("Key copied")).catch(() => toast.error("Clipboard unavailable"));

  return (
    <div className="space-y-4 p-4 text-sm">
      {issued ? (
        <div className="rounded-md border border-emerald-200 bg-emerald-50 p-3" role="status">
          <div className="flex items-center gap-2">
            <Chip tone="ok">New key</Chip>
            <span className="text-[12.5px] text-slate-600">{issued.name} · {issued.key_prefix}</span>
          </div>
          <p className="mt-1.5 text-emerald-900">Copy it now. Only its hash is stored; it cannot be shown again.</p>
          <div className="mt-2 flex items-center gap-2">
            <code className="min-w-0 flex-1 break-all rounded bg-white px-2 py-1 font-mono text-[12.5px] text-slate-900">{issued.key}</code>
            <Button size="sm" variant="secondary" onClick={() => copy(issued.key)}><Copy className="h-3.5 w-3.5" aria-hidden /> Copy</Button>
          </div>
          <Button size="sm" variant="ghost" className="mt-2" onClick={onDismissIssued}>I have stored it</Button>
        </div>
      ) : null}

      <div className="flex flex-wrap items-center gap-2">
        {a.disabled ? <Chip tone="fail">Disabled</Chip> : <Chip tone="ok">Enabled</Chip>}
        {a.description ? <span className="text-slate-600">{a.description}</span> : null}
      </div>
      <dl className="grid grid-cols-[110px_minmax(0,1fr)] gap-y-1">
        <dt className="text-slate-500">Created</dt>
        <dd>{formatDateTime(a.created_at)}</dd>
        <dt className="text-slate-500">Last used</dt>
        <dd>{a.last_used_at ? formatDateTime(a.last_used_at) : "Never"}</dd>
        <dt className="text-slate-500">Role</dt>
        <dd className="flex items-center gap-2">
          <Select value={role} onChange={(e) => setRole(e.target.value as Account["role"])} className="!min-h-8 w-36 py-1">
            {ROLES.map((r) => <option key={r} value={r}>{r}</option>)}
          </Select>
          {role !== a.role ? (
            <Button size="sm" onClick={() => patch.mutate({ role })} disabled={patch.isPending}>Apply</Button>
          ) : null}
        </dd>
      </dl>
      <div className="flex flex-wrap gap-2">
        {!a.disabled ? (
          <Button size="sm" onClick={onNewKey}><KeyRound className="h-3.5 w-3.5" aria-hidden /> Issue key</Button>
        ) : null}
        <Button
          size="sm"
          variant={a.disabled ? "secondary" : "danger"}
          disabled={patch.isPending}
          onClick={() => {
            if (a.disabled || window.confirm(`Disable “${a.name}”? Every key of the account stops on its next request. You can enable it again later.`)) {
              patch.mutate({ disabled: !a.disabled });
            }
          }}
        >
          <ShieldOff className="h-3.5 w-3.5" aria-hidden /> {a.disabled ? "Enable" : "Disable"}
        </Button>
      </div>

      <section>
        <h3 className="mb-1.5 text-[13px] font-semibold uppercase tracking-wide text-slate-500">Keys</h3>
        {a.keys.length === 0 ? (
          <p className="text-slate-500">No keys yet. Issue one to let this account call the API.</p>
        ) : (
          <ul className="divide-y divide-slate-100 rounded-md border border-slate-200">
            {a.keys.map((k) => {
              const st = keyState(k);
              return (
                <li key={k.id} className="flex items-start gap-2 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-[13px] text-slate-900">{k.key_prefix}…</span>
                      <span className="text-slate-600">{k.name}</span>
                      <Chip tone={st.tone}>{st.label}</Chip>
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[12px] text-slate-500" title={k.scopes.join(", ")}>{k.scopes.join(" · ")}</div>
                    <div className="mt-0.5 text-[12px] text-slate-500">
                      Created {relativeTime(k.created_at)} · {k.expires_at ? `expires ${formatDateTime(k.expires_at)}` : "never expires"} · {k.last_used_at ? `used ${relativeTime(k.last_used_at)}` : "never used"}
                      {k.revoked_at ? ` · revoked ${relativeTime(k.revoked_at)}` : ""}
                    </div>
                  </div>
                  {!k.revoked_at ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={revoke.isPending}
                      onClick={() => { if (window.confirm(`Revoke ${k.key_prefix}… (${k.name})? Anything using it fails on its next request.`)) revoke.mutate(k); }}
                    >
                      Revoke
                    </Button>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
