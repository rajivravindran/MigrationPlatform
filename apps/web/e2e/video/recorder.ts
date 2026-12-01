/**
 * Screen recorder for the feature video (e2e/feature-video.spec.ts).
 *
 * Records a page with the Chrome DevTools screencast (full-resolution JPEG
 * frames, one per repaint) and a list of cues: captions, cuts (dropped
 * stretches such as page loads), speed changes and freezes. The frames and
 * cues are written to `<dir>/timeline.json`; `scripts/video/build_tour.py`
 * turns them into the video.
 */
import fs from "node:fs";
import path from "node:path";

import type { CDPSession, Locator, Page } from "@playwright/test";

export type Cue =
  | { t: number; kind: "cap"; text: string }
  | { t: number; kind: "speed"; factor: number }
  | { t: number; kind: "cut" }
  | { t: number; kind: "uncut" }
  | { t: number; kind: "hold"; secs: number };

type Frame = { f: string; t: number };

const now = () => Date.now() / 1000;

export class Recorder {
  private cdp?: CDPSession;
  private n = 0;
  private frames: Frame[] = [];
  private cues: Cue[] = [];
  private writes: Promise<void>[] = [];
  private t0 = 0;

  constructor(private page: Page, readonly dir: string, private id: string) {}

  async start() {
    fs.rmSync(this.dir, { recursive: true, force: true });
    fs.mkdirSync(path.join(this.dir, "frames"), { recursive: true });
    this.cdp = await this.page.context().newCDPSession(this.page);
    this.cdp.on("Page.screencastFrame", (ev: any) => {
      const f = `frames/${String(++this.n).padStart(6, "0")}.jpg`;
      this.frames.push({ f, t: now() });
      this.writes.push(fs.promises.writeFile(path.join(this.dir, f), Buffer.from(ev.data, "base64")));
      this.cdp!.send("Page.screencastFrameAck", { sessionId: ev.sessionId }).catch(() => undefined);
    });
    await this.cdp.send("Page.startScreencast", { format: "jpeg", quality: 92, maxWidth: 1920, maxHeight: 1080, everyNthFrame: 1 });
    this.t0 = now();
    // A first frame even when nothing repaints.
    await this.page.mouse.move(1, 1);
    await this.page.waitForTimeout(300);
  }

  cap(text: string) { this.cues.push({ t: now(), kind: "cap", text }); }
  speed(factor: number) { this.cues.push({ t: now(), kind: "speed", factor }); }
  cut() { this.cues.push({ t: now(), kind: "cut" }); }
  uncut() { this.cues.push({ t: now(), kind: "uncut" }); }
  hold(secs: number) { this.cues.push({ t: now(), kind: "hold", secs }); }

  async stop() {
    await this.page.waitForTimeout(400);
    const t1 = now();
    await this.cdp?.send("Page.stopScreencast").catch(() => undefined);
    await Promise.all(this.writes);
    fs.writeFileSync(
      path.join(this.dir, "timeline.json"),
      JSON.stringify({ id: this.id, t0: this.t0, t1, frames: this.frames, cues: this.cues })
    );
  }
}

/** A visible mouse pointer and click ripple (headless screencasts have none). */
export const CURSOR_SCRIPT = `(() => {
  const KEY = "__vcur";
  let pos = { x: -100, y: -100 };
  try { const s = sessionStorage.getItem(KEY); if (s) pos = JSON.parse(s); } catch (e) {}
  let el = null;
  const place = () => { if (el) el.style.transform = "translate(" + pos.x + "px," + pos.y + "px)"; };
  const mount = () => {
    if ((el && el.isConnected) || !document.body) return;
    el = document.createElement("div");
    el.setAttribute("aria-hidden", "true");
    el.style.cssText = "position:fixed;left:0;top:0;width:24px;height:24px;pointer-events:none;z-index:2147483647;";
    el.innerHTML = '<svg width="24" height="24" viewBox="0 0 24 24" style="overflow:visible;filter:drop-shadow(0 1px 2px rgba(0,0,0,.4))"><path d="M2 1.5 L2 19 L6.8 14.6 L10.2 22 L13.4 20.6 L10.1 13.4 L16.6 13.4 Z" fill="#111827" stroke="#ffffff" stroke-width="1.5" stroke-linejoin="round"/></svg>';
    document.body.appendChild(el);
    place();
  };
  addEventListener("mousemove", (e) => {
    pos = { x: e.clientX, y: e.clientY };
    try { sessionStorage.setItem(KEY, JSON.stringify(pos)); } catch (err) {}
    mount(); place();
  }, true);
  addEventListener("mousedown", (e) => {
    const r = document.createElement("div");
    r.style.cssText = "position:fixed;left:" + (e.clientX - 18) + "px;top:" + (e.clientY - 18) + "px;width:36px;height:36px;border-radius:50%;background:rgba(37,99,235,.30);border:2px solid rgba(37,99,235,.85);pointer-events:none;z-index:2147483646;transform:scale(.3);opacity:1;transition:transform .5s ease-out,opacity .5s ease-out;";
    document.body.appendChild(r);
    requestAnimationFrame(() => requestAnimationFrame(() => { r.style.transform = "scale(1.5)"; r.style.opacity = "0"; }));
    setTimeout(() => r.remove(), 700);
  }, true);
  const later = () => setTimeout(mount, 300);
  if (document.readyState === "complete") later(); else addEventListener("load", later);
  setInterval(mount, 500);
})();`;

/** Mouse helpers that move the pointer the way a person would. */
export class Hand {
  private at = { x: 760, y: 430 };

  constructor(private page: Page) {}

  async glide(x: number, y: number) {
    const from = { ...this.at };
    const dist = Math.hypot(x - from.x, y - from.y);
    const ms = Math.min(850, 260 + dist * 0.55);
    const steps = Math.max(6, Math.round(ms / 16));
    for (let i = 1; i <= steps; i++) {
      const p = i / steps;
      const e = p < 0.5 ? 2 * p * p : 1 - Math.pow(-2 * p + 2, 2) / 2;
      await this.page.mouse.move(from.x + (x - from.x) * e, from.y + (y - from.y) * e);
      await this.page.waitForTimeout(10);
    }
    this.at = { x, y };
  }

  /** Move the pointer onto an element (no click). */
  async point(loc: Locator, dx = 0.5, dy = 0.5) {
    await loc.waitFor({ state: "visible", timeout: 20_000 });
    await loc.scrollIntoViewIfNeeded().catch(() => undefined);
    const b = await loc.boundingBox();
    if (b) await this.glide(b.x + b.width * dx, b.y + b.height * dy);
  }

  async click(loc: Locator, after = 450) {
    await this.point(loc);
    await this.page.waitForTimeout(160);
    await loc.click();
    await this.page.waitForTimeout(after);
  }

  /** Click a field, clear it and type into it like a person. */
  async type(loc: Locator, text: string, delay = 45) {
    await this.click(loc, 150);
    await loc.fill("");
    await this.page.keyboard.type(text, { delay });
    await this.page.waitForTimeout(300);
  }

  async select(loc: Locator, value: string | { label: string }) {
    await this.point(loc);
    await this.page.waitForTimeout(250);
    await loc.selectOption(value as any);
    await this.page.waitForTimeout(500);
  }
}
