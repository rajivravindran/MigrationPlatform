"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronLeft } from "lucide-react";
import Link from "next/link";
import { useState } from "react";
import { toast } from "sonner";

import { FitPage, Pager, Panel } from "@/components/layout";
import { Chip, Tabs } from "@/components/ops";
import { Badge, Button, Card, ErrorState, FormField, Input, LoadingState, PageHeader, Select, formatDateTime, pageOf, useFitRows } from "@/components/ui";
import { apiFetch } from "@/lib/api";
import { useCan } from "@/lib/can";

type Capabilities = {
  event_types: { type: string; description: string }[];
  channel_kinds: ("webhook" | "slack" | "email")[];
  email_available: boolean;
  app_base_url: string;
  private_targets_allowed: boolean;
  max_attempts: number;
};

type Channel = {
  id: number;
  name: string;
  kind: "webhook" | "slack" | "email";
  enabled: boolean;
  events: string[];
  has_secret: boolean;
  url?: string;
  recipients?: string[];
  health: { delivered_7d: number; failed_7d: number; pending: number; last_failure_at?: string | null; last_failure_error?: string | null };
};

type Delivery = {
  id: number;
  status: "pending" | "sending" | "delivered" | "failed";
  attempts: number;
  next_attempt_at?: string | null;
  last_error?: string | null;
  last_http_status?: number | null;
  updated_at: string;
  channel: { id: number; name: string; kind: string };
  event: { event_id: string; event_type: string; subject: { kind: string; id: number }; occurred_at: string };
};

type SlaTarget = { template_key: string; template_name?: string | null; target_minutes: number };
type Template = { id: number; name: string; template_key?: string };

const KIND_LABEL = { webhook: "Webhook (signed JSON)", slack: "Slack-compatible incoming webhook", email: "Email (SMTP)" } as const;

