# Run 1: `ojito.dev` perspective demo (2026-11-28)

First production run filming a live Astro landing (`https://ojito.dev/?theme=dark`) with an interactive macOS desktop (`Desk.astro`, `Panel.astro`, `story.ts`) on a tilted 3D plane.

## Output shipped

- Final master: `/Users/raillyhugo/Downloads/ojito-perspective-demo.mp4` (`12 MB`, `1920x1080`, `30 fps`, `18.400 s`, `5.24 Mbps`, full `bt709`, stereo `48 kHz` AAC, `-15.7` to `-16.3 dB` mean volume verified across all three thirds).
- 4K stills: `3840x2160` PNGs across all four product moments (`⌘⌘` Capture, `⌥⌥` Find, Looks private 2FA, Claude Code MCP).

## Iteration arc (v1 to v3)

| Version | Key changes | Result |
|---|---|---|
| v1 | Initial capture of `.desk` with `rz -24`, `p 1650`, 4 shots + end card | Crisp real UI, but wide-angle distortion, left edge of Shot 4 clipped, no sheen or rack focus, silent |
| v2 | Added inverse-masked `L0` DoF, telephoto `p 2600`, `#fx-sheen`, card glow, `rack()`, fixed Shot 4 margin, pre-generated grain tiles; hit and fixed Chrome `translateZ` + `backdrop-filter` GPU tile cutoff | Verified visual leap in side-by-side v1 vs v2 stills and video |
| v3 | Beat-aligned 5 shots (`18.4 s`), continuity `4 -> 5 -> 6`, `.mini` eyes framed in Shot 1, screen-space `#hud-keys` (`⌘⌘` / `⌥⌥`), brand-correct `148 px` end card with live eye blink, full `bt709` tags, and authentic Ojito audio (ElevenLabs `music_v2` `force_instrumental: true` 91 BPM groove + real macOS `Grab.aif` from `CaptureHUD.swift` + chord thock + subtle typing) | Approved by owner and exported to `~/Downloads/ojito-perspective-demo.mp4` |
