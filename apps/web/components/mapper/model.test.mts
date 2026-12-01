// Designer model tests (DEF-006, DEF-009, DEF-013, DEF-014).
// Run: npm run test:unit  (node --test with built-in TypeScript type stripping)
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

import {
  addCall,
  appendStep,
  authBlock,
  cryptoKeyRefs,
  cryptoPlaceholder,
  stepKind,
  stepName,
  stepsOf,
  withCrypto,
  authProblems,
  bodyKeyProblem,
  callName,
  calls,
  clone,
  estimateSeconds,
  fieldRows,
  inferType,
  insertStep,
  linkSource,
  unlinkSource,
  libraryRefs,
  moveStep,
  passingRecords,
  patchCall,
  patchDestination,
  removedDestinationKeys,
  renameCall,
  setFieldType,
  setRowNode,
  setSpeed,
  speedOf,
  stepPassCount,
  templateProblems,
  updateRowSteps,
  withInput,
  type PreviewRow,
  type TemplateJson
} from "./model.ts";

const fixture = (name: string): TemplateJson =>
  JSON.parse(readFileSync(new URL(`../../../../packages/rule-schema/fixtures/${name}`, import.meta.url), "utf-8"));

/** Everything the designer does not show, set the way the API or a release would. */
const loaded: TemplateJson = {
  id: "rt_crs",
  version: 4,
  name: "CRS Guest Migration",
  source: { type: "csv", schema: [{ name: "phone", type: "string" }, { name: "last_name", type: "string" }], options: { header: true, delimiter: "," } },
  preprocess: [{ id: "p1", field: "last_name", fn: "builtin.trim" }],
  mapping: {
    payload: {
      profile: { lastName: { $from: "last_name" } },
      contact: { phone: { $from: "phone", $steps: [{ fn: "builtin.trim" }] } },
      source: { $literal: "crs" }
    }
  },
  destination: {
    type: "http",
    method: "POST",
    url: "https://crs.example.test/v1/guests",
    headers: { "X-Tenant": { $literal: "acme" } },
    auth: { type: "bearer", secretRef: "crs_token" },
    idempotencyHeader: "Idempotency-Key",
    quota: { key: "crs-prod", requestsPerSecond: 25 },
    delivery: { mode: "idempotent" },
    futureSetting: { kept: true }
  },
  retry: { maxAttempts: 5, backoff: "exponential" },
  unknownTopLevel: [1, 2, 3]
};

test("load and save without changes gives back identical JSON", () => {
  for (const tpl of [loaded, fixture("golden.json"), fixture("golden_steps.json"), fixture("golden_field_steps.json"), fixture("golden_url_templating.json")]) {
    const before = JSON.stringify(tpl);
    // The designer state is the JSON itself; deriving the saved template is
    // the identity on an unchanged state.
    const state = clone(tpl);
    assert.deepEqual(state, tpl);
    assert.equal(JSON.stringify(state), before, "key order is kept too");
  }
});

test("editing a field keeps auth, idempotency header, quota and unknown keys (DEF-014)", () => {
  const rows = fieldRows(calls(loaded)[0]);
  const last = rows.find((r) => r.label === "profile.lastName")!;
  let next = updateRowSteps(loaded, 0, last, [{ fn: "builtin.uppercase" }]);
  next = patchDestination(next, 0, { url: "https://crs.example.test/v2/guests" });
  const d = calls(next)[0].destination as Record<string, unknown>;
  assert.deepEqual(d.auth, { type: "bearer", secretRef: "crs_token" });
  assert.equal(d.idempotencyHeader, "Idempotency-Key");
  assert.deepEqual(d.quota, { key: "crs-prod", requestsPerSecond: 25 });
  assert.deepEqual(d.delivery, { mode: "idempotent" });
  assert.deepEqual(d.futureSetting, { kept: true });
  assert.deepEqual(d.headers, { "X-Tenant": { $literal: "acme" } });
  assert.equal(d.url, "https://crs.example.test/v2/guests");
  assert.deepEqual(next.retry, loaded.retry);
  assert.deepEqual(next.unknownTopLevel, [1, 2, 3]);
  assert.deepEqual(next.preprocess, loaded.preprocess);
  assert.ok(!("steps" in next), "a single-destination template keeps its shape");
  assert.deepEqual((next.mapping!.payload.profile as Record<string, unknown>).lastName, {
    $from: "last_name",
    $steps: [{ fn: "builtin.uppercase" }]
  });
  assert.deepEqual(removedDestinationKeys(loaded, next), []);
});

