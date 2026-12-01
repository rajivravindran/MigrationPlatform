/**
 * Template designer, Links view: source fields linked to destination
 * fields, with transformation steps on the links.
 *
 * Creates a throwaway draft template, edits it in the Links view (link by
 * clicking, one source to two destinations, a new destination field, a link
 * made with the keyboard, steps added on links, a link removed), saves a
 * version, checks the saved JSON and deletes both drafts again.
 */
import { request, type APIRequestContext, type Page } from "@playwright/test";

import { test, expect } from "./fixtures";

const API = process.env.API_BASE_URL || "http://localhost:8080";
const EMAIL = process.env.E2E_EMAIL || "admin@example.com";
const PASSWORD = process.env.E2E_PASSWORD || "admin123";
const RUN = Math.random().toString(36).slice(2, 8);

const field = (path: string) => `body:${JSON.stringify(path.split("."))}`;
const node = (page: Page, id: string) => page.locator(`[data-link-node=${JSON.stringify(id)}]`);
const link = (page: Page, id: string) => page.getByTestId(`rf__edge-${id}`);

/** Point the mouse at the middle of a link (React Flow draws links as SVG paths). */
async function pointAt(page: Page, edgeId: string) {
  // The view eases to a new zoom when a step column appears; measure after it.
  await page.waitForTimeout(400);
  const p = await link(page, edgeId)
    .locator(".react-flow__edge-interaction")
    .evaluate((el) => {
      const b = el.getBoundingClientRect();
      return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
    });
  await page.mouse.move(p.x, p.y);
  return p;
}

let api: APIRequestContext;
let token: string;
const created: number[] = [];

test.beforeAll(async () => {
  api = await request.newContext({ baseURL: API });
  const login = await api.post("/auth/login", { data: { email: EMAIL, password: PASSWORD } });
  expect(login.ok()).toBeTruthy();
  token = (await login.json()).token;
});

test.afterAll(async () => {
  for (const id of created.reverse()) await api.delete(`/rule-templates/${id}`, { headers: { Authorization: `Bearer ${token}` } });
  await api.dispose();
});

