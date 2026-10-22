import { z } from "zod";

export const SourceSchema = z.object({
  type: z.enum(["csv", "json", "xml", "salesforce", "watched_prefix"]),
  schema: z
    .array(
      z.object({
        name: z.string(),
        type: z.enum(["string", "integer", "number", "boolean", "datetime", "object"])
      })
    )
    .optional(),
  options: z.record(z.any()).optional(),
  connectorId: z.number().int().optional()
});

export const PreprocessStepSchema = z.object({
  id: z.string(),
  field: z.string(),
  fn: z.string(),
  args: z.record(z.any()).optional(),
  code: z.string().optional()
});

export const ValueExprSchema = z.union([
  z.string(),
  z.object({ $from: z.string().min(1) }).strict(),
  z.object({ $literal: z.string() }).strict(),
  z
    .object({
      $fromResponse: z.string().min(1),
      path: z.string().min(1).regex(/^\$/, "JSONPath must start with $")
    })
    .strict()
]);
export type ValueExpr = z.infer<typeof ValueExprSchema>;

export const QueryParamValueSchema = z.union([ValueExprSchema, z.array(ValueExprSchema)]);

export const DestinationSchema = z.object({
  type: z.literal("http"),
  method: z.enum(["GET", "POST", "PUT", "PATCH", "DELETE"]),
  url: z.string().min(1),
  pathParams: z.record(ValueExprSchema).optional(),
  queryParams: z.record(QueryParamValueSchema).optional(),
  headers: z.record(ValueExprSchema).optional(),
  auth: z
    .object({
      type: z.enum(["bearer", "basic", "api_key", "oauth2_client"]),
      secretRef: z
        .string()
        .regex(/^[A-Za-z0-9_.-]{1,128}$/)
        .optional(),
      headerName: z.string().optional()
    })
    .optional(),
  idempotencyKey: z.any().optional(),
  idempotencyHeader: z.string().optional(),
  delivery: z
    .object({
      mode: z.enum(["idempotent", "lookup", "manual"]),
      idempotencyRetentionHours: z.number().int().min(1).max(8760).optional(),
      lookup: z
        .object({
          method: z.literal("GET").optional(),
          url: z.string().min(1),
          pathParams: z.record(ValueExprSchema).optional(),
          queryParams: z.record(ValueExprSchema).optional(),
          headers: z.record(ValueExprSchema).optional(),
          foundPath: z.string().startsWith("$")
        })
        .strict()
        .optional()
    })
    .strict()
    .optional(),
  /** Coordinated per-account request budget shared by all workers. */
  quota: z
    .object({
      key: z
        .string()
        .regex(/^[A-Za-z0-9_.:-]{1,128}$/)
        .optional(),
      requestsPerSecond: z.number().positive().max(100000).optional(),
      burst: z.number().int().min(1).max(100000).optional()
    })
    .strict()
    .optional()
});

export const MappingSchema = z.object({ payload: z.record(z.any()) });

export const OnFailureSchema = z.enum(["stop", "continue"]);
export type OnFailure = z.infer<typeof OnFailureSchema>;

export const StepSchema = z.object({
  name: z.string().regex(/^[A-Za-z_][A-Za-z0-9_]*$/),
  description: z.string().optional(),
  mapping: MappingSchema.optional(),
  destination: DestinationSchema,
  /** After this step definitively fails: stop the chain (default) or continue. */
  onFailure: OnFailureSchema.optional()
});
export type Step = z.infer<typeof StepSchema>;

export const RetrySchema = z.object({
  maxAttempts: z.number().int().min(1).max(20).optional(),
  backoff: z.enum(["exponential", "fixed"]).optional(),
  initialIntervalMs: z.number().int().min(10).optional()
});

export const ExportColumnSchema = z.object({
  name: z.string().min(1),
  $from: z.string().min(1).optional(),
  $fromResponse: z.string().min(1).optional(),
  path: z.string().min(1).optional()
});

export const ExportSchema = z.object({
  columns: z.array(ExportColumnSchema).max(64).optional()
});

/** One field the verification read-back must carry (ADR 0006). */
export const ReconcileCompareSchema = z
  .object({
    path: z.string().min(1).regex(/^\$/, "JSONPath must start with $"),
    expect: ValueExprSchema
  })
  .strict();

/**
 * Read-only verification call run in a separate, rate-limited reconciliation
 * pass. It renders like a destination: `{"$from": "field"}` reads the source
 * record, `{"$fromResponse": "step", "path": "$.id"}` reads a step's receipt.
 */
export const ReconcileVerifySchema = z
  .object({
    method: z.enum(["GET", "HEAD"]).optional(),
    url: z.string().min(1),
    pathParams: z.record(ValueExprSchema).optional(),
    queryParams: z.record(ValueExprSchema).optional(),
    headers: z.record(ValueExprSchema).optional(),
    foundPath: z.string().min(1).startsWith("$").optional(),
    compare: z.array(ReconcileCompareSchema).max(32).optional(),
    ratePerSecond: z.number().positive().max(50).optional()
  })
  .strict();

export const ReconciliationSchema = z
  .object({
    step: z
      .string()
      .regex(/^[A-Za-z_][A-Za-z0-9_]*$/)
      .optional(),
    idPath: z.string().min(1).startsWith("$").optional(),
    verify: ReconcileVerifySchema.optional()
  })
  .strict();
export type Reconciliation = z.infer<typeof ReconciliationSchema>;

const RuleTemplateBase = z.object({
  id: z.string().min(1),
  version: z.number().int().min(1),
  name: z.string().min(1),
  source: SourceSchema,
  preprocess: z.array(PreprocessStepSchema),
  retry: RetrySchema.optional(),
  /** Accepted for compatibility; not enforced. Use execution. */
  concurrency: z.number().int().min(1).max(512).optional(),
  /** Row scheduling: independent rows may run up to maxParallelRows at once. */
  execution: z
    .object({
      rows: z.enum(["sequential", "independent"]).optional(),
      maxParallelRows: z.number().int().min(1).max(64).optional()
    })
    .strict()
    .optional(),
  export: ExportSchema.optional(),
  reconciliation: ReconciliationSchema.optional()
});

/** Single-destination (legacy / one-step) shape. */
export const SingleRuleTemplateSchema = RuleTemplateBase.extend({
  mapping: MappingSchema,
  destination: DestinationSchema
});

/** Multi-step chain shape. */
export const ChainRuleTemplateSchema = RuleTemplateBase.extend({
  steps: z.array(StepSchema).min(1).max(10)
});

// Chain shape is tried first so that a template carrying `steps` is always
// interpreted as a chain (the authoritative JSON Schema rejects templates
// with both shapes present; Zod is the advisory client-side mirror).
export const RuleTemplateSchema = z.union([ChainRuleTemplateSchema, SingleRuleTemplateSchema]);

export type RuleTemplate = z.infer<typeof RuleTemplateSchema>;

/** Normalize either shape into a step list for execution/preview. */
export function templateSteps(tpl: RuleTemplate): Step[] {
  if ("steps" in tpl && tpl.steps) return tpl.steps;
  const single = tpl as z.infer<typeof SingleRuleTemplateSchema>;
  return [{ name: "main", mapping: single.mapping, destination: single.destination }];
}
