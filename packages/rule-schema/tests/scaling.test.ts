import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ChainRuleTemplateSchema, DestinationSchema } from "../src/index.js";

const jsonSchema = JSON.parse(
  readFileSync(resolve(__dirname, "../schema/rule-template.schema.json"), "utf-8")
);

const destination = {
  type: "http",
  method: "POST",
  url: "https://api.example.com/v1/customers"
};

const chain = {
  id: "rt_scale",
  version: 1,
  name: "scale",
  source: { type: "csv" },
  preprocess: [],
  steps: [{ name: "create", destination }]
};

test("destination quota parses and rejects invalid budgets", () => {
  const quota = { key: "crm-prod", requestsPerSecond: 12.5, burst: 25 };
  expect(DestinationSchema.parse({ ...destination, quota }).quota).toEqual(quota);
  expect(DestinationSchema.parse({ ...destination, quota: {} }).quota).toEqual({});
  for (const bad of [
    { requestsPerSecond: 0 },
    { requestsPerSecond: -1 },
    { burst: 0 },
    { burst: 1.5 },
    { key: "has space" },
    { key: "x".repeat(129) },
    { rps: 10 }
  ]) {
    expect(() => DestinationSchema.parse({ ...destination, quota: bad })).toThrow();
  }
});

test("execution declares row independence with a bounded limit", () => {
  const execution = { rows: "independent", maxParallelRows: 8 };
  expect(ChainRuleTemplateSchema.parse({ ...chain, execution }).execution).toEqual(execution);
  for (const bad of [
    { rows: "parallel" },
    { rows: "independent", maxParallelRows: 0 },
    { rows: "independent", maxParallelRows: 65 },
    { rows: "independent", workers: 4 }
  ]) {
    expect(() => ChainRuleTemplateSchema.parse({ ...chain, execution: bad })).toThrow();
  }
});

test("zod and the JSON Schema agree on scaling fields", () => {
  const exec = jsonSchema.properties.execution;
  expect(exec.properties.rows.enum).toEqual(["sequential", "independent"]);
  expect(exec.properties.maxParallelRows.maximum).toBe(64);
  const quota = jsonSchema.$defs.quota.properties;
  expect(new RegExp(quota.key.pattern).test("crm-prod:eu.1")).toBe(true);
  expect(new RegExp(quota.key.pattern).test("has space")).toBe(false);
  expect(jsonSchema.$defs.destination.properties.quota.$ref).toBe("#/$defs/quota");
});