test("removing a destination setting is detected before saving", () => {
  const next = patchDestination(loaded, 0, { auth: undefined, quota: undefined });
  assert.deepEqual(removedDestinationKeys(loaded, next), ["main: auth", "main: quota"]);
});

test("pipelines: add, move and remove steps; removing the last step leaves the plain field", () => {
  const phone = fieldRows(calls(loaded)[0]).find((r) => r.label === "contact.phone")!;
  assert.equal(phone.canHaveSteps, true);
  const lib = { lib: { module: "hotel_helpers", version: "1.2.0", function: "normalize_phone" }, args: { default_country: "PT" } };
  let next = updateRowSteps(loaded, 0, phone, [...phone.steps, lib]);
  let row = fieldRows(calls(next)[0]).find((r) => r.label === "contact.phone")!;
  assert.deepEqual(row.steps.map((s) => s.fn ?? s.lib?.function), ["builtin.trim", "normalize_phone"]);
  next = updateRowSteps(next, 0, row, moveStep(row.steps, 1, 0));
  row = fieldRows(calls(next)[0]).find((r) => r.label === "contact.phone")!;
  assert.deepEqual(row.steps.map((s) => s.fn ?? s.lib?.function), ["normalize_phone", "builtin.trim"]);
  assert.deepEqual(libraryRefs(next), [lib.lib]);
  next = updateRowSteps(next, 0, row, []);
  assert.deepEqual((next.mapping!.payload.contact as Record<string, unknown>).phone, { $from: "phone" });
  const literal = fieldRows(calls(loaded)[0]).find((r) => r.label === "source")!;
  assert.equal(literal.canHaveSteps, false);
});

test("changing a field's input keeps its steps; several input fields give a list", () => {
  const node = withInput({ $from: "phone", $steps: [{ fn: "builtin.trim" }] }, { kind: "field", fields: ["first_name", "last_name"] });
  assert.deepEqual(node, { $from: ["first_name", "last_name"], $steps: [{ fn: "builtin.trim" }] });
});

test("body, path, query and header rows can be added and removed", () => {
  let next = setRowNode(loaded, 0, "body", ["stay", "arrival"], { $from: "arrival_date" });
  next = setRowNode(next, 0, "path", ["guestId"], { $from: "phone" });
  next = setRowNode(next, 0, "query", ["region"], { $literal: "eu" });
  const labels = fieldRows(calls(next)[0]).map((r) => r.label);
  assert.ok(labels.includes("stay.arrival") && labels.includes("{guestId}") && labels.includes("?region") && labels.includes("X-Tenant"));
  next = setRowNode(next, 0, "body", ["stay", "arrival"], undefined);
  assert.ok(!("stay" in next.mapping!.payload), "empty parents are removed");
  next = setRowNode(next, 0, "path", ["guestId"], undefined);
  assert.ok(!("pathParams" in (next.destination as Record<string, unknown>)));
  assert.equal(bodyKeyProblem(["contact"], calls(next)[0]), '"contact" and "contact.phone" can\'t both be body fields: one would contain the other.');
  assert.equal(bodyKeyProblem(["contact", "email"], calls(next)[0]), null);
});

