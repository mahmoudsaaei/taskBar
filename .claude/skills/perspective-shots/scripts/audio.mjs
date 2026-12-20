#!/usr/bin/env node
// Deterministic 48 kHz audio mixer (video stream copied untouched via -c:v copy).
// Usage: node scripts/audio.mjs <in-video.mp4> <out-video.mp4> [audio.config.json]
import { execFileSync } from "node:child_process";
import fs from "node:fs";

const [inVideo, outVideo, cfgPath = "audio.config.json"] = process.argv.slice(2);
if (!inVideo || !outVideo) {
  console.error("usage: bun scripts/audio.mjs <in-video.mp4> <out-video.mp4> [audio.config.json]");
  process.exit(1);
}

const cfg = JSON.parse(fs.readFileSync(cfgPath, "utf8"));
const SR = 48000;
const LEN = Number(cfg.length);
const bedGain = cfg.bedGain ?? 0.80;
const fadeOut = cfg.fadeOut ?? 0.42;
const lufs = cfg.lufs ?? -15;
const cues = cfg.cues || [];

const inputs = ["-i", inVideo, "-i", cfg.bed];
const chains = [];
const labels = [];

cues.forEach((c, i) => {
  const idx = 2 + i;
  inputs.push("-i", c.file);
  const delay = Math.max(0, Math.round(c.t * SR));
  const pitch = c.pitch ?? 1.0;
  const rate = Math.round(SR * pitch);
  const parts = [
    `aformat=sample_rates=${SR}:channel_layouts=stereo`,
    pitch !== 1.0 ? `asetrate=${rate},aresample=${SR}` : null,
    `volume=${(c.gain ?? 1.0).toFixed(2)}`,
    `adelay=${delay}S:all=1`,
  ].filter(Boolean);
  chains.push(`[${idx}:a]${parts.join(",")}[s${i}]`);
  labels.push(`[s${i}]`);
});

const fadeStart = Math.max(0, LEN - fadeOut - 0.03).toFixed(2);
if (labels.length) {
  chains.push(
    `${labels.join("")}amix=inputs=${labels.length}:duration=longest:normalize=0[sfx]`,
    `[1:a]aformat=sample_rates=${SR}:channel_layouts=stereo,volume=${bedGain.toFixed(2)},afade=t=out:st=${fadeStart}:d=${fadeOut.toFixed(2)}[bed]`,
    `[bed][sfx]amix=inputs=2:duration=first:normalize=0,atrim=0:${LEN.toFixed(3)},loudnorm=I=${lufs}:TP=-1:LRA=11[aout]`
  );
} else {
  chains.push(
    `[1:a]aformat=sample_rates=${SR}:channel_layouts=stereo,volume=${bedGain.toFixed(2)},afade=t=out:st=${fadeStart}:d=${fadeOut.toFixed(2)},atrim=0:${LEN.toFixed(3)},loudnorm=I=${lufs}:TP=-1:LRA=11[aout]`
  );
}

execFileSync("ffmpeg", [
  "-v", "error", "-y",
  ...inputs,
  "-filter_complex", chains.join(";"),
  "-map", "0:v:0", "-map", "[aout]",
  "-c:v", "copy",
  "-c:a", "aac", "-b:a", "192k", "-ar", String(SR),
  "-movflags", "+faststart",
  outVideo,
], { stdio: "inherit" });

console.log(`mixed ${labels.length} cues + ${cfg.bed} -> ${outVideo}`);