test("Links view: link by clicking, fan out, add steps on links, remove a link", async ({ page }) => {
  const h = { Authorization: `Bearer ${token}` };
  const key = `links_e2e_${RUN}`;
  const schema = {
    id: key,
    version: 1,
    name: `Links e2e ${RUN}`,
    source: {
      type: "csv",
      schema: ["email", "first_name", "phone"].map((name) => ({ name, type: "string" })),
      options: { header: true, delimiter: "," }
    },
    preprocess: [],
    mapping: { payload: { contact_email: { $from: "first_name" }, login: { $literal: "x" } } },
    // Never sent: the test only saves a draft.
    destination: { type: "http", method: "POST", url: "http://destination-fixture:8099/v1/links-e2e", headers: { "X-Tenant": "links-e2e" } }
  };
  const res = await api.post("/rule-templates", { headers: h, data: { name: schema.name, schema_json: schema, template_key: key } });
  const tpl = await res.json();
  expect(tpl.id, JSON.stringify(tpl)).toBeTruthy();
  created.push(tpl.id);

  await page.addInitScript(
    ([t]) => {
      window.localStorage.setItem("migration.jwt", t);
      window.localStorage.setItem("migration.workspace", "designer");
    },
    [token]
  );
  await page.goto(`/templates/${tpl.id}`);
  await page.getByRole("button", { name: "Links", exact: true }).click();
  await expect(page.getByTestId("links-canvas")).toBeVisible();
  await expect(node(page, "src:email")).toBeVisible();

  // 1. Click a source, then a destination: contact_email now reads email.
  await node(page, "src:email").click();
  await expect(page.getByTestId("links-hint")).toContainText("Linking from email");
  await node(page, `dst:${field("contact_email")}`).click();
  await expect(link(page, `${field("contact_email")}|0|email`)).toBeAttached();
  await expect(link(page, `${field("contact_email")}|0|first_name`)).toHaveCount(0);

  // 2. The source stays picked: a second destination, then a new destination field.
  await node(page, `dst:${field("login")}`).click();
  await expect(link(page, `${field("login")}|0|email`)).toBeAttached();
  await expect(page.locator('[data-testid^="rf__edge-"][data-testid$="|0|email"]')).toHaveCount(2);
  await node(page, "new-destination").click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue("email");
  await dialog.getByRole("textbox", { name: "Name" }).fill("work_email");
  await dialog.getByRole("button", { name: "Map", exact: true }).click();
  await expect(link(page, `${field("work_email")}|0|email`)).toBeAttached();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("links-hint")).not.toContainText("Linking from");

  // Keyboard: focus a source, Enter, focus a destination, Enter.
  await node(page, "src:phone").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("links-hint")).toContainText("Linking from phone");
  await node(page, `dst:${field("work_email")}`).focus();
  await page.keyboard.press("Enter");
  await expect(link(page, `${field("work_email")}|0|phone`)).toBeAttached();
  await page.keyboard.press("Escape");

  // 3. + Step on a link: the library panel adds the step at that point.
  await pointAt(page, `${field("contact_email")}|0|email`);
  await page.getByTestId(`link-tools-${field("contact_email")}|0|email`).getByRole("button", { name: "+ Step" }).click();
  await expect(page.getByText(/Adding a step to contact_email between email and contact_email/)).toBeVisible();
  await page.getByLabel("Search transformations").fill("lower");
  await page.locator("button", { hasText: "Lower case" }).first().click();
  await expect(node(page, `step:${field("contact_email")}#0`)).toContainText("Lower case");
  await expect(page.getByRole("tab", { name: "Step", selected: true })).toBeVisible();
  // A second step before it, on the link from the source into the first step.
  // (contact_email is selected, so its links are on top of the other links leaving email.)
  await pointAt(page, `${field("contact_email")}|0|email`);
  await page.getByTestId(`link-tools-${field("contact_email")}|0|email`).getByRole("button", { name: "+ Step" }).click();
  await expect(page.getByText(/before Lower case/)).toBeVisible();
  await page.getByLabel("Search transformations").fill("trim");
  await page.locator("button", { hasText: "Trim spaces" }).first().click();
  await expect(node(page, `step:${field("contact_email")}#0`)).toContainText("Trim spaces");
  await expect(node(page, `step:${field("contact_email")}#1`)).toContainText("Lower case");
  await expect(link(page, `${field("contact_email")}|2`)).toBeAttached();

  // 4. Select a link and remove it: login is no longer sent.
  const p = await pointAt(page, `${field("login")}|0|email`);
  await page.mouse.click(p.x, p.y);
  await expect(page.getByTestId("links-hint")).toContainText("Remove stops sending login");
  await page.getByRole("button", { name: "Remove link" }).click();
  await expect(node(page, `dst:${field("login")}`)).toHaveCount(0);
  await expect(page.getByText("login is no longer sent")).toBeVisible();

  // Save a version and check what was saved.
  await page.getByRole("button", { name: "Save version" }).click();
  await page.waitForURL((u) => /\/templates\/\d+$/.test(u.pathname) && !u.pathname.endsWith(`/${tpl.id}`), { timeout: 30_000 });
  const savedId = Number(page.url().split("/").pop());
  created.push(savedId);
  const saved = await (await api.get(`/rule-templates/${savedId}`, { headers: h })).json();
  expect(saved.schema_json.mapping.payload).toEqual({
    contact_email: { $from: "email", $steps: [{ fn: "builtin.trim" }, { fn: "builtin.lowercase" }] },
    work_email: { $from: "phone" }
  });
  expect(saved.schema_json.destination).toEqual(schema.destination);
  expect(saved.schema_json.source).toEqual(schema.source);
});
