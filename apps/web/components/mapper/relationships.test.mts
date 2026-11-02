// Designer model: migrated-parent lookups and record identity (R10, ADR 0009).
// Run: node --no-warnings --test components/mapper/relationships.test.mts
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  calls,
  fieldRows,
  identityOf,
  identityProblems,
  inputOf,
  lookupEntities,
  lookupProblems,
  nodeFor,
  sampleInput,
  setIdentity,
  setRowNode,
  templateProblems,
  updateRowSteps,
  withInput,
  type LookupInput,
  type TemplateJson
} from "./model.ts";

const golden: TemplateJson = JSON.parse(
  readFileSync(new URL("../../../../packages/rule-schema/fixtures/golden_relationships.json", import.meta.url), "utf-8")
);

test("lookups load as their own input kind and save back unchanged", () => {
  const rows = fieldRows(calls(golden)[0]);
  const customer = rows.find((r) => r.label === "customerId")!;
  assert.equal(customer.input.kind, "lookup");
  const input = customer.input as LookupInput;
  assert.equal(input.entity, "customer");
  assert.deepEqual(input.key, [{ field: "region" }, { field: "customer_number" }]);
  assert.equal(input.field, "id");
  assert.equal(customer.canHaveSteps, true);
  for (const r of rows) assert.deepEqual(nodeFor(r.input), r.input.kind === "lookup" ? { $lookup: (r.node as { $lookup: unknown }).$lookup } : nodeFor(r.input));

  const country = rows.find((r) => r.label === "billingCountry")!;
  assert.equal((country.input as LookupInput).field, "receipt");
  assert.equal((country.input as LookupInput).path, "$.data.country");
  assert.deepEqual(country.steps, [{ fn: "builtin.upper" }]);
  assert.deepEqual(withInput(country.node, country.input), country.node, "a pipeline on a lookup keeps its steps");

  const reseller = rows.find((r) => r.label === "resellerId")!;
  assert.equal((reseller.input as LookupInput).optional, true);
  const path = rows.find((r) => r.kind === "path")!;
  assert.equal(path.input.kind, "lookup");

  assert.deepEqual(lookupEntities(golden), ["customer", "reseller"]);
  assert.deepEqual(templateProblems(golden), []);
  assert.equal(sampleInput(customer, {}), "id of the migrated customer record");
});

test("a lookup input writes $lookup with only the settings in use", () => {
  const input: LookupInput = { kind: "lookup", entity: "customer", key: [{ field: "customer_number" }], field: "id", optional: false };
  assert.deepEqual(nodeFor(input), { $lookup: { entity: "customer", key: { $from: "customer_number" } } });
  assert.deepEqual(nodeFor({ ...input, field: "receipt", path: "$.data.x", optional: true, key: [{ literal: "eu" }, { field: "n" }] }), {
    $lookup: { entity: "customer", key: [{ $literal: "eu" }, { $from: "n" }], field: "receipt", path: "$.data.x", optional: true }
  });
  assert.deepEqual(inputOf(nodeFor(input)), input);

  // Switching a body value to a lookup and adding steps keeps both.
  let tpl = setRowNode(golden, 0, "body", ["plan"], nodeFor(input));
  const row = fieldRows(calls(tpl)[0]).find((r) => r.label === "plan")!;
  tpl = updateRowSteps(tpl, 0, row, [{ fn: "builtin.trim" }]);
  const node = fieldRows(calls(tpl)[0]).find((r) => r.label === "plan")!.node;
  assert.deepEqual(node, { $lookup: { entity: "customer", key: { $from: "customer_number" } }, $steps: [{ fn: "builtin.trim" }] });
});

test("lookup and identity problems are explained before saving", () => {
  assert.equal(lookupProblems({ kind: "lookup", entity: "", key: [], field: "id", optional: false }).length, 2);
  assert.deepEqual(lookupProblems({ kind: "lookup", entity: "customer", key: [{ field: "a" }], field: "receipt", path: "data", optional: false }), [
    "the receipt path is a JSONPath starting with $"
  ]);
  const bad = setRowNode(golden, 0, "body", ["plan"], { $lookup: { entity: "customer", key: { $from: "nope" } } });
  assert.ok(templateProblems(bad).some((p) => p.includes('"nope"')), "a key field the source lacks");

  const id = identityOf(golden)!;
  assert.deepEqual(id, { entity: "subscription", key: [{ field: "subscription_number" }], step: "createSubscription", idPath: "$.data.id", onDuplicate: "fail" });
  const noPath = setIdentity({ ...golden, reconciliation: undefined }, { ...id, idPath: "" });
  assert.ok(identityProblems(noPath).some((p) => p.includes("JSONPath")));
  const fallback = setIdentity(golden, { ...id, idPath: "" });
  assert.deepEqual(identityProblems(fallback), [], "reconciliation.idPath is the default");
  assert.ok(identityProblems(setIdentity(golden, { ...id, step: "gone" })).some((p) => p.includes('"gone"')));
});

test("a protected body value switched to a parent lookup keeps its Protect step as the last pipeline step", () => {
  const protectedNode = { $crypto: { op: "tokenize", keyRef: "vault", $from: "customer_number" } };
  const lookup: LookupInput = { kind: "lookup", entity: "customer", key: [{ field: "customer_number" }], field: "id", optional: false };
  assert.deepEqual(withInput(protectedNode, lookup), {
    $lookup: { entity: "customer", key: { $from: "customer_number" } },
    $steps: [{ $crypto: { op: "tokenize", keyRef: "vault" } }]
  });
  const row = inputOf({ $lookup: { entity: "customer", key: "C-1" }, $steps: [{ $crypto: { op: "decrypt", keyRef: "k" } }] });
  assert.equal(row.kind, "lookup");
});

test("identity saves only what differs from the defaults and can be removed", () => {
  const id = identityOf(golden)!;
  const next = setIdentity(golden, { ...id, step: "", onDuplicate: "first_wins" });
  assert.deepEqual(next.identity, { entity: "subscription", key: { $from: "subscription_number" }, idPath: "$.data.id", onDuplicate: "first_wins" });
  const removed = setIdentity(golden, null);
  assert.equal("identity" in removed, false);
  assert.equal(identityOf(removed), null);
  assert.deepEqual(setIdentity(golden, id).identity, golden.identity, "loading and saving without changes gives the same JSON");
});
