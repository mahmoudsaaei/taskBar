//! Layout math, hit testing, and state management for window preview cards and their close buttons.

use crate::layout::Rect;

/// Minimum physical hit area for interactive controls (20px standard at 100% scale).
pub const MIN_CLOSE_HIT_TARGET: f32 = 20.0;
/// Nominal diameter of the visible close circle at scale 1.0.
pub const CLOSE_BUTTON_DIAMETER: f32 = 18.0;
/// Corner radius used by the preview card's rounded clip.
pub const PREVIEW_CARD_CORNER_RADIUS: f32 = 12.0;
/// Keeps the close button inside the preview card's rounded-corner clip.
pub const CLOSE_BUTTON_INSET: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardHit {
    None,
    Card(usize),
    Close(usize),
}

/// Geometry of a preview card's close button.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CloseButtonBounds {
    /// Visual circle bounds (for rendering).
    pub visual: Rect,
    /// Hit target bounds (expanded to meet accessibility / touch guidelines).
    pub hit: Rect,
}

/// Computes the close button's visual and hit rectangles for a given preview card.
#[must_use]
pub fn close_button_bounds(card: Rect, scale: f32) -> CloseButtonBounds {
    let scale = scale.max(0.5);
    let visual_size = (CLOSE_BUTTON_DIAMETER * scale).round();
    let inset = (CLOSE_BUTTON_INSET * scale).ceil();

    let visual = Rect {
        x: card.x + card.width - inset - visual_size,
        y: card.y + inset,
        width: visual_size,
        height: visual_size,
    };

    let hit_size = (MIN_CLOSE_HIT_TARGET * scale).max(visual_size);
    let offset = (hit_size - visual_size) / 2.0;
    let hit = Rect {
        x: visual.x - offset,
        y: visual.y - offset,
        width: hit_size,
        height: hit_size,
    };

    CloseButtonBounds { visual, hit }
}

/// The three macOS "traffic light" controls of a preview card, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowControl {
    Close,
    Minimize,
    Maximize,
}

impl WindowControl {
    /// Left-to-right order, as on macOS: red, yellow, green.
    pub const ALL: [Self; 3] = [Self::Close, Self::Minimize, Self::Maximize];
}

/// Distance from the card's left and top edges to the first light, at scale 1.0.
pub const TRAFFIC_LIGHT_INSET: f32 = 8.0;

/// Smallest and largest light diameters accepted, in logical pixels.
pub const TRAFFIC_LIGHT_SIZE_RANGE: (u8, u8) = (10, 20);

/// Visual and hit rectangles of the three traffic lights of `card`, in
/// `WindowControl::ALL` order. `diameter` and `spacing` are logical pixels.
/// Neighbouring hit targets tile without overlapping, so a click always
/// belongs to exactly one control.
#[must_use]
pub fn traffic_light_bounds(
    card: Rect,
    scale: f32,
    diameter: f32,
    spacing: f32,
) -> [CloseButtonBounds; 3] {
    let scale = scale.max(0.5);
    let side = (diameter * scale).round().max(1.0);
    let gap = (spacing * scale).round().max(0.0);
    let inset = (TRAFFIC_LIGHT_INSET * scale).ceil();
    let hit_height = (MIN_CLOSE_HIT_TARGET * scale).max(side);
    let vertical = (hit_height - side) / 2.0;
    std::array::from_fn(|index| {
        let x = card.x + inset + index as f32 * (side + gap);
        let visual = Rect {
            x,
            y: card.y + inset,
            width: side,
            height: side,
        };
        let hit = Rect {
            x: x - gap / 2.0,
            y: visual.y - vertical,
            width: side + gap,
            height: hit_height,
        };
        CloseButtonBounds { visual, hit }
    })
}

/// Right edge of the last traffic light, relative to the card's left edge.
#[must_use]
pub fn traffic_light_extent(scale: f32, diameter: f32, spacing: f32) -> f32 {
    let bounds = traffic_light_bounds(
        Rect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        },
        scale,
        diameter,
        spacing,
    );
    bounds[2].visual.x + bounds[2].visual.width
}

