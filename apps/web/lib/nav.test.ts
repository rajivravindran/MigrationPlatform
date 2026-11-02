/**
 * DEF-018: every sidebar link of every workspace must open a page that exists.
 * The Administrator's "Credentials" item pointed at /settings/credentials,
 * which has no page (404). Run with `npm test`.
 */
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { ALL_WORKSPACES, DESTINATION_CREDENTIALS_HREF, activeNavHref, navFor } from "./nav.ts";

const APP = join(dirname(fileURLToPath(import.meta.url)), "..", "app");

function pageFor(href: string): string {
  const path = href.split("?")[0].replace(/^\/+/, "");
  return join(APP, path, "page.tsx");
}

test("every sidebar link of every workspace has a page", () => {
  for (const ws of ALL_WORKSPACES) {
    for (const item of navFor(ws)) {
      assert.ok(existsSync(pageFor(item.href)), `${ws} sidebar "${item.label}" -> ${item.href} has no app/${item.href}/page.tsx`);
    }
  }
});

test("administrator Credentials opens destination credentials and highlights Credentials", () => {
  const items = navFor("admin");
  const creds = items.find((i) => i.label === "Credentials");
  assert.equal(creds?.href, DESTINATION_CREDENTIALS_HREF);
  assert.equal(activeNavHref(items, "/settings/destination-credentials"), DESTINATION_CREDENTIALS_HREF);
  assert.equal(activeNavHref(items, "/settings/notifications"), "/settings");
});