test("calls: a second call moves the template to the chain shape and keeps the first call's settings", () => {
  let next = addCall(loaded, "createReservation");
  assert.equal(calls(next).length, 2);
  assert.ok(!("mapping" in next) && !("destination" in next));
  assert.deepEqual(calls(next)[0].destination, loaded.destination);
  next = renameCall(next, 0, "createGuest");
  next = patchCall(next, 0, { onFailure: "continue" });
  assert.equal(callName(calls(next)[0]), "createGuest");
  assert.equal(calls(next)[0].onFailure, "continue");
  const single = renameCall(loaded, 0, "createGuest");
  assert.equal(calls(single).length, 1);
  assert.equal(callName(calls(single)[0]), "createGuest");
});

test("speed: new setting writes execution.rows and maxParallelRows, keeping other keys (DEF-009)", () => {
  const tpl = { ...loaded, execution: { rows: "sequential", custom: 1 } } as TemplateJson;
  const on = setSpeed(tpl, { independent: true, maxParallelRows: 100 });
  assert.deepEqual(on.execution, { rows: "independent", custom: 1, maxParallelRows: 64 });
  assert.deepEqual(speedOf(on), { independent: true, maxParallelRows: 64 });
  const off = setSpeed(on, { independent: false, maxParallelRows: 16 });
  assert.deepEqual(off.execution, { rows: "sequential", custom: 1 });
  // 20,000 records, one call: sequential is ~5/s, 16 in parallel hits the 50/s quota.
  assert.equal(Math.round(estimateSeconds(20000, 1, { independent: false, maxParallelRows: 16 }, 50)), 4000);
  assert.equal(Math.round(estimateSeconds(20000, 1, { independent: true, maxParallelRows: 16 }, 50)), 400);
});

test("auth blocks keep only the keys their type uses (DEF-013)", () => {
  assert.equal(authBlock({ type: "none", secretRef: "x" }), undefined);
  assert.deepEqual(authBlock({ type: "api_key", secretRef: "k", headerName: "X-Key", tokenUrl: "https://x" }), {
    type: "api_key",
    secretRef: "k",
    headerName: "X-Key"
  });
  assert.deepEqual(
    authBlock({ type: "oauth2_client", secretRef: "s", tokenUrl: "https://id/token", clientId: "c", scope: "w", audience: " " }),
    { type: "oauth2_client", secretRef: "s", tokenUrl: "https://id/token", clientId: "c", scope: "w" }
  );
  assert.deepEqual(authProblems({ type: "oauth2_client", secretRef: "s" }), [
    "Token URL must be an absolute http(s) URL without a user or password.",
    "Client ID is required."
  ]);
  assert.deepEqual(authBlock({ type: "oauth2_client", secretRef: "s", tokenUrl: "https://id/token", clientId: "c", clientAuth: "post" }).clientAuth, "post");
  const incomplete = patchDestination(loaded, 0, { auth: { type: "oauth2_client", secretRef: "s" } });
  assert.ok(templateProblems(incomplete).some((p) => p.includes("Token URL")), "an incomplete auth block blocks saving");
});

test("sample type inference keeps phone numbers and padded codes as text (DEF-007)", () => {
  assert.equal(inferType(["+351912345678", "+819012345678"]), "string");
  assert.equal(inferType(["007", "012"]), "string");
  assert.equal(inferType(["5551234567"]), "string");
  assert.equal(inferType(["1", "22", "-3"]), "integer");
  assert.equal(inferType(["2026-11-14"]), "datetime");
  const next = setFieldType(loaded, "phone", "integer");
  assert.equal(next.source.schema![0].type, "integer");
  assert.deepEqual(next.source.options, loaded.source.options);
});

test("preview traces give per-step pass counts", () => {
  const rows: PreviewRow[] = [
    { index: 0, input: {}, steps: [{ step: "main", payload: {}, traces: [{ location: "contact.phone", input: "1", output: "+1", steps: [{ value: "1" }, { value: "+1" }] }] }] },
    { index: 1, input: {}, steps: [{ step: "main", payload: {}, errors: [{ kind: "python", location: "contact.phone", error: "x" }], traces: [{ location: "contact.phone", input: "n/a", output: null, error: "step 2", steps: [{ value: "n/a" }, { error: "no digits" }] }] }] }
  ];
  assert.deepEqual(stepPassCount(rows, "main", ["contact", "phone"], 0), { pass: 2, total: 2 });
  assert.deepEqual(stepPassCount(rows, "main", ["contact", "phone"], 1), { pass: 1, total: 2 });
  assert.deepEqual(passingRecords(rows), { pass: 1, total: 2 });
});

