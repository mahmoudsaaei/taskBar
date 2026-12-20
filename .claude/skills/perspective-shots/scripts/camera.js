// Crafter Station 3D camera, anti-halo DoF, specular sheen, rack focus, and deterministic easing primitives.
if (window.CAPTURE?.root) {
  if (CAPTURE.root.htmlClass) document.documentElement.className = CAPTURE.root.htmlClass;
  if (CAPTURE.root.theme) document.documentElement.dataset.theme = CAPTURE.root.theme;
}

const VW = innerWidth;
const VH = innerHeight;
const ZOOM = 1.5;

/* ---------- Deterministic math & easing ---------- */
const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
const lerp = (a, b, t) => a + (b - a) * t;
const seg = (t, start, dur) => clamp((t - start) / dur);

function cubicBezier(p1x, p1y, p2x, p2y) {
  const B = (t, a, b) => 3 * (1 - t) * (1 - t) * t * a + 3 * (1 - t) * t * t * b + t * t * t;
  const dB = (t, a, b) => 3 * (1 - t) * (1 - t) * a + 6 * (1 - t) * t * (b - a) + 3 * t * t * (1 - b);
  const N = 64;
  const table = Float64Array.from({ length: N + 1 }, (_, i) => B(i / N, p1x, p2x));
  return (x) => {
    if (x <= 0) return 0;
    if (x >= 1) return 1;
    let i = 0;
    while (i < N - 1 && table[i + 1] < x) i++;
    let t = (i + (x - table[i]) / (table[i + 1] - table[i] || 1)) / N;
    for (let k = 0; k < 6; k++) {
      const slope = dB(t, p1x, p2x);
      if (Math.abs(slope) < 1e-7) break;
      t = clamp(t - (B(t, p1x, p2x) - x) / slope);
    }
    return B(t, p1y, p2y);
  };
}

const easeOutQuint = cubicBezier(0.23, 1, 0.32, 1);
const easeOutQuart = cubicBezier(0.165, 0.84, 0.44, 1);
const easeInOutCubic = cubicBezier(0.645, 0.045, 0.355, 1);
const drift = cubicBezier(0.37, 0, 0.63, 1);

function prng(seed) {
  let s = (Math.imul(seed ^ 0x9e3779b9, 0x85ebca6b) ^ 0xc2b2ae35) >>> 0 || 1;
  return () => {
    s ^= s << 13; s >>>= 0;
    s ^= s >>> 17;
    s ^= s << 5; s >>>= 0;
    return s / 4294967296;
  };
}

const mix = (a, b, p) =>
  Object.fromEntries(Object.keys(a).map((k) => [k, typeof a[k] === "number" ? lerp(a[k], b[k], p) : a[k]]));

const K = (key) => document.querySelectorAll(`[data-k="${key}"]`);
const setAll = (key, fn) => K(key).forEach(fn);

/* ---------- Micro-interaction helpers ---------- */
function swap(prev, cur, since) {
  if (since < 0) return { text: prev, style: "" };
  if (since < 0.12) {
    const p = easeOutQuint(since / 0.12);
    return { text: prev, style: `opacity:${(1 - p).toFixed(3)};filter:blur(${(2 * p).toFixed(2)}px);transform:translateY(${(-3 * p).toFixed(2)}px)` };
  }
  const p = easeOutQuint(clamp((since - 0.12) / 0.2));
  return { text: cur, style: `opacity:${p.toFixed(3)};filter:blur(${(2 * (1 - p)).toFixed(2)}px);transform:translateY(${(3 * (1 - p)).toFixed(2)}px)` };
}

function pulse(since) {
  if (since < 0) return 0;
  return since < 0.12 ? easeOutQuint(since / 0.12) : 1 - easeInOutCubic(clamp((since - 0.12) / 0.9));
}

