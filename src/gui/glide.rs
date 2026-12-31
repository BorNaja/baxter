//! What iced lacks for scrolling with a touchpad: its movement in the pixels that iced lays out in,
//! and going on for a while after the fingers left it. The wheel of a mouse stays as it is.

use iced::advanced::widget::operation::Scrollable;
use iced::advanced::widget::{Id, Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Renderer, Shell, Widget, layout, mouse, overlay, renderer};
use iced::mouse::ScrollDelta;
use iced::time::{Duration, Instant};
use iced::{Element, Event, Length, Point, Rectangle, Size, Vector, keyboard, touch, window};

/// macOS itself goes on with what was scrolled. On Windows and X11 touchpads turn a wheel, as far as
/// winit tells, so this is for Wayland.
const COASTS: bool = cfg!(not(target_os = "macos"));
/// How much of the movement before the fingers left counts for the speed
const WINDOW: Duration = Duration::from_millis(70);
/// Moves shorter than this, in pixels, do not count for it: fingers make them as they leave, in any direction
const JITTER: f32 = 1.0;
/// The least time that it is taken to have lasted, as events may come all at once
const SPAN: Duration = Duration::from_millis(20);
/// Fingers that were still for this long before they left do not throw
const REST: Duration = Duration::from_millis(50);
/// Speed falls to 1/e in this time, in seconds
const SLOWDOWN: f32 = 0.45;
/// Speeds in pixels per second: the least to start with, the most, and where it stops
const START: f32 = 80.0;
const MOST: f32 = 6000.0;
const STOP: f32 = 15.0;
/// After no frame for this long, such as for a hidden window, it does not go on
const STALLED: Duration = Duration::from_millis(250);

/// The movement of the fingers that are on the touchpad
#[derive(Default)]
struct Swipe(Vec<(Instant, Vector)>);

impl Swipe {
    fn push(&mut self, now: Instant, by: Vector) {
        if length(by) < JITTER {
            return;
        }
        // What was before a turn does not count
        if self.0.last().is_some_and(|(_, last)| last.x * by.x + last.y * by.y < 0.0) {
            self.0.clear();
        }
        self.0.retain(|(at, _)| now.saturating_duration_since(*at) <= WINDOW);
        self.0.push((now, by));
    }

    /// The speed that the fingers left with, if they threw
    fn lift(&mut self, now: Instant) -> Option<Vector> {
        let moves = std::mem::take(&mut self.0);
        let ((first, _), (last, _)) = (moves.first()?, moves.last()?);
        if now.saturating_duration_since(*last) > REST {
            return None;
        }
        // The first one was made before its time
        let way = moves[1..].iter().fold(Vector::ZERO, |way, (_, by)| way + *by);
        let velocity = way * (1.0 / last.saturating_duration_since(*first).max(SPAN).as_secs_f32());
        let speed = length(velocity);
        (speed >= START).then(|| velocity * (MOST / speed).min(1.0))
    }
}

fn length(v: Vector) -> f32 {
    v.x.hypot(v.y)
}

/// Scrolling that goes on without the fingers
struct Coast {
    velocity: Vector,
    /// How far it is
    at: Instant,
    /// Where the mouse was, so that it stays with what was scrolled
    cursor: mouse::Cursor,
}

impl Coast {
    /// How far to scroll until `now`. The sum does not depend on how many frames there are.
    fn step(&mut self, now: Instant) -> Vector {
        let passed = now.saturating_duration_since(self.at);
        self.at = self.at.max(now);
        if passed > STALLED {
            self.velocity = Vector::ZERO;
        }
        let left = (-passed.as_secs_f32() / SLOWDOWN).exp();
        let by = self.velocity * (SLOWDOWN * (1.0 - left));
        self.velocity *= left;
        if length(self.velocity) < STOP {
            self.velocity = Vector::ZERO;
        }
        by
    }
}

/// Finds out whether what is scrolled at a point can go on in a direction
struct Room {
    at: Point,
    velocity: Vector,
    /// Across, and down. The last one found counts, as it is on top.
    free: (bool, bool),
}

