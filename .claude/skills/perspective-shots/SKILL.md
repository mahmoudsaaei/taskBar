---
name: perspective-shots
description: Film a product's real UI on a tilted 3D plane with anti-halo optical depth of field, specular sheen, rack focus, live deterministic interactions, and synced product-native audio. Captures real DOM, CSS, fonts, and local assets, then renders frame by frame to 4K stills and a 1080p launch/feature clip. Use when asked for perspective shots, tilted or angled UI shots, macro pans across a product or landing page, depth-of-field product stills, or Linear/Apple-style angled product clips. Triggers on: perspective shots, tilted UI, angled screenshot, isometric UI, macro pan, depth of field UI, product shots.
---

# Perspective Shots

Build one tight launch/feature clip (14 to 20 s, 1080p, 30 or 60 fps) and 4 to 8 high-res stills (3840x2160) from the product's real UI on a tilted 3D plane. Every frame is a pure function of time (`frameAt(t)`), rendered deterministically one frame at a time. Never screen-record.

## 1. Set up the project

1. Create a working folder outside the product repo (e.g. `/tmp/<product>-perspective`).
2. Copy `scripts/` into it, copy `scripts/stage.html` to `index.html`, and install `playwright-core` (`bun init -y && bun add playwright-core` or `npm i playwright-core`). Requires Node 18+, Google Chrome, and `ffmpeg` on `PATH`.
3. Never hand-draw a replica of the UI. Capture the real DOM, compiled CSS, fonts, and local assets.

## 2. Capture the real UI

1. Create `shots.config.json` with explicit `theme` (`"dark"` or `"light"`) and per-page `{ url, selector }` entries so you capture exact containers (navs, interactive desks, panels, footers) without losing sibling elements.
2. Copy any local `/img/` or `/icons/` directories referenced by the page into `capture/img/` and `capture/icons/` before capturing so `scripts/capture.mjs` rewrites paths cleanly for offline `file://` rendering.
3. Run `node scripts/capture.mjs`. Confirm font count is non-zero and every captured scene has valid HTML.
4. In `cleanChrome(root)`, strip scroll-animation inline styles (GSAP, ScrollTrigger, Framer Motion) while keeping semantic inline colors (like avatar fills).
5. Pin any `vw` / `svh` / `dvh` stage container to fixed pixels in `index.html` so it does not relayout against `1920x1080`.

## 3. Inspect flat and measure from numbers

1. Run `node scripts/inspect.mjs flat` and visually inspect every `out/flat-<scene>.png`. Fix missing images, theme mismatches, clipped text, or empty states before aiming the camera.
2. Run `node scripts/inspect.mjs measure <scene> "<sel1>" "<sel2>" ...`. `PAGE` is in unzoomed pixels while `tx`/`ty` and focus `x`/`y` are in zoomed (`1.5x`) scene coordinates. Always aim from measured coordinates.

## 4. Camera, lens, and optical DoF

Pick camera geometry by content density:

- **Dense dashboards / feeds / tables:** `rz` `-54` to `-60`, `rx` `50` to `54`, `p` `1600` to `2400`.
- **Prose / tweets / terminals / marketing landings:** gentler `rz` (`-16` to `-24`), `rx` `48` to `52`, telephoto `p` `2400` to `2800` so copy stays readable without wide-angle distortion.
- **One move family per reel:** constant-speed pans (`track`) left-to-right plus holds, hard cuts (`xfade: 0`) landing on motion. Never mix pan and zoom inside one shot.
- **3-of-4 edges rule:** UI must reach at least three frame edges; one dark corner is the look, empty background in the center wastes the frame. Keep the subject in the 40% to 60% vertical band.
- **Rack focus:** use `rack(from, to, at, dur)` in `scripts/camera.js` to pull focus across the narrative beat (source window to destination card, query to highlighted results).
- **Chrome compositor guardrail:** never combine `transform-style: preserve-3d` + `translateZ` on elements using `backdrop-filter: blur(...)` across 3+ masked/blurred layers at 4K; Chrome clips black GPU tiles. Use layered drop shadows and rim highlights instead.

## 5. Live motion and silent-first readability

1. Drive every UI state purely from `t` (CSS animations and transitions are disabled on the stage).
2. **Continuity:** counters and visible items must progress naturally across cuts (`4 -> 5 -> 6`, never `0 -> 1` then jumping to `5`).
3. **Organic micro-motion:** arc paths for flying windows (`y - lift * sin(pi * p)`), seeded jitter for typing (`120` to `180 ms`), and a solid caret while typing (blink only when idle).
4. **Silent-first social viewing:** show a flat screen-space keycap HUD (`#hud-keys`, e.g. `⌘⌘ CAPTURE`, `⌥⌥ SEARCH`) so the opening second makes sense muted on X.
5. **End card:** phone-readable hierarchy (wordmark ~140-150 px, URL ~36 px), disciplined accent usage (never flood headlines with the brand accent), and a character beat via `shot.endState(t)` (e.g. blinking wordmark eyes).

## 6. Product-native audio (decoupled pass)

Keep audio decoupled from video encoding so remixing takes 1 second instead of minutes:

1. **Start from the product's real sounds.** Inspect the app's source code for native sound cues (e.g. macOS `Grab.aif` for capture) and any prior approved launch film before synthesizing generic foley.
2. **Restraint wins:** a tight instrumental groove matching the brand's energy plus 2 to 3 real tactile sounds (shortcut chord thock, real capture sound, subtle typing) beats a crowded foley track.
3. **Zero-vocal music generation:** when generating a bed with ElevenLabs `music_v2`, use `prompt` mode with `"force_instrumental": true` (`composition_plan` text fields can introduce vocals). Freeze audio assets in `audio/`.
4. **Safe muxing (`scripts/audio.mjs`):** keep the full-length bed as input 0 of `amix=inputs=2:duration=first:normalize=0`, avoid `sidechaincompress` with shorter SFX streams (it terminates at the shorter EOF), normalize to `-14` to `-15 LUFS / -1 dBTP`, and mux with `-c:v copy`.

## 7. Review, encode, and verify

1. Render key frames first (`node scripts/render.mjs frames <t1,t2,...>`) and inspect them visually before encoding the full clip.
2. Render 4K stills: `SCALE=2 node scripts/render.mjs stills 1,2,3,4`.
3. Render the silent video master: `QUALITY=15 FPS=30 node scripts/render.mjs video out/silent.mp4` (or `FPS=60` for fast motion). `scripts/render.mjs` writes full `bt709` matrix, primaries, transfer, and `aq-mode=3`.
4. Mux audio: `node scripts/audio.mjs out/silent.mp4 out/final.mp4 audio.config.json`.
5. Verify the encoded MP4 with `ffprobe` (`width`, `height`, `r_frame_rate`, `duration`, `color_space=bt709`, `color_transfer=bt709`, `color_primaries=bt709`, audio sample rate/duration) and run `ffmpeg -af volumedetect` across early, middle, and late slices to confirm uninterrupted audio to the final frame.