test("template problems name the row, the call and the missing source field", async () => {
  const { templateProblems, applySampleColumns, stepKind, stepName, sampleInput, stepValues } = await import("./model.ts");
  assert.deepEqual(templateProblems(loaded), []);
  let bad = applySampleColumns(loaded, [{ name: "phone", type: "string" }], "json");
  assert.equal(bad.source.type, "json");
  assert.deepEqual(bad.source.options, {});
  bad = patchDestination(bad, 0, { url: "localhost/x" });
  bad = updateRowSteps(bad, 0, fieldRows(calls(bad)[0]).find((r) => r.label === "contact.phone")!, [{ fn: "python", code: " " }]);
  assert.deepEqual(templateProblems(bad), [
    "The destination needs an absolute http(s) URL.",
    'profile.lastName reads "last_name", which the source does not have.',
    "contact.phone: step 1 (Python) has no code."
  ]);
  const lib = { lib: { module: "m", version: "1", function: "f" } };
  assert.equal(stepKind(lib), "library");
  assert.equal(stepKind({ fn: "python", code: "result = 1" }), "python");
  assert.equal(stepName(lib), "f");
  assert.equal(stepName({ fn: "builtin.date_format" }), "date format");
  assert.equal(stepName({ fn: "builtin.trim" }, (fn) => (fn === "builtin.trim" ? "Trim spaces" : undefined)), "Trim spaces");
  const row = fieldRows(calls(loaded)[0]).find((r) => r.label === "contact.phone")!;
  assert.equal(sampleInput(row, { phone: "+351" }), "+351");
  const trace = { location: "contact.phone", input: " a ", output: "A", steps: [{ value: "a" }, { error: "boom" }] };
  assert.deepEqual(stepValues(trace, 0), { before: " a ", after: "a", error: undefined, ran: true });
  assert.deepEqual(stepValues(trace, 1), { before: "a", after: undefined, error: "boom", ran: true });
  assert.deepEqual(stepValues(trace, 2), { before: undefined, after: undefined, ran: false });
});

test("an AI suggestion replaces mappings but keeps destination settings (DEF-014)", async () => {
  const { applySuggestion } = await import("./model.ts");
  const suggestion = {
    source: { type: "csv", schema: [{ name: "phone", type: "string" }, { name: "email", type: "string" }] },
    mapping: { payload: { email: { $from: "email" } } },
    destination: { type: "http", method: "PUT", url: "https://new.example.test/v1/guests" }
  } as TemplateJson;
  const next = applySuggestion(loaded, suggestion);
  assert.deepEqual(next.mapping, { payload: { email: { $from: "email" } } });
  const d = next.destination as Record<string, unknown>;
  assert.equal(d.url, "https://new.example.test/v1/guests");
  assert.equal(d.method, "PUT");
  assert.deepEqual(d.auth, { type: "bearer", secretRef: "crs_token" });
  assert.deepEqual(d.quota, { key: "crs-prod", requestsPerSecond: 25 });
  assert.deepEqual(next.source.schema!.map((f) => f.name), ["phone", "email"]);
  assert.deepEqual(next.unknownTopLevel, [1, 2, 3]);
});

/* ------------------------------------------------- $crypto (BL-005) */

