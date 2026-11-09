import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { CryptoNodeSchema, CryptoStepSchema, FieldPipelineSchema, RuleTemplateSchema, ValueExprSchema, isCryptoStep, templateSteps } from "../src/index.js";

const fixture = JSON.parse(readFileSync(resolve(__dirname, "../fixtures/golden_crypto.json"), "utf-8"));
const jsonSchema = JSON.parse(readFileSync(resolve(__dirname, "../schema/rule-template.schema.json"), "utf-8"));

test("crypto fixture parses and round-trips", () => {
  const parsed = RuleTemplateSchema.parse(fixture);
  const steps = templateSteps(parsed);
  const payload = steps[0].mapping!.payload as Record<string, any>;
  expect(payload.aadhaar.$crypto).toEqual({ op: "encrypt", keyRef: "pii-field-key", alg: "aes-gcm", $from: "aadhaar" });
  expect(isCryptoStep(payload.mrn.$steps[1])).toBe(true);
  expect(isCryptoStep(payload.mrn.$steps[0])).toBe(false);
  expect(steps[1].destination.pathParams!.accountId).toEqual({
    $crypto: { op: "decrypt", keyRef: "partner-wrap", $fromResponse: "register", path: "$.encryptedId" }
  });
  expect(RuleTemplateSchema.parse(JSON.parse(JSON.stringify(parsed)))).toEqual(parsed);
});

test.each([
  [{ $crypto: { op: "hash", keyRef: "k", $from: "a" } }],
  [{ $crypto: { op: "encrypt", $from: "a" } }],
  [{ $crypto: { op: "encrypt", keyRef: "../k", $from: "a" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k", $from: "a", $fromResponse: "s", path: "$.x" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k", $fromResponse: "s" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k", alg: "rsa", $from: "a" } }],
  [{ $crypto: { op: "tokenize", keyRef: "k", format: "digits", $from: "a" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k", $from: "a", persistDecrypted: "yes" } }],
  [{ $crypto: { op: "encrypt", keyRef: "k", $from: "a" }, extra: 1 }]
])("rejects invalid standalone crypto node %#", (node) => {
  expect(CryptoNodeSchema.safeParse(node).success).toBe(false);
  expect(ValueExprSchema.safeParse(node).success).toBe(false);
  const bad = JSON.parse(JSON.stringify(fixture));
  bad.steps[0].mapping.payload.bad = node;
  expect(RuleTemplateSchema.safeParse(bad).success).toBe(false);
  const badParam = JSON.parse(JSON.stringify(fixture));
  badParam.steps[1].destination.pathParams.accountId = node;
  expect(RuleTemplateSchema.safeParse(badParam).success).toBe(false);
});

test("a crypto pipeline step takes the pipeline value and comes last", () => {
  expect(CryptoStepSchema.safeParse({ $crypto: { op: "encrypt", keyRef: "k" } }).success).toBe(true);
  expect(CryptoStepSchema.safeParse({ $crypto: { op: "encrypt", keyRef: "k", $from: "a" } }).success).toBe(false);
  expect(FieldPipelineSchema.safeParse({ $from: "a", $steps: [{ fn: "builtin.trim" }, { $crypto: { op: "encrypt", keyRef: "k" } }] }).success).toBe(true);
  const notLast = { $from: "a", $steps: [{ $crypto: { op: "encrypt", keyRef: "k" } }, { fn: "builtin.trim" }] };
  expect(FieldPipelineSchema.safeParse(notLast).success).toBe(false);
  const bad = JSON.parse(JSON.stringify(fixture));
  bad.steps[0].mapping.payload.mrn = notLast;
  expect(RuleTemplateSchema.safeParse(bad).success).toBe(false);
});

test("$literal data is never read as a crypto node", () => {
  const ok = JSON.parse(JSON.stringify(fixture));
  ok.steps[0].mapping.payload.raw = { $literal: { $crypto: "not a step" } };
  expect(RuleTemplateSchema.safeParse(ok).success).toBe(true);
});

test("JSON Schema documents the crypto shapes", () => {
  const defs = jsonSchema.$defs;
  expect(Object.keys(defs.cryptoSpec.properties).sort()).toEqual(["$from", "$fromResponse", "alg", "format", "keyRef", "op", "path", "persistDecrypted"]);
  expect(defs.cryptoSpec.properties.op.enum).toEqual(["encrypt", "decrypt", "tokenize", "detokenize"]);
  expect(defs.cryptoSpec.additionalProperties).toBe(false);
  expect(defs.fieldStep.then.$ref).toBe("#/$defs/cryptoStep");
  expect(defs.valueExpr.anyOf.some((a: any) => a.$ref === "#/$defs/cryptoNode")).toBe(true);
  expect(defs.payloadNode.else.else.then.$ref).toBe("#/$defs/cryptoNode");
});
