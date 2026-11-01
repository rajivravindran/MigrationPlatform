"use client";

import { Button, Select } from "@/components/ui";

import {
  calls,
  display,
  missingSourceFields,
  setFieldType,
  setRowNode,
  sourceFields,
  withInput,
  type FieldInput,
  type FieldRow,
  type TemplateJson
} from "./model";
import { SectionTitle, Setting, compactInput } from "./ui";

type Props = {
  tpl: TemplateJson;
  callIndex: number;
  row: FieldRow;
  record?: Record<string, unknown>;
  canEdit: boolean;
  onChange: (tpl: TemplateJson) => void;
  onRemove: () => void;
};

const FIELD_TYPES = ["string", "integer", "number", "boolean", "datetime"];

type Mode = "field" | "fields" | "response" | "literal" | "python";

function modeOf(input: FieldInput): Mode {
  if (input.kind === "field") return input.fields.length > 1 ? "fields" : "field";
  if (input.kind === "none") return "field";
  return input.kind;
}

/** Where a destination value comes from, and the source field's type (DEF-007). */
export function FieldPanel({ tpl, callIndex, row, record, canEdit, onChange, onRemove }: Props) {
  const fields = sourceFields(tpl);
  const names = fields.map((f) => f.name);
  const earlier = calls(tpl).slice(0, callIndex).map((c) => (typeof c.name === "string" ? c.name : "main"));
  const input = row.input;
  const mode = modeOf(input);
  const missing = missingSourceFields(tpl, row);

  const setInput = (next: FieldInput) => onChange(setRowNode(tpl, callIndex, row.kind, row.path, withInput(row.node, next)));
  const setMode = (m: Mode) => {
    const first = input.kind === "field" ? input.fields[0] ?? names[0] ?? "" : names[0] ?? "";
    switch (m) {
      case "field":
        return setInput({ kind: "field", fields: first ? [first] : [] });
      case "fields":
        return setInput({ kind: "field", fields: input.kind === "field" ? input.fields : first ? [first] : [] });
      case "response":
        return setInput({ kind: "response", step: earlier[earlier.length - 1] ?? "", path: "$.id" });
      case "literal":
        return setInput({ kind: "literal", value: "" });
      case "python":
        return setInput({ kind: "python", expr: "row['" + (first || "field") + "']" });
    }
  };

  const kindLabel = row.kind === "body" ? "body field" : row.kind === "path" ? "path parameter" : row.kind === "query" ? "query parameter" : "header";
  const singleField = input.kind === "field" && input.fields.length === 1 ? fields.find((f) => f.name === input.fields[0]) : undefined;

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
      <div className="flex items-baseline gap-2">
        <span className="truncate font-mono text-[15px] font-semibold text-brand-800">{row.label}</span>
        <span className="ml-auto text-xs text-slate-500">{kindLabel}</span>
      </div>
      {row.kind !== "body" ? <p className="text-xs text-slate-500">Path, query and header values are sent as text; transformations apply to body fields.</p> : null}

      <SectionTitle>Value comes from</SectionTitle>
      <Select className="!min-h-8 !py-1 !text-xs" value={mode} disabled={!canEdit} onChange={(e) => setMode(e.target.value as Mode)}>
        <option value="field">A field of the file</option>
        {row.kind === "body" ? <option value="fields">Several fields (a list, e.g. to join)</option> : null}
        {earlier.length ? <option value="response">The response of an earlier call</option> : null}
        <option value="literal">A fixed value</option>
        {row.kind === "body" ? <option value="python">A Python expression ($py)</option> : null}
      </Select>

      {mode === "field" ? (
        <>
          <Setting label="Field">
            <Select className="!min-h-8 !py-1 !text-xs" value={input.kind === "field" ? input.fields[0] ?? "" : ""} disabled={!canEdit} onChange={(e) => setInput({ kind: "field", fields: [e.target.value] })}>
              {missing.map((m) => (
                <option key={m} value={m}>{m} (not in the source)</option>
              ))}
              {names.map((n) => (
                <option key={n} value={n}>{n}</option>
              ))}
            </Select>
          </Setting>
          {singleField ? (
            <Setting label="Field type" hint="Guessed from the sample. Phone numbers, codes with leading zeros and long identifiers should stay text.">
              <Select className="!min-h-8 !py-1 !text-xs" value={singleField.type} disabled={!canEdit} onChange={(e) => onChange(setFieldType(tpl, singleField.name, e.target.value))}>
                {FIELD_TYPES.includes(singleField.type) ? null : <option value={singleField.type}>{singleField.type}</option>}
                {FIELD_TYPES.map((t) => (
                  <option key={t} value={t}>{t}</option>
                ))}
              </Select>
            </Setting>
          ) : null}
          <Setting label="Sample value">
            <span className="block truncate font-mono text-xs text-slate-700">{display(record && input.kind === "field" ? record[input.fields[0]] : undefined)}</span>
          </Setting>
        </>
      ) : null}

      {mode === "fields" ? (
        <div className="flex flex-col gap-1 text-xs">
          <span className="text-slate-500">Tick the fields, in order. The value becomes a list; add a Join fields step to make one text.</span>
          <div className="grid grid-cols-2 gap-x-3 gap-y-1">
            {names.map((n) => {
              const chosen = input.kind === "field" ? input.fields : [];
              const on = chosen.includes(n);
              return (
                <label key={n} className="flex items-center gap-1.5 font-mono">
                  <input
                    type="checkbox"
                    checked={on}
                    disabled={!canEdit}
                    onChange={() => setInput({ kind: "field", fields: on ? chosen.filter((f) => f !== n) : [...chosen, n] })}
                  />
                  {n}
                </label>
              );
            })}
          </div>
        </div>
      ) : null}

      {mode === "response" && input.kind === "response" ? (
        <>
          <Setting label="Earlier call">
            <Select className="!min-h-8 !py-1 !text-xs" value={input.step} disabled={!canEdit} onChange={(e) => setInput({ ...input, step: e.target.value })}>
              {earlier.map((n) => (
                <option key={n} value={n}>{n}</option>
              ))}
            </Select>
          </Setting>
          <Setting label="JSONPath" hint="Into that call's JSON response, e.g. $.id">
            <input className={compactInput} value={input.path} disabled={!canEdit} onChange={(e) => setInput({ ...input, path: e.target.value })} />
          </Setting>
        </>
      ) : null}

      {mode === "literal" && input.kind === "literal" ? (
        <Setting label="Value">
          <input className={compactInput} value={typeof input.value === "string" ? input.value : JSON.stringify(input.value ?? "")} disabled={!canEdit} onChange={(e) => setInput({ kind: "literal", value: e.target.value })} />
        </Setting>
      ) : null}

      {mode === "python" && input.kind === "python" ? (
        <Setting label="Expression" hint="row is in scope, e.g. row['country'][:2]">
          <input className={compactInput} value={input.expr} disabled={!canEdit} onChange={(e) => setInput({ kind: "python", expr: e.target.value })} />
        </Setting>
      ) : null}

      {canEdit ? (
        <div className="mt-auto flex pt-2">
          <Button variant="secondary" size="sm" className="ml-auto !border-rose-300 !text-rose-700" onClick={onRemove}>
            Remove {kindLabel}
          </Button>
        </div>
      ) : null}
    </div>
  );
}
