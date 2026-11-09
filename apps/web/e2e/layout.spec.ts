/**
 * Layout qualification (P8, product owner UI rules, docs/ui/designs/2026-10-30):
 *
 * - every page reachable from each workspace's sidebar, plus the job page,
 *   template designer, Python library, dependencies graph, data keys,
 *   service accounts and destination credentials pages, fits the window with
 *   no page scroll (document scrollHeight <= innerHeight, no horizontal
 *   scroll) at 1440x900 and 1280x800, in the light and the dark theme;
 * - no sidebar link leads to a "page could not be found";
 * - the Executive workspace shows no action buttons (DEF-002).
 *
 * Runs against a live stack (seeded, with at least one job). Set
 * LAYOUT_SCREENSHOTS_DIR to save one screenshot per page at 1440x900 light
 * and a few dark ones as evidence.
 */
import fs from "node:fs";
import path from "node:path";

import { request, type Page } from "@playwright/test";

import { test, expect } from "./fixtures";

const API = process.env.API_BASE_URL || "http://localhost:8080";
const EMAIL = process.env.E2E_EMAIL || "admin@example.com";
const PASSWORD = process.env.E2E_PASSWORD || "admin123";
const SHOTS = process.env.LAYOUT_SCREENSHOTS_DIR;

const WORKSPACES = ["operator", "designer", "coordinator", "executive", "admin"] as const;
type Workspace = (typeof WORKSPACES)[number];

const VIEWPORTS = [
  { width: 1440, height: 900 },
  { width: 1280, height: 800 }
];
const THEMES = ["light", "dark"] as const;

/** Data-changing verbs that must not appear on a button in the Executive workspace. */
const ACTION =
  /^\s*\+?\s*(upload|start|new|create|add|build|run|retry|edit|delete|remove|publish|save|pause|resume|cancel|approve|activate|import|assign|resolve|reopen|make|rotate|revoke|issue|send|acknowledge|test connection|disable|enable)\b/i;

type Ids = { token: string; jobId?: number; templateId?: number };

async function seedIds(): Promise<Ids> {
  const ctx = await request.newContext({ baseURL: API });
  const login = await ctx.post("/auth/login", { data: { email: EMAIL, password: PASSWORD } });
  expect(login.ok(), `login failed: ${login.status()}`).toBeTruthy();
  const { token } = await login.json();
  const headers = { Authorization: `Bearer ${token}` };
  const jobs = await (await ctx.get("/jobs?page=1&page_size=1", { headers })).json();
  const jobItems = Array.isArray(jobs) ? jobs : jobs.items ?? [];
  const tpls = await (await ctx.get("/rule-templates", { headers })).json();
  const tplItems = Array.isArray(tpls) ? tpls : tpls.items ?? [];
  await ctx.dispose();
  return { token, jobId: jobItems[0]?.id, templateId: tplItems[0]?.id };
}

/** Pages checked in a workspace besides its sidebar links. */
function extraPages(ws: Workspace, ids: Ids): string[] {
  switch (ws) {
    case "operator":
      return ids.jobId ? [`/jobs/${ids.jobId}`] : [];
    case "designer":
      return ids.templateId
        ? [`/templates/${ids.templateId}`, `/templates/${ids.templateId}/versions`, `/templates/${ids.templateId}/activity`]
        : [];
    case "coordinator":
      return ["/dependencies"];
    case "admin":
      return ["/settings/data-keys", "/settings/service-accounts", "/settings/destination-credentials", "/settings/notifications"];
    default:
      return [];
  }
}

async function prime(page: Page, token: string, ws: Workspace, theme: string) {
  await page.addInitScript(
    ([t, w, th]) => {
      window.localStorage.setItem("migration.jwt", t);
      window.localStorage.setItem("migration.workspace", w);
      window.localStorage.setItem("mp-theme", th);
    },
    [token, ws, theme]
  );
}

/** Wait until the client has rendered the shell and the page's first data. */
async function settle(page: Page) {
  await page.waitForLoadState("domcontentloaded");
  await page.locator('aside[aria-label="Workspace"] nav a').first().waitFor({ state: "visible", timeout: 20_000 });
  await page.waitForLoadState("networkidle", { timeout: 5_000 }).catch(() => undefined);
  // Pages poll every few seconds; give the first responses time to lay out.
  await page.waitForTimeout(800);
}

type Measure = {
  scrollH: number;
  innerH: number;
  scrollW: number;
  innerW: number;
  notFound: boolean;
  theme: string | undefined;
  /** The deepest elements that end below the window: what to fix when the page scrolls. */
  overflow: string[];
};

