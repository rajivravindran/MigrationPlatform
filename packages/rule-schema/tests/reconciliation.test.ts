import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { ReconciliationSchema, RuleTemplateSchema } from "../src/index.js";

const jsonSchema = JSON.parse(readFileSync(resolve(__dirname, "../schema/rule-template.schema.json"), "utf-8"));
const goldenSteps = JSON.parse(readFileSync(resolve(__dirname, "../fixtures/golden_steps.json"), "utf-8"));

test("the golden chain declares a read-only verification that round-trips", () => {
  const parsed = RuleTemplateSchema.parse(goldenSteps);
  expect(parsed.reconciliation?.step).toBe("createContact");
  expect(parsed.reconciliation?.verify?.method).toBe("GET");
  expect(RuleTemplateSchema.parse(JSON.parse(JSON.stringify(parsed)))).toEqual(parsed);
});

test("verification is a read and its fields are closed", () => {
  for (const rec of [
    { verify: { method: "POST", url: "https://x" } },
    { verify: { method: "DELETE", url: "https://x" } },
    { verify: { url: "https://x", body: {} } },
    { verify: { url: "https://x", ratePerSecond: 0 } },
    { verify: { url: "https://x", ratePerSecond: 51 } },
    { idPath: "id" },
    { extra: true }
  ]) {
    expect(() => ReconciliationSchema.parse(rec)).toThrow();
  }
});

test("zod and the JSON Schema agree on verification methods", () => {
  const verify = jsonSchema.$defs.reconciliation.properties.verify.properties;
  expect(verify.method.enum).toEqual(["GET", "HEAD"]);
  expect(ReconciliationSchema.shape.verify.unwrap().shape.method.unwrap().options).toEqual(verify.method.enum);
});