/* ---------- 3-layer stage (sharp inverse-masked + soft + heavy blur) ---------- */
let LAYERS = [];
const sceneOf = (L, name) => L.scenes.find((s) => s.dataset.s === name);

function buildLayers() {
  LAYERS = ["L0", "L1", "L2"].map((id) => {
    const el = document.getElementById(id);
    el.innerHTML = Object.keys(PAGE)
      .map(
        (s) =>
          `<div class="cam-wrap" data-s="${s}"><div class="cam-rig"><div class="scene-node" data-s="${s}"><div class="scene-zoom" style="zoom:${ZOOM};width:${PAGE[s][0]}px;height:${PAGE[s][1]}px">${CAPTURE[s]}</div></div></div></div>`
      )
      .join("");
    const scenes = [...el.querySelectorAll(".scene-node")];
    for (const s of scenes) {
      const zoom = s.firstElementChild;
      const page = zoom.firstElementChild;
      const [w, h] = PAGE[s.dataset.s];
      if (typeof cleanChrome === "function") cleanChrome(page);
      if (typeof BUILD !== "undefined") BUILD[s.dataset.s]?.(zoom);
      page.style.width = `${w}px`;
      page.style.height = `${h}px`;
    }
    return { el, cams: [...el.querySelectorAll(".cam-wrap")], scenes };
  });
}

function withSceneShown(name, fn) {
  for (const L of LAYERS) sceneOf(L, name).style.display = "block";
  try { return fn(); } finally { for (const L of LAYERS) sceneOf(L, name).style.display = "none"; }
}

/* ---------- 3D camera rig & projector ---------- */
function projector(c) {
  const m = new DOMMatrix()
    .translate(VW / 2 + c.ox, VH / 2 + c.oy, c.dz)
    .rotateAxisAngle(1, 0, 0, c.rx)
    .rotateAxisAngle(0, 0, 1, c.rz);
  return (x, y, z = 0) => {
    const p = m.transformPoint(new DOMPoint(x, y, z, 1));
    const k = c.p / (c.p - p.z);
    return { x: VW / 2 + (p.x - VW / 2) * k, y: VH / 2 + (p.y - VH / 2) * k, z: p.z };
  };
}

function unproject(c, sx, sy) {
  const m = new DOMMatrix()
    .translate(VW / 2 + c.ox, VH / 2 + c.oy, c.dz)
    .rotateAxisAngle(1, 0, 0, c.rx)
    .rotateAxisAngle(0, 0, 1, c.rz)
    .inverse();
  const e = m.transformPoint(new DOMPoint(VW / 2, VH / 2, c.p, 1));
  const q = m.transformPoint(new DOMPoint(sx, sy, 0, 1));
  const k = e.z / (e.z - q.z);
  return { x: e.x + (q.x - e.x) * k + c.tx, y: e.y + (q.y - e.y) * k + c.ty };
}

function placeCameras(list) {
  document.getElementById("endcard").style.display = "none";
  for (const L of LAYERS) {
    L.el.style.visibility = "visible";
    for (const cam of L.cams) cam.style.display = "none";
    list.forEach(([c, alpha], i) => {
      const cam = L.cams.find((x) => x.dataset.s === c.scene);
      const scene = cam.querySelector(".scene-node");
      Object.assign(cam.style, { display: "block", opacity: alpha, zIndex: i, perspective: `${c.p}px` });
      cam.firstElementChild.style.transform = `translate3d(${VW / 2 + c.ox}px, ${VH / 2 + c.oy}px, ${c.dz}px) rotateX(${c.rx}deg) rotateZ(${c.rz}deg)`;
      scene.style.display = "block";
      scene.style.transform = `translate(${-c.tx}px, ${-c.ty}px)`;
    });
  }
}

const placeCamera = (c) => placeCameras([[c, 1]]);