function errorMessage(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

function subjectHref(d: Delivery) {
  const { kind, id } = d.event.subject;
  if (kind === "job") return `/jobs/${id}`;
  if (kind === "batch") return `/batches/${id}`;
  return null;
}

function deliveryTone(s: Delivery["status"]) {
  return s === "delivered" ? "ok" : s === "failed" ? "fail" : "warn";
}

function ChannelForm({ caps, onDone }: { caps: Capabilities; onDone: () => void }) {
  const client = useQueryClient();
  const [name, setName] = useState("");
  const [kind, setKind] = useState<Channel["kind"]>("webhook");
  const [url, setUrl] = useState("");
  const [secret, setSecret] = useState("");
  const [recipients, setRecipients] = useState("");
  const [events, setEvents] = useState<string[]>(["job.failed", "job.unresolved"]);

  const create = useMutation({
    mutationFn: () =>
      apiFetch<Channel>("/notification-channels", {
        method: "POST",
        body: JSON.stringify({
          name,
          kind,
          events,
          url: kind === "webhook" ? url : undefined,
          signing_secret: kind === "webhook" && secret ? secret : undefined,
          webhook_url: kind === "slack" ? url : undefined,
          recipients: kind === "email" ? recipients.split(/[\s,;]+/).filter(Boolean) : undefined
        })
      }),
    onSuccess: () => {
      toast.success("Channel added");
      client.invalidateQueries({ queryKey: ["notification-channels"] });
      onDone();
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  return (
    <Card>
      <h2 className="mb-3 text-lg font-medium">Add a channel</h2>
      <div className="grid gap-3 sm:grid-cols-2">
        <FormField label="Name" required>
          <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="Ops on-call" />
        </FormField>
        <FormField label="Kind" required>
          <Select value={kind} onChange={(e) => setKind(e.target.value as Channel["kind"])}>
            {caps.channel_kinds.map((k) => (
              <option key={k} value={k}>
                {KIND_LABEL[k]}
              </option>
            ))}
          </Select>
        </FormField>
        {kind === "webhook" ? (
          <>
            <FormField label="Endpoint URL" required hint={caps.private_targets_allowed ? "Private network targets are allowed on this installation." : "Must be https and reachable on a public address."}>
              <Input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://hooks.example.com/migration" />
            </FormField>
            <FormField label="Signing secret" hint="At least 16 characters. Stored encrypted; used for the X-MP-Signature HMAC header. Optional but recommended.">
              <Input type="password" value={secret} onChange={(e) => setSecret(e.target.value)} autoComplete="new-password" />
            </FormField>
          </>
        ) : null}
        {kind === "slack" ? (
          <FormField label="Incoming webhook URL" required hint="Treated as a credential: stored encrypted and never shown again.">
            <Input type="password" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://hooks.slack.com/services/…" autoComplete="off" />
          </FormField>
        ) : null}
        {kind === "email" ? (
          <FormField label="Recipients" required hint="Comma-separated, up to 20 addresses.">
            <Input value={recipients} onChange={(e) => setRecipients(e.target.value)} placeholder="ops@example.com, lead@example.com" />
          </FormField>
        ) : null}
      </div>
      <fieldset className="mt-4">
        <legend className="text-sm font-medium text-slate-700">Notify on</legend>
        <div className="mt-2 grid gap-1 sm:grid-cols-2">
          {caps.event_types.map((e) => (
            <label key={e.type} className="flex items-start gap-2 text-sm text-slate-700">
              <input
                type="checkbox"
                className="mt-1"
                checked={events.includes(e.type)}
                onChange={(ev) => setEvents(ev.target.checked ? [...events, e.type] : events.filter((x) => x !== e.type))}
              />
              <span>{e.description}</span>
            </label>
          ))}
        </div>
      </fieldset>
      <div className="mt-4 flex gap-2">
        <Button onClick={() => create.mutate()} disabled={create.isPending || !name || (kind !== "email" && !url) || (kind === "email" && !recipients)}>
          {create.isPending ? "Saving…" : "Add channel"}
        </Button>
        <Button variant="secondary" onClick={onDone}>Cancel</Button>
      </div>
    </Card>
  );
}

function ChannelCard({ channel, caps }: { channel: Channel; caps: Capabilities }) {
  const client = useQueryClient();
  const invalidate = () => {
    client.invalidateQueries({ queryKey: ["notification-channels"] });
    client.invalidateQueries({ queryKey: ["notification-deliveries"] });
  };
  const update = useMutation({
    mutationFn: (body: Partial<{ enabled: boolean; events: string[] }>) =>
      apiFetch<Channel>(`/notification-channels/${channel.id}`, { method: "PATCH", body: JSON.stringify(body) }),
    onSuccess: invalidate,
    onError: (err) => toast.error(errorMessage(err))
  });
  const test = useMutation({
    mutationFn: () => apiFetch<Delivery>(`/notification-channels/${channel.id}/test`, { method: "POST" }),
    onSuccess: (d) => {
      if (d.status === "delivered") toast.success("Test notification delivered");
      else toast.error(`Test notification ${d.status === "pending" ? "will be retried" : "failed"}: ${d.last_error ?? "unknown error"}`);
      invalidate();
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const remove = useMutation({
    mutationFn: () => apiFetch(`/notification-channels/${channel.id}`, { method: "DELETE" }),
    onSuccess: () => {
      toast.success("Channel deleted");
      invalidate();
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const toggle = (type: string, on: boolean) => update.mutate({ events: on ? [...channel.events, type] : channel.events.filter((e) => e !== type) });
  const canManage = useCan("manage_settings");

  return (
    <Card>
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-base font-medium text-slate-950">{channel.name}</h3>
        <Badge tone="neutral">{channel.kind}</Badge>
        <Chip tone={channel.enabled ? "ok" : "neutral"}>{channel.enabled ? "Enabled" : "Disabled"}</Chip>
        {canManage ? <div className="ml-auto flex gap-2">
          <Button size="sm" variant="secondary" onClick={() => test.mutate()} disabled={test.isPending}>
            {test.isPending ? "Sending…" : "Send test"}
          </Button>
          <Button size="sm" variant="secondary" onClick={() => update.mutate({ enabled: !channel.enabled })}>
            {channel.enabled ? "Disable" : "Enable"}
          </Button>
          <Button size="sm" variant="danger" onClick={() => window.confirm(`Delete channel ${channel.name}? Its stored secret is erased.`) && remove.mutate()}>
            Delete
          </Button>
        </div> : null}
      </div>
      <div className="mt-1 text-[13px] text-slate-500">
        {channel.kind === "webhook" ? <>{channel.url} · {channel.has_secret ? "signed" : "unsigned"}</> : null}
        {channel.kind === "slack" ? "Webhook URL stored encrypted" : null}
        {channel.kind === "email" ? (channel.recipients ?? []).join(", ") : null}
        {channel.kind === "email" && !caps.email_available ? <span className="ml-2 text-rose-700">SMTP is not configured on this installation; deliveries will fail.</span> : null}
      </div>
      <div className="mt-2 text-[13px] text-slate-600">
        Last 7 days: {channel.health.delivered_7d} delivered · {channel.health.failed_7d} failed · {channel.health.pending} pending
        {channel.health.last_failure_error ? (
          <div className="mt-1 text-rose-700">
            Last problem {formatDateTime(channel.health.last_failure_at)}: {channel.health.last_failure_error}
          </div>
        ) : null}
      </div>
      <fieldset className="mt-3">
        <legend className="sr-only">Events for {channel.name}</legend>
        <div className="grid gap-1 sm:grid-cols-2">
          {caps.event_types.map((e) => (
            <label key={e.type} className="flex items-start gap-2 text-sm text-slate-700">
              <input type="checkbox" className="mt-1" checked={channel.events.includes(e.type)} disabled={update.isPending || !canManage} onChange={(ev) => toggle(e.type, ev.target.checked)} />
              <span>{e.description}</span>
            </label>
          ))}
        </div>
      </fieldset>
    </Card>
  );
}

function StallSettings() {
  const client = useQueryClient();
  const q = useQuery({ queryKey: ["notification-settings"], queryFn: () => apiFetch<{ stall_minutes: number; is_default: boolean }>("/notification-settings") });
  const [value, setValue] = useState<string>("");
  const canManage = useCan("manage_settings");
  const save = useMutation({
    mutationFn: () => apiFetch("/notification-settings", { method: "PUT", body: JSON.stringify({ stall_minutes: Number(value) }) }),
    onSuccess: () => {
      toast.success("Stall threshold saved");
      setValue("");
      client.invalidateQueries({ queryKey: ["notification-settings"] });
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  return (
    <Card>
      <h2 className="text-lg font-medium">Stall threshold</h2>
      <p className="mt-1 text-sm text-slate-500">
        A running job is stalled when no row reaches an outcome for this long. Paused jobs never count as stalled. Currently {q.data?.stall_minutes ?? "…"} minutes{q.data?.is_default ? " (default)" : ""}.
      </p>
      {canManage ? <div className="mt-3 flex items-end gap-2">
        <FormField label="Minutes (1–1440)">
          <Input type="number" min={1} max={1440} value={value} onChange={(e) => setValue(e.target.value)} placeholder={String(q.data?.stall_minutes ?? 30)} />
        </FormField>
        <Button onClick={() => save.mutate()} disabled={!value || save.isPending}>Save</Button>
      </div> : null}
    </Card>
  );
}

function SlaTargets() {
  const client = useQueryClient();
  const targets = useQuery({ queryKey: ["sla-targets"], queryFn: () => apiFetch<{ items: SlaTarget[] }>("/sla-targets") });
  const templates = useQuery({ queryKey: ["templates"], queryFn: () => apiFetch<{ items: Template[] }>("/rule-templates") });
  const keys = Array.from(new Map((templates.data?.items ?? []).filter((t) => t.template_key).map((t) => [t.template_key as string, t.name])).entries());
  const [key, setKey] = useState("");
  const [minutes, setMinutes] = useState("");
  const canSet = useCan("set_sla_targets");
  const invalidate = () => client.invalidateQueries({ queryKey: ["sla-targets"] });
  const save = useMutation({
    mutationFn: () => apiFetch(`/sla-targets/${encodeURIComponent(key)}`, { method: "PUT", body: JSON.stringify({ target_minutes: Number(minutes) }) }),
    onSuccess: () => {
      toast.success("SLA target saved");
      setMinutes("");
      invalidate();
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const remove = useMutation({
    mutationFn: (k: string) => apiFetch(`/sla-targets/${encodeURIComponent(k)}`, { method: "DELETE" }),
    onSuccess: invalidate,
    onError: (err) => toast.error(errorMessage(err))
  });
  return (
    <Card>
      <h2 className="text-lg font-medium">Template SLA targets</h2>
      <p className="mt-1 text-sm text-slate-500">
        Maximum time from a job&apos;s creation to its finish, for every version of a template. A job is at risk when its ETA lands after the deadline, or when 80% of the target has passed without a reliable ETA.
      </p>
      {targets.data?.items.length ? (
        <ul className="mt-3 divide-y divide-slate-200 text-sm">
          {targets.data.items.map((t) => (
            <li key={t.template_key} className="flex items-center gap-3 py-2">
              <span className="flex-1">{t.template_name ?? t.template_key}</span>
              <span className="tnum text-slate-600">{t.target_minutes} min</span>
              {canSet ? <Button size="sm" variant="ghost" onClick={() => remove.mutate(t.template_key)}>Remove</Button> : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="mt-3 text-sm text-slate-500">No targets set.</p>
      )}
      {canSet ? <div className="mt-3 flex flex-wrap items-end gap-2">
        <FormField label="Template">
          <Select value={key} onChange={(e) => setKey(e.target.value)}>
            <option value="">Choose…</option>
            {keys.map(([k, name]) => (
              <option key={k} value={k}>{name}</option>
            ))}
          </Select>
        </FormField>
        <FormField label="Target (minutes)">
          <Input type="number" min={1} value={minutes} onChange={(e) => setMinutes(e.target.value)} />
        </FormField>
        <Button onClick={() => save.mutate()} disabled={!key || !minutes || save.isPending}>Set target</Button>
      </div> : null}
    </Card>
  );
}

function DeliveryLog() {
  const client = useQueryClient();
  const canRetry = useCan("retry_notifications");
  const q = useQuery({ queryKey: ["notification-deliveries"], queryFn: () => apiFetch<{ items: Delivery[] }>("/notification-deliveries?limit=50"), refetchInterval: 15_000 });
  const retry = useMutation({
    mutationFn: (id: number) => apiFetch(`/notification-deliveries/${id}/retry`, { method: "POST" }),
    onSuccess: () => {
      toast.success("Delivery re-queued with the same event ID");
      client.invalidateQueries({ queryKey: ["notification-deliveries"] });
    },
    onError: (err) => toast.error(errorMessage(err))
  });
  const { ref, size: fit } = useFitRows(57, 8);
  const size = Math.max(3, fit - 1);
  const [page, setPage] = useState(1);
  const items = q.data?.items ?? [];
  const pages = Math.max(1, Math.ceil(items.length / size));
  const current = Math.min(page, pages);
  return (
    <>
      {q.error ? <div className="p-3"><ErrorState error={q.error} retry={() => q.refetch()} /></div> : null}
      <div ref={ref} className="min-h-0 flex-1 overflow-auto">
        {items.length ? (
          <table className="w-full min-w-[760px] table-fixed text-left text-sm">
            <caption className="sr-only">Recent notification deliveries (the latest 50)</caption>
            <thead className="bg-slate-50 text-[13px] text-slate-500">
              <tr className="h-[37px]">
                <th className="px-3 font-normal">Event</th>
                <th className="w-[18%] px-3 font-normal">Channel</th>
                <th className="w-[12%] px-3 font-normal">Status</th>
                <th className="w-[9%] px-3 font-normal">Attempts</th>
                <th className="w-[30%] px-3 font-normal">Detail</th>
              </tr>
            </thead>
            <tbody>
              {pageOf(items, current, size).map((d) => {
                const href = subjectHref(d);
                return (
                  <tr key={d.id} className="h-[57px] border-t border-slate-200">
                    <td className="px-3">
                      <div className="truncate text-slate-950">{d.event.event_type}</div>
                      <div className="truncate text-xs text-slate-500">
                        {href ? <Link href={href} className="underline">{d.event.subject.kind} {d.event.subject.id}</Link> : `${d.event.subject.kind} ${d.event.subject.id}`} · {formatDateTime(d.event.occurred_at)}
                      </div>
                    </td>
                    <td className="truncate px-3">{d.channel.name}</td>
                    <td className="px-3"><Chip tone={deliveryTone(d.status)}>{d.status}</Chip></td>
                    <td className="tnum px-3">{d.attempts}</td>
                    <td className="px-3 text-xs text-slate-600">
                      {d.last_error ? <div className="truncate text-rose-700" title={d.last_error}>{d.last_error}</div> : null}
                      {d.status === "pending" && d.next_attempt_at ? <div className="truncate">Next attempt {formatDateTime(d.next_attempt_at)}</div> : null}
                      {d.status === "failed" && canRetry ? <Button size="sm" variant="ghost" onClick={() => retry.mutate(d.id)}>Retry</Button> : null}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        ) : (
          <p className="p-4 text-sm text-slate-500">{q.isLoading ? "Loading…" : "No notifications have been sent yet."}</p>
        )}
      </div>
      {items.length > size ? <Pager page={current} pageSize={size} total={items.length} onPage={setPage} /> : null}
    </>
  );
}

export default function NotificationsSettingsPage() {
  const caps = useQuery({ queryKey: ["notification-capabilities"], queryFn: () => apiFetch<Capabilities>("/notifications/capabilities") });
  const channels = useQuery({ queryKey: ["notification-channels"], queryFn: () => apiFetch<{ items: Channel[] }>("/notification-channels") });
  const [adding, setAdding] = useState(false);
  const [tab, setTab] = useState<"channels" | "alerts" | "deliveries">("channels");
  const canManage = useCan("manage_settings");

  if (caps.isLoading || channels.isLoading) return <LoadingState label="Loading notifications" />;
  if (caps.error || channels.error) return <ErrorState error={caps.error ?? channels.error} retry={() => { caps.refetch(); channels.refetch(); }} />;
  const c = caps.data!;

  return (
    <FitPage
      header={
        <div className="space-y-1">
          <Link href="/settings" className="inline-flex items-center gap-1 text-sm text-brand-700 hover:underline">
            <ChevronLeft className="h-4 w-4" /> Settings
          </Link>
          <PageHeader
            title="Notifications"
            description="Tell people when a job needs intervention. Messages carry identifiers, counts and a link to the app; never row data, error text or credentials. Each event has a stable ID so receivers can drop repeats."
            actions={adding || !canManage ? null : <Button onClick={() => { setAdding(true); setTab("channels"); }}>Add channel</Button>}
          />
        </div>
      }
    >
      <Panel className="flex-1" bodyClassName="flex flex-col">
        <div className="shrink-0 px-4 pt-2">
          <Tabs
            idBase="notifications"
            value={tab}
            onChange={setTab}
            tabs={[
              { id: "channels", label: "Channels", count: channels.data?.items.length ?? 0 },
              { id: "alerts", label: "Stall and SLA thresholds" },
              { id: "deliveries", label: "Recent deliveries" }
            ]}
          />
        </div>
        {tab === "channels" ? (
          <div className="min-h-0 flex-1 space-y-3 overflow-y-auto p-4">
            {!c.email_available ? (
              <p className="text-sm text-slate-500">Email channels are unavailable: set SMTP_HOST and SMTP_FROM on the API to enable them.</p>
            ) : null}
            {adding && canManage ? <ChannelForm caps={c} onDone={() => setAdding(false)} /> : null}
            {channels.data?.items.length ? (
              channels.data.items.map((ch) => <ChannelCard key={ch.id} channel={ch} caps={c} />)
            ) : !adding ? (
              <Card>
                <p className="text-sm text-slate-500">
                  {canManage ? "No channels yet. Add a webhook, Slack-compatible webhook or email channel, then send a test." : "No channels yet. An administrator adds them."}
                </p>
              </Card>
            ) : null}
          </div>
        ) : null}
        {tab === "alerts" ? (
          <div className="grid min-h-0 flex-1 gap-3 overflow-y-auto p-4 lg:grid-cols-2">
            <StallSettings />
            <SlaTargets />
          </div>
        ) : null}
        {tab === "deliveries" ? <DeliveryLog /> : null}
      </Panel>
    </FitPage>
  );
}
