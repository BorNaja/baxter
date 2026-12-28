//! Scrolling to the text input that Tab moved to, which iced does not do.

use iced::advanced::widget::operation::{Focusable, Operation, Outcome, Scrollable, scrollable};
use iced::advanced::widget::{Id, operate};
use iced::widget::operation::AbsoluteOffset;
use iced::{Rectangle, Task, Vector};

/// The list of the settings
pub const SETTINGS: Id = Id::new("settings");
/// Left above and below the input, for its label and what is wrong with it
const MARGIN: f32 = 40.0;

/// Scroll the settings, if they are shown, until the focused input is in view
pub fn reveal<T: Send + 'static>() -> Task<T> {
    operate(Reveal::default())
}

#[derive(Default)]
struct Reveal {
    /// The list on screen, and how far it is scrolled
    list: Option<(Rectangle, f32)>,
    /// Where the focused input would be if nothing was scrolled
    input: Option<Rectangle>,
}

impl<T: 'static> Operation<T> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<T>)) {
        operate(self);
    }

    fn scrollable(&mut self, id: Option<&Id>, bounds: Rectangle, _: Rectangle, translation: Vector, _: &mut dyn Scrollable) {
        if id == Some(&SETTINGS) {
            self.list = Some((bounds, translation.y));
        }
    }

    fn focusable(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.input = Some(bounds);
        }
    }

    fn finish(&self) -> Outcome<T> {
        let (Some((list, at)), Some(input)) = (self.list, self.input) else { return Outcome::None };
        match offset(list, at, input) {
            Some(y) => Outcome::Chain(Box::new(scrollable::scroll_to(SETTINGS, AbsoluteOffset { x: None, y: Some(y) }))),
            None => Outcome::None,
        }
    }
}

/// How far to scroll `list`, now at `at`, to show `input`; None if it is in view
fn offset(list: Rectangle, at: f32, input: Rectangle) -> Option<f32> {
    let top = (input.y - list.y - MARGIN).max(0.0);
    let bottom = input.y - list.y + input.height + MARGIN;
    if top < at {
        Some(top)
    } else if bottom > at + list.height {
        Some(bottom - list.height)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_only_as_far_as_needed() {
        let list = Rectangle { x: 0.0, y: 100.0, width: 500.0, height: 400.0 };
        let to = |at, y: f32| offset(list, at, Rectangle { x: 0.0, y: 100.0 + y, width: 200.0, height: 30.0 });
        // In view
        assert_eq!((to(0.0, 5.0), to(0.0, 330.0), to(300.0, 340.0)), (None, None, None));
        // Below, and above
        assert_eq!((to(0.0, 600.0), to(300.0, 200.0)), (Some(270.0), Some(160.0)));
        // Never above the start
        assert_eq!(to(300.0, 5.0), Some(0.0));
    }
}
