// Renders HTML snippets to PNG (title cards, captions, frames for the videos).
// Usage: NODE_PATH=apps/web/node_modules node scripts/video/render.cjs jobs.json
// jobs.json: [{"out": "a.png", "w": 1920, "h": 1080, "html": "...", "transparent": true}]
const fs = require("node:fs");
const { chromium } = require("@playwright/test");

(async () => {
  const jobs = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
  const browser = await chromium.launch();
  const pages = new Map();
  for (const job of jobs) {
    const key = `${job.w}x${job.h}`;
    if (!pages.has(key)) pages.set(key, await (await browser.newContext({ viewport: { width: job.w, height: job.h } })).newPage());
    const page = pages.get(key);
    await page.setContent(job.html, { waitUntil: "load" });
    await page.evaluate(() => document.fonts.ready);
    await page.screenshot({ path: job.out, omitBackground: !!job.transparent });
  }
  await browser.close();
  console.log(`rendered ${jobs.length}`);
})().catch((e) => { console.error(e); process.exit(1); });
