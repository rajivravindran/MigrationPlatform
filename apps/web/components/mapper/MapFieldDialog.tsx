"use client";

import { useEffect, useState } from "react";

import { Button, Input, Select } from "@/components/ui";

import { Dialog } from "./Dialog";
import { bodyKeyProblem, fieldRows, nodeFor, type Obj, type TargetKind } from "./model";

type Props = {
  open: boolean;
  call: Obj;
  fields: string[];
  /** The source field to start from (Links view: the source being linked). */
  initialFrom?: string;
  onClose: () => void;
  onSubmit: (kind: TargetKind, path: string[], node: unknown) => void;
};

const KINDS: { value: TargetKind; label: string; placeholder: string; hint: string }[] = [
  { value: "body", label: "Body field", placeholder: "contact.email", hint: "Dots nest it: data.contact.email is sent as {\"data\": {\"contact\": {\"email\": …}}}." },
  { value: "path", label: "Path parameter", placeholder: "guestId", hint: "Must match a {name} segment in the URL." },
  { value: "query", label: "Query parameter", placeholder: "region", hint: "Appended to the URL as ?name=…" },
  { value: "header", label: "Header", placeholder: "X-Tenant-Id", hint: "Sent as an HTTP request header." }
];

/** "+ Map a field": a destination value and where it comes from. */
export function MapFieldDialog({ open, call, fields, initialFrom, onClose, onSubmit }: Props) {
  const [kind, setKind] = useState<TargetKind>("body");
  const [key, setKey] = useState("");
  const [from, setFrom] = useState<string>("");
  const [literal, setLiteral] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setKind("body");
    setKey(initialFrom ?? "");
    setFrom(initialFrom && fields.includes(initialFrom) ? initialFrom : fields[0] ?? "");
    setLiteral("");
    setError(null);
  }, [open, fields, initialFrom]);

  const meta = KINDS.find((k) => k.value === kind)!;
  const submit = () => {
    const name = key.trim();
    if (!name) return setError("Give the field a name.");
    const path = kind === "body" ? name.split(".") : [name];
    if (kind === "body") {
      const problem = bodyKeyProblem(path, call);
      if (problem) return setError(problem);
    } else if (fieldRows(call).some((r) => r.kind === kind && r.path[0] === name)) {
      return setError(`"${name}" is already mapped.`);
    }
    const node = from === "__literal" ? nodeFor({ kind: "literal", value: literal }) : nodeFor({ kind: "field", fields: [from] });
    onSubmit(kind, path, node);
    onClose();
  };

  return (
    <Dialog
      open={open}
      title="Map a field"
      description="Choose what to send and where its value comes from. Transformations can be added afterwards."
      onClose={onClose}
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>Cancel</Button>
          <Button onClick={submit}>Map</Button>
        </>
      }
    >
      <label className="block text-xs font-medium text-slate-600">
        Send as
        <Select className="mt-1" value={kind} onChange={(e) => setKind(e.target.value as TargetKind)}>
          {KINDS.map((k) => (
            <option key={k.value} value={k.value}>{k.label}</option>
          ))}
        </Select>
      </label>
      <label className="block text-xs font-medium text-slate-600">
        Name
        <Input
          className="mt-1 font-mono"
          value={key}
          placeholder={meta.placeholder}
          onChange={(e) => {
            setKey(e.target.value);
            setError(null);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              submit();
            }
          }}
        />
        <span className="mt-1 block font-normal text-slate-500">{meta.hint}</span>
      </label>
      <label className="block text-xs font-medium text-slate-600">
        Value from
        <Select className="mt-1" value={from} onChange={(e) => setFrom(e.target.value)}>
          {fields.map((f) => (
            <option key={f} value={f}>{f}</option>
          ))}
          <option value="__literal">A fixed value</option>
        </Select>
      </label>
      {from === "__literal" ? (
        <label className="block text-xs font-medium text-slate-600">
          Fixed value
          <Input className="mt-1" value={literal} onChange={(e) => setLiteral(e.target.value)} />
        </label>
      ) : null}
      {fields.length === 0 ? <p className="text-xs text-amber-800">The source has no fields yet; sample a file first, or send a fixed value.</p> : null}
      {error ? <p role="alert" className="text-xs text-rose-700">{error}</p> : null}
    </Dialog>
  );
}
