import { useEffect, useRef, useState } from "react";
import { Card, Row, SubRow, Select, Toggle } from "./controls";
import { applyWallpaper, loadWallpaperSelection, loadWallpaperSlideshow, setWallpaperSlideshow, loadWallpaperPreview, type WallpaperSlideshow, type WallpaperProgress } from "./config";
import { WALLPAPERS } from "./wallpaper-catalog";

// Stable preview crops, distributed by accumulated height rather than repeating
// the same six-card sequence down every CSS column. No DOM measurements/listeners.
const previewRatios = [4 / 3, 1, 16 / 9, 5 / 4, 16 / 10, 7 / 6];
const wallpaperColumns: Array<Array<typeof WALLPAPERS[number] & { ratio: number }>> = [[], [], [], []];
const columnHeights = [0, 0, 0, 0];
for (const [index, wallpaper] of WALLPAPERS.entries()) {
  const ratio = previewRatios[index % previewRatios.length];
  const column = columnHeights.indexOf(Math.min(...columnHeights));
  wallpaperColumns[column].push({ ...wallpaper, ratio });
  columnHeights[column] += 1 / ratio;
}

interface WallpaperTexts {
  wallpaperGalleryTitle: string;
  wallpaperApplyLabel: string;
  wallpaperApplying: string;
  wallpaperApplyError: string;
  wallpaperNames: readonly string[];
  wallpaperAutomatic: string;
  wallpaperAutomaticHint: string;
  wallpaperInterval: string;
  wallpaperIntervalOptions: readonly string[];
  wallpaperSlideshowPreparing: string;
  wallpaperSlideshowError: string;
  saveRetry: string;
  saveErrorDetails: string;
}