test("the crypto golden fixture loads and saves unchanged", () => {
  const tpl = fixture("golden_crypto.json");
  const before = clone(tpl);
  const rows = fieldRows(calls(tpl)[0]);
  const aadhaar = rows.find((r) => r.label === "aadhaar")!;
  assert.deepEqual(aadhaar.input, { kind: "field", fields: ["aadhaar"] });
  assert.deepEqual(aadhaar.steps, [{ $crypto: { op: "encrypt", keyRef: "pii-field-key", alg: "aes-gcm" } }]);
  assert.equal(aadhaar.canHaveSteps, true);
  const mrn = rows.find((r) => r.label === "mrn")!;
  assert.deepEqual(mrn.steps.map(stepKind), ["builtin", "crypto"]);
  assert.equal(stepName(mrn.steps[1]), "Tokenize · mrn-vault");
  const link = fieldRows(calls(tpl)[1]);
  const account = link.find((r) => r.label === "{accountId}")!;
  assert.deepEqual(account.input, { kind: "response", step: "register", path: "$.encryptedId" });
  assert.equal(account.steps[0].$crypto?.op, "decrypt");
  assert.deepEqual(templateProblems(tpl), []);
  assert.deepEqual(cryptoKeyRefs(tpl), ["mrn-vault", "partner-wrap", "pii-field-key"]);
  assert.deepEqual(tpl, before, "reading never changes the template");
});

test("editing a standalone crypto value keeps the protection", () => {
  const node = { $crypto: { op: "encrypt", keyRef: "k", $from: "aadhaar" } };
  assert.deepEqual(withInput(node, { kind: "field", fields: ["pan"] }), { $crypto: { op: "encrypt", keyRef: "k", $from: "pan" } });
  assert.deepEqual(withInput(node, { kind: "response", step: "a", path: "$.c" }), {
    $crypto: { op: "encrypt", keyRef: "k", $fromResponse: "a", path: "$.c" }
  });
  // Adding a step turns it into the equivalent pipeline, Protect last.
  const steps = appendStep(stepsOf(node), { fn: "builtin.trim" });
  assert.deepEqual(steps, [{ fn: "builtin.trim" }, { $crypto: { op: "encrypt", keyRef: "k" } }]);
  let tpl = { source: { type: "csv", schema: [{ name: "aadhaar", type: "string" }] }, mapping: { payload: { a: node } }, destination: { type: "http", method: "POST", url: "https://x" } } as TemplateJson;
  const row = fieldRows(calls(tpl)[0])[0];
  tpl = updateRowSteps(tpl, 0, row, steps);
  assert.deepEqual(tpl.mapping!.payload.a, { $from: "aadhaar", $steps: steps });
  // Removing the last step leaves the plain input.
  const plain = updateRowSteps(tpl, 0, fieldRows(calls(tpl)[0])[0], []);
  assert.deepEqual(plain.mapping!.payload.a, { $from: "aadhaar" });
});

test("Protect steps go last and replace each other", () => {
  const enc = { $crypto: { op: "encrypt" as const, keyRef: "k" } };
  const tok = { $crypto: { op: "tokenize" as const, keyRef: "v" } };
  assert.deepEqual(appendStep([{ fn: "builtin.trim" }, enc], { fn: "builtin.uppercase" }), [{ fn: "builtin.trim" }, { fn: "builtin.uppercase" }, enc]);
  assert.deepEqual(appendStep([{ fn: "builtin.trim" }, enc], tok), [{ fn: "builtin.trim" }, tok]);
});

test("path, query and header values are protected in place", () => {
  const plain = { $fromResponse: "register", path: "$.encryptedId" };
  const spec = { op: "decrypt" as const, keyRef: "partner-wrap", persistDecrypted: true };
  const node = withCrypto(plain, spec);
  assert.deepEqual(node, { $crypto: { ...spec, $fromResponse: "register", path: "$.encryptedId" } });
  assert.deepEqual(withCrypto(node, { op: "decrypt", keyRef: "other" }), { $crypto: { op: "decrypt", keyRef: "other", $fromResponse: "register", path: "$.encryptedId" } });
  assert.deepEqual(withCrypto(node, undefined), plain);
  assert.deepEqual(withCrypto({ $literal: "x" }, spec), { $literal: "x" }, "a fixed value cannot be protected");
});

