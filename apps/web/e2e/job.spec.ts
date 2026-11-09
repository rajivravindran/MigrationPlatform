import fs from "node:fs";
import path from "node:path";
import os from "node:os";

import { test, expect } from "./fixtures";

test.describe("job lifecycle", () => {
  test("uploads CSV, starts a job, watches it to completion", async ({ page, seed }) => {
    const csv = path.join(os.tmpdir(), `e2e-${Date.now()}.csv`);
    fs.writeFileSync(
      csv,
      "email,country,amount\n" +
        "alice@example.com,usa,10\n" +
        "bob@example.com,uk,42\n" +
        "carol@example.com,canada,7\n"
    );

    await page.goto("/login");
    await page.getByLabel(/email/i).fill(process.env.E2E_EMAIL || "admin@example.com");
    await page.getByLabel(/password/i).fill(process.env.E2E_PASSWORD || "admin123");
    await page.getByRole("button", { name: /sign in/i }).click();
    await page.waitForURL((url) => !url.pathname.startsWith("/login"));

    // Jobs → Upload a file: the template is matched from the file's columns
    // and can be changed in the dialog (DEF-001, WS2).
    await page.goto("/jobs");
    await page.getByTestId("upload-a-file").click();
    await page.getByTestId("upload-input").setInputFiles(csv);
    const tplSelect = page.getByLabel("Template for this file");
    await expect(tplSelect).toBeVisible({ timeout: 30_000 });
    await tplSelect.selectOption(String(seed.templateId));
    await page.getByRole("radio", { name: /full run/i }).click();
    await page.getByTestId("start-job").click();

    await page.waitForURL(/\/jobs\/\d+/);
    // Live progress band: x of y, rate and ETA (DEF-008).
    await expect(page.getByTestId("job-progress")).toBeVisible();
    await expect(page.getByTestId("job-eta")).toBeVisible();

    // The chip shows operator wording (Reconciled / Needs attention / Cancelled);
    // the raw job status is on data-status.
    await expect
      .poll(
        async () => (await page.getByTestId("job-status").getAttribute("data-status"))?.trim().toLowerCase(),
        { timeout: 60_000, intervals: [1000, 2000, 5000] }
      )
      .toMatch(/succeeded|failed|cancelled/);
  });
});