/// Which traffic light of `card`, if any, `point` is over.
#[must_use]
pub fn hit_test_traffic_lights(
    card: Rect,
    scale: f32,
    diameter: f32,
    spacing: f32,
    point: Point,
) -> Option<WindowControl> {
    let bounds = traffic_light_bounds(card, scale, diameter, spacing);
    WindowControl::ALL
        .into_iter()
        .zip(bounds)
        .find(|(_, bounds)| contains(bounds.hit, point))
        .map(|(control, _)| control)
}

/// Checks whether `point` is inside `rect`.
#[must_use]
pub fn contains(rect: Rect, point: Point) -> bool {
    point.x >= rect.x
        && point.x < rect.x + rect.width
        && point.y >= rect.y
        && point.y < rect.y + rect.height
}

/// Hit-tests a list of preview card rects against a point. Close button hit
/// targets take precedence over card bodies.
#[must_use]
pub fn hit_test_cards(cards: &[Rect], scale: f32, point: Point) -> CardHit {
    for (i, card) in cards.iter().enumerate() {
        let bounds = close_button_bounds(*card, scale);
        if contains(bounds.hit, point) {
            return CardHit::Close(i);
        }
    }
    for (i, card) in cards.iter().enumerate() {
        if contains(*card, point) {
            return CardHit::Card(i);
        }
    }
    CardHit::None
}

/// Animation state for card dismissal when closing a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClosingCard {
    pub index: usize,
    /// Progress from 0.0 (just clicked) to 1.0 (fully faded/shrunk and removed).
    pub progress: f32,
}

impl ClosingCard {
    #[must_use]
    pub fn new(index: usize) -> Self {
        Self {
            index,
            progress: 0.0,
        }
    }

    /// Advances the closing animation progress with elapsed seconds and total duration.
    pub fn advance(&mut self, elapsed_secs: f32, duration_secs: f32) -> bool {
        if duration_secs <= 0.0 {
            self.progress = 1.0;
            return true;
        }
        self.progress = (self.progress + elapsed_secs / duration_secs).min(1.0);
        self.progress >= 1.0
    }

    /// Card scale factor: 1.0 at start, shrinking to 0.0 at completion.
    #[must_use]
    pub fn scale_factor(&self) -> f32 {
        (1.0 - self.progress).max(0.0)
    }

    /// Opacity factor: 1.0 at start, fading to 0.0 at completion.
    #[must_use]
    pub fn opacity_factor(&self) -> f32 {
        (1.0 - self.progress).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_button_hit_target_meets_minimum_at_all_scales() {
        let card = Rect {
            x: 100.0,
            y: 200.0,
            width: 216.0,
            height: 164.0,
        };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let bounds = close_button_bounds(card, scale);
            assert!(bounds.hit.width >= MIN_CLOSE_HIT_TARGET * scale);
            assert!(bounds.hit.height >= MIN_CLOSE_HIT_TARGET * scale);
            assert!(bounds.visual.x >= card.x);
            assert!(bounds.visual.y >= card.y);
            assert!(bounds.visual.x + bounds.visual.width <= card.x + card.width);
        }
    }

    #[test]
    fn close_button_visual_stays_inside_rounded_corner_clip_at_all_scales() {
        let card = Rect {
            x: 100.0,
            y: 200.0,
            width: 216.0,
            height: 164.0,
        };
        for scale in [0.75, 1.0, 1.1, 1.25, 1.5, 2.0] {
            let bounds = close_button_bounds(card, scale);
            let radius = PREVIEW_CARD_CORNER_RADIUS * scale;
            let corner = Point {
                x: card.x + card.width - radius,
                y: card.y + radius,
            };
            // The farthest corner of the button's bounding box remains inside
            // the rounded top-right clip, including fractional DPI rounding.
            let dx = (bounds.visual.x + bounds.visual.width - corner.x).max(0.0);
            let dy = (corner.y - bounds.visual.y).max(0.0);
            assert!(dx * dx + dy * dy <= radius * radius);
            assert!(bounds.hit.x + bounds.hit.width <= card.x + card.width);
            assert!(bounds.visual.x > card.x + card.width / 2.0);
        }
    }

