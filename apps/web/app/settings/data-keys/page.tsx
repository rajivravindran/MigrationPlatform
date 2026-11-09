"use client";

import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { clsx } from "clsx";
import { KeyRound, Plus, RotateCw, Search, ShieldOff } from "lucide-react";
import Link from "next/link";
import { useDeferredValue, useEffect, useState } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel, usePageSize } from "@/components/layout";
import { Chip, relativeTime } from "@/components/ops";
import { Breadcrumbs, Button, ErrorState, FormField, Input, PageHeader, formatDateTime } from "@/components/ui";
import { ApiError, apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

/** One data key as `GET /crypto-keys` lists it (BL-005). Key material is never returned. */
type UsedBy = { template_id: number; name: string; version: number };
type KeyVersion = { version: number; created_at: string; created_by_email?: string | null };
type DataKey = {
  name: string;
  label?: string;
  current_version: number;
  versions: KeyVersion[];
  token_count: number;
  created_at: string;
  updated_at: string;
  updated_by_email?: string;
  revoked_at?: string | null;
  used_by: UsedBy[];
};
type KeyList = { items: DataKey[]; total: number };

const ROW_HEIGHT = 56;
const NAME_PATTERN = /^[A-Za-z0-9_.-]{1,128}$/;

function errorText(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

export default function DataKeysPage() {
  // Same rule as destination credentials: admins change, editors read.
  const canManage = useCan("manage_credentials");
  const client = useQueryClient();
  const [search, setSearch] = useState("");
  const query = useDeferredValue(search.trim());
  const [showRevoked, setShowRevoked] = useState(true);
  const [page, setPage] = useState(1);
  const { ref, size } = usePageSize(ROW_HEIGHT, 8);
  const [selectedName, setSelectedName] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);

  useEffect(() => setPage(1), [query, showRevoked, size]);

  const params = new URLSearchParams({ limit: String(size), offset: String((page - 1) * size), include_revoked: String(showRevoked) });
  if (query) params.set("q", query);
  const list = useQuery({
    queryKey: ["crypto-keys", "page", params.toString()],
    queryFn: () => apiFetch<KeyList>(`/crypto-keys?${params}`),
    placeholderData: keepPreviousData
  });
  const items = list.data?.items ?? [];
  const selected = items.find((k) => k.name === selectedName) ?? null;
  const refresh = () => client.invalidateQueries({ queryKey: ["crypto-keys"] });

  const rotate = useMutation({
    mutationFn: (name: string) => apiFetch<DataKey>(`/crypto-keys/${encodeURIComponent(name)}/rotate`, { method: "POST" }),
    onSuccess: (k) => {
      toast.success(`Rotated ${k.name} to version ${k.current_version}. Earlier versions still decrypt.`);
      refresh();
    },
    onError: (err) => toast.error(errorText(err))
  });
  const revoke = useMutation({
    mutationFn: (name: string) => apiFetch<DataKey>(`/crypto-keys/${encodeURIComponent(name)}`, { method: "DELETE" }),
    onSuccess: (k) => {
      toast.success(`Revoked ${k.name}. Calls that use it now fail before sending.`);
      refresh();
    },
    onError: (err) => toast.error(errorText(err))
  });

  const confirmRotate = (k: DataKey) => {
    if (window.confirm(`Rotate “${k.name}”? New values use version ${k.current_version + 1}; values protected with earlier versions still decrypt.`)) {
      rotate.mutate(k.name);
    }
  };
  const confirmRevoke = (k: DataKey) => {
    const uses = k.used_by.length
      ? `${k.used_by.length} template${k.used_by.length === 1 ? "" : "s"} use it; their calls will fail before sending.`
      : "No template uses it.";
    if (window.confirm(`Revoke “${k.name}”? Nothing protected with it can be decrypted or detokenized by a job any more. ${uses} This cannot be undone here.`)) {
      revoke.mutate(k.name);
    }
  };

  const forbidden = list.error instanceof ApiError && list.error.status === 403;

  return (
    <FitPage
      header={
        <div className="space-y-2">
          <Breadcrumbs items={[{ label: "Settings", href: "/settings" }, { label: "Data keys" }]} />
          <PageHeader
            title="Data keys"
            description="Keys that encrypt, decrypt and tokenize field values in your data. They are generated and stored encrypted by the platform and only used inside the orchestrator when a call is sent: nobody can read them."
            actions={
              canManage ? (
                <Button onClick={() => { setAdding(true); setSelectedName(null); }}>
                  <Plus className="h-4 w-4" aria-hidden /> Create key
                </Button>
              ) : null
            }
          />
        </div>
      }
    >
      {forbidden ? (
        <ErrorState title="Only administrators and editors can see data keys" error="Ask an administrator to create or rotate a key." />
      ) : (
        <div className="grid min-h-0 flex-1 gap-3 md:grid-cols-[minmax(0,1fr)_400px]">
          <Panel
            title="Keys"
            actions={
              <>
                <label className="relative">
                  <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-slate-400" aria-hidden />
                  <Input
                    aria-label="Search data keys"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                    placeholder="Search name or label"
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
              <div className="p-3"><ErrorState title="Couldn’t load data keys" error={list.error} retry={() => list.refetch()} /></div>
            ) : null}
            <div className="grid shrink-0 grid-cols-[minmax(0,1.3fr)_88px_minmax(0,1fr)_minmax(0,1.1fr)_96px] gap-3 border-b border-slate-200 bg-slate-50 px-4 py-2 text-[12px] font-semibold uppercase tracking-wide text-slate-500">
              <span>Name · label</span>
              <span>Version</span>
              <span>Last change</span>
              <span>Used by</span>
              <span>Status</span>
            </div>
            <div ref={ref} className="min-h-0 flex-1 overflow-hidden">
              {list.isLoading ? (
                <div className="p-4 text-sm text-slate-500">Loading…</div>
              ) : items.length === 0 ? (
                <div className="p-6 text-center text-sm text-slate-500">
                  {query ? "No key matches this search." : "No data keys yet."}
                  {canManage && !query ? <div className="mt-1">Use <b>Create key</b>, then pick it in a field’s <b>Protect</b> step.</div> : null}
                </div>
              ) : (
                <ul>
                  {items.map((k) => (
                    <li key={k.name}>
                      <button
                        type="button"
                        onClick={() => { setSelectedName(k.name); setAdding(false); }}
                        className={clsx(
                          "grid w-full grid-cols-[minmax(0,1.3fr)_88px_minmax(0,1fr)_minmax(0,1.1fr)_96px] items-center gap-3 border-b border-slate-100 px-4 text-left text-sm hover:bg-slate-50",
                          selectedName === k.name && "bg-brand-50 hover:bg-brand-50"
                        )}
                        style={{ height: ROW_HEIGHT }}
                      >
                        <span className="min-w-0">
                          <span className="block truncate font-mono text-[13px] font-semibold text-slate-900">{k.name}</span>
                          <span className="block truncate text-[12.5px] text-slate-500">{k.label || "No label"}</span>
                        </span>
                        <span className="font-mono text-[13px] text-slate-700">v{k.current_version}</span>
                        <span className="min-w-0 text-[13px] text-slate-700">
                          <span className="block truncate" title={formatDateTime(k.updated_at)}>{relativeTime(k.updated_at)}</span>
                          <span className="block truncate text-[12.5px] text-slate-500">{k.updated_by_email ?? "—"}</span>
                        </span>
                        <span className="min-w-0 truncate text-[13px] text-slate-700">
                          {k.used_by.length === 0
                            ? <span className="text-slate-400">Not used</span>
                            : `${k.used_by[0].name}${k.used_by.length > 1 ? ` +${k.used_by.length - 1} more` : ""}`}
                        </span>
                        <span>{k.revoked_at ? <Chip tone="fail">Revoked</Chip> : <Chip tone="ok">Active</Chip>}</span>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </div>
            <Pager page={page} pageSize={size} total={list.data?.total ?? 0} onPage={setPage} />
          </Panel>

          <Panel title={adding ? "Create key" : selected ? selected.name : "Details"} bodyClassName="overflow-y-auto">
            {adding && canManage ? (
              <CreateKeyForm
                onCancel={() => setAdding(false)}
                onSaved={(k) => { refresh(); setSelectedName(k.name); setAdding(false); }}
              />
            ) : selected ? (
              <KeyDetails
                dataKey={selected}
                canManage={canManage}
                onRotate={() => confirmRotate(selected)}
                onRevoke={() => confirmRevoke(selected)}
                busy={rotate.isPending || revoke.isPending}
              />
            ) : (
              <div className="space-y-3 p-4 text-sm text-slate-600">
                <p>Select a key to see its versions and which templates use it, or to rotate or revoke it.</p>
                <p>
                  In the designer, add a <b>Protect</b> step to a field: <b>Encrypt</b> or <b>Tokenize</b> a source value before it is sent,
                  or <b>Decrypt</b> / <b>Detokenize</b> a value from an earlier call’s response before it is used.
                </p>
                <p>
                  Job records and previews show <code className="rounded bg-slate-100 px-1">&lt;encrypted with key&gt;</code> instead of protected values,
                  and decrypted values are not kept unless a step asks for it.
                </p>
              </div>
            )}
          </Panel>
        </div>
      )}
    </FitPage>
  );
}

function CreateKeyForm({ onCancel, onSaved }: { onCancel: () => void; onSaved: (k: DataKey) => void }) {
  const [name, setName] = useState("");
  const [label, setLabel] = useState("");
  const nameError = name && !NAME_PATTERN.test(name) ? "Use letters, digits, '_', '.' or '-' (up to 128)." : undefined;
  const save = useMutation({
    mutationFn: () => apiFetch<DataKey>("/crypto-keys", { method: "POST", body: JSON.stringify({ name, label: label.trim() }) }),
    onSuccess: (k) => {
      toast.success(`Created ${k.name} (version 1).`);
      onSaved(k);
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
      <p className="text-sm text-slate-600">The platform generates the key. You never see or enter key material.</p>
      <FormField label="Name" required hint="Templates refer to this name in keyRef. A name cannot be reused, even after revoking." error={nameError}>
        <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="pii-field-key" autoComplete="off" />
      </FormField>
      <FormField label="Label" hint="Optional, e.g. “Aadhaar numbers” or “MRN vault”.">
        <Input value={label} onChange={(e) => setLabel(e.target.value)} maxLength={120} placeholder="What this key protects" />
      </FormField>
      <div className="flex gap-2">
        <Button type="submit" disabled={save.isPending || !name || Boolean(nameError)}>{save.isPending ? "Creating…" : "Create key"}</Button>
        <Button type="button" variant="secondary" onClick={onCancel}>Cancel</Button>
      </div>
    </form>
  );
}

function KeyDetails({ dataKey: k, canManage, onRotate, onRevoke, busy }: { dataKey: DataKey; canManage: boolean; onRotate: () => void; onRevoke: () => void; busy: boolean }) {
  return (
    <div className="space-y-4 p-4 text-sm">
      <div className="flex flex-wrap items-center gap-2">
        {k.revoked_at ? <Chip tone="fail">Revoked {relativeTime(k.revoked_at)}</Chip> : <Chip tone="ok">Active</Chip>}
        {k.label ? <span className="text-slate-600">{k.label}</span> : null}
      </div>
      <dl className="grid grid-cols-[120px_minmax(0,1fr)] gap-y-1">
        <dt className="text-slate-500">Current version</dt>
        <dd className="font-mono">v{k.current_version}</dd>
        <dt className="text-slate-500">Created</dt>
        <dd>{formatDateTime(k.created_at)}</dd>
        <dt className="text-slate-500">{k.revoked_at ? "Revoked" : "Last change"}</dt>
        <dd>{formatDateTime(k.updated_at)}{k.updated_by_email ? ` by ${k.updated_by_email}` : ""}</dd>
        <dt className="text-slate-500">Tokens in vault</dt>
        <dd>{k.token_count.toLocaleString()}</dd>
        <dt className="text-slate-500">Key material</dt>
        <dd className="text-slate-500">Hidden (never leaves the platform)</dd>
      </dl>
      {canManage && !k.revoked_at ? (
        <div className="flex gap-2">
          <Button size="sm" onClick={onRotate} disabled={busy}>
            <RotateCw className="h-3.5 w-3.5" aria-hidden /> Rotate
          </Button>
          <Button size="sm" variant="danger" onClick={onRevoke} disabled={busy}>
            <ShieldOff className="h-3.5 w-3.5" aria-hidden /> Revoke
          </Button>
        </div>
      ) : null}

      <section>
        <h3 className="mb-1.5 text-[13px] font-semibold uppercase tracking-wide text-slate-500">Versions</h3>
        <ul className="divide-y divide-slate-100 rounded-md border border-slate-200">
          {k.versions.map((v) => (
            <li key={v.version} className="flex items-center gap-2 px-3 py-1.5">
              <KeyRound className="h-3.5 w-3.5 text-amber-600" aria-hidden />
              <span className="font-mono">v{v.version}</span>
              {v.version === k.current_version ? <Chip tone="ok">current</Chip> : <span className="text-[12px] text-slate-500">decrypt only</span>}
              <span className="ml-auto truncate text-[12.5px] text-slate-500" title={formatDateTime(v.created_at)}>
                {relativeTime(v.created_at)}{v.created_by_email ? ` · ${v.created_by_email}` : ""}
              </span>
            </li>
          ))}
        </ul>
      </section>

      <section>
        <h3 className="mb-1.5 text-[13px] font-semibold uppercase tracking-wide text-slate-500">Used by</h3>
        {k.used_by.length === 0 ? (
          <p className="text-slate-500">No template uses this key.</p>
        ) : (
          <ul className="divide-y divide-slate-100 rounded-md border border-slate-200">
            {k.used_by.map((t) => (
              <li key={t.template_id} className="flex items-center gap-2 px-3 py-1.5">
                <Link href={`/templates/${t.template_id}`} className="min-w-0 flex-1 truncate text-brand-700 hover:underline">{t.name}</Link>
                <span className="text-[12.5px] text-slate-500">v{t.version}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
