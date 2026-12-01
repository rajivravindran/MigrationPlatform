// Links view graph (owner request 2026-11-04): nodes and links derived from the rows.
// Run: npm run test:unit
import assert from "node:assert/strict";
import { test } from "node:test";

import { LANE_H, NEW_DEST_ID, destNodeId, entryNodeId, linkGraph, linkInto, nearestNode, sourceNodeId, stepNodeId, tidyOrder, type LinkGraph } from "./links.ts";
import { calls, fieldRows, linkSource, setRowNode, sourceFields, type TemplateJson } from "./model.ts";

const tpl = {
  source: { type: "csv", schema: ["email", "first_name", "last_name", "profile_number", "unused"].map((name) => ({ name, type: "string" })) },
  mapping: {
    payload: {
      email: { $from: "email", $steps: [{ fn: "builtin.trim" }, { fn: "builtin.lowercase" }] },
      display_name: { $from: ["first_name", "last_name"], $steps: [{ fn: "builtin.join" }] },
      login: { $from: "email" },
      guest: { $lookup: { entity: "guest", key: { $from: "profile_number" } } },
      channel: { $literal: "crs" },
      prior: { $fromResponse: "createGuest", path: "$.id" },
      legacy: { $from: "old_column" }
    }
  },
  destination: { type: "http", method: "POST", url: "https://x", pathParams: { id: { $fromResponse: "createGuest", path: "$.id" } } }
} as TemplateJson;
const rows = fieldRows(calls(tpl)[0]);
const graph = linkGraph(rows, sourceFields(tpl));
const row = (label: string) => rows.find((r) => r.label === label)!;
const nodeIn = (g: LinkGraph, id: string) => g.nodes.find((n) => n.id === id)!;
const node = (id: string) => nodeIn(graph, id);
const edgesFrom = (id: string) => graph.edges.filter((e) => e.source === id);

test("a source links to every value it feeds, through each value's steps", () => {
  // email -> trim -> lowercase -> email, and email -> login directly.
  assert.deepEqual(edgesFrom(sourceNodeId("email")).map((e) => e.target), [stepNodeId(row("email").id, 0), destNodeId(row("login").id)]);
  assert.deepEqual(node(sourceNodeId("email")).rowIds, [row("email").id, row("login").id]);
  const chain = graph.edges.filter((e) => e.rowId === row("email").id).map((e) => [e.source, e.target, e.at]);
  assert.deepEqual(chain, [
    [sourceNodeId("email"), stepNodeId(row("email").id, 0), 0],
    [stepNodeId(row("email").id, 0), stepNodeId(row("email").id, 1), 1],
    [stepNodeId(row("email").id, 1), destNodeId(row("email").id), 2]
  ]);
  assert.equal(entryNodeId(row("login")), destNodeId(row("login").id));
  assert.equal(linkInto(graph, destNodeId(row("email").id))?.at, 2);
});

test("several input fields link in order into the first step", () => {
  const into = graph.edges.filter((e) => e.target === stepNodeId(row("display_name").id, 0));
  assert.deepEqual(
    into.map((e) => [e.field, e.order]),
    [
      ["first_name", 1],
      ["last_name", 2]
    ]
  );
});

test("lookups, fixed values and responses are other inputs under the file fields", () => {
  const lookup = graph.nodes.find((n) => n.kind === "lookup")!;
  const lastField = Math.max(...graph.nodes.filter((n) => n.kind === "source").map((n) => n.y));
  assert.equal(lookup.x, 0);
  assert.ok(graph.otherY !== null && graph.otherY > lastField && lookup.y > graph.otherY);
  assert.deepEqual(edgesFrom(lookup.id).map((e) => e.target), [destNodeId(row("guest").id)]);
  // The parent's business key field counts as feeding the value (for highlighting).
  assert.deepEqual(node(sourceNodeId("profile_number")).rowIds, [row("guest").id]);
  assert.equal(graph.nodes.filter((n) => n.kind === "fixed").length, 1);
  // One response node feeds both values that read it (body and path param).
  const resp = graph.nodes.filter((n) => n.kind === "response");
  assert.equal(resp.length, 1);
  assert.deepEqual(resp[0].rowIds, [row("prior").id, row("{id}").id]);
});

test("a field the source lacks is still drawn, flagged missing; unused fields are listed", () => {
  assert.equal(node(sourceNodeId("old_column")).missing, true);
  assert.deepEqual(node(sourceNodeId("unused")).rowIds, []);
});

test("columns: sources, steps by position, destinations; a new-destination target ends the list", () => {
  const xs = (kind: string) => [...new Set(graph.nodes.filter((n) => n.kind === kind).map((n) => n.x))];
  assert.deepEqual(xs("source"), [0]);
  assert.equal(xs("step").length, 2, "one column per step position");
  assert.ok(0 < Math.min(...xs("step")) && Math.max(...xs("step")) < xs("dest")[0]);
  // A value's steps share its destination's lane.
  assert.ok(graph.nodes.filter((n) => n.rowIds[0] === row("email").id).every((n) => n.y === node(destNodeId(row("email").id)).y));
  assert.equal(node(NEW_DEST_ID).x, xs("dest")[0]);
  assert.ok(node(NEW_DEST_ID).y > Math.max(...graph.nodes.filter((n) => n.kind === "dest").map((n) => n.y)));
});

test("arrow keys move to the nearest node in a column or the next column", () => {
  assert.equal(nearestNode(graph, sourceNodeId("email"), "down")?.id, sourceNodeId("first_name"));
  assert.equal(nearestNode(graph, sourceNodeId("email"), "up"), undefined);
  assert.equal(nearestNode(graph, destNodeId(row("login").id), "up")?.id, destNodeId(row("display_name").id));
  assert.equal(nearestNode(graph, destNodeId(row("email").id), "left")?.id, stepNodeId(row("email").id, 1));
});

test("tidy order puts values next to the fields they read; new values go last until tidied again", () => {
  const order = tidyOrder(rows, sourceFields(tpl));
  const labels = (ids: string[]) => ids.map((id) => rows.find((r) => r.id === id)?.label ?? id);
  assert.deepEqual(labels(order), ["email", "login", "display_name", "guest", "channel", "prior", "legacy", "{id}"]);
  const g = linkGraph(rows, sourceFields(tpl), order);
  assert.equal(nodeIn(g, destNodeId(row("login").id)).y, LANE_H, "login now sits next to email");
  // A value added later keeps the order of the others and goes at the end.
  const next = setRowNode(tpl, 0, "body", ["aaa"], { $from: "email" });
  const g2 = linkGraph(fieldRows(calls(next)[0]), sourceFields(next), order);
  const lanes = g2.nodes.filter((n) => n.kind === "dest").sort((a, b) => a.y - b.y).map((n) => n.id);
  assert.equal(lanes.at(-1), destNodeId('body:["aaa"]'));
  assert.equal(lanes[1], destNodeId(row("login").id));
});

test("the graph follows edits: a new link appears, the old one is gone", () => {
  const next = linkSource(tpl, 0, row("login"), { kind: "field", field: "first_name" }).tpl;
  const g = linkGraph(fieldRows(calls(next)[0]), sourceFields(next));
  assert.deepEqual(
    g.edges.filter((e) => e.rowId === row("login").id).map((e) => e.source),
    [sourceNodeId("first_name")]
  );
});
