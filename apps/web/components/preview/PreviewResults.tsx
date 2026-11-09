"use client";

import { AlertTriangle, CircleSlash, FlaskConical } from "lucide-react";

import { Badge } from "@/components/ui";

import type { PreviewResponse, RowPreview, StepPreview } from "./types";

/** Renders a preview: real Python results, fixture-driven responses and
 * clearly labelled placeholders/errors per row and step. */
export function PreviewResults({ result }: { result: PreviewResponse }) {
  const real = result.engine === "transform-worker";
  return (
    <div className="space-y-3" data-testid="preview-results">
      <div className="flex flex-wrap items-center gap-2 text-xs text-slate-600">
        <Badge tone={real ? "ok" : "warn"}>{real ? "transform worker" : "local placeholders"}</Badge>
        {real ? (
          <span>
            {result.python_evaluated ? "Python ran in the isolated sandbox. " : "No Python in this template. "}
            No request was sent to any destination.
          </span>
        ) : (
          <span>Python and response values were not evaluated.</span>
        )}
      </div>
      {result.warnings.map((w) => (
        <div key={w} role="status" className="flex gap-2 rounded border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900">
          <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden />
          {w}
        </div>
      ))}
      {result.expectations ? <ExpectationSummary result={result} /> : null}
      {result.rows.map((row) => (
        <RowCard key={row.index} row={row} />
      ))}
    </div>
  );
}

function ExpectationSummary({ result }: { result: PreviewResponse }) {
  const e = result.expectations!;
  const ok = e.failed.length === 0;
  return (
    <div className={`rounded border px-3 py-2 text-xs ${ok ? "border-emerald-200 bg-emerald-50 text-emerald-900" : "border-rose-200 bg-rose-50 text-rose-900"}`}>
      <div className="font-medium">
        {ok ? "All expectations met" : "Expectations failed"}: {e.passed}/{e.checked} step payloads match
        {result.fixture ? ` · fixture “${result.fixture.name}” (saved with v${result.fixture.saved_with_version}, run on v${result.template_version})` : ""}
      </div>
      {e.failed.map((f) => (
        <div key={`${f.row}-${f.step}`} className="mt-1.5">
          Row {f.row + 1}, step <code>{f.step}</code>:
          <ul className="ml-4 list-disc">
            {f.mismatches.map((m) => (
              <li key={m.path}>
                <code>{m.path}</code> expected <code>{JSON.stringify(m.expected)}</code>, got <code>{JSON.stringify(m.actual)}</code>
                {m.note ? ` (${m.note})` : ""}
              </li>
            ))}
          </ul>
        </div>
      ))}
    </div>
  );
}

function RowCard({ row }: { row: RowPreview }) {
  return (
    <details open={row.index < 3} className="rounded border border-slate-200 bg-white">
      <summary className="cursor-pointer px-3 py-2 text-xs font-medium text-slate-800">
        Row {row.index + 1}
        {row.error ? <span className="ml-2 text-rose-700">· preprocessing failed</span> : null}
        {row.steps.some((s) => s.errors?.length) ? <span className="ml-2 text-rose-700">· has errors</span> : null}
        {row.steps.some((s) => s.placeholders?.length) ? <span className="ml-2 text-amber-700">· has placeholders</span> : null}
      </summary>
      <div className="space-y-2 border-t border-slate-100 p-3">
        {row.error ? (
          <p role="alert" className="rounded bg-rose-50 px-2 py-1.5 text-xs text-rose-800">
            {row.error}. A job would fail this row before any request.
          </p>
        ) : null}
        {row.steps.map((s) => (
          <StepCard key={s.step} step={s} />
        ))}
      </div>
    </details>
  );
}

function StepCard({ step }: { step: StepPreview }) {
  return (
    <div className={`rounded border p-2 ${step.not_reached ? "border-dashed border-slate-300 opacity-70" : "border-slate-200"}`}>
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <code className="font-semibold text-slate-900">{step.step}</code>
        {step.method ? <Badge>{step.method}</Badge> : null}
        {step.url ? <code className="break-all text-slate-600">{step.url}</code> : null}
        <Badge tone={step.response_source === "fixture" ? "ok" : "neutral"}>
          {step.response_source === "fixture" ? "fixture response" : "no response fixture"}
        </Badge>
      </div>
      {step.not_reached ? (
        <p className="mt-1 flex items-center gap-1 text-xs text-slate-600">
          <CircleSlash className="h-3.5 w-3.5" aria-hidden /> {step.not_reached}
        </p>
      ) : null}
      {step.errors?.length ? (
        <ul role="alert" className="mt-1.5 space-y-1">
          {step.errors.map((e, i) => (
            <li key={`${e.location}-${i}`} className="rounded bg-rose-50 px-2 py-1 text-xs text-rose-800">
              <Badge tone="fail">{e.kind}</Badge> <code>{e.location}</code>: {e.error}
            </li>
          ))}
        </ul>
      ) : null}
      {step.placeholders?.length ? (
        <ul className="mt-1.5 space-y-1">
          {step.placeholders.map((p) => (
            <li key={p.location} className="flex items-start gap-1.5 rounded bg-amber-50 px-2 py-1 text-xs text-amber-900">
              <FlaskConical className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden />
              <span>
                <Badge tone="warn">placeholder</Badge> <code>{p.location}</code>
                {p.step ? (
                  <> reads <code>{p.path}</code> from step <code>{p.step}</code>, which has no response fixture.</>
                ) : (
                  <> was not evaluated.</>
                )}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {step.payload ? (
        <pre className="mt-2 max-h-56 overflow-auto rounded border border-slate-200 bg-slate-50 p-2 font-mono text-xs text-slate-800">
          {JSON.stringify(step.payload, null, 2)}
        </pre>
      ) : (
        <p className="mt-1 text-xs text-slate-500">No request body.</p>
      )}
    </div>
  );
}
