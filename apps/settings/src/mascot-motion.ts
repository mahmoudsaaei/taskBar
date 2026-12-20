import type { MascotCharacter } from "./config";
import { WORKOUT_ATLAS } from "./mascot-workouts";

// Frames are exported in this order from the Dock renderer.
const POSE = { idle: 0, blink: 1, happy: 2, walk: 3, wave: 4, love: 5, loveStep: 6 } as const;
type Pose = keyof typeof POSE;
type Beat = { at: number; pose?: Pose; x?: number; y?: number; sx?: number; sy?: number; tilt?: number };
type Routine = { duration: number; phase: number; beats: Beat[] };

const blink = (at: number): Beat[] => [{ at, pose: "blink" }, { at: at + .16, pose: "idle" }];
const walk = (at: number, duration: number, from: number, to: number): Beat[] =>
  Array.from({ length: 9 }, (_, i) => ({
    at: at + duration * i / 8, x: from + (to - from) * i / 8,
    pose: i % 2 ? "walk" : "idle",
  }));
const hop = (at: number, height = 8): Beat[] => [
  { at, y: 0, sx: 1.07, sy: .94, pose: "happy" },
  { at: at + .16, y: -height, sx: .97, sy: 1.03 },
  { at: at + .36, y: 0, sx: 1.07, sy: .94 },
  { at: at + .5, sx: 1, sy: 1, pose: "idle" },
];
const wave = (at: number): Beat[] => [
  ...Array.from({ length: 6 }, (_, i): Beat => ({ at: at + i * .2, pose: i % 2 ? "wave" : "happy" })),
  { at: at + 1.2, pose: "idle" },
];
const love = (at: number): Beat[] => [
  { at, pose: "love" }, { at: at + .25, pose: "loveStep" },
  { at: at + .5, pose: "love" }, { at: at + .75, pose: "loveStep" },
  { at: at + 1.1, pose: "happy" },
];

/** Short character-specific acts with quiet intervals, rather than synchronized loops. */
export const MASCOT_ROUTINES: Record<MascotCharacter, Routine> = {
  crab: { duration: 12, phase: .1, beats: [
    ...blink(.3), ...walk(1.2, 1.8, 0, -10), ...hop(3.6, 6),
    ...walk(5.5, 2, -10, 10), ...wave(8), ...walk(10, 1.6, 10, 0),
  ] },
  cat: { duration: 14, phase: .24, beats: [
    ...blink(.5), ...walk(1.5, 2.2, 0, -10),
    { at: 4.3, sx: 1.08, sy: .92, tilt: -3, pose: "blink" },
    { at: 4.9, sx: 1, sy: 1, tilt: 0, pose: "idle" },
    ...hop(5.8), ...love(7.5), ...walk(9.5, 2.2, -10, 0), ...blink(12.4),
  ] },
  fox: { duration: 13, phase: .42, beats: [
    { at: .4, tilt: -4 }, { at: .9, tilt: 4 }, { at: 1.4, tilt: 0 },
    ...walk(1.8, 2, 0, 11), ...hop(4.4, 7), ...love(6.1),
    ...walk(8.6, 2, 11, 0), ...blink(11.3),
  ] },
  capybara: { duration: 16, phase: .05, beats: [
    ...blink(.8), ...walk(2, 3, 0, 8),
    { at: 5.8, sy: .97, pose: "blink" }, { at: 6.3, sy: 1, pose: "idle" },
    ...love(6.9), ...blink(8.2), ...walk(10, 3, 8, 0), ...hop(13.8, 3), ...blink(15),
  ] },
  mochi: { duration: 11.5, phase: .16, beats: [
    ...blink(.4), ...hop(1.5, 9), ...hop(2.4, 12), ...love(4),
    ...walk(6, 1.6, 0, 8), ...hop(8.2), ...walk(9.2, 1.6, 8, 0),
  ] },
  girl: { duration: 14.5, phase: .08, beats: [
    ...wave(.3), ...walk(2.2, 2, 0, -10), ...hop(4.8, 7), ...love(6.5),
    ...walk(8.5, 2.2, -10, 0), ...hop(11.3, 6), ...blink(13),
  ] },
  santa: { duration: 15, phase: 0, beats: [
    ...wave(.3), ...walk(2.6, 2, 0, 9), ...hop(5.2, 6), ...hop(6, 6),
    ...love(7.4), ...walk(9.8, 2.2, 9, 0), ...wave(12.7), ...blink(14.3),
  ] },
};

