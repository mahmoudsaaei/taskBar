import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import test from "node:test";
import { transformWithEsbuild } from "vite";

const file = new URL("../src/mascot-motion.ts", import.meta.url);
const { code } = await transformWithEsbuild(readFileSync(file, "utf8"), file.pathname, { format: "cjs" });
const atlasFile = new URL("../src/mascot-workouts.ts", import.meta.url);
const atlasCode = await transformWithEsbuild(readFileSync(atlasFile, "utf8"), atlasFile.pathname, { format: "cjs" });
const atlasModule = { exports: {} };
runInNewContext(atlasCode.code, { module: atlasModule, exports: atlasModule.exports, require: (path) => path });

function fixture(reduced = false) {
  const listeners = new Map(), mediaListeners = new Map(), animations = [];
  const preference = { matches: reduced,
    addEventListener: (name, callback) => mediaListeners.set(name, callback),
    removeEventListener: (name) => mediaListeners.delete(name),
  };
  const document = { hidden: false,
    addEventListener: (name, callback) => listeners.set(name, callback),
    removeEventListener: (name) => listeners.delete(name),
  };
  let intersection, disconnected = false;
  const module = { exports: {} };
  runInNewContext(code, {
    module, exports: module.exports, require: () => atlasModule.exports, window: { matchMedia: () => preference }, document,
    IntersectionObserver: class {
      constructor(callback) { intersection = callback; }
      observe() {}
      disconnect() { disconnected = true; }
    },
  });
  const element = () => ({ animate(frames, timing) {
    const animation = { state: "running", frames, timing,
      play() { this.state = "running"; }, pause() { this.state = "paused"; }, cancel() { this.state = "cancelled"; } };
    animations.push(animation);
    return animation;
  } });
  const root = {}, actor = element(), sprite = element(), workout = element();
  return { ...module.exports, root, actor, sprite, workout, animations, listeners, mediaListeners,
    get disconnected() { return disconnected; },
    intersect(visible) { intersection([{ target: root, isIntersecting: visible, intersectionRatio: visible ? 1 : 0 }]); },
    hide(hidden) { document.hidden = hidden; listeners.get("visibilitychange")(); },
    reduce(matches) { preference.matches = matches; mediaListeners.get("change")(); },
  };
}

test("each mascot has several real poses and its own bounded, seamless routine", () => {
  const view = fixture();
  const routines = Object.keys(view.MASCOT_ROUTINES);
  assert.equal(routines.length, 7);
  const unique = new Set();
  for (const character of routines) {
    const sequence = view.mascotKeyframes(character, 7);
    unique.add(JSON.stringify(sequence));
    assert.ok(sequence.duration >= 18400 && sequence.duration <= 23400);
    for (const frames of [sequence.motion, sequence.poses, sequence.workout]) {
      assert.equal(frames[0].offset, 0);
      assert.equal(frames.at(-1).offset, 1);
      assert.ok(frames.every((frame, i) => Number.isFinite(frame.offset) && frame.offset >= (frames[i - 1]?.offset ?? 0) && frame.offset <= 1));
    }
    assert.equal(sequence.motion[0].transform, sequence.motion.at(-1).transform);
    assert.equal(sequence.poses[0].backgroundPosition, sequence.poses.at(-1).backgroundPosition);
    assert.ok(new Set(sequence.poses.map((pose) => pose.backgroundPosition)).size >= 5);
    for (const frame of sequence.motion) {
      const [x, y] = frame.transform.match(/translate3d\(([-\d.]+)px, ([-\d.]+)px/).slice(1).map(Number);
      assert.ok(Math.abs(x) <= 12 && y <= 0 && y >= -12, `${character}: keep the sprite inside its tile`);
    }
    for (const pose of sequence.poses) {
      assert.ok(parseFloat(pose.backgroundPosition) >= 0 && parseFloat(pose.backgroundPosition) <= 100);
      assert.equal(pose.easing, "steps(1, end)");
    }
  }
  assert.equal(unique.size, 7);
});

test("preview animation pauses offscreen and in hidden Settings, and cleans up on unmount", () => {
  const view = fixture();
  const stop = view.startMascotPreview(view.root, view.actor, view.sprite, "santa", 7, view.workout);
  const states = () => view.animations.map((animation) => animation.state);
  assert.deepEqual(states(), ["paused", "paused", "paused"]);
  view.intersect(true);
  assert.deepEqual(states(), ["running", "running", "running"]);
  view.hide(true);
  assert.deepEqual(states(), ["paused", "paused", "paused"]);
  view.hide(false);
  assert.deepEqual(states(), ["running", "running", "running"]);
  view.intersect(false);
  assert.deepEqual(states(), ["paused", "paused", "paused"]);
  stop();
  assert.deepEqual(states(), ["cancelled", "cancelled", "cancelled"]);
  assert.equal(view.listeners.size + view.mediaListeners.size, 0);
  assert.equal(view.disconnected, true);
});

test("reduced motion renders the resting pose and changes live without leaving animations behind", () => {
  const view = fixture(true);
  const stop = view.startMascotPreview(view.root, view.actor, view.sprite, "mochi", 7, view.workout);
  assert.equal(view.animations.length, 0);
  view.intersect(true);
  view.reduce(false);
  assert.deepEqual(view.animations.map((animation) => animation.state), ["running", "running", "running"]);
  view.reduce(true);
  assert.deepEqual(view.animations.map((animation) => animation.state), ["cancelled", "cancelled", "cancelled"]);
  stop();
  assert.equal(view.listeners.size + view.mediaListeners.size, 0);
});

test("all pets lift the complete native rig without overlapping their resting hands or losing a frame", () => {
  const view = fixture();
  const atlas = atlasModule.exports.WORKOUT_ATLAS;
  for (const character of Object.keys(view.MASCOT_ROUTINES)) {
    const sequence = view.mascotKeyframes(character, 7);
    const frames = sequence.workout.filter((frame) => frame.opacity === 1);
    assert.equal(frames.length, atlas.frames);
    assert.equal(new Set(frames.map((frame) => frame.backgroundPosition)).size, atlas.frames);
    assert.ok(Math.abs((frames.at(-1).offset - frames[0].offset) * sequence.duration - atlas.duration) < .001);
    for (let i = 0; i < frames.length; i++) {
      assert.equal(frames[i].backgroundPosition, view.workoutPosition(i));
      const resting = sequence.poses.findLast((frame) => frame.offset <= frames[i].offset);
      assert.equal(resting.opacity, 0, `${character}: resting hands visible during a lift`);
    }
    const image = new URL(`../src/${atlasModule.exports.WORKOUT_PREVIEWS[character]}`, import.meta.url);
    const png = readFileSync(image);
    assert.equal(png.readUInt32BE(16), atlas.width * atlas.columns);
    assert.equal(png.readUInt32BE(20), atlas.height * atlas.rows);
  }
});
