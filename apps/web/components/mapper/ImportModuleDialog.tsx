"use client";

import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";

import { Button, Input } from "@/components/ui";
import { ApiError } from "@/lib/api";

import { Dialog } from "./Dialog";
import { MODULE_NAME_RE, MODULE_VERSION_RE, moduleNameFromFile, uploadErrors, uploadModule, type ModuleSource } from "./library";

type Props = {
  open: boolean;
  onClose: () => void;
  onImported?: (m: ModuleSource) => void;
};

/**
 * Import a .py file into the organization's Python library (DEF-006). The
 * API checks syntax, the sandbox rules and the import allowlist and stores
 * the file as a new immutable version; every problem is listed here.
 */
export function ImportModuleDialog({ open, onClose, onImported }: Props) {
  const client = useQueryClient();
  const fileRef = useRef<HTMLInputElement>(null);
  const [filename, setFilename] = useState("");
  const [source, setSource] = useState("");
  const [name, setName] = useState("");
  const [version, setVersion] = useState("");
  const [errors, setErrors] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!open) return;
    setFilename("");
    setSource("");
    setName("");
    setVersion("");
    setErrors([]);
    setBusy(false);
  }, [open]);

  const choose = async (file: File | undefined) => {
    if (!file) return;
    setFilename(file.name);
    setSource(await file.text());
    setName((n) => n || moduleNameFromFile(file.name));
    setErrors([]);
  };

  const submit = async () => {
    const problems: string[] = [];
    if (!source.trim()) problems.push("Choose a .py file.");
    if (!MODULE_NAME_RE.test(name)) problems.push("The module name must start with a letter and use only letters, digits and _.");
    if (version && !MODULE_VERSION_RE.test(version)) problems.push("The version must look like 3, 1.2 or 1.2.0.");
    if (problems.length) return setErrors(problems);
    setBusy(true);
    try {
      const res = await uploadModule({ name, source, filename: filename || undefined, version: version || undefined });
      client.invalidateQueries({ queryKey: ["python-modules"] });
      client.invalidateQueries({ queryKey: ["python-module", name] });
      const fns = res.functions.map((f) => f.name).join(", ");
      toast.success(res.unchanged ? `${name}@${res.version} already has this code; nothing new was stored.` : `Imported ${name}@${res.version}: ${fns || "no step functions"}`);
      for (const w of res.warnings ?? []) toast.warning(w);
      onImported?.(res);
      onClose();
    } catch (err) {
      const details = err instanceof ApiError ? uploadErrors(err.details) : [];
      setErrors(details.length ? details : [err instanceof Error ? err.message : String(err)]);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={open}
      title="Import a Python file"
      description="Each top-level function f(value, row, …) becomes a step you can add to any field in any template. Parameters after value and row become its settings. Imports allowed: re, datetime, math, decimal, json, string."
      onClose={onClose}
      className="max-w-lg"
      footer={
        <>
          <Button variant="ghost" onClick={onClose} disabled={busy}>Cancel</Button>
          <Button onClick={submit} disabled={busy || !source}>{busy ? "Checking…" : "Import"}</Button>
        </>
      }
    >
      <input ref={fileRef} type="file" accept=".py,text/x-python" className="hidden" onChange={(e) => choose(e.target.files?.[0])} />
      <div className="flex items-center gap-2">
        <Button variant="secondary" size="sm" onClick={() => fileRef.current?.click()}>Choose .py file</Button>
        <span className="truncate font-mono text-xs text-slate-600">{filename || "no file chosen"}</span>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_120px] gap-2">
        <label className="block text-xs font-medium text-slate-600">
          Module name
          <Input className="mt-1 font-mono" value={name} placeholder="hotel_helpers" onChange={(e) => setName(e.target.value)} />
        </label>
        <label className="block text-xs font-medium text-slate-600">
          Version
          <Input className="mt-1 font-mono" value={version} placeholder="next" onChange={(e) => setVersion(e.target.value)} />
        </label>
      </div>
      <p className="text-xs text-slate-500">Versions never change once stored: a template that uses one keeps running the same code. Leave the version empty to get the next number.</p>
      {source ? (
        <pre className="max-h-40 overflow-auto rounded-lg bg-slate-900 p-2.5 font-mono text-[11px] leading-relaxed text-slate-100">{source}</pre>
      ) : null}
      {errors.length ? (
        <ul role="alert" className="list-disc space-y-0.5 rounded-md border border-rose-200 bg-rose-50 py-2 pl-6 pr-3 text-xs text-rose-800">
          {errors.map((e) => (
            <li key={e}>{e}</li>
          ))}
        </ul>
      ) : null}
    </Dialog>
  );
}