/* ---------- Anti-halo DoF, lighting falloff, and camera-tracked specular sheen ---------- */
function camFocus(c) {
  return {
    x: c.fx ?? c.tx,
    y: c.fy ?? c.ty,
    band: c.band ?? 220,
    r1: c.r1 ?? 540,
    r2: c.r2 ?? 1080,
    b1: c.b1 ?? 2.3,
    b2: c.b2 ?? 6.5,
  };
}

const focusAtScreen = (c, sx, sy, f) => ({ ...unproject(c, sx, sy), ...f });

function rack(from, to, at, dur, extra = {}) {
  return (t) => {
    const p = easeInOutCubic(seg(t, at, dur));
    return {
      x: lerp(from.x, to.x, p),
      y: lerp(from.y, to.y, p),
      band: lerp(from.band ?? 220, to.band ?? 220, p),
      r1: lerp(from.r1 ?? 540, to.r1 ?? 540, p),
      r2: lerp(from.r2 ?? 1080, to.r2 ?? 1080, p),
      b1: lerp(from.b1 ?? 2.3, to.b1 ?? 2.3, p),
      b2: lerp(from.b2 ?? 6.5, to.b2 ?? 6.5, p),
      ...extra,
    };
  };
}

function applyFocus(c, f) {
  const proj = projector(c);
  const lx = f.x - c.tx;
  const ly = f.y - c.ty;
  const a = proj(lx, ly), b = proj(lx + 1, ly), d = proj(lx, ly + 1);
  let gx = b.z - a.z, gy = d.z - a.z;
  const gl = Math.hypot(gx, gy) || 1;
  gx /= -gl; gy /= -gl;

  const at = (s) => proj(lx + gx * s, ly + gy * s);
  const far = at(400);
  const ang = Math.atan2(far.x - a.x, -(far.y - a.y));
  const ux = Math.sin(ang), uy = -Math.cos(ang);
  const len = Math.abs(VW * ux) + Math.abs(VH * uy);
  const pos = (s) => {
    const p = at(s);
    if (c.p - p.z < 60) return s < 0 ? -300 : 400;
    return (((p.x - VW / 2) * ux + (p.y - VH / 2) * uy) / len + 0.5) * 100;
  };

  const deg = (ang * 180) / Math.PI;
  let last = -Infinity;
  const pct = (v) => { last = Math.max(last, v); return `${last.toFixed(2)}%`; };
  const reset = () => (last = -Infinity);

  reset();
  const sharp = `linear-gradient(${deg}deg, transparent ${pct(pos(-f.r2 * 0.95))}, #000 ${pct(pos(-f.r1))}, #000 ${pct(pos(f.r1))}, transparent ${pct(pos(f.r2 * 0.95))})`;
  reset();
  const soft = `linear-gradient(${deg}deg, #000 ${pct(pos(-f.r1))}, transparent ${pct(pos(-f.band))}, transparent ${pct(pos(f.band))}, #000 ${pct(pos(f.r1))})`;
  reset();
  const heavy = `linear-gradient(${deg}deg, #000 ${pct(pos(-f.r2))}, transparent ${pct(pos(-f.r1))}, transparent ${pct(pos(f.r1 * 1.05))}, #000 ${pct(pos(f.r2))})`;

  LAYERS[0].el.style.cssText = `-webkit-mask-image: ${sharp}; mask-image: ${sharp}`;
  LAYERS[1].el.style.cssText = `filter: blur(${f.b1}px); -webkit-mask-image: ${soft}; mask-image: ${soft}`;
  LAYERS[2].el.style.cssText = `filter: blur(${f.b2}px); -webkit-mask-image: ${heavy}; mask-image: ${heavy}`;

  reset();
  document.getElementById("fx-light").style.background =
    `linear-gradient(${deg}deg, rgb(0 0 0 / 0.10) ${pct(pos(-f.r2))}, transparent ${pct(pos(-f.band))}, transparent ${pct(pos(f.band * 0.6))}, rgb(0 0 0 / 0.36) ${pct(pos(f.r2 * 1.6))})`;

  const sheen = document.getElementById("fx-sheen");
  if (sheen) {
    const shift = 46 + (c.ox || 0) * 0.08 + (c.rz || 0) * 0.18;
    const sDeg = (deg + 52).toFixed(1);
    sheen.style.background = `linear-gradient(${sDeg}deg, transparent ${(shift - 20).toFixed(1)}%, rgba(255, 242, 224, 0.045) ${(shift - 4).toFixed(1)}%, rgba(255, 250, 242, 0.075) ${shift.toFixed(1)}%, rgba(255, 236, 210, 0.03) ${(shift + 7).toFixed(1)}%, transparent ${(shift + 22).toFixed(1)}%)`;
    const mask = "radial-gradient(ellipse 68% 64% at 52% 54%, #000 35%, transparent 92%)";
    sheen.style.webkitMaskImage = mask;
    sheen.style.maskImage = mask;
  }
  document.getElementById("fx-vig").style.opacity = 1;
}

