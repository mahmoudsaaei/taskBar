#!/usr/bin/env node
// Deterministic frame, still, and H.264 (full bt709 + aq-mode=3) video renderer.
//   node scripts/render.mjs frames 0.4,4.5,9.5
//   SCALE=2 node scripts/render.mjs stills 1,2,3,4
//   FPS=30 QUALITY=15 node scripts/render.mjs video out/silent.mp4
import { chromium } from "playwright-core";
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [width, height] = (process.env.SIZE || "1920x1080").split("x").map(Number);
const cfg = {
  width,
  height,
  scale: Number(process.env.SCALE || 1),
  fps: Number(process.env.FPS || 30),
  reel: process.env.REEL || "",
  quality: Number(process.env.QUALITY || 15),
  theme: process.env.THEME || "dark",
  chrome: process.env.CHROME || "",
};

const [command, arg] = process.argv.slice(2);
if (!["frames", "stills", "video"].includes(command)) {
  console.error("usage: bun scripts/render.mjs frames <t,...> | stills <n,...> | video [out.mp4]");
  process.exit(1);
}

fs.mkdirSync("out", { recursive: true });
const browser = await chromium.launch({
  ...(cfg.chrome ? { executablePath: cfg.chrome } : { channel: "chrome" }),
  args: ["--allow-file-access-from-files", "--force-color-profile=srgb"],
});
const page = await browser.newPage({
  viewport: { width: cfg.width, height: cfg.height },
  deviceScaleFactor: cfg.scale,
  colorScheme: cfg.theme,
});

const errors = [];
page.on("pageerror", (e) => errors.push(e.message));
const url = new URL("file://" + path.resolve("index.html"));
if (cfg.reel) url.hash = cfg.reel;
await page.goto(url.href);
await page.waitForFunction(() => typeof window.frameAt === "function" && document.fonts.status === "loaded");
if (errors.length) throw new Error(`Stage error: ${errors.join(" | ")}`);

const reelName = cfg.reel || (await page.evaluate(() => Object.keys(REELS)[0]));

async function snap(fn, val) {
  await page.evaluate(([f, v]) => window[f](v), [fn, val]);
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => r())));
  return page.screenshot({ type: "png" });
}

try {
  if (command === "frames" || command === "stills") {
    for (const val of (arg || "0").split(",").map(Number)) {
      const png = await snap(command === "frames" ? "frameAt" : "stillAt", val);
      const out = command === "frames" ? `out/${reelName}-${val}s.png` : `out/still-${val}.png`;
      fs.writeFileSync(out, png);
      console.log(out);
    }
  } else {
    const outFile = arg || `out/${reelName}.mp4`;
    const length = await page.evaluate(() => window.reelLength);
    const total = Math.round(length * cfg.fps);
    const ff = spawn("ffmpeg", [
      "-v", "error", "-y",
      "-f", "image2pipe", "-vcodec", "png", "-r", String(cfg.fps), "-i", "pipe:0",
      "-vf", "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p",
      "-c:v", "libx264", "-preset", "slower", "-crf", String(cfg.quality),
      "-x264-params", "aq-mode=3:colorprim=bt709:transfer=bt709:colormatrix=bt709",
      "-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709",
      "-pix_fmt", "yuv420p", "-movflags", "+faststart", outFile,
    ], { stdio: ["pipe", "inherit", "inherit"] });

    const done = new Promise((ok, fail) =>
      ff.on("close", (code) => (code === 0 ? ok() : fail(new Error(`ffmpeg exited ${code}`))))
    );

    for (let n = 0; n < total; n++) {
      const png = await snap("frameAt", n / cfg.fps);
      if (!ff.stdin.write(png)) await new Promise((r) => ff.stdin.once("drain", r));
      if (n % cfg.fps === 0) process.stdout.write(`\r${Math.round((100 * n) / total)}%`);
    }
    ff.stdin.end();
    await done;
    console.log(`\r${outFile}`);
  }
} finally {
  await browser.close();
}
