// Shapes returned by POST /dry-run and POST /rule-templates/:id/fixtures/:fid/run.

export type Placeholder = { location: string; step: string; path: string; text: string };
export type FieldError = { kind: "python" | "mapping" | "destination" | string; location: string; error: string };

export type StepTrace = { value?: unknown; error?: string };
export type FieldTrace = { location: string; input: unknown; steps: StepTrace[]; output: unknown; error?: string };

export type StepPreview = {
  step: string;
  method?: string;
  url?: string;
  headers?: Record<string, string>;
  payload: Record<string, unknown> | null;
  placeholders?: Placeholder[];
  errors?: FieldError[];
  /** Field pipelines ($steps): the value after each step (DEF-006). */
  traces?: FieldTrace[];
  response?: unknown;
  response_source: "fixture" | "none";
  not_reached?: string;
};

export type RowPreview = {
  index: number;
  input: Record<string, unknown>;
  preprocessed?: Record<string, unknown>;
  error?: string;
  steps: StepPreview[];
};

export type Mismatch = { path: string; expected: unknown; actual: unknown; note?: string };

export type Expectations = {
  checked: number;
  passed: number;
  failed: { row: number; step: string; mismatches: Mismatch[] }[];
};

export type PreviewResponse = {
  engine: "transform-worker" | "local-placeholder" | string;
  python_evaluated: boolean;
  truncated: boolean;
  rows: RowPreview[];
  warnings: string[];
  expectations?: Expectations;
  fixture?: { id: number; name: string; saved_with_version: number };
  template_version?: number;
};

export type Fixture = {
  id: number;
  template_key: string;
  template_version: number;
  name: string;
  description?: string | null;
  rows: Record<string, unknown>[];
  responses: Record<string, unknown>;
  row_responses: (Record<string, unknown> | null)[];
  expected: (Record<string, unknown> | null)[];
  updated_at: string;
};
