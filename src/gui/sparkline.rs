//! A small chart of the last samples of a speed, the newest on the right. Drawn with plain
//! rectangles, as iced's canvas would need another renderer feature for it.

use iced::advanced::{Layout, Renderer as _, Widget, layout, mouse, renderer, widget::Tree};
use iced::{Color, Element, Fill, Length, Rectangle, Renderer, Size, Theme, border};

/// How wide the steps are that the line is made of, in pixels
const STEP: f32 = 2.0;
const THICKNESS: f32 = 1.5;

/// `most` is how many samples fill the width
pub fn sparkline<'a, Message: 'a>(
    samples: Vec<f32>,
    most: usize,
    height: f32,
    color: fn(&Theme) -> Color,
) -> Element<'a, Message> {
    Element::new(Sparkline { samples, most, height, color })
}

struct Sparkline {
    samples: Vec<f32>,
    most: usize,
    height: f32,
    color: fn(&Theme) -> Color,
}

/// The part of the highest sample that there is at `at`, from 0 for the oldest one there is room
/// for to 1 for the newest, or None before the first sample
fn level(samples: &[f32], most: usize, at: f32) -> Option<f32> {
    let highest = samples.iter().copied().fold(0.0, f32::max);
    let place = at * (most.max(2) - 1) as f32 - (most as f32 - samples.len() as f32);
    if place < 0.0 || samples.is_empty() {
        return None;
    }
    let left = (place as usize).min(samples.len() - 1);
    let right = (left + 1).min(samples.len() - 1);
    let value = samples[left] + (samples[right] - samples[left]) * (place - left as f32);
    Some(if highest > 0.0 { value / highest } else { 0.0 })
}

impl<Message> Widget<Message, Theme, Renderer> for Sparkline {
    fn size(&self) -> Size<Length> {
        Size::new(Fill, Length::Fixed(self.height))
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        layout::atomic(limits, Fill, self.height)
    }

    fn draw(
        &self,
        _: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if !bounds.intersects(viewport) {
            return;
        }
        let color = (self.color)(theme);
        let mut fill = |y: f32, x: f32, height: f32, color: Color| {
            let bounds = Rectangle { x, y, width: STEP, height };
            let quad = renderer::Quad { bounds, border: border::rounded(0), ..renderer::Quad::default() };
            renderer.fill_quad(quad, color);
        };
        let floor = bounds.y + bounds.height;
        let y = |level: f32| floor - THICKNESS - level * (bounds.height - THICKNESS);
        let steps = (bounds.width / STEP) as usize;
        let at = |step: usize| level(&self.samples, self.most, step as f32 / steps as f32).map(y);
        for step in 0..steps {
            let (Some(from), Some(to)) = (at(step), at(step + 1)) else { continue };
            let (top, x) = (from.min(to), bounds.x + step as f32 * STEP);
            fill(top, x, floor - top, Color { a: 0.18 * color.a, ..color });
            fill(top, x, (from - to).abs().max(THICKNESS), color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_sample_is_on_the_right() {
        assert_eq!(level(&[], 5, 1.0), None);
        let samples = [2.0, 4.0, 1.0];
        assert_eq!([0.0, 0.25, 0.5, 0.75, 1.0].map(|at| level(&samples, 5, at)), [None, None, Some(0.5), Some(1.0), Some(0.25)]);
        assert_eq!(level(&samples, 5, 0.625), Some(0.75));
        // Nothing came in
        assert_eq!(level(&[0.0; 5], 5, 0.5), Some(0.0));
    }
}
