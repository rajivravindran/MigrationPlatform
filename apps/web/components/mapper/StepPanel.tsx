"use client";

import { clsx } from "clsx";

import { Button, Select } from "@/components/ui";

import { BUILTINS, DATE_FORMATS, builtinFor, pairsToTable, tableToPairs, type Builtin, type BuiltinParam } from "./builtins";
import { useDataKeys } from "./keys";
import { formatDefault, useModule, useModuleSource, type LibFunction } from "./library";
import {
  CRYPTO_OPS,
  cryptoPlaceholder,
  display,
  stepKind,
  stepName,
  stepPassCount,
  stepValues,
  traceFor,
  type CryptoOp,
  type CryptoSpec,
  type FieldRow,
  type PipelineStep,
  type PreviewRow
} from "./model";
import { SectionTitle, Setting, StepTag, compactInput } from "./ui";

type Props = {
  row: FieldRow;
  index: number;
  step: PipelineStep;
  stepCount: number;
  call: string;
  previewRows: PreviewRow[];
  canEdit: boolean;
  onChange: (step: PipelineStep) => void;
  onMove: (to: number) => void;
  onRemove: () => void;
};

const SAMPLE_ROWS = 6;

function withArgs(step: PipelineStep, args: Record<string, unknown>): PipelineStep {
  const clean = Object.fromEntries(Object.entries(args).filter(([, v]) => v !== undefined && v !== ""));
  const next = { ...step };
  if (Object.keys(clean).length) next.args = clean;
  else delete next.args;
  return next;
}