export function WallpaperGallery({ texts, onApplied }: { texts: WallpaperTexts; onApplied: (preview: string) => void }) {
  const [selected, setSelected] = useState<number | null>(null);
  const [pending, setPending] = useState<number | null>(null);
  const [failed, setFailed] = useState(false);
  const [slideshow, setSlideshow] = useState<WallpaperSlideshow>();
  const [changing, setChanging] = useState(false);
  const [slideshowError, setSlideshowError] = useState<string>();
  const [progress, setProgress] = useState<WallpaperProgress>();
  const retryChange = useRef<{ enabled: boolean; minutes: number } | null>(null);
  const busy = useRef(false);
  const revision = useRef(0);
  const mounted = useRef(true);
  const reload = useRef<() => void>(() => {});

  useEffect(() => {
    let alive = true;
    mounted.current = true;
    const refresh = () => {
      if (busy.current) return;
      const current = ++revision.current;
      loadWallpaperSelection().then((id) => {
        if (alive && revision.current === current) setSelected(id);
      }).catch(() => { /* A failed selection read must not prevent a choice. */ });
      loadWallpaperSlideshow().then((state) => {
        if (alive && revision.current === current) { setSlideshow(state); setSlideshowError(undefined); retryChange.current = null; }
      }).catch((error) => { if (alive && revision.current === current) { setSlideshow(undefined); setSlideshowError(String(error)); } });
    };
    reload.current = refresh;
    refresh();
    // Read only on entry/focus, never poll or overwrite a change made in Windows.
    window.addEventListener("focus", refresh);
    return () => { alive = false; mounted.current = false; window.removeEventListener("focus", refresh); };
  }, []);

  const choose = async (id: number, preview: string) => {
    if (busy.current) return;
    busy.current = true;
    revision.current += 1;
    setPending(id);
    setFailed(false);
    try {
      await applyWallpaper(id);
      onApplied(preview);
      if (mounted.current) setSelected(id);
      try {
        const state = await loadWallpaperSlideshow();
        if (mounted.current) { setSlideshow(state); setSlideshowError(undefined); retryChange.current = null; }
      } catch (error) {
        if (mounted.current) { setSlideshow(undefined); setSlideshowError(String(error)); retryChange.current = null; }
      }
    } catch {
      if (mounted.current) setFailed(true);
    } finally {
      busy.current = false;
      if (mounted.current) setPending(null);
    }
  };

  const changeSlideshow = async (enabled: boolean, minutes: number) => {
    if (busy.current) return;
    busy.current = true;
    const current = ++revision.current;
    setChanging(true);
    setSlideshowError(undefined);
    setProgress(undefined);
    retryChange.current = null;
    try {
      const state = await setWallpaperSlideshow(enabled, minutes, (value) => {
        if (mounted.current && busy.current && revision.current === current) setProgress(value);
      });
      if (mounted.current) setSlideshow(state);
    } catch (error) {
      // A system call can partially succeed. Re-read rather than guessing state.
      let applied = false;
      try {
        const state = await loadWallpaperSlideshow();
        if (mounted.current) setSlideshow(state);
        applied = state.enabled === enabled && (!enabled || state.intervalMinutes === minutes);
      } catch { if (mounted.current) setSlideshow(undefined); }
      if (mounted.current && !applied) {
        setSlideshowError(String(error));
        retryChange.current = { enabled, minutes };
      }
    } finally {
      busy.current = false;
      if (mounted.current) setChanging(false);
    }
    // Auxiliary gallery reads cannot turn a confirmed Windows change into an
    // activation failure. Guard late results against a newer user operation.
    const selected = await loadWallpaperSelection().catch(() => null);
    if (mounted.current && revision.current === current) setSelected(selected);
    const preview = await loadWallpaperPreview();
    if (mounted.current && revision.current === current && preview) onApplied(preview);
  };

  const intervals = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
  const minutes = slideshow?.intervalMinutes ?? 4;
  const supportedInterval = intervals.includes(minutes);
  const options = intervals.map((value, index) => ({ value: String(value), label: texts.wallpaperIntervalOptions[index] }));

  return <Card title={texts.wallpaperGalleryTitle}>
    <Row label={texts.wallpaperAutomatic} hint={texts.wallpaperAutomaticHint}>
      <Toggle label={texts.wallpaperAutomatic} checked={slideshow?.enabled} disabled={changing || pending !== null}
        onChange={(enabled) => void changeSlideshow(enabled, supportedInterval ? minutes : 4)} />
    </Row>
    <SubRow open={slideshow?.enabled ?? false} label={texts.wallpaperInterval}>
      <Select label={texts.wallpaperInterval} value={supportedInterval ? String(minutes) : ""} options={options}
        placeholder={supportedInterval ? undefined : "—"}
        disabled={changing || pending !== null} onChange={(value) => void changeSlideshow(true, Number(value))} />
    </SubRow>
    {changing || slideshowError ? <div className="wallpaper-status" role={slideshowError ? "alert" : "status"}>
      {slideshowError ? texts.wallpaperSlideshowError : texts.wallpaperSlideshowPreparing}
      {changing && progress ? <span> {progress.completed}/{progress.total}</span> : null}
      {slideshowError ? <>
        <button type="button" className="push" disabled={changing || pending !== null} onClick={() => {
          const request = retryChange.current;
          if (request) void changeSlideshow(request.enabled, request.minutes);
          else reload.current();
        }}>{texts.saveRetry}</button>
        <details><summary>{texts.saveErrorDetails}</summary><span>{slideshowError}</span></details>
      </> : null}
    </div> : null}
    <div className="wallpaper-grid">
      {wallpaperColumns.map((column, index) => <div className="wallpaper-column" key={index}>
        {column.map(({ id, preview, width, height, ratio }) => {
          const name = texts.wallpaperNames[id - 1];
          return <button type="button" className="wallpaper-choice" key={id}
            data-wallpaper-id={id} title={name}
            aria-label={texts.wallpaperApplyLabel.replace("{name}", name)}
            aria-pressed={selected === id} aria-busy={pending === id || undefined}
            disabled={pending !== null || changing} onClick={() => choose(id, preview)}>
            <span className="wallpaper-image" style={{ aspectRatio: ratio }}>
              <img src={preview} width={width} height={height} loading="lazy" decoding="async" alt="" />
              {pending === id ? <span className="wallpaper-pending" aria-hidden="true" /> : null}
              {selected === id ? <span className="wallpaper-check" aria-hidden="true">
                <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="2"><path d="m4 8 2.5 2.5L12 5" /></svg>
              </span> : null}
              <span className="wallpaper-name" aria-hidden="true">{name}</span>
            </span>
          </button>;
        })}
      </div>)}
    </div>
    {pending !== null || failed ? <p className="wallpaper-status" role={failed ? "alert" : "status"}>
      {failed ? texts.wallpaperApplyError : texts.wallpaperApplying}
    </p> : null}
  </Card>;
}