    #[test]
    fn hit_test_prioritizes_close_button_over_card_body() {
        let card = Rect {
            x: 50.0,
            y: 50.0,
            width: 200.0,
            height: 150.0,
        };
        let cards = [card];
        let bounds = close_button_bounds(card, 1.0);

        // Point inside close button
        let close_pt = Point {
            x: bounds.hit.x + bounds.hit.width / 2.0,
            y: bounds.hit.y + bounds.hit.height / 2.0,
        };
        assert_eq!(hit_test_cards(&cards, 1.0, close_pt), CardHit::Close(0));

        // Point inside card but outside close button
        let body_pt = Point {
            x: card.x + card.width / 2.0,
            y: card.y + card.height / 2.0,
        };
        assert_eq!(hit_test_cards(&cards, 1.0, body_pt), CardHit::Card(0));

        // Point outside card
        let outside_pt = Point {
            x: card.x - 10.0,
            y: card.y - 10.0,
        };
        assert_eq!(hit_test_cards(&cards, 1.0, outside_pt), CardHit::None);
    }

    #[test]
    fn closing_card_state_advances_and_fades() {
        let mut closing = ClosingCard::new(2);
        assert_eq!(closing.index, 2);
        assert_eq!(closing.progress, 0.0);
        assert_eq!(closing.opacity_factor(), 1.0);

        let finished = closing.advance(0.05, 0.1);
        assert!(!finished);
        assert!((closing.progress - 0.5).abs() < 1e-4);
        assert!((closing.opacity_factor() - 0.5).abs() < 1e-4);

        let finished = closing.advance(0.06, 0.1);
        assert!(finished);
        assert_eq!(closing.progress, 1.0);
        assert_eq!(closing.opacity_factor(), 0.0);
    }
    #[test]
    fn traffic_lights_run_left_to_right_inside_the_card() {
        let card = Rect {
            x: 100.0,
            y: 200.0,
            width: 216.0,
            height: 164.0,
        };
        for scale in [0.75, 1.0, 1.25, 1.5, 2.0] {
            for (diameter, spacing) in [(10.0, 4.0), (12.0, 8.0), (20.0, 16.0)] {
                let lights = traffic_light_bounds(card, scale, diameter, spacing);
                assert!(lights[0].visual.x < lights[1].visual.x);
                assert!(lights[1].visual.x < lights[2].visual.x);
                assert!(lights[0].visual.x >= card.x);
                assert!(lights[2].visual.x + lights[2].visual.width <= card.x + card.width);
                // Hit targets never overlap, so one click is one control.
                assert!(lights[0].hit.x + lights[0].hit.width <= lights[1].hit.x + 0.001);
                assert!(lights[1].hit.x + lights[1].hit.width <= lights[2].hit.x + 0.001);
                // Every hit target covers its visible circle.
                for light in lights {
                    assert!(light.hit.x <= light.visual.x + 0.001);
                    assert!(light.hit.y <= light.visual.y + 0.001);
                    assert!(light.hit.height >= light.visual.height);
                }
            }
        }
    }

    #[test]
    fn traffic_light_hit_test_picks_the_control_under_the_pointer() {
        let card = Rect {
            x: 0.0,
            y: 0.0,
            width: 216.0,
            height: 152.0,
        };
        let lights = traffic_light_bounds(card, 1.0, 12.0, 8.0);
        let centre = |index: usize| Point {
            x: lights[index].visual.x + lights[index].visual.width / 2.0,
            y: lights[index].visual.y + lights[index].visual.height / 2.0,
        };
        assert_eq!(
            hit_test_traffic_lights(card, 1.0, 12.0, 8.0, centre(0)),
            Some(WindowControl::Close)
        );
        assert_eq!(
            hit_test_traffic_lights(card, 1.0, 12.0, 8.0, centre(1)),
            Some(WindowControl::Minimize)
        );
        assert_eq!(
            hit_test_traffic_lights(card, 1.0, 12.0, 8.0, centre(2)),
            Some(WindowControl::Maximize)
        );
        let body = Point { x: 150.0, y: 100.0 };
        assert_eq!(hit_test_traffic_lights(card, 1.0, 12.0, 8.0, body), None);
    }

    #[test]
    fn traffic_light_extent_matches_the_last_light() {
        let card = Rect {
            x: 0.0,
            y: 0.0,
            width: 216.0,
            height: 152.0,
        };
        let lights = traffic_light_bounds(card, 1.5, 14.0, 6.0);
        let extent = traffic_light_extent(1.5, 14.0, 6.0);
        assert!((extent - (lights[2].visual.x + lights[2].visual.width)).abs() < 0.001);
    }
}