impl Operation for Room {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(&mut self, _: Option<&Id>, bounds: Rectangle, content: Rectangle, at: Vector, _: &mut dyn Scrollable) {
        let most = Vector::new(content.width - bounds.width, content.height - bounds.height);
        if bounds.contains(self.at) && (most.x > 0.0 || most.y > 0.0) {
            // `at` is in whole pixels
            let free =
                |velocity: f32, at: f32, most: f32| if velocity < 0.0 { at + 0.5 < most } else { velocity > 0.0 && at > 0.0 };
            self.free = (free(self.velocity.x, at.x, most.x), free(self.velocity.y, at.y, most.y));
        }
    }
}

#[derive(Default)]
struct State {
    swipe: Swipe,
    coast: Option<Coast>,
}

/// Goes around all that scrolls
pub struct Glide<'a, Message, Theme, R> {
    content: Element<'a, Message, Theme, R>,
    /// How far to scroll for each pixel that a touchpad says. Those are of the screen, though iced takes
    /// them for its own.
    gain: f32,
}

impl<'a, Message, Theme, R> Glide<'a, Message, Theme, R> {
    pub fn new(content: impl Into<Element<'a, Message, Theme, R>>, gain: f32) -> Self {
        Self { content: content.into(), gain }
    }
}

impl<Message, Theme, R: Renderer> Widget<Message, Theme, R> for Glide<'_, Message, Theme, R> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &R, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &R, operation: &mut dyn Operation) {
        self.content.as_widget_mut().operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &R,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let (content, inner) = (self.content.as_widget_mut(), &mut tree.children[0]);
        let pixels = |by: Vector| Event::Mouse(mouse::Event::WheelScrolled { delta: ScrollDelta::Pixels { x: by.x, y: by.y } });
        match event {
            // Wayland tells so that the fingers left
            Event::Mouse(mouse::Event::WheelScrolled { delta: ScrollDelta::Pixels { x: 0.0, y: 0.0 } }) => {
                let now = Instant::now();
                if COASTS && let Some(velocity) = state.swipe.lift(now) {
                    state.coast = Some(Coast { velocity, at: now, cursor });
                    shell.request_redraw();
                }
                return;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta: ScrollDelta::Pixels { x, y } }) => {
                state.coast = None;
                let by = Vector::new(*x, *y) * self.gain;
                content.update(inner, &pixels(by), layout, cursor, renderer, clipboard, shell, viewport);
                if shell.is_event_captured() {
                    state.swipe.push(Instant::now(), by);
                } else {
                    // Nothing scrolled
                    state.swipe = Swipe::default();
                }
                return;
            }
            Event::Mouse(mouse::Event::WheelScrolled { .. } | mouse::Event::ButtonPressed(_))
            | Event::Touch(touch::Event::FingerPressed { .. })
            | Event::Keyboard(keyboard::Event::KeyPressed { .. }) => *state = State::default(),
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(coast) = &mut state.coast {
                    let at = coast.cursor.position().unwrap_or_default();
                    let mut room = Room { at, velocity: coast.velocity, free: (false, false) };
                    content.operate(inner, layout, renderer, &mut room);
                    let stop = |free, speed| if free { speed } else { 0.0 };
                    coast.velocity = Vector::new(stop(room.free.0, coast.velocity.x), stop(room.free.1, coast.velocity.y));
                    let by = coast.step(*now);
                    if by != Vector::ZERO {
                        // Not in `shell`: who sees the frame as captured would not get ready for it
                        let mut messages = Vec::new();
                        let mut aside = Shell::new(&mut messages);
                        content.update(inner, &pixels(by), layout, coast.cursor, renderer, clipboard, &mut aside, viewport);
                        messages.into_iter().for_each(|message| shell.publish(message));
                    }
                    if coast.velocity == Vector::ZERO {
                        state.coast = None;
                    }
                    shell.request_redraw();
                }
            }
            _ => {}
        }
        content.update(inner, event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &R,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut R,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &R,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, R>> {
        self.content.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a, Message: 'a, Theme: 'a, R: Renderer + 'a> From<Glide<'a, Message, Theme, R>> for Element<'a, Message, Theme, R> {
    fn from(glide: Glide<'a, Message, Theme, R>) -> Self {
        Element::new(glide)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(8);

    fn down(y: f32) -> Vector {
        Vector::new(0.0, -y)
    }

    /// `count` moves by `by`, a frame apart, and when the last one was
    fn swipe(by: Vector, count: u32) -> (Swipe, Instant) {
        let (mut swipe, start) = (Swipe::default(), Instant::now());
        (0..count).for_each(|n| swipe.push(start + FRAME * n, by));
        (swipe, start + FRAME * (count - 1))
    }

    #[test]
    fn fingers_throw_as_fast_as_they_were() {
        let (mut fingers, end) = swipe(down(8.0), 30);
        let velocity = fingers.lift(end + FRAME).unwrap();
        assert!((velocity.y + 1000.0).abs() < 1.0 && velocity.x == 0.0, "{velocity:?}");
        // Only once
        assert_eq!(fingers.lift(end + FRAME), None);
        // Not after a rest, nor if they were slow, nor with one move
        assert_eq!(swipe(down(8.0), 30).0.lift(end + REST * 2), None);
        let lifted = |by, count| {
            let (mut swipe, end) = swipe(by, count);
            swipe.lift(end)
        };
        assert_eq!((lifted(down(0.5), 30), lifted(down(8.0), 1)), (None, None));
        // There is a limit
        assert!((length(lifted(down(900.0), 30).unwrap()) - MOST).abs() < 1.0);
        // All at once
        let (mut fingers, now) = (Swipe::default(), Instant::now());
        (0..3).for_each(|_| fingers.push(now, down(10.0)));
        assert!((fingers.lift(now).unwrap().y + 1000.0).abs() < 1.0);
        // Neither slowing down nor jitter as they leave takes the speed away
        let (mut fingers, end) = swipe(down(8.0), 30);
        for (n, y) in (1..).zip([4.0, 0.4, -0.3, 0.1]) {
            fingers.push(end + FRAME * n, down(y));
        }
        assert!(fingers.lift(end + FRAME * 5).unwrap().y < -900.0);
        // But fingers that hardly moved for a while do not throw
        let (mut fingers, end) = swipe(down(8.0), 30);
        (1..=10).for_each(|n| fingers.push(end + FRAME * n, down(0.4)));
        assert_eq!(fingers.lift(end + FRAME * 10), None);
        // Only what was since they turned
        let (mut fingers, end) = swipe(down(20.0), 10);
        (1..=4).for_each(|n| fingers.push(end + FRAME * n, down(-8.0)));
        assert!((fingers.lift(end + FRAME * 4).unwrap().y - 1000.0).abs() < 1.0);
    }

    #[test]
    fn coasting_slows_down_and_ends() {
        let coast = |frame: Duration| {
            let mut now = Instant::now();
            let mut coast = Coast { velocity: down(2000.0), at: now, cursor: mouse::Cursor::Unavailable };
            let (mut way, mut last, mut frames) = (0.0, f32::INFINITY, 0);
            while coast.velocity != Vector::ZERO {
                now += frame;
                let by = -coast.step(now).y;
                assert!(by > 0.0 && by < last, "{by} after {last}");
                (way, last, frames) = (way + by, by, frames + 1);
                assert!(frame * frames < Duration::from_secs(3));
            }
            assert_eq!(coast.step(now + frame), Vector::ZERO);
            way
        };
        // As far whatever the screen does, and never further than this
        let (fast, slow) = (coast(Duration::from_millis(7)), coast(Duration::from_millis(33)));
        assert!((fast - slow).abs() < 2.0 && fast < 2000.0 * SLOWDOWN && fast > 1900.0 * SLOWDOWN, "{fast} {slow}");

        // The same frame again, and one after the window was hidden
        let now = Instant::now();
        let mut coast = Coast { velocity: down(2000.0), at: now, cursor: mouse::Cursor::Unavailable };
        assert_eq!((coast.step(now), coast.velocity), (Vector::ZERO, down(2000.0)));
        assert_eq!((coast.step(now + STALLED * 2), coast.velocity), (Vector::ZERO, Vector::ZERO));
    }
}

/// With a real list. The renderer `()` is only in debug builds of iced.
#[cfg(all(test, debug_assertions))]
mod widget_tests {
    use super::*;
    use iced::Theme;
    use iced::advanced::clipboard;
    use iced::keyboard::{Key, Modifiers, key};
    use iced::widget::{scrollable, space};

    /// How far down a list is scrolled, 100 pixels of whose 1000 show
    struct List {
        tree: Tree,
        gain: f32,
        at: f32,
    }

    fn view<'a>(gain: f32) -> Glide<'a, f32, Theme, ()> {
        Glide::new(scrollable(space().width(50).height(1000)).height(100).on_scroll(|v| v.absolute_offset().y), gain)
    }

    fn wheel(delta: ScrollDelta) -> Event {
        Event::Mouse(mouse::Event::WheelScrolled { delta })
    }

    fn fingers(y: f32) -> Event {
        wheel(ScrollDelta::Pixels { x: 0.0, y })
    }

    impl List {
        fn new(gain: f32) -> Self {
            Self { tree: Tree::new(Element::from(view(gain))), gain, at: 0.0 }
        }

        /// Where the list is after this
        fn on(&mut self, event: Event) -> f32 {
            let mut view = view(self.gain);
            view.diff(&mut self.tree);
            let node = view.layout(&mut self.tree, &(), &layout::Limits::new(Size::ZERO, Size::new(200.0, 200.0)));
            let (cursor, mut messages) = (mouse::Cursor::Available(Point::new(10.0, 10.0)), Vec::new());
            let viewport = Rectangle::with_size(Size::new(200.0, 200.0));
            let (mut shell, layout) = (Shell::new(&mut messages), Layout::new(&node));
            view.update(&mut self.tree, &event, layout, cursor, &(), &mut clipboard::Null, &mut shell, &viewport);
            self.at = messages.pop().unwrap_or(self.at);
            self.at
        }

        fn coast(&mut self) -> &mut Option<Coast> {
            &mut self.tree.state.downcast_mut::<State>().coast
        }

        fn throw(&mut self, y: f32) {
            (0..4).for_each(|_| _ = self.on(fingers(y)));
            self.on(fingers(0.0));
        }

        /// So many frames after the fingers left
        fn frames(&mut self, count: u32) -> f32 {
            for _ in 0..count {
                let Some(coast) = self.coast() else { break };
                let next = coast.at + Duration::from_millis(16);
                self.on(Event::Window(window::Event::RedrawRequested(next)));
            }
            self.at
        }
    }

    #[test]
    fn the_gain_is_for_fingers_but_not_for_the_wheel() {
        assert_eq!(List::new(1.0).on(fingers(-30.0)), 30.0);
        assert_eq!(List::new(0.5).on(fingers(-30.0)), 15.0);
        assert_eq!(List::new(1.6).on(fingers(-30.0)), 48.0);
        assert_eq!(List::new(2.0).on(wheel(ScrollDelta::Lines { x: 0.0, y: -1.0 })), 60.0);
    }

    #[test]
    fn a_thrown_list_goes_on_until_something_is_done() {
        let mut list = List::new(1.0);
        list.throw(-5.0);
        if !COASTS {
            return assert!(list.coast().is_none());
        }
        let left = list.at;
        let early = list.frames(5);
        let late = list.frames(1000);
        assert!(left == 20.0 && early > left && late > early && late < 900.0, "{left} {early} {late}");
        assert!(list.coast().is_none());

        let key = Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(key::Named::Shift),
            modified_key: Key::Named(key::Named::Shift),
            physical_key: key::Physical::Code(key::Code::ShiftLeft),
            location: keyboard::Location::Left,
            modifiers: Modifiers::empty(),
            text: None,
            repeat: false,
        });
        let press = |button| Event::Mouse(mouse::Event::ButtonPressed(button));
        let line = wheel(ScrollDelta::Lines { x: 0.0, y: -1.0 });
        for event in [key, press(mouse::Button::Left), press(mouse::Button::Middle), line, fingers(3.0), fingers(-3.0)] {
            let mut list = List::new(1.0);
            list.throw(-5.0);
            assert!(list.frames(2) > 20.0 && list.coast().is_some());
            let said = format!("{event:?}");
            let at = list.on(event);
            assert!(list.coast().is_none(), "{said}");
            list.on(Event::Window(window::Event::RedrawRequested(Instant::now() + FRAMES)));
            assert_eq!(list.at, at, "{said}");
        }
    }

    const FRAMES: Duration = Duration::from_millis(100);

    #[test]
    fn a_thrown_list_stops_at_its_ends() {
        let mut list = List::new(1.0);
        list.throw(-100.0);
        if !COASTS {
            return assert!(list.at == 400.0 && list.coast().is_none());
        }
        assert_eq!(list.frames(60), 900.0);
        assert!(list.coast().is_none());
        list.throw(100.0);
        assert_eq!(list.frames(60), 0.0);
        assert!(list.coast().is_none());
        // Nor does it go on from there
        let mut list = List::new(1.0);
        list.throw(50.0);
        assert!(list.frames(1) == 0.0 && list.coast().is_none());
    }
}