test("problems name a Protect step without a key or not last", () => {
  const tpl = {
    source: { type: "csv", schema: [{ name: "a", type: "string" }] },
    mapping: { payload: { a: { $from: "a", $steps: [{ $crypto: { op: "encrypt", keyRef: "" } }, { fn: "builtin.trim" }] } } },
    destination: { type: "http", method: "POST", url: "https://x" }
  } as TemplateJson;
  const problems = templateProblems(tpl);
  assert.ok(problems.some((p) => p.includes("has no data key")), problems.join("; "));
  assert.ok(problems.some((p) => p.includes("must be the last step")), problems.join("; "));
  assert.equal(cryptoPlaceholder({ op: "tokenize", keyRef: "mrn-vault" }), "<tokenized with mrn-vault>");
});

/* ------------------------------------------------ Links view edits */

const linksTpl = (): TemplateJson =>
  ({
    source: { type: "csv", schema: ["email", "first_name", "last_name", "phone"].map((name) => ({ name, type: "string" })) },
    mapping: {
      payload: {
        contact: { email: { $from: "email", $steps: [{ fn: "builtin.trim" }, { fn: "builtin.lowercase" }] } },
        display_name: { $from: ["first_name", "last_name"], $steps: [{ fn: "builtin.join", args: { separator: " " } }] },
        source: { $literal: "crs" }
      }
    },
    destination: { type: "http", method: "POST", url: "https://x", headers: { "X-Tenant": "acme" }, auth: { type: "bearer", secretRef: "t" } }
  }) as TemplateJson;
const rowOf = (tpl: TemplateJson, label: string) => fieldRows(calls(tpl)[0]).find((r) => r.label === label)!;

test("links: linking a field replaces a single input and keeps the steps", () => {
  const tpl = linksTpl();
  const { tpl: next, outcome } = linkSource(tpl, 0, rowOf(tpl, "contact.email"), { kind: "field", field: "phone" });
  assert.equal(outcome, "replaced");
  assert.deepEqual((next.mapping!.payload.contact as Record<string, unknown>).email, {
    $from: "phone",
    $steps: [{ fn: "builtin.trim" }, { fn: "builtin.lowercase" }]
  });
  // The same link again changes nothing.
  const again = linkSource(next, 0, rowOf(next, "contact.email"), { kind: "field", field: "phone" });
  assert.equal(again.outcome, "unchanged");
  assert.equal(again.tpl, next);
  // Settings the view does not touch are kept.
  assert.deepEqual(calls(next)[0].destination, calls(tpl)[0].destination);
});

test("links: one source feeds several destinations (fan-out)", () => {
  let tpl = linksTpl();
  tpl = linkSource(tpl, 0, rowOf(tpl, "source"), { kind: "field", field: "email" }).tpl;
  tpl = linkSource(tpl, 0, rowOf(tpl, "X-Tenant"), { kind: "field", field: "email" }).tpl;
  const readers = fieldRows(calls(tpl)[0]).filter((r) => r.input.kind === "field" && r.input.fields.includes("email"));
  assert.deepEqual(readers.map((r) => r.label), ["contact.email", "source", "X-Tenant"]);
  assert.deepEqual(tpl.mapping!.payload.source, { $from: "email" }, "a fixed value becomes a direct mapping");
  assert.deepEqual((calls(tpl)[0].destination as Record<string, unknown>).headers, { "X-Tenant": { $from: "email" } });
});

test("links: a value combining several fields gains one more; Shift adds to a single field", () => {
  let tpl = linksTpl();
  let r = linkSource(tpl, 0, rowOf(tpl, "display_name"), { kind: "field", field: "email" });
  assert.equal(r.outcome, "added");
  assert.deepEqual(r.tpl.mapping!.payload.display_name, {
    $from: ["first_name", "last_name", "email"],
    $steps: [{ fn: "builtin.join", args: { separator: " " } }]
  });
  assert.equal(linkSource(r.tpl, 0, rowOf(r.tpl, "display_name"), { kind: "field", field: "first_name" }).outcome, "unchanged");
  r = linkSource(tpl, 0, rowOf(tpl, "contact.email"), { kind: "field", field: "phone" }, true);
  assert.equal(r.outcome, "added");
  assert.deepEqual(((r.tpl.mapping!.payload.contact as Record<string, unknown>).email as Record<string, unknown>).$from, ["email", "phone"]);
  // Headers take a single input: Shift still replaces.
  tpl = linkSource(tpl, 0, rowOf(tpl, "X-Tenant"), { kind: "field", field: "phone" }, true).tpl;
  assert.deepEqual((calls(tpl)[0].destination as Record<string, unknown>).headers, { "X-Tenant": { $from: "phone" } });
});

