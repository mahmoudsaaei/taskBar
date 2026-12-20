//! White exercise weights, rasterized once at the companion's DPI.
use super::*;

impl Gfx {
    pub(crate) fn barbell_brush(&self, width: u32, height: u32) -> Result<CompositionSurfaceBrush> {
        self.draw(width, height, |dc| {
            paint_barbell(dc, width as f32, height as f32)
        })
    }
}

pub(crate) fn paint_barbell(dc: &ID2D1DeviceContext, width: f32, height: f32) -> Result<()> {
    // One shared white brush covers the bar, collars and all plates. Keep
    // their silhouette and animation geometry, without dark rims or grips.
    let white = unsafe { dc.CreateSolidColorBrush(&WHITE, None)? };
    let round = |x: f32, y: f32, w: f32, h: f32, r: f32| {
        // SAFETY: Geometry and brush live for this immediate draw.
        unsafe {
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x * width / 100.0,
                        top: y * height / 26.0,
                        right: (x + w) * width / 100.0,
                        bottom: (y + h) * height / 26.0,
                    },
                    radiusX: r * width / 100.0,
                    radiusY: r * height / 26.0,
                },
                &white,
            );
        }
    };
    round(1.0, 10.6, 98.0, 5.0, 1.2);
    for x in [5.0, 90.5] {
        round(x, 8.8, 4.5, 8.4, 1.0);
    }
    for (x, y, w, h) in [
        (9.0, 4.0, 6.5, 18.0),
        (15.5, 1.0, 8.0, 24.0),
        (76.5, 1.0, 8.0, 24.0),
        (84.5, 4.0, 6.5, 18.0),
    ] {
        round(x, y, w, h, 2.0);
    }
    Ok(())
}

#[cfg(test)]
#[path = "fitness_preview.rs"]
mod preview;
