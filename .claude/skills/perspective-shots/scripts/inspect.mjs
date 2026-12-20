#!/usr/bin/env node
// Inspect captured scenes before camera work:
//   node scripts/inspect.mjs flat [scene1,scene2]
//   node scripts/inspect.mjs measure <scene> "<selector1>" "<selector2>" ...
import { chromium } from "playwright-core";
import fs from "node:fs";
import path from "node:path";

const [mode, ...rest] = process.argv.slice(2);
if (!["flat", "measure"].includes(mode)) {
  console.error("usage: bun scripts/inspect.mjs flat [scenes] | measure <scene> <selectors...>");
  process.exit(1);
}

const browser = await chromium.launch({ channel: "chrome", args: ["--allow-file-access-from-files"] });
const page = await browser.newPage({ viewport: { width: 1920, height: 1080 }, colorScheme: process.env.THEME || "dark" });
const errs = [];
page.on("pageerror", (e) => errs.push(e.message));
await page.goto("file://" + path.resolve("index.html"));
await page.evaluate(() => document.fonts.ready);
await page.waitForTimeout(300);

if (mode === "flat") {
  fs.mkdirSync("out", { recursive: true });
  const scenes = rest[0] ? rest[0].split(",") : await page.evaluate(() => Object.keys(PAGE));
  for (const scene of scenes) {
    await page.evaluate((s) => {
      if (typeof FLAT_STATE !== "undefined" && FLAT_STATE[s]) FLAT_STATE[s]();
      placeCamera({ scene: s, tx: 0, ty: 0, rx: 0, rz: 0, dz: 0, ox: -innerWidth / 2, oy: -innerHeight / 2, p: 100000 });
      document.querySelectorAll(".dof-layer").forEach((l, i) => (l.style.cssText = i ? "display:none" : ""));
      ["fx-light", "fx-sheen", "fx-vig", "grain", "hud-keys"].forEach((id) => {
        const el = document.getElementById(id);
        if (el) el.style.display = "none";
      });
    }, scene);
    await page.screenshot({ path: `out/flat-${scene}.png` });
    console.log(`out/flat-${scene}.png`);
  }
  console.log(errs.join("\n") || "no errors");
} else {
  const [scene, ...targets] = rest;
  const lines = await page.evaluate(([s, sels]) => {
    placeCamera({ scene: s, tx: 0, ty: 0, rx: 0, rz: 0, dz: 0, ox: -innerWidth / 2, oy: -innerHeight / 2, p: 100000 });
    const root = document.querySelector(`#L0 .scene-node[data-s="${s}"]`);
    return sels.map((sel) => {
      const el = sel.startsWith("dt=")
        ? [...root.querySelectorAll("dt")].find((d) => d.textContent.trim() === sel.slice(3))?.parentElement
        : root.querySelector(sel);
      if (!el) return `${sel}: not found`;
      const r = el.getBoundingClientRect();
      return `${sel}: x ${Math.round(r.left)}-${Math.round(r.right)}  y ${Math.round(r.top)}-${Math.round(r.bottom)}  center (${Math.round((r.left + r.right) / 2)}, ${Math.round((r.top + r.bottom) / 2)})`;
    });
  }, [scene, targets]);
  console.log(lines.join("\n"));
}

await browser.close();
