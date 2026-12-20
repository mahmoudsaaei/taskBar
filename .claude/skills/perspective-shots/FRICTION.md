# Friction log: perspective-shots

Real bugs and taste misses encountered in production runs, promoted into `scripts/` and `SKILL.md`.

## Run 1: `ojito.dev` (2026-11-28)

1. **Relative `/img/` and `/icons/` assets broke under `file://`.**
   - Capturing only `.woff2` fonts left local images and CSS `url("/img/...")` wallpapers broken on Astro/Next landings.
   - Fix: copy `public/img` and `public/icons` into `capture/` and rewrite `/img/` and `/icons/` paths in both captured HTML and `capture/app.css`.

2. **Theme mismatch between capture and render.**
   - Capturing in dark mode without propagating `THEME` / `colorScheme` to `inspect.mjs` and `render.mjs` (or losing `data-theme` on `<html>`) caused dark pages to render light.
   - Fix: persist `data-theme` in `capture/data.js` and pass `THEME` consistently across every Playwright script.

3. **Viewport units (`svh` / `vw`) relayouted `.desk` in the `1920x1080` stage.**
   - `.desk` sized with `73svh` x `min(1240px, 92vw)` shifted to `y=746` in zoomed scene space.
   - Fix: pin stage containers to fixed pixel dimensions in `index.html` and always aim with `scripts/inspect.mjs measure`.

4. **Chrome GPU tile cutoff with `translateZ` + `backdrop-filter: blur(40px)` at 4K.**
   - Putting `preserve-3d` + `translateZ` on `backdrop-filter` surfaces across 4 masked/blurred layers at `SCALE=2` (3840x2160) caused hard black rectangular compositor clips.
   - Fix: stay at 3 layers (`L0..L2`) with an inverse mask on `L0` synchronized to `L1` full opacity, and create elevation with layered drop shadows and rim highlights.

5. **`ffmpeg` left `color_primaries` and `color_transfer` as `unknown` (BT.601 color shift).**
   - Passing `-color_primaries bt709` alone without an explicit scale matrix and `x264` VUI params left metadata `unknown` in `ffprobe`.
   - Fix: `-vf scale=out_color_matrix=bt709:out_range=tv,format=yuv420p` plus `-x264-params aq-mode=3:colorprim=bt709:transfer=bt709:colormatrix=bt709`.

6. **ElevenLabs `music_v2` `composition_plan` introduced faint vocals.**
   - `force_instrumental: true` only works in `prompt` mode; chunk `text` in `composition_plan` can trigger singing.
   - Fix: use `prompt` mode with `"force_instrumental": true` for guaranteed instrumental beds.

7. **Sleepy felt piano and crowded foley clashed with Ojito's real brand identity.**
   - A 75 BPM felt piano + marimba/paper/hush foley felt off-brand next to Ojito's real sound (91 BPM Apple Mac mini / Spline groove + macOS `Grab.aif` from `CaptureHUD.swift` + shortcut chord thock).
   - Fix: inspect the app's source code and approved launch films first; keep SFX minimal and product-native.

8. **`ffmpeg` `sidechaincompress` truncated the music bed at 5.3 s.**
   - When the shorter SFX sidechain input hit EOF at 5.3 s, `sidechaincompress` stopped outputting, leaving `6..18.4 s` at `-91 dB`.
   - Fix: mix directly with `amix=inputs=2:duration=first:normalize=0` (bed as input 0) and verify early/mid/late slices with `ffmpeg -af volumedetect`.