document.getElementById("fx-vig").style.background =
  "radial-gradient(ellipse 80% 80% at 50% 50%, transparent 56%, rgb(0 0 0 / 0.34) 100%)";

/* ---------- Pre-generated grain tiles with seeded per-frame offset ---------- */
const gctx = document.getElementById("grain").getContext("2d");
const GTILES = Array.from({ length: 16 }, (_, idx) => {
  const c = document.createElement("canvas");
  c.width = 256; c.height = 256;
  const ctx = c.getContext("2d");
  const img = ctx.createImageData(256, 256);
  const d = img.data;
  const r = prng(2000 + idx);
  for (let i = 0; i < d.length; i += 4) {
    const v = r() * 255;
    d[i] = d[i + 1] = d[i + 2] = v;
    d[i + 3] = 255;
  }
  ctx.putImageData(img, 0, 0);
  return gctx.createPattern(c, "repeat");
});

function grain(frame) {
  const r = prng(5000 + frame);
  const idx = Math.floor(r() * GTILES.length);
  const ox = Math.floor(r() * 256);
  const oy = Math.floor(r() * 256);
  gctx.save();
  gctx.translate(-ox, -oy);
  gctx.fillStyle = GTILES[idx];
  gctx.fillRect(ox, oy, 1920, 1080);
  gctx.restore();
}

/* ---------- Camera move builders (linear track + cruise arc) ---------- */
function track(base, from, to, dur) {
  return { dur, path: (t) => mix({ ...base, ...from }, { ...base, ...to }, clamp(t / dur)) };
}

function cruise(x) {
  if (x <= 0) return 0;
  if (x >= 1) return 1;
  const ramp = 0.25;
  const speed = 1 / (1 - ramp);
  if (x < ramp) return 0.5 * speed * (x * x) / ramp;
  if (x > 1 - ramp) return 1 - 0.5 * speed * ((1 - x) * (1 - x)) / ramp;
  return 0.5 * speed * ramp + speed * (x - ramp);
}

function arc(base, from, to, dur) {
  return { dur, path: (t) => mix({ ...base, ...from }, { ...base, ...to }, cruise(clamp(t / dur))) };
}

/* ---------- End card focus reveal ---------- */
function endCard(t, alpha = 1) {
  for (const L of LAYERS) L.el.style.visibility = alpha >= 1 ? "hidden" : "visible";
  const el = document.getElementById("endcard");
  el.style.display = "flex";
  el.style.opacity = alpha;
  const reveal = (key, at) => {
    const p = easeOutQuint(seg(t, at, 0.7));
    setAll(key, (n) => {
      n.style.opacity = p.toFixed(3);
      n.style.filter = `blur(${(12 * (1 - p)).toFixed(2)}px)`;
    });
  };
  reveal("end-logo", 0.15);
  reveal("end-title", 0.35);
  reveal("end-url", 0.90);
}
