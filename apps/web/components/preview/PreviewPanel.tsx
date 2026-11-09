"use client";

import MonacoEditor from "@monaco-editor/react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Play, Save, Trash2 } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";

import { Button, Card, FormField, Input, Select, Textarea } from "@/components/ui";
import { apiFetch } from "@/lib/api";

import { PreviewResults } from "./PreviewResults";
import type { Fixture, PreviewResponse } from "./types";

type Props = {
  templateId: number;
  /** Current (possibly unsaved) designer template JSON. */
  template: unknown;
  stepNames: string[];
  /** Sample rows as JSON text; shared with the designer's file sampling. */
  rows: string;
  onRowsChange: (rows: string) => void;
  /** Step response fixtures as JSON text per step; owned here unless given. */
  responses?: Record<string, string>;
  onResponsesChange?: (responses: Record<string, string>) => void;
  /** Called with every preview result, so the designer can show it per field. */
  onResult?: (result: PreviewResponse) => void;
  /** Render without the surrounding card (inside a panel). */
  bare?: boolean;
};

function parseJson(label: string, text: string): unknown {
  try {
    return JSON.parse(text);
  } catch (err) {
    throw new Error(`${label} is not valid JSON: ${err instanceof Error ? err.message : String(err)}`);
  }
}

function errorMessage(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

/**
 * Designer preview: renders sample rows through the real transform path
 * (Python sandbox included) with step-response fixtures, and saves/runs
 * named fixtures so mapping tests are repeatable.
 */
export function PreviewPanel({ templateId, template, stepNames, rows, onRowsChange, responses: givenResponses, onResponsesChange, onResult, bare }: Props) {
  const client = useQueryClient();
  const [ownResponses, setOwnResponses] = useState<Record<string, string>>({});
  const responses = givenResponses ?? ownResponses;
  const setResponses = (next: Record<string, string>) => {
    setOwnResponses(next);
    onResponsesChange?.(next);
  };
  const showResult = (r: PreviewResponse) => {
    setResult(r);
    onResult?.(r);
  };
  const [fixtureId, setFixtureId] = useState<number | "">("");
  const [fixtureName, setFixtureName] = useState("");
  const [saveExpected, setSaveExpected] = useState(false);
  const [result, setResult] = useState<PreviewResponse | null>(null);

  // Responses only make sense for steps a later step can read from.
  const responseSteps = stepNames.slice(0, Math.max(0, stepNames.length - 1));

  const fixtures = useQuery({
    queryKey: ["fixtures", templateId],
    queryFn: () => apiFetch<{ items: Fixture[] }>(`/rule-templates/${templateId}/fixtures`)
  });

  const collectResponses = () => {
    const out: Record<string, unknown> = {};
    for (const step of responseSteps) {
      const text = responses[step]?.trim();
      if (text) out[step] = parseJson(`Response fixture for “${step}”`, text);
    }
    return out;
  };

  const preview = useMutation({
    mutationFn: async () => {
      const parsedRows = parseJson("Sample rows", rows);
      if (!Array.isArray(parsedRows)) throw new Error("Sample rows must be a JSON array of objects.");
      return apiFetch<PreviewResponse>("/dry-run", {
        method: "POST",
        body: JSON.stringify({ template, rows: parsedRows, responses: collectResponses() })
      });
    },
    onSuccess: showResult,
    onError: (err) => toast.error(errorMessage(err))
  });

  const save = useMutation({
    mutationFn: async () => {
      const name = fixtureName.trim();
      if (!name) throw new Error("Name the fixture first.");
      const parsedRows = parseJson("Sample rows", rows);
      let expected: Record<string, unknown>[] = [];
      if (saveExpected) {
        if (!result) throw new Error("Run a preview first to capture its payloads as the expected output.");
        expected = result.rows.map((r) =>
          Object.fromEntries(
            r.steps.filter((s) => !s.errors?.length && !s.not_reached && s.payload).map((s) => [s.step, s.payload])
          )
        );
      }
      return apiFetch<Fixture>(`/rule-templates/${templateId}/fixtures`, {
        method: "POST",
        body: JSON.stringify({ name, rows: parsedRows, responses: collectResponses(), expected })
      });
    },
    onSuccess: (f) => {
      toast.success(`Saved fixture “${f.name}”`);
      setFixtureId(f.id);
      client.invalidateQueries({ queryKey: ["fixtures", templateId] });
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const runSaved = useMutation({
    mutationFn: async (id: number) =>
      apiFetch<PreviewResponse>(`/rule-templates/${templateId}/fixtures/${id}/run`, { method: "POST" }),
    onSuccess: showResult,
    onError: (err) => toast.error(errorMessage(err))
  });

  const remove = useMutation({
    mutationFn: async (id: number) => apiFetch(`/rule-templates/${templateId}/fixtures/${id}`, { method: "DELETE" }),
    onSuccess: () => {
      setFixtureId("");
      client.invalidateQueries({ queryKey: ["fixtures", templateId] });
    },
    onError: (err) => toast.error(errorMessage(err))
  });

  const loadFixture = (id: number | "") => {
    setFixtureId(id);
    const f = fixtures.data?.items.find((x) => x.id === id);
    if (!f) return;
    onRowsChange(JSON.stringify(f.rows, null, 2));
    setResponses(Object.fromEntries(Object.entries(f.responses).map(([k, v]) => [k, JSON.stringify(v, null, 2)])));
    setFixtureName(f.name);
  };

  const selected = fixtures.data?.items.find((x) => x.id === fixtureId);

  const Wrapper = bare ? "div" : Card;
  return (
    <Wrapper className={bare ? "p-4" : undefined}>
      {bare ? null : <h3 className="mb-1 text-sm font-semibold text-slate-900">Preview</h3>}
      <p className="mb-3 text-xs leading-relaxed text-slate-500">
        Renders sample rows exactly as a job would, with Python run in the isolated sandbox. Nothing is sent to the destination;
        responses of earlier steps come from the fixtures below.
      </p>

      <h4 className="mb-1 text-xs font-medium text-slate-700">Sample rows</h4>
      <MonacoEditor
        theme="vs-dark"
        height="120px"
        language="json"
        value={rows}
        onChange={(v) => onRowsChange(v ?? "")}
        options={{ minimap: { enabled: false }, fontSize: 11, scrollBeyondLastLine: false }}
      />

      {responseSteps.length ? (
        <details className="mt-3 rounded border border-slate-200" open={Object.values(responses).some((v) => v.trim())}>
          <summary className="cursor-pointer px-3 py-2 text-xs font-medium text-slate-700">Step response fixtures</summary>
          <div className="space-y-2 border-t border-slate-100 p-3">
            <p className="text-xs text-slate-500">
              A representative response body for each step, used wherever a later step reads <code>$fromResponse</code>.
              Leave empty to see a labelled placeholder instead.
            </p>
            {responseSteps.map((step) => (
              <FormField key={step} label={`Response of ${step}`}>
                <Textarea
                  className="font-mono text-xs"
                  rows={3}
                  placeholder='{"id": "cus_123"}'
                  value={responses[step] ?? ""}
                  onChange={(e) => setResponses({ ...responses, [step]: e.target.value })}
                />
              </FormField>
            ))}
          </div>
        </details>
      ) : null}

      <Button className="mt-3 w-full" onClick={() => preview.mutate()} disabled={preview.isPending}>
        <Play className="h-3.5 w-3.5" aria-hidden />
        {preview.isPending ? "Running preview…" : "Run preview"}
      </Button>

      <details className="mt-3 rounded border border-slate-200">
        <summary className="cursor-pointer px-3 py-2 text-xs font-medium text-slate-700">
          Saved fixtures{fixtures.data ? ` (${fixtures.data.items.length})` : ""}
        </summary>
        <div className="space-y-2 border-t border-slate-100 p-3">
          <FormField label="Fixture" hint={selected ? `Saved with v${selected.template_version}; runs against this saved version.` : "Load a saved fixture into the editors, or run it."}>
            <Select value={fixtureId} onChange={(e) => loadFixture(e.target.value ? Number(e.target.value) : "")}>
              <option value="">Select a fixture…</option>
              {fixtures.data?.items.map((f) => (
                <option key={f.id} value={f.id}>
                  {f.name} ({f.rows.length} row{f.rows.length === 1 ? "" : "s"}
                  {f.expected.length ? ", with expectations" : ""})
                </option>
              ))}
            </Select>
          </FormField>
          {selected ? (
            <div className="flex gap-2">
              <Button size="sm" variant="secondary" onClick={() => runSaved.mutate(selected.id)} disabled={runSaved.isPending}>
                {runSaved.isPending ? "Running…" : "Run saved test"}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                aria-label={`Delete fixture ${selected.name}`}
                onClick={() => window.confirm(`Delete fixture “${selected.name}”?`) && remove.mutate(selected.id)}
              >
                <Trash2 className="h-3.5 w-3.5" aria-hidden /> Delete
              </Button>
            </div>
          ) : null}
          <FormField label="Save current rows and responses as">
            <Input value={fixtureName} placeholder="happy path" onChange={(e) => setFixtureName(e.target.value)} />
          </FormField>
          <label className="flex items-start gap-2 text-xs text-slate-600">
            <input type="checkbox" className="mt-0.5" checked={saveExpected} onChange={(e) => setSaveExpected(e.target.checked)} />
            Use the last preview’s payloads as the expected output (re-runs then report any difference).
          </label>
          <Button size="sm" variant="secondary" onClick={() => save.mutate()} disabled={save.isPending}>
            <Save className="h-3.5 w-3.5" aria-hidden />
            {save.isPending ? "Saving…" : "Save fixture"}
          </Button>
        </div>
      </details>

      {result ? (
        <div className="mt-3">
          <PreviewResults result={result} />
        </div>
      ) : null}
    </Wrapper>
  );
}
