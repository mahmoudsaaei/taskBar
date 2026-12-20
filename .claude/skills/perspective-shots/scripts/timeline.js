// Timeline runtime: builds layers, publishes window.reelLength, frameAt(t), stillAt(n), and cueSheet.
buildLayers();
if (typeof afterBuild === "function") afterBuild();

const reelName = location.hash.slice(1) || window.REEL || Object.keys(REELS)[0];
const reel = REELS[reelName];
if (!reel) throw new Error(`Unknown reel "${reelName}"`);
const stretch = (typeof SPEEDS !== "undefined" && SPEEDS[reelName]) || 1;

function cameraFor(shot, local) {
  if (shot.path) return shot.path(local);
  return mix(shot.cam[0], shot.cam[1], clamp(local / shot.dur));
}

function overlapAfter(i) {
  const a = reel[i], b = reel[i + 1];
  if (!b) return 0;
  const samePage = !a.end && !b.end && cameraFor(a, 0).scene === cameraFor(b, 0).scene;
  return samePage ? 0 : (b.xfade ?? 0);
}

const starts = [];
let total = 0;
reel.forEach((shot, i) => {
  starts.push(total);
  total += shot.dur - overlapAfter(i);
});

window.reelLength = total * stretch;
window.cueSheet = reel.flatMap((shot, i) =>
  (shot.sfx || []).map((c) => ({ ...c, t: Number(((starts[i] + c.t) * stretch).toFixed(4)) }))
);

window.frameAt = (seconds) => {
  grain(Math.round(seconds * 60));
  const t = seconds / stretch;
  const live = [];
  reel.forEach((shot, i) => {
    const local = t - starts[i];
    const last = i === reel.length - 1;
    if (local >= 0 && (local < shot.dur || last)) live.push({ shot, i, local });
  });

  const [under, over] = live.length > 1 ? live.slice(-2) : [live[0], null];
  const mixIn = over ? easeInOutCubic(clamp(over.local / overlapAfter(under.i))) : 0;
  const onStage = [under, over].filter((x) => x && !x.shot.end);
  const card = [under, over].find((x) => x && x.shot.end);

  if (onStage.length) {
    const cams = onStage.map((x) => cameraFor(x.shot, x.local));
    placeCameras(cams.map((c, k) => [c, k === 0 ? 1 : mixIn]));
    onStage.forEach((x) => x.shot.state?.(x.local));
    const lead = cams.length > 1 && mixIn > 0.5 ? 1 : 0;
    const leadShot = onStage[lead];
    const foc = leadShot.shot.focus ? leadShot.shot.focus(leadShot.local, cams[lead]) : camFocus(cams[lead]);
    applyFocus(cams[lead], foc);
  }
  if (card) {
    const hud = document.getElementById("hud-keys");
    if (hud) hud.style.opacity = "0";
    endCard(card.local, card === over ? mixIn : 1);
    card.shot.endState?.(card.local);
  }
};

window.stillAt = (n) => {
  const still = STILLS[n - 1];
  if (!still) throw new Error(`Still ${n} not found (STILLS length: ${STILLS.length})`);
  grain(n);
  placeCamera(still.cam);
  still.state?.();
  applyFocus(still.cam, still.focus ?? camFocus(still.cam));
};

window.frameAt(0);
