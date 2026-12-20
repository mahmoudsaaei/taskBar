import { useEffect, useRef, type CSSProperties } from "react";
import type { MascotCharacter } from "./config";
import { MASCOT_FRAME_COUNT, MASCOT_PREVIEWS } from "./mascots";
import { WORKOUT_ATLAS, WORKOUT_PREVIEWS } from "./mascot-workouts";
import { posePosition, startMascotPreview } from "./mascot-motion";

/** The Dock's poses at a fixed cell size, animated only while the tile is visible. */
export function MascotPreview({ character, enabled = true }: { character: MascotCharacter; enabled?: boolean }) {
  const root = useRef<HTMLSpanElement>(null);
  const actor = useRef<HTMLSpanElement>(null);
  const sprite = useRef<HTMLSpanElement>(null);
  const workout = useRef<HTMLSpanElement>(null);
  const preview = MASCOT_PREVIEWS[character];
  useEffect(() => {
    if (enabled && root.current && actor.current && sprite.current && workout.current) {
      return startMascotPreview(root.current, actor.current, sprite.current, character, MASCOT_FRAME_COUNT, workout.current);
    }
  }, [character, enabled]);
  return <span ref={root} className="preview-screen preview-screen-mascot" data-character={character} aria-hidden="true">
    <span className="mascot-shadow" />
    <span className="mascot-anchor" style={{ width: preview.width * 2.8, height: preview.height * 2.8 }}>
      <span ref={actor} className="mascot-actor">
        <span ref={sprite} className="mascot-sprite" style={{
          backgroundImage: `url(${preview.src})`, backgroundSize: `${MASCOT_FRAME_COUNT * 100}% 100%`,
          backgroundPosition: posePosition(2, MASCOT_FRAME_COUNT),
        } as CSSProperties} />
      </span>
    </span>
    <span ref={workout} className="mascot-workout" style={{
      width: WORKOUT_ATLAS.width * 2.8 / WORKOUT_ATLAS.cell,
      height: WORKOUT_ATLAS.height * 2.8 / WORKOUT_ATLAS.cell,
      backgroundImage: `url(${WORKOUT_PREVIEWS[character]})`,
      backgroundSize: `${WORKOUT_ATLAS.columns * 100}% ${WORKOUT_ATLAS.rows * 100}%`,
    }} />
  </span>;
}