export const posePosition = (index: number, frames: number) => `${index / (frames - 1) * 100}% 0`;

export const workoutPosition = (index: number) =>
  `${index % WORKOUT_ATLAS.columns / (WORKOUT_ATLAS.columns - 1) * 100}% ${Math.floor(index / WORKOUT_ATLAS.columns) / (WORKOUT_ATLAS.rows - 1) * 100}%`;

export function mascotKeyframes(character: MascotCharacter, frames: number) {
  const routine = MASCOT_ROUTINES[character];
  const start = routine.duration + .4;
  const end = start + WORKOUT_ATLAS.duration / 1000;
  const duration = end + .4;
  const beats: Beat[] = [{ at: 0, pose: "happy" }, ...routine.beats,
    { at: routine.duration, x: 0, y: 0, sx: 1, sy: 1, tilt: 0, pose: "happy" }];
  const state = { x: 0, y: 0, sx: 1, sy: 1, tilt: 0, pose: "happy" as Pose };
  const motion: Keyframe[] = [], poses: Keyframe[] = [];
  for (const beat of beats) {
    Object.assign(state, beat);
    const offset = beat.at / duration;
    motion.push({ offset, transform: `translate3d(${state.x}px, ${state.y}px, 0) rotate(${state.tilt}deg) scale(${state.sx}, ${state.sy})` });
    poses.push({ offset, opacity: 1, backgroundPosition: posePosition(POSE[state.pose], frames), easing: "steps(1, end)" });
  }
  motion.push({ ...motion.at(-1), offset: 1 });
  // Swap complete poses: the lifting body has no resting hands underneath.
  for (const [at, opacity] of [[start, 0], [end, 0], [end + .001, 1], [duration, 1]]) {
    poses.push({ offset: at / duration, opacity, backgroundPosition: posePosition(POSE.happy, frames), easing: "steps(1, end)" });
  }
  const workout: Keyframe[] = [{ offset: 0, opacity: 0, backgroundPosition: workoutPosition(0), easing: "steps(1, end)" }];
  for (let i = 0; i < WORKOUT_ATLAS.frames; i++) {
    workout.push({ offset: (start + (end - start) * i / (WORKOUT_ATLAS.frames - 1)) / duration,
      opacity: 1, backgroundPosition: workoutPosition(i), easing: "steps(1, end)" });
  }
  workout.push({ offset: (end + .001) / duration, opacity: 0, backgroundPosition: workoutPosition(0), easing: "steps(1, end)" },
    { offset: 1, opacity: 0, backgroundPosition: workoutPosition(0), easing: "steps(1, end)" });
  return { motion, poses, workout, duration: duration * 1000, delay: -routine.phase * duration * 1000 };
}

/** Browser-owned animation; no JS frame timer or React render loop. */
export function startMascotPreview(root: HTMLElement, actor: HTMLElement, sprite: HTMLElement, character: MascotCharacter, frames: number, workout: HTMLElement) {
  if (typeof actor.animate !== "function") return () => {};
  const preference = window.matchMedia("(prefers-reduced-motion: reduce)");
  const sequence = mascotKeyframes(character, frames);
  let visible = false;
  let animations: Animation[] = [];
  const updatePlayback = () => {
    for (const animation of animations) {
      if (visible && !document.hidden && !preference.matches) animation.play();
      else animation.pause();
    }
  };
  const configure = () => {
    animations.forEach((animation) => animation.cancel());
    animations = [];
    if (!preference.matches) {
      const timing = { duration: sequence.duration, delay: sequence.delay, iterations: Infinity, fill: "both" as const };
      animations = [actor.animate(sequence.motion, timing), sprite.animate(sequence.poses, timing), workout.animate(sequence.workout, timing)];
    }
    updatePlayback();
  };
  const observer = typeof IntersectionObserver === "function" ? new IntersectionObserver((entries) => {
    visible = entries.some((entry) => entry.target === root && entry.isIntersecting && entry.intersectionRatio > 0);
    updatePlayback();
  }) : null;
  if (observer) observer.observe(root);
  else visible = true;
  preference.addEventListener("change", configure);
  document.addEventListener("visibilitychange", updatePlayback);
  configure();
  return () => {
    observer?.disconnect();
    preference.removeEventListener("change", configure);
    document.removeEventListener("visibilitychange", updatePlayback);
    animations.forEach((animation) => animation.cancel());
  };
}
