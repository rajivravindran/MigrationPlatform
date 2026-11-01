/**
 * Regression tests for the designer's save path (DEF-014): loading a template
 * into the canvas and saving it back must keep every destination setting the
 * designer does not show. Run with `npm test` (Node's built-in test runner).
 */
import assert from "node:assert/strict";
import { test } from "node:test";

import type { StepUI } from "../components/mapper/types.ts";
import {
  authProblem,
  deriveStepJson,
  describeExtras,
  initSrcNodes,
  initStepUI,
  probeDestination,
  schemaSteps,
  type StepDef,
  type TemplateSchema
} from "./template-json.ts";

const ORIGINAL: TemplateSchema = {
  id: "rt_1",
  version: 1,
  name: "CRM contacts",
  source: { type: "csv", schema: [{ name: "email", type: "string" }, { name: "id", type: "string" }], options: { header: true } },
  preprocess: [],
  steps: [
    {
      name: "create",
      description: "Create the contact",
      mapping: { payload: { email: { $from: "email" }, data: { externalId: { $from: "id" } } } },
      destination: {
        type: "http",
        method: "POST",
        url: "https://api.example.com/v1/contacts/{tenant}",
        pathParams: { tenant: { $from: "id" } },
        queryParams: { region: { $from: "id" } },
        headers: { "X-Tenant": { $from: "id" } },
        auth: { type: "bearer", secretRef: "crm_token" },
        idempotencyKey: { $from: "id" },
        idempotencyHeader: "Idempotency-Key",
        quota: { key: "crm-prod", requestsPerSecond: 12.5, concurrency: 4 },
        delivery: { mode: "lookup", lookup: { method: "GET", url: "https://api.example.com/v1/contacts", queryParams: { external_id: { $from: "id" } } } }
      }
    },
    {
      name: "tag",
      mapping: { payload: { contactId: { $fromResponse: "create", path: "$.id" } } },
      destination: {
        type: "http",
        method: "POST",
        url: "https://api.example.com/v1/tags",
        auth: {
          type: "oauth2_client",
          tokenUrl: "https://login.example.com/oauth/token",
          clientId: "migration-platform",
          secretRef: "crm_client_secret",
          scope: "contacts.write",
          clientAuth: "post"
        }
      },
      onFailure: "continue"
    }
  ]
};

function roundTrip(schema: TemplateSchema): StepDef[] {
  const src = initSrcNodes(schema).length;
  return schemaSteps(schema).map((s) => deriveStepJson(initStepUI(s, src)));
}

test("load then save without changes reproduces every destination setting", () => {
  assert.deepEqual(roundTrip(ORIGINAL), ORIGINAL.steps);
});

test("moving a field keeps auth, idempotency header and quota (DEF-014 acceptance 1)", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![0], src);
  // Re-map the body field "email" from the "id" column instead.
  const moved: StepUI = {
    ...ui,
    edges: ui.edges.map((e) => (e.target === "dst:email" ? { ...e, source: "src:id" } : e))
  };
  const saved = deriveStepJson(moved);
  const d = saved.destination;
  assert.deepEqual(saved.mapping, { payload: { email: { $from: "id" }, data: { externalId: { $from: "id" } } } });
  assert.deepEqual(d.auth, { type: "bearer", secretRef: "crm_token" });
  assert.equal(d.idempotencyHeader, "Idempotency-Key");
  assert.deepEqual(d.idempotencyKey, { $from: "id" });
  assert.deepEqual(d.quota, { key: "crm-prod", requestsPerSecond: 12.5, concurrency: 4 });
  assert.deepEqual(d.delivery, ORIGINAL.steps![0].destination.delivery);
  assert.equal(saved.description, "Create the contact");
});

test("the designer's own edits win over the loaded values", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![0], src);
  const edited: StepUI = { ...ui, method: "PUT", url: "https://api.example.com/v2/contacts", auth: { type: "api_key", secretRef: "crm_key", headerName: "X-API-Key" } };
  const d = deriveStepJson(edited).destination;
  assert.equal(d.method, "PUT");
  assert.equal(d.url, "https://api.example.com/v2/contacts");
  assert.deepEqual(d.auth, { type: "api_key", secretRef: "crm_key", headerName: "X-API-Key" });
  assert.equal(d.quota !== undefined, true, "quota is still there");
});

test("removing authentication explicitly drops only auth", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![0], src);
  const { auth: _removed, ...noAuth } = ui;
  const d = deriveStepJson(noAuth).destination;
  assert.equal("auth" in d, false);
  assert.equal(d.idempotencyHeader, "Idempotency-Key");
});

test("oauth2 fields round-trip and empty optional fields are not written", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![1], src);
  assert.equal(ui.auth?.type, "oauth2_client");
  assert.equal(ui.auth?.clientAuth, "post");
  const saved = deriveStepJson({ ...ui, auth: { ...ui.auth!, audience: "  " } });
  assert.deepEqual(saved.destination.auth, ORIGINAL.steps![1].destination.auth);
  assert.equal(saved.onFailure, "continue");
});

test("legacy single-destination templates keep their settings as step main", () => {
  const legacy: TemplateSchema = {
    source: { type: "csv", schema: [{ name: "id", type: "string" }] },
    mapping: { payload: { id: { $from: "id" } } },
    destination: {
      type: "http",
      method: "POST",
      url: "https://api.example.com/v1/items",
      auth: { type: "basic", secretRef: "pms_basic" },
      idempotencyHeader: "X-Request-Id"
    }
  };
  const [main] = roundTrip(legacy);
  assert.equal(main.name, "main");
  assert.deepEqual(main.destination, legacy.destination);
});

test("authProblem explains what an auth block still needs", () => {
  assert.equal(authProblem(undefined), null);
  assert.match(authProblem({ type: "bearer" }) ?? "", /credential/);
  assert.equal(authProblem({ type: "bearer", secretRef: "t" }), null);
  assert.match(authProblem({ type: "oauth2_client", secretRef: "s" }) ?? "", /token URL/);
  assert.match(authProblem({ type: "oauth2_client", secretRef: "s", tokenUrl: "ftp://x" }) ?? "", /http/);
  assert.match(authProblem({ type: "oauth2_client", secretRef: "s", tokenUrl: "https://idp/t" }) ?? "", /client ID/);
  assert.equal(authProblem({ type: "oauth2_client", secretRef: "s", tokenUrl: "https://idp/t", clientId: "c" }), null);
});

test("test-connection probe carries auth and static headers only", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![0], src);
  ui.nodes.push({ id: "hdr:X-Static", type: "field", position: { x: 0, y: 0 }, data: { label: "X-Static", kind: "hdr", fieldName: "X-Static" } });
  const probe = probeDestination(ui);
  assert.equal(probe.url, ORIGINAL.steps![0].destination.url);
  assert.deepEqual(probe.auth, { type: "bearer", secretRef: "crm_token" });
  // "X-Tenant" is mapped per row ($from) and "X-Static" has no value: neither is sent.
  assert.equal(probe.headers, undefined);
});

test("describeExtras names what a save keeps", () => {
  const src = initSrcNodes(ORIGINAL).length;
  const ui = initStepUI(ORIGINAL.steps![0], src);
  assert.deepEqual(describeExtras(ui.destinationExtras), [
    "idempotencyKey",
    "idempotencyHeader (Idempotency-Key)",
    "quota (crm-prod, 12.5 req/s, 4 in flight)",
    "delivery (lookup)"
  ]);
});
