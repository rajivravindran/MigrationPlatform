import { test, expect } from "./fixtures";

/**
 * The library search box keeps every letter typed at human speed (it used to
 * lose focus after the first letter while the filtered list loaded).
 */
test("python library search keeps the text typed key by key", async ({ page, seed }) => {
  await page.addInitScript((t) => {
    window.localStorage.setItem("migration.jwt", t);
    window.localStorage.setItem("migration.workspace", "designer");
  }, seed.token);
  await page.goto("/python-library");
  const box = page.getByPlaceholder("Search name or function");
  const empty = page.getByText("No Python modules yet");
  await expect(box.or(empty)).toBeVisible({ timeout: 20_000 });
  test.skip(await empty.isVisible(), "no Python modules on this stack");
  await box.click();
  await page.keyboard.type("helpers", { delay: 80 });
  await expect(box).toHaveValue("helpers");
  await expect(box).toBeFocused();
});