async function measure(page: Page): Promise<Measure> {
  return page.evaluate(() => {
    const de = document.documentElement;
    const body = document.body;
    const H = window.innerHeight;
    const overflow: string[] = [];
    for (const el of Array.from(document.querySelectorAll("body *")) as HTMLElement[]) {
      const r = el.getBoundingClientRect();
      if (r.height > 0 && r.bottom > H + 0.5 && !Array.from(el.children).some((c) => (c as HTMLElement).getBoundingClientRect().bottom > H + 0.5)) {
        overflow.push(`${el.tagName.toLowerCase()}.${String(el.className).split(" ").slice(0, 4).join(".")} "${(el.innerText || "").slice(0, 40)}" bottom=${Math.round(r.bottom)}`);
      }
    }
    return {
      scrollH: Math.max(de.scrollHeight, body.scrollHeight),
      innerH: H,
      scrollW: Math.max(de.scrollWidth, body.scrollWidth),
      innerW: window.innerWidth,
      notFound: /could not be found|404/i.test(document.title) || !!document.querySelector("h1.next-error-h1"),
      theme: de.dataset.theme,
      overflow: overflow.slice(0, 5)
    };
  });
}

function shotName(ws: string, route: string, vp: { width: number }, theme: string) {
  const slug = route === "/" ? "home" : route.replace(/^\//, "").replace(/\/\d+/g, "-id").replace(/[^a-z0-9-]+/gi, "-");
  return `${ws}-${slug}-${vp.width}-${theme}.png`;
}

/** Representative evidence: every page once at 1440x900 light; job page, designer,
 * Jobs, dependencies and the executive overview also in dark at 1280x800. */
function wantShot(route: string, vp: { width: number }, theme: string) {
  if (vp.width === 1440 && theme === "light") return true;
  return vp.width === 1280 && theme === "dark" && (/^\/(jobs|dependencies)(\/\d+)?$/.test(route) || /^\/templates\/\d+$/.test(route) || route === "/");
}

let ids: Ids;
/** One screenshot per page (per workspace for the home page), not per workspace. */
const shotsTaken = new Set<string>();

test.beforeAll(async () => {
  ids = await seedIds();
  if (SHOTS) fs.mkdirSync(SHOTS, { recursive: true });
});

for (const ws of WORKSPACES) {
  for (const vp of VIEWPORTS) {
    for (const theme of THEMES) {
      test(`${ws} workspace fits ${vp.width}x${vp.height} (${theme})`, async ({ page }) => {
        test.setTimeout(180_000);
        await page.setViewportSize(vp);
        await prime(page, ids.token, ws, theme);
        await page.goto("/");
        await settle(page);
        const sidebar = await page
          .locator('aside[aria-label="Workspace"] nav a')
          .evaluateAll((as) => as.map((a) => (a as HTMLAnchorElement).getAttribute("href") || ""));
        expect(sidebar.length, "sidebar has links").toBeGreaterThan(0);
        const routes = [...new Set([...sidebar, ...extraPages(ws, ids)])];

        for (const route of routes) {
          await page.goto(route);
          await settle(page);
          const m = await measure(page);
          expect.soft(m.notFound, `${ws} ${route}: page not found`).toBe(false);
          expect.soft(m.theme, `${ws} ${route}: theme applied`).toBe(theme);
          expect.soft(m.scrollH, `${ws} ${route} ${vp.width}x${vp.height} ${theme}: vertical page scroll; below the fold: ${m.overflow.join(" | ")}`).toBeLessThanOrEqual(m.innerH);
          expect.soft(m.scrollW, `${ws} ${route} ${vp.width}x${vp.height} ${theme}: horizontal page scroll`).toBeLessThanOrEqual(m.innerW);

          if (ws === "executive") {
            const labels = await page
              .locator("button:visible, a[role=button]:visible, input[type=submit]:visible")
              .evaluateAll((els) =>
                els.map((e) => ((e as HTMLElement).innerText || e.getAttribute("aria-label") || (e as HTMLInputElement).value || "").trim())
              );
            const actions = labels.filter((l) => ACTION.test(l));
            expect.soft(actions, `executive ${route}: action buttons`).toEqual([]);
            await expect.soft(page.getByTestId("read-only-pill"), `executive ${route}: read-only pill`).toBeVisible();
          }

          const key = `${route === "/" ? ws : ""}${route} ${vp.width} ${theme}`;
          if (SHOTS && wantShot(route, vp, theme) && !shotsTaken.has(key)) {
            shotsTaken.add(key);
            await page.screenshot({ path: path.join(SHOTS, shotName(ws, route, vp, theme)) });
          }
        }
      });
    }
  }
}
