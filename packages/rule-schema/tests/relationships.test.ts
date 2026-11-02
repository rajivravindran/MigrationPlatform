import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { IdentitySchema, LookupExprSchema, RuleTemplateSchema, ValueExprSchema } from "../src/index.js";

const jsonSchema = JSON.parse(readFileSync(resolve(__dirname, "../schema/rule-template.schema.json"), "utf-8"));
const golden = JSON.parse(readFileSync(resolve(__dirname, "../fixtures/golden_relationships.json"), "utf-8"));

test("the relationships golden template parses and round-trips", () => {
  const parsed = RuleTemplateSchema.parse(golden);
  expect(parsed.identity?.entity).toBe("subscription");
  expect(parsed.identity?.onDuplicate).toBe("fail");
  expect(RuleTemplateSchema.parse(JSON.parse(JSON.stringify(parsed)))).toEqual(parsed);
});

test("$lookup is a value expression for paths, queries, headers and compare", () => {
  expect(ValueExprSchema.parse({ $lookup: { entity: "customer", key: { $from: "customer_number" } } })).toBeTruthy();
  expect(ValueExprSchema.parse({ $lookup: { entity: "customer", key: [{ $literal: "eu" }, { $from: "n" }], optional: true } })).toBeTruthy();
});

test("lookups and identities are closed and read keys from the source only", () => {
  for (const body of [
    { entity: "customer" },
    { entity: "9customer", key: "x" },
    { entity: "customer", key: { $fromResponse: "a", path: "$.id" } },
    { entity: "customer", key: { $py: "row['id']" } },
    { entity: "customer", key: "x", field: "name" },
    { entity: "customer", key: "x", path: "$.a" },
    { entity: "customer", key: "x", optional: "yes" },
    { entity: "customer", key: "x", extra: 1 },
    { entity: "customer", key: [] }
  ]) {
    expect(LookupExprSchema.safeParse({ $lookup: body }).success).toBe(false);
  }
  expect(IdentitySchema.safeParse({ entity: "customer", key: { $from: "n" }, onDuplicate: "random" }).success).toBe(false);
  expect(IdentitySchema.safeParse({ entity: "customer", key: { $from: "n" }, idPath: "id" }).success).toBe(false);
  expect(IdentitySchema.safeParse({ entity: "customer", key: { $from: "n" }, idPath: "$.id", onDuplicate: "first_wins" }).success).toBe(true);
});

test("a payload $lookup is checked, and a pipeline has one input", () => {
  const withPayload = (payload: unknown) => ({ ...golden, steps: [{ ...golden.steps[0], mapping: { payload } }] });
  expect(RuleTemplateSchema.safeParse(withPayload({ p: { $lookup: { entity: "customer", key: "x", field: "name" } } })).success).toBe(false);
  expect(
    RuleTemplateSchema.safeParse(withPayload({ p: { $from: "a", $lookup: { entity: "customer", key: "x" }, $steps: [] } })).success
  ).toBe(false);
  expect(RuleTemplateSchema.safeParse(withPayload({ p: { $lookup: { entity: "customer", key: "x" }, $steps: [{ fn: "builtin.trim" }] } })).success).toBe(true);
});

test("$lookup and $crypto combine only as a pipeline ending in the $crypto step", () => {
  const withPayload = (payload: unknown) => ({ ...golden, steps: [{ ...golden.steps[0], mapping: { payload } }] });
  const pipeline = {
    $lookup: { entity: "customer", key: { $from: "customer_number" }, field: "receipt", path: "$.data.countryEnc" },
    $steps: [{ $crypto: { op: "decrypt", keyRef: "partner-wrap" } }]
  };
  expect(RuleTemplateSchema.safeParse(withPayload({ country: pipeline })).success).toBe(true);
  const standalone = { $crypto: { op: "encrypt", keyRef: "pii", $lookup: { entity: "customer", key: "x" } } };
  expect(RuleTemplateSchema.safeParse(withPayload({ x: standalone })).success).toBe(false);
  const cryptoKey = { $lookup: { entity: "customer", key: { $crypto: { op: "encrypt", keyRef: "pii", $from: "a" } } } };
  expect(RuleTemplateSchema.safeParse(withPayload({ x: cryptoKey })).success).toBe(false);
  expect(Object.keys(jsonSchema.$defs.fieldPipeline.properties)).toContain("$lookup");
});

test("zod and the JSON Schema agree on the duplicate policies and lookup fields", () => {
  expect(jsonSchema.$defs.identity.properties.onDuplicate.enum).toEqual(["fail", "first_wins", "latest_wins"]);
  expect(jsonSchema.$defs.lookupBody.properties.field.enum).toEqual(["id", "receipt"]);
  expect(Object.keys(jsonSchema.$defs.lookupBody.properties).sort()).toEqual(["entity", "field", "key", "optional", "path"]);
  expect(jsonSchema.properties.identity.$ref).toBe("#/$defs/identity");
});
