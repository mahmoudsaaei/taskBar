//! One peak reader for every display; sampled events only touch existing bars.
use anyhow::Result;
use muelle_shell::{audio_meter, system};
use windows_numerics::Vector3;

use super::{MUSIC_LEVELS_CHANGED, MenuBar};

impl MenuBar {
    fn wants_music_levels(&self) -> bool {
        self.shown()
            && !self.music_bars.is_empty()
            && self.look.as_ref().is_some_and(|look| {
                look.widgets.music_visualizer
                    && look.track.as_ref().is_some_and(|track| track.playing)
                    && look
                        .status
                        .volume
                        .is_some_and(|volume| !volume.muted && volume.percent > 0)
            })
    }

    pub(crate) fn sync_music_meter(&mut self) {
        // `lend` temporarily removes the primary Look while updating mirrors.
        if self.mirror.is_some() || self.look.is_none() {
            return;
        }
        let enabled = self.widgets.music_visualizer && self.media_enabled;
        let active = enabled
            && system::animations_enabled()
            && (self.wants_music_levels() || self.mirrors.iter().any(Self::wants_music_levels));
        if !enabled {
            self.music_meter = None;
        } else {
            if active && self.music_meter.is_none() {
                self.music_meter =
                    audio_meter::Watch::new(self.hwnd.0 as isize, MUSIC_LEVELS_CHANGED);
            }
            if let Some(meter) = &self.music_meter {
                let changed = meter.set_active(active);
                if changed || active {
                    // Also seed newly rebuilt visuals when the peak is steady.
                    let _ = self.music_levels_changed();
                }
            }
        }
    }

    pub fn music_levels_changed(&mut self) -> Result<()> {
        let levels = self
            .music_meter
            .as_ref()
            .map_or([0; 4], audio_meter::Watch::levels);
        self.paint_music_levels(levels)?;
        for mirror in &self.mirrors {
            mirror.paint_music_levels(levels)?;
        }
        Ok(())
    }

    fn paint_music_levels(&self, levels: [u8; 4]) -> Result<()> {
        paint_levels(
            &self.music_bars,
            if self.wants_music_levels() {
                levels
            } else {
                [0; 4]
            },
        )
    }
}

pub(super) fn paint_levels(
    bars: &[windows::UI::Composition::ShapeVisual],
    levels: [u8; 4],
) -> Result<()> {
    for (bar, level) in bars.iter().zip(levels) {
        bar.SetScale(Vector3::new(
            1.0,
            0.2 + f32::from(level.min(32)) * 0.025,
            1.0,
        ))?;
    }
    Ok(())
}
