#!/usr/bin/env node
// Captures real DOM, compiled CSS, fonts, and theme attributes into capture/ for deterministic rendering.
// Usage: node scripts/capture.mjs [shots.config.json]
import { chromium } from "playwright-core";
import fs from "node:fs";

const cfgPath = process.argv[2] || "shots.config.json";
const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8"));
const [W, H] = cfg.viewport || [1440, 1000];
const SETTLE = cfg.settle ?? 2000;
const THEME = cfg.theme || "dark";

fs.mkdirSync("capture/fonts", { recursive: true });
const browser = await chromium.launch({ channel: "chrome" });
const page = await browser.newPage({ viewport: { width: W, height: H }, colorScheme: THEME });

const bundle = {};
const cssChunks = [];
let primarySheet = null;
let rootMeta = null;

for (const [name, entry] of Object.entries(cfg.pages || {})) {
  const url = typeof entry === "string" ? entry : entry.url;
  const selector = typeof entry === "string" ? null : entry.selector;
  await page.goto(cfg.base + url, { waitUntil: "networkidle", timeout: 120000 });
  await page.waitForSelector(selector || "main, h1", { timeout: 90000 });
  await page.waitForTimeout(SETTLE);

  const snap = await page.evaluate((sel) => {
    document.querySelectorAll("nextjs-portal, script, noscript, [data-sonner-toaster], iframe").forEach((n) => n.remove());
    let target = sel ? document.querySelector(sel) : document.querySelector("main") || document.querySelector("h1")?.parentElement;
    if (!target) target = document.body;
    const css = [...document.styleSheets]
      .map((s) => {
        try { return [...s.cssRules].map((r) => r.cssText).join("\n"); } catch { return ""; }
      })
      .join("\n");
    const sheet = [...document.styleSheets].find((s) => s.href)?.href || location.href;
    return {
      html: target.outerHTML,
      css,
      sheet,
      htmlClass: document.documentElement.className,
      theme: document.documentElement.dataset.theme || "",
    };
  }, selector);

  bundle[name] = snap.html
    .replaceAll('src="/img/', 'src="capture/img/')
    .replaceAll('src="/icons/', 'src="capture/icons/');
  if (snap.css && !cssChunks.includes(snap.css)) cssChunks.push(snap.css);
  primarySheet = primarySheet || snap.sheet;
  rootMeta = rootMeta || { htmlClass: snap.htmlClass, theme: snap.theme || THEME };
  console.log(`captured ${name} (${bundle[name].length} chars)`);
}

let mergedCss = cssChunks
  .join("\n")
  .replaceAll('url("/img/', 'url("img/')
  .replaceAll("url('/img/", "url('img/")
  .replaceAll("url(/img/", "url(img/")
  .replaceAll('url("/icons/', 'url("icons/')
  .replaceAll("url('/icons/", "url('icons/")
  .replaceAll("url(/icons/", "url(icons/");

const fontUrls = [...new Set([...mergedCss.matchAll(/url\("?([^")]+\.(?:woff2?|ttf|otf))"?\)/g)].map((m) => m[1]))];
for (const raw of fontUrls) {
  const abs = new URL(raw, primarySheet || cfg.base).href;
  const safeName = abs.split("/").pop().split("?")[0].replace(/[^\w.-]/g, "_").replace(/^\.+/, "") || "font.woff2";
  const rel = `fonts/${safeName}`;
  const res = await page.request.get(abs);
  if (!res.ok()) {
    console.warn(`font skipped (${res.status()}): ${abs}`);
    continue;
  }
  fs.writeFileSync(`capture/${rel}`, await res.body());
  mergedCss = mergedCss.split(raw).join(rel);
}

fs.writeFileSync("capture/app.css", mergedCss);
bundle.root = rootMeta || { htmlClass: "", theme: THEME };
fs.writeFileSync("capture/data.js", `window.CAPTURE=${JSON.stringify(bundle)};`);
console.log(`saved capture/app.css + ${fontUrls.length} fonts -> capture/data.js`);

await browser.close();