/** Settings and sample results of one transformation step (mock-up: Step settings). */
export function StepPanel({ row, index, step, stepCount, call, previewRows, canEdit, onChange, onMove, onRemove }: Props) {
  const kind = stepKind(step);
  const builtin = kind === "builtin" ? builtinFor(step.fn) : undefined;
  const pass = stepPassCount(previewRows, call, row.path, index);
  // The preview has not caught up with this step yet (it re-runs shortly).
  const stale = previewRows.some((r) => {
    const t = traceFor(r, call, row.path);
    return !t || (!t.error && t.steps.length <= index);
  });
  const args = step.args ?? {};
  const setArg = (key: string, value: unknown) => onChange(withArgs(step, { ...args, [key]: value }));

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
      <div className="flex items-center gap-2">
        <StepTag kind={kind} />
        <span className="truncate text-[15px] font-semibold text-slate-900">{stepName(step, (fn) => builtinFor(fn)?.name)}</span>
        <span className="ml-auto truncate font-mono text-xs text-slate-500">
          step {index + 1} · {row.label}
        </span>
      </div>

      {kind === "crypto" ? (
        <CryptoSettings spec={step.$crypto!} canEdit={canEdit} onChange={(spec) => onChange({ $crypto: spec })} />
      ) : kind === "builtin" ? (
        <BuiltinSettings builtin={builtin} fn={step.fn ?? ""} args={args} canEdit={canEdit} setArg={setArg} />
      ) : kind === "library" ? (
        <LibrarySettings step={step} args={args} canEdit={canEdit} setArg={setArg} onChange={onChange} />
      ) : (
        <PythonSettings step={step} canEdit={canEdit} onChange={onChange} />
      )}

      {kind === "crypto" ? null : (
      <div>
        <SectionTitle
          right={
            previewRows.length === 0 ? (
              "no sample yet"
            ) : stale ? (
              "updating…"
            ) : (
              <span className={clsx("font-semibold", pass.pass === pass.total ? "text-emerald-700" : "text-rose-700")}>
                {pass.pass} of {pass.total} records pass
              </span>
            )
          }
        >
          Tested on your sample
        </SectionTitle>
        <table className="mt-1 w-full border-collapse text-xs">
          <tbody>
            {previewRows.slice(0, SAMPLE_ROWS).map((r) => {
              const trace = traceFor(r, call, row.path);
              const v = stepValues(trace, index);
              const after = v.error ? `error: ${v.error}` : v.ran ? display(v.after) : trace?.error ? "not run (an earlier step failed)" : "…";
              return (
                <tr key={r.index} className="border-t border-slate-100">
                  <td className="max-w-[150px] truncate py-1 pr-2 font-mono text-slate-500" title={display(v.before)}>{v.ran || v.error ? display(v.before) : "…"}</td>
                  <td className="w-4 text-slate-400" aria-hidden>→</td>
                  <td className={clsx("max-w-[180px] truncate py-1 font-mono", v.error ? "text-rose-700" : v.ran ? "text-emerald-700" : "text-slate-400")} title={after}>
                    {after}
                  </td>
                </tr>
              );
            })}
            {previewRows.length === 0 ? (
              <tr>
                <td colSpan={3} className="py-2 text-slate-500">Sample a file or add sample rows in Preview to see this step run.</td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      )}

      {canEdit ? (
        <div className="mt-auto flex gap-2 pt-2">
          <Button variant="secondary" size="sm" disabled={index === 0} onClick={() => onMove(index - 1)}>Move earlier</Button>
          <Button variant="secondary" size="sm" disabled={index >= stepCount - 1} onClick={() => onMove(index + 1)}>Move later</Button>
          <Button variant="secondary" size="sm" className="ml-auto !border-rose-300 !text-rose-700" onClick={onRemove}>Remove step</Button>
        </div>
      ) : null}
    </div>
  );
}

function BuiltinSettings({ builtin, fn, args, canEdit, setArg }: { builtin?: Builtin; fn: string; args: Record<string, unknown>; canEdit: boolean; setArg: (k: string, v: unknown) => void }) {
  if (!builtin) {
    return <p className="text-xs text-slate-600">Built-in <code>{fn}</code> is not known to the designer; its settings are kept as they are.</p>;
  }
  return (
    <>
      <p className="text-[12.5px] text-slate-600">{builtin.about}</p>
      <div className="flex flex-col gap-1.5">
        <SectionTitle>{builtin.params.length ? "Settings" : "No settings"}</SectionTitle>
        {builtin.params.map((p) => (
          <ParamControl key={p.key} param={p} value={args[p.key]} disabled={!canEdit} onChange={(v) => setArg(p.key, v)} />
        ))}
      </div>
    </>
  );
}

function ParamControl({ param, value, disabled, onChange }: { param: BuiltinParam; value: unknown; disabled: boolean; onChange: (v: unknown) => void }) {
  const listId = `fmt-${param.key}`;
  switch (param.kind) {
    case "boolean":
      return (
        <Setting label={param.label} hint={param.hint}>
          <input type="checkbox" className="h-4 w-4" checked={Boolean(value)} disabled={disabled} onChange={(e) => onChange(e.target.checked || undefined)} />
        </Setting>
      );
    case "number":
      return (
        <Setting label={param.label} hint={param.hint}>
          <input type="number" className={compactInput} value={value === undefined || value === null ? "" : String(value)} placeholder={param.placeholder} disabled={disabled} onChange={(e) => onChange(e.target.value === "" ? undefined : Number(e.target.value))} />
        </Setting>
      );
    case "select":
      return (
        <Setting label={param.label} hint={param.hint}>
          <Select className="!min-h-8 !py-1 !text-xs" value={String(value ?? param.default ?? "")} disabled={disabled} onChange={(e) => onChange(e.target.value)}>
            {param.options?.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
          </Select>
        </Setting>
      );
    case "pairs":
      return (
        <Setting label={param.label} hint={param.hint}>
          <textarea rows={3} className={compactInput} placeholder={param.placeholder} disabled={disabled} defaultValue={tableToPairs(value)} onBlur={(e) => onChange(Object.keys(pairsToTable(e.target.value)).length ? pairsToTable(e.target.value) : undefined)} />
        </Setting>
      );
    case "list":
      return (
        <Setting label={param.label} hint={param.hint ?? "Comma separated."}>
          <input className={compactInput} value={Array.isArray(value) ? value.join(", ") : ""} placeholder={param.placeholder} disabled={disabled} onChange={(e) => onChange(e.target.value.trim() ? e.target.value.split(",").map((s) => s.trim()) : undefined)} />
        </Setting>
      );
    case "date":
      return (
        <Setting label={param.label} hint={param.hint}>
          <input className={compactInput} list={listId} value={typeof value === "string" ? value : ""} placeholder={param.placeholder} disabled={disabled} onChange={(e) => onChange(e.target.value || undefined)} />
          <datalist id={listId}>
            {DATE_FORMATS.map((f) => <option key={f.value} value={f.value}>{f.label}</option>)}
          </datalist>
        </Setting>
      );
    default:
      return (
        <Setting label={param.label} hint={param.hint}>
          <input className={compactInput} value={typeof value === "string" ? value : value === undefined ? "" : String(value)} placeholder={param.placeholder} disabled={disabled} onChange={(e) => onChange(e.target.value || undefined)} />
        </Setting>
      );
  }
}

function LibrarySettings({ step, args, canEdit, setArg, onChange }: { step: PipelineStep; args: Record<string, unknown>; canEdit: boolean; setArg: (k: string, v: unknown) => void; onChange: (s: PipelineStep) => void }) {
  const lib = step.lib!;
  const moduleQ = useModule(lib.module);
  const sourceQ = useModuleSource(lib.module, lib.version);
  const versions = moduleQ.data?.versions ?? [];
  const version = versions.find((v) => v.version === lib.version);
  const fn: LibFunction | undefined = (version?.functions ?? sourceQ.data?.functions ?? []).find((f) => f.name === lib.function);
  const known = versions.some((v) => v.version === lib.version);
  return (
    <>
      <p className="text-[12.5px] text-slate-600">{fn?.doc || (moduleQ.isLoading ? "Loading…" : fn ? "No description in the function's docstring." : `Function ${lib.function} is not in ${lib.module}@${lib.version}.`)}</p>
      <div className="flex items-center gap-2 text-xs text-slate-600">
        <span>
          From <strong className="font-mono text-slate-900">{lib.module}</strong>
        </span>
        <label className="ml-auto flex items-center gap-1.5">
          Version
          <Select
            className="!min-h-7 !w-auto !py-0.5 !text-xs"
            value={lib.version}
            disabled={!canEdit}
            onChange={(e) => onChange({ ...step, lib: { ...lib, version: e.target.value } })}
          >
            {!known ? <option value={lib.version}>{lib.version} (missing)</option> : null}
            {versions.map((v) => (
              <option key={v.version} value={v.version}>{v.version}</option>
            ))}
          </Select>
        </label>
      </div>
      {moduleQ.isError ? <p className="text-xs text-rose-700">Module {lib.module} is not in this organization&apos;s library. Import it, or remove the step.</p> : null}
      <pre className="max-h-40 overflow-auto rounded-lg bg-slate-900 p-2.5 font-mono text-[11px] leading-relaxed text-slate-100">
        {sourceQ.data ? functionSource(sourceQ.data.source, lib.function) : sourceQ.isLoading ? "Loading source…" : "Source unavailable."}
      </pre>
      <div className="flex flex-col gap-1.5">
        <SectionTitle>{fn?.params.length ? "Settings (from the function's parameters)" : "No settings"}</SectionTitle>
        {(fn?.params ?? []).map((p) => (
          <Setting key={p.name} label={p.name} hint={p.default !== null && p.default !== undefined ? `default ${formatDefault(p.default)}` : undefined}>
            <input
              className={compactInput}
              value={args[p.name] === undefined ? "" : formatDefault(args[p.name])}
              placeholder={formatDefault(p.default)}
              disabled={!canEdit}
              onChange={(e) => setArg(p.name, parseLike(e.target.value, p.default))}
            />
          </Setting>
        ))}
      </div>
    </>
  );
}

/** A typed value for a library setting, following the default's type. */
function parseLike(text: string, like: unknown): unknown {
  if (text === "") return undefined;
  if (typeof like === "number" && text.trim() !== "" && !Number.isNaN(Number(text))) return Number(text);
  if (typeof like === "boolean") return /^(true|yes|1)$/i.test(text.trim());
  if (like !== null && typeof like === "object") {
    try {
      return JSON.parse(text);
    } catch {
      return text;
    }
  }
  return text;
}

/** The lines of `def name(` up to the next top-level statement. */
export function functionSource(source: string, name: string): string {
  const lines = source.split("\n");
  const start = lines.findIndex((l) => new RegExp(`^def\\s+${name}\\s*\\(`).test(l));
  if (start < 0) return source;
  let end = lines.length;
  for (let i = start + 1; i < lines.length; i += 1) {
    if (lines[i].trim() !== "" && !/^\s/.test(lines[i])) {
      end = i;
      break;
    }
  }
  return lines.slice(start, end).join("\n").trimEnd();
}

/**
 * A Protect step (BL-005): encrypt / tokenize a value before it is sent, or
 * decrypt / detokenize one from an earlier response. It runs only inside
 * the orchestrator when the job sends the call.
 */
function CryptoSettings({ spec, canEdit, onChange }: { spec: CryptoSpec; canEdit: boolean; onChange: (spec: CryptoSpec) => void }) {
  const keys = useDataKeys();
  const items = keys.data?.items ?? [];
  const known = items.some((k) => k.name === spec.keyRef);
  const reveals = spec.op === "decrypt" || spec.op === "detokenize";
  const setOp = (op: CryptoOp) => {
    const next: CryptoSpec = { op, keyRef: spec.keyRef };
    if (op === "encrypt" || op === "decrypt") next.alg = "aes-gcm";
    if (op === "tokenize") next.format = "token";
    if ((op === "decrypt" || op === "detokenize") && spec.persistDecrypted) next.persistDecrypted = true;
    onChange(next);
  };
  return (
    <>
      <p className="text-[12.5px] text-slate-600">
        Runs only inside the orchestrator when the job sends this call: the data key never reaches the browser, the Python sandbox or the job’s
        history. Previews and job records show <code>{cryptoPlaceholder(spec)}</code>.
      </p>
      <div className="flex flex-col gap-1.5">
        <SectionTitle>Settings</SectionTitle>
        <Setting label="Operation" hint={CRYPTO_OPS.find((o) => o.op === spec.op)?.hint}>
          <Select className="!min-h-8 !py-1 !text-xs" value={spec.op} disabled={!canEdit} onChange={(e) => setOp(e.target.value as CryptoOp)}>
            {CRYPTO_OPS.map((o) => <option key={o.op} value={o.op}>{o.name}</option>)}
          </Select>
        </Setting>
        <Setting label="Data key" hint={items.length === 0 && !keys.isLoading ? "No data keys yet: create one in Settings → Data keys." : undefined}>
          <Select className="!min-h-8 !py-1 !text-xs" value={spec.keyRef} disabled={!canEdit} onChange={(e) => onChange({ ...spec, keyRef: e.target.value })}>
            {!spec.keyRef ? <option value="">Choose a key…</option> : null}
            {spec.keyRef && !known ? (
              // Viewers cannot list keys: only say "missing" when the list loaded.
              <option value={spec.keyRef}>{spec.keyRef}{keys.isLoading || keys.isError ? "" : " (missing or revoked)"}</option>
            ) : null}
            {items.map((k) => (
              <option key={k.name} value={k.name}>{k.label ? `${k.name} — ${k.label}` : k.name} (v{k.current_version})</option>
            ))}
          </Select>
        </Setting>
        {reveals ? (
          <Setting label="Keep in records" hint="Off (recommended): the decrypted value is removed from the recorded response and from errors.">
            <input
              type="checkbox"
              className="h-4 w-4"
              checked={Boolean(spec.persistDecrypted)}
              disabled={!canEdit}
              onChange={(e) => {
                const next = { ...spec };
                if (e.target.checked) next.persistDecrypted = true;
                else delete next.persistDecrypted;
                onChange(next);
              }}
            />
          </Setting>
        ) : null}
        <p className="text-[11.5px] text-slate-500">
          {spec.op === "encrypt"
            ? "Sends mpenc1:<version>:<ciphertext> (AES-256-GCM). Rotating the key keeps older values decryptable."
            : spec.op === "tokenize"
              ? "Sends tok1_… — the same value always gets the same token for this key; Detokenize returns the value."
              : "The value must come from this platform (Encrypt or Tokenize with the same key). Put this step last."}
        </p>
      </div>
    </>
  );
}

function PythonSettings({ step, canEdit, onChange }: { step: PipelineStep; canEdit: boolean; onChange: (s: PipelineStep) => void }) {
  return (
    <>
      <p className="text-[12.5px] text-slate-600">
        Runs in the sandbox with <code>value</code> (the value so far) and <code>row</code> (the whole record) in scope; assign <code>result</code>.
        For a function you can reuse in other templates, import a .py file instead.
      </p>
      <textarea
        aria-label="Python code"
        rows={8}
        spellCheck={false}
        className={clsx(compactInput, "!bg-slate-900 !text-slate-100 leading-relaxed")}
        value={step.code ?? ""}
        disabled={!canEdit}
        onChange={(e) => onChange({ ...step, code: e.target.value })}
      />
    </>
  );
}

export { BUILTINS };
