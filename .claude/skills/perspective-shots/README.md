# perspective-shots

Capture a product's real UI on a tilted 3D plane and render 4K stills plus a 1080p launch or feature clip with anti-halo optical depth of field, camera-tracked specular sheen, rack focus, silent-first keycap HUD, full `bt709` color fidelity, and deterministic product-native audio.

## Quick start

```sh
mkdir -p /tmp/my-shots
cp -r skills/perspective-shots/scripts /tmp/my-shots/scripts
cp skills/perspective-shots/scripts/stage.html /tmp/my-shots/index.html
cd /tmp/my-shots && bun init -y && bun add playwright-core

node scripts/capture.mjs
node scripts/inspect.mjs flat
node scripts/inspect.mjs measure desk ".panel" ".win"
node scripts/render.mjs frames 0.4,4.5,9.5
SCALE=2 node scripts/render.mjs stills 1,2,3,4
QUALITY=15 FPS=30 node scripts/render.mjs video out/silent.mp4
node scripts/audio.mjs out/silent.mp4 out/final.mp4 audio.config.json
```

## Files

| File | Role |
|---|---|
| `SKILL.md` | Workflow, camera geometry, motion craft, audio rules, and verification checklist |
| `scripts/capture.mjs` | Captures DOM, compiled CSS, fonts, theme, and local `/img/` and `/icons/` paths |
| `scripts/stage.html` | Base stage template with `#fx-sheen`, `#hud-keys`, `soft-light` grain, and `#endcard` |
| `scripts/camera.js` | 3D camera projector, anti-halo 3-layer DoF, specular sheen, `rack()`, grain tiles, easings |
| `scripts/timeline.js` | Timeline runtime publishing `frameAt(t)`, `stillAt(n)`, `reelLength`, and `cueSheet` |
| `scripts/inspect.mjs` | Unified `flat` screenshot and `measure` coordinate CLI |
| `scripts/render.mjs` | Frame-by-frame PNG and H.264 (`bt709` + `aq-mode=3`) renderer |
| `scripts/audio.mjs` | Deterministic 48 kHz audio mixer (`-15 LUFS`, `-c:v copy`) |
| `FRICTION.md` | Real production bugs hit and resolved across runs |
| `runs/2026-11-28-ojito-demo.md` | Run 1 log (`ojito.dev` v1 to v3) |
