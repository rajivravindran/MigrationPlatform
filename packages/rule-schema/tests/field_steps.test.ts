import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { FieldPipelineSchema, RuleTemplateSchema, templateSteps } from "../src/index.js";

const fixture = JSON.parse(
  readFileSync(resolve(__dirname, "../fixtures/golden_field_steps.json"), "utf-8")
);
const jsonSchema = JSON.parse(
  readFileSync(resolve(__dirname, "../schema/rule-template.schema.json"), "utf-8")
);

test("field pipelines fixture parses and round-trips", () => {
  const parsed = RuleTemplateSchema.parse(fixture);
  const steps = templateSteps(parsed);
  const payload = steps[0].mapping!.payload as Record<string, any>;
  expect(payload.contact.phone.$steps[1].lib.function).toBe("normalize_phone");
  expect(steps[0].destination.auth).toEqual({
    type: "oauth2_client",
    tokenUrl: "https://login.example.com/oauth2/token",
    clientId: "migration-client",
    secretRef: "crs_client_secret",
    scope: "guests.write",
    audience: "https://crs.example.com"
  });
  expect(RuleTemplateSchema.parse(JSON.parse(JSON.stringify(parsed)))).toEqual(parsed);
});

test.each([
  [{ $from: "a", $steps: [{ fn: "builtin.trim", lib: { module: "m", version: "1", function: "f" } }] }],
  [{ $from: "a", $steps: [{}] }],
  [{ $from: "a", $steps: [{ fn: "python" }] }],
  [{ $from: "a", $steps: [{ fn: "builtin.trim", code: "x" }] }],
  [{ $from: "a", $steps: [{ fn: "os.system" }] }],
  [{ $from: "a", $steps: [{ lib: { module: "m", version: "latest", function: "f" } }] }],
  [{ $from: "a", $steps: [], extra: 1 }],
  [{ $from: [], $steps: [] }],
  [{ $from: "a", $fromResponse: "s", path: "$.id", $steps: [] }]
])("rejects invalid pipeline %#", (node) => {
  expect(FieldPipelineSchema.safeParse(node).success).toBe(false);
  const bad = JSON.parse(JSON.stringify(fixture));
  bad.steps[0].mapping.payload.profile.bad = node;
  expect(RuleTemplateSchema.safeParse(bad).success).toBe(false);
});

test("$literal data is never read as a pipeline", () => {
  const ok = JSON.parse(JSON.stringify(fixture));
  ok.steps[0].mapping.payload.raw = { $literal: { $steps: "not a pipeline" } };
  expect(RuleTemplateSchema.safeParse(ok).success).toBe(true);
});

test("auth rejects unknown keys", () => {
  const bad = JSON.parse(JSON.stringify(fixture));
  bad.steps[1].destination.auth.token = "inline";
  expect(RuleTemplateSchema.safeParse(bad).success).toBe(false);
});

test("JSON Schema documents the pipeline and OAuth2 shapes", () => {
  const defs = jsonSchema.$defs;
  expect(defs.mapping.properties.payload.additionalProperties.$ref).toBe("#/$defs/payloadNode");
  expect(defs.fieldPipeline.required).toEqual(["$steps"]);
  expect(defs.fieldStep.else.$ref).toBe("#/$defs/pythonFieldStep");
  expect(Object.keys(defs.pythonFieldStep.properties).sort()).toEqual(["args", "code", "fn", "lib"]);
  expect(Object.keys(defs.destination.properties.auth.properties).sort()).toEqual([
    "audience",
    "clientAuth",
    "clientId",
    "headerName",
    "scope",
    "secretRef",
    "tokenUrl",
    "type"
  ]);
  expect(defs.destination.properties.auth.additionalProperties).toBe(false);
});