test("links: a prior call's response can be linked", () => {
  const tpl = linksTpl();
  const { tpl: next, outcome } = linkSource(tpl, 0, rowOf(tpl, "contact.email"), { kind: "response", step: "lookup", path: "$.email" });
  assert.equal(outcome, "replaced");
  assert.deepEqual((next.mapping!.payload.contact as Record<string, unknown>).email, {
    $fromResponse: "lookup",
    path: "$.email",
    $steps: [{ fn: "builtin.trim" }, { fn: "builtin.lowercase" }]
  });
});

test("links: removing a link stops sending the value (steps too); one of several fields drops only that field", () => {
  const tpl = linksTpl();
  const gone = unlinkSource(tpl, 0, rowOf(tpl, "contact.email"));
  assert.ok(!("contact" in gone.mapping!.payload), "the value and its steps are removed");
  const one = unlinkSource(tpl, 0, rowOf(tpl, "display_name"), "first_name");
  assert.deepEqual(one.mapping!.payload.display_name, { $from: ["last_name"], $steps: [{ fn: "builtin.join", args: { separator: " " } }] }, "the list shape is kept for the steps");
  const header = unlinkSource(tpl, 0, rowOf(tpl, "X-Tenant"));
  assert.ok(!("headers" in (calls(header)[0].destination as Record<string, unknown>)));
  assert.deepEqual((calls(header)[0].destination as Record<string, unknown>).auth, { type: "bearer", secretRef: "t" });
});

test("links: a step added on a link goes at that point; Protect stays last", () => {
  const trim = { fn: "builtin.trim" };
  const lower = { fn: "builtin.lowercase" };
  const upper = { fn: "builtin.uppercase" };
  const enc = { $crypto: { op: "encrypt" as const, keyRef: "k" } };
  assert.deepEqual(insertStep([trim, lower], 0, upper), [upper, trim, lower]);
  assert.deepEqual(insertStep([trim, lower], 1, upper), [trim, upper, lower]);
  assert.deepEqual(insertStep([trim, lower], 2, upper), [trim, lower, upper]);
  assert.deepEqual(insertStep([], 0, upper), [upper]);
  assert.deepEqual(insertStep([trim, enc], 2, upper), [trim, upper, enc], "after a Protect step means just before it");
  assert.deepEqual(insertStep([trim, lower], 0, enc), [trim, lower, enc]);
  const tpl = linksTpl();
  const row = rowOf(tpl, "contact.email");
  const next = updateRowSteps(tpl, 0, row, insertStep(row.steps, 1, upper));
  assert.deepEqual(((next.mapping!.payload.contact as Record<string, unknown>).email as Record<string, unknown>).$steps, [trim, upper, lower]);
});

test("links: loading and saving without edits gives back the same JSON", () => {
  for (const tpl of [linksTpl(), loaded, fixture("golden_field_steps.json"), fixture("golden_steps.json")]) {
    const before = JSON.stringify(tpl);
    // Linking a value to what it already reads is a no-op on the JSON.
    for (const [i, call] of calls(tpl).entries()) {
      for (const row of fieldRows(call)) {
        if (row.input.kind !== "field" || row.input.fields.length !== 1) continue;
        const r = linkSource(tpl, i, row, { kind: "field", field: row.input.fields[0] });
        assert.equal(r.outcome, "unchanged");
        assert.equal(JSON.stringify(r.tpl), before);
      }
    }
    assert.equal(JSON.stringify(clone(tpl)), before);
  }
});
