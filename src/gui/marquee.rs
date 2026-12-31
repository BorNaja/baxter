//! What the mouse does on the results beside clicks on them: a box is drawn to select comics,
//! a click between them selects nothing, and a right click asks for a menu.

use super::state::Action;
use super::theme;
use iced::advanced::widget::{Operation, Tree, tree};
use iced::advanced::{Clipboard, Layout, Renderer, Shell, Widget, layout, mouse, overlay, renderer};
use iced::keyboard::{self, Key, key::Named};
use iced::mouse::Button;
use iced::{Element, Event, Length, Point, Rectangle, Size, Theme, Vector, window};

/// How far the mouse moves, in pixels, before a click is a drag
const THRESHOLD: f32 = 5.0;

/// A box that is drawn with the mouse
#[derive(Debug, Clone, PartialEq)]
pub enum Drag {
    Start,
    /// It is now over the comics at these indices
    Over(Vec<usize>),
    /// The mouse was released. The comic is the one in the box that is nearest to where it started.
    End(Option<usize>),
    /// Everything is to be as it was before
    Cancel,
}

/// The left button since it was pressed. Positions are in the content, so that they scroll with it.
#[derive(Default)]
enum Held {
    #[default]
    No,
    Pressed {
        from: Point,
        /// Not on a comic
        gap: bool,
    },
    Drawing {
        from: Point,
        to: Point,
        over: Vec<usize>,
    },
    /// What it was pressed for is off, but it is not released yet
    Cancelled,
}

/// Goes around the content of a scrollable, whose first child has the comics as its first children
pub struct Marquee<'a, R = iced::Renderer> {
    content: Element<'a, Action, Theme, R>,
    /// The index of the first comic
    first: usize,
    count: usize,
    on_scroll: Option<Box<OnScroll<'a>>>,
}

/// Given how far the content is scrolled, how much of it shows, and how high all of it is
type OnScroll<'a> = dyn Fn(f32, f32, f32) -> Option<Action> + 'a;

impl<'a, R> Marquee<'a, R> {
    pub fn new(content: impl Into<Element<'a, Action, Theme, R>>, comics: std::ops::Range<usize>) -> Self {
        Self { content: content.into(), first: comics.start, count: comics.len(), on_scroll: None }
    }

    /// Asked once for each frame. That of the scrollable sends a message for each event, of which a
    /// touchpad has more than there are frames, and each message builds and lays out the whole view.
    pub fn on_scroll(mut self, on_scroll: impl Fn(f32, f32, f32) -> Option<Action> + 'a) -> Self {
        self.on_scroll = Some(Box::new(on_scroll));
        self
    }

    /// Where the comics are
    fn comics<'l>(&self, layout: Layout<'l>) -> impl Iterator<Item = (usize, Rectangle)> + use<'l, R> {
        let comics = layout.children().next().into_iter().flat_map(|comics| comics.children());
        (self.first..).zip(comics.take(self.count).map(|comic| comic.bounds()))
    }

    /// Follow the mouse, which is at `at`
    fn follow(&self, held: &mut Held, at: Point, layout: Layout<'_>, viewport: &Rectangle, shell: &mut Shell<'_, Action>) {
        if let Held::Pressed { from, .. } = *held
            && from.distance(at) >= THRESHOLD
        {
            *held = Held::Drawing { from, to: from, over: Vec::new() };
            shell.publish(Action::Drag(Drag::Start));
        }
        let Held::Drawing { from, to, over } = held else { return };
        // Outside of the window is nothing to see, so nothing there is selected
        let at =
            Point::new(at.x.clamp(viewport.x, viewport.x + viewport.width), at.y.clamp(viewport.y, viewport.y + viewport.height));
        if *to == at {
            return;
        }
        *to = at;
        shell.request_redraw();
        let area = area(*from, at);
        let now: Vec<_> = self.comics(layout).filter(|(_, comic)| comic.intersects(&area)).map(|(index, _)| index).collect();
        if now != *over {
            over.clone_from(&now);
            shell.publish(Action::Drag(Drag::Over(now)));
        }
    }
}

/// The box between two corners. It is at least a pixel wide and high, as a straight line crosses comics too.
fn area(a: Point, b: Point) -> Rectangle {
    let size = Size::new((a.x - b.x).abs().max(1.0), (a.y - b.y).abs().max(1.0));
    Rectangle::new(Point::new(a.x.min(b.x), a.y.min(b.y)), size)
}

impl<R: Renderer> Widget<Action, Theme, R> for Marquee<'_, R> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Held>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Held::default())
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
        shell: &mut Shell<'_, Action>,
        viewport: &Rectangle,
    ) {
        use mouse::Event::{ButtonPressed, ButtonReleased};
        let held = tree.state.downcast_mut::<Held>();
        // Also outside of the results, as the button is still held there
        if let Some(at) = cursor.land().position() {
            self.follow(held, at, layout, viewport, shell);
        }
        let mut released = false;
        match event {
            // The last release was lost
            Event::Mouse(ButtonPressed(Button::Left)) if !matches!(held, Held::No) => {
                if let Held::Drawing { .. } = std::mem::take(held) {
                    shell.publish(Action::Drag(Drag::End(None)));
                }
                // The comic that was pressed then would take the release of this click for its own
                let release = Event::Mouse(ButtonReleased(Button::Left));
                let (content, state) = (self.content.as_widget_mut(), &mut tree.children[0]);
                let (mut nothing, nowhere) = (Vec::new(), mouse::Cursor::Unavailable);
                let mut aside = Shell::new(&mut nothing);
                content.update(state, &release, layout, nowhere, renderer, clipboard, &mut aside, viewport);
            }
            Event::Mouse(ButtonPressed(_)) if !matches!(held, Held::No) => return shell.capture_event(),
            Event::Mouse(ButtonPressed(Button::Right)) => {
                if let Some(at) = cursor.position_over(*viewport) {
                    let on = self.comics(layout).find(|(_, comic)| comic.contains(at)).map(|(index, _)| index);
                    // The scrollable has moved both by how far it is scrolled
                    let at = at - (viewport.position() - layout.position());
                    shell.publish(Action::OpenMenu { at, on });
                    return shell.capture_event();
                }
            }
            Event::Mouse(ButtonReleased(Button::Left)) => match std::mem::take(held) {
                Held::Drawing { from, over, .. } => {
                    let near = self.comics(layout).filter(|(index, _)| over.contains(index));
                    let near = near.min_by(|(_, a), (_, b)| a.distance(from).total_cmp(&b.distance(from)));
                    shell.publish(Action::Drag(Drag::End(near.map(|(index, _)| index))));
                    shell.request_redraw();
                    released = true;
                }
                Held::Cancelled => released = true,
                Held::Pressed { gap: true, .. } => shell.publish(Action::ClickGap),
                Held::Pressed { .. } | Held::No => {}
            },
            Event::Window(window::Event::RedrawRequested(_)) => {
                let all = layout.bounds();
                let told = self.on_scroll.as_ref().and_then(|told| told(viewport.y - all.y, viewport.height, all.height));
                told.into_iter().for_each(|action| shell.publish(action));
            }
            Event::Keyboard(keyboard::Event::KeyPressed { key: Key::Named(Named::Escape), .. }) => {
                if let Held::Drawing { .. } = held {
                    *held = Held::Cancelled;
                    shell.publish(Action::Drag(Drag::Cancel));
                    shell.request_redraw();
                    return shell.capture_event();
                }
            }
            Event::Window(window::Event::Unfocused) if !matches!(held, Held::No) => {
                if let Held::Drawing { .. } = std::mem::replace(held, Held::Cancelled) {
                    shell.publish(Action::Drag(Drag::Cancel));
                    shell.request_redraw();
                }
            }
            _ => {}
        }
        // What is below the box is not pressed, nor does it light up
        let off = released || matches!(held, Held::Drawing { .. } | Held::Cancelled);
        let inner = if off { mouse::Cursor::Unavailable } else { cursor };
        let (content, state) = (self.content.as_widget_mut(), &mut tree.children[0]);
        content.update(state, event, layout, inner, renderer, clipboard, shell, viewport);

        if let Event::Mouse(ButtonPressed(Button::Left)) = event
            && let Some(from) = cursor.position_over(*viewport)
        {
            let gap = !self.comics(layout).any(|(_, comic)| comic.contains(from));
            // Or else it is on another button
            if !gap || !shell.is_event_captured() {
                *held = Held::Pressed { from, gap };
            }
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &R,
    ) -> mouse::Interaction {
        if let Held::Drawing { .. } = tree.state.downcast_ref::<Held>() {
            return mouse::Interaction::None;
        }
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
        if let Held::Drawing { from, to, .. } = tree.state.downcast_ref::<Held>() {
            let (fill, border) = theme::marquee(theme);
            let quad = renderer::Quad { bounds: area(*from, *to), border, ..renderer::Quad::default() };
            // A layer of its own, as covers and texts are drawn above what else is in theirs
            renderer.with_layer(*viewport, |renderer| renderer.fill_quad(quad, fill));
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &R,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Action, Theme, R>> {
        self.content.as_widget_mut().overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a, R: Renderer + 'a> From<Marquee<'a, R>> for Element<'a, Action, Theme, R> {
    fn from(marquee: Marquee<'a, R>) -> Self {
        Element::new(marquee)
    }
}

// The renderer `()` is only in debug builds of iced
#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use iced::advanced::clipboard;
    use iced::widget::{button, column, space};
    use mouse::Event::{ButtonPressed, ButtonReleased, CursorMoved};

    /// Three comics, 100 wide and 40 high with 10 between them, from index 5 on, and a button below.
    /// The window shows 200 x 300 of them, scrolled by `scrolled`.
    struct Results {
        tree: Tree,
        scrolled: f32,
    }

    /// The results are at this height in the window
    const TOP: f32 = 100.0;

    fn view<'a>() -> Marquee<'a, ()> {
        let comic = |index| button(space()).width(100).height(40).on_press(Action::Click(index)).into();
        let comics = column([5, 6, 7].map(comic)).spacing(10);
        Marquee::new(column![comics, button(space()).width(100).height(20).on_press(Action::NextPage)], 5..8)
    }

    impl Results {
        fn new() -> Self {
            Self { tree: Tree::new(Element::from(view())), scrolled: 0.0 }
        }

        /// What an event with the mouse at `x` and `y` of the window leads to
        fn on(&mut self, event: Event, x: f32, y: f32) -> (Vec<Action>, bool) {
            let mut view = view();
            view.diff(&mut self.tree);
            let limits = layout::Limits::new(Size::ZERO, Size::new(200.0, f32::INFINITY));
            let node = view.layout(&mut self.tree, &(), &limits).move_to(Point::new(0.0, TOP));
            let viewport = Rectangle::new(Point::new(0.0, TOP + self.scrolled), Size::new(200.0, 300.0));
            let cursor = mouse::Cursor::Available(Point::new(x, y + self.scrolled));
            // As a scrollable does outside of its bounds
            let cursor = if cursor.is_over(viewport) { cursor } else { cursor.levitate() };
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            let layout = Layout::new(&node);
            view.update(&mut self.tree, &event, layout, cursor, &(), &mut clipboard::Null, &mut shell, &viewport);
            let captured = shell.is_event_captured();
            (messages, captured)
        }

        fn mouse(&mut self, event: mouse::Event, x: f32, y: f32) -> String {
            format!("{:?}", self.on(Event::Mouse(event), x, y).0)
        }

        fn press(&mut self, x: f32, y: f32) -> String {
            self.mouse(ButtonPressed(Button::Left), x, y)
        }

        fn go(&mut self, x: f32, y: f32) -> String {
            self.mouse(CursorMoved { position: Point::new(x, y) }, x, y)
        }

        fn release(&mut self, x: f32, y: f32) -> String {
            self.mouse(ButtonReleased(Button::Left), x, y)
        }
    }

    fn escape() -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            modified_key: Key::Named(Named::Escape),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        })
    }

    #[test]
    fn a_click_is_no_drag_until_the_mouse_moved_far_enough() {
        let mut r = Results::new();
        assert_eq!(
            (r.press(50.0, 120.0), r.go(53.0, 123.0), r.release(53.0, 123.0)),
            ("[]".into(), "[]".into(), "[Click(5)]".into())
        );
        // Between two comics, below them, and beside them
        for (x, y) in [(50.0, 145.0), (50.0, 350.0), (150.0, 120.0)] {
            assert_eq!((r.press(x, y), r.go(x + 4.0, y), r.release(x + 4.0, y)), ("[]".into(), "[]".into(), "[ClickGap]".into()));
        }
        // Another button is no gap, nor is what is outside
        assert_eq!((r.press(50.0, 250.0), r.release(50.0, 250.0)), ("[]".into(), "[NextPage]".into()));
        assert_eq!((r.press(50.0, 50.0), r.release(50.0, 50.0)), ("[]".into(), "[]".into()));
        assert_eq!((r.press(50.0, 120.0), r.go(55.0, 120.0)), ("[]".into(), "[Drag(Start), Drag(Over([5]))]".into()));
    }

    #[test]
    fn a_box_is_over_what_it_touches() {
        // From a comic too, which is then not clicked
        let mut r = Results::new();
        r.press(50.0, 120.0);
        assert_eq!(r.go(50.0, 144.0), "[Drag(Start), Drag(Over([5]))]");
        // Only what changes is told
        assert_eq!(r.go(60.0, 145.0), "[]");
        assert_eq!(r.go(60.0, 160.0), "[Drag(Over([5, 6]))]");
        assert_eq!(r.go(60.0, 110.0), "[Drag(Over([5]))]");
        assert_eq!(r.release(60.0, 110.0), "[Drag(End(Some(5)))]");
        assert_eq!(r.go(60.0, 230.0), "[]");

        // Upwards from below, the nearest to the start is the last one
        r.press(150.0, 350.0);
        assert_eq!(r.go(120.0, 150.0), "[Drag(Start)]");
        assert_eq!(r.go(90.0, 150.0), "[Drag(Over([6, 7]))]");
        assert_eq!(r.release(90.0, 150.0), "[Drag(End(Some(7)))]");
        r.press(150.0, 350.0);
        assert_eq!((r.go(150.0, 300.0), r.release(150.0, 300.0)), ("[Drag(Start)]".into(), "[Drag(End(None))]".into()));
    }

    #[test]
    fn a_box_scrolls_with_the_results_but_ends_at_their_edge() {
        let mut r = Results::new();
        r.press(150.0, 105.0);
        assert_eq!(r.go(90.0, 110.0), "[Drag(Start), Drag(Over([5]))]");
        r.scrolled = 60.0;
        let redraw = Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
        assert_eq!(format!("{:?}", r.on(redraw, 90.0, 110.0).0), "[Drag(Over([5, 6]))]");
        r.release(90.0, 110.0);
        // The first comic is scrolled out above
        r.press(50.0, 170.0);
        assert_eq!(r.go(50.0, 0.0), "[Drag(Start), Drag(Over([6, 7]))]");
        assert_eq!(r.release(50.0, -20.0), "[Drag(End(Some(7)))]");
    }

    #[test]
    fn a_box_never_gets_stuck() {
        let blur = Event::Window(window::Event::Unfocused);
        for (event, captured) in [(escape(), true), (blur.clone(), false)] {
            let mut r = Results::new();
            r.press(50.0, 120.0);
            r.go(50.0, 180.0);
            let (told, was_captured) = r.on(event, 50.0, 180.0);
            assert_eq!((format!("{told:?}"), was_captured), ("[Drag(Cancel)]".into(), captured));
            // The button is still held
            assert_eq!((r.go(50.0, 120.0), r.release(50.0, 120.0)), ("[]".into(), "[]".into()));
            assert_eq!((r.press(50.0, 120.0), r.release(50.0, 120.0)), ("[]".into(), "[Click(5)]".into()));
        }
        let mut r = Results::new();
        // Without a box, Escape is not for here, and a click does not outlast the focus
        r.press(50.0, 145.0);
        assert!(matches!(r.on(escape(), 50.0, 145.0), (told, false) if told.is_empty()));
        assert!(r.on(blur, 50.0, 145.0).0.is_empty());
        assert_eq!((r.go(50.0, 220.0), r.release(50.0, 220.0)), ("[]".into(), "[]".into()));
        // Released outside of the window
        r.press(50.0, 120.0);
        r.go(50.0, 180.0);
        assert_eq!(
            (r.release(-30.0, 900.0), r.go(50.0, 120.0)),
            ("[Drag(Over([5, 6, 7])), Drag(End(Some(5)))]".into(), "[]".into())
        );
        // A release that never came, also after the focus went
        for blurred in [false, true] {
            r.press(50.0, 120.0);
            r.go(50.0, 180.0);
            if blurred {
                r.on(Event::Window(window::Event::Unfocused), 50.0, 180.0);
            }
            r.press(50.0, 180.0);
            assert_eq!(r.release(50.0, 180.0), "[Click(6)]", "{blurred}");
        }
        r.press(50.0, 120.0);
        r.go(50.0, 180.0);
        assert_eq!((r.press(50.0, 180.0), r.release(50.0, 180.0)), ("[Drag(End(None))]".into(), "[Click(6)]".into()));
    }

    #[test]
    fn a_right_click_tells_where_in_the_window_and_on_what() {
        let mut r = Results::new();
        let right = |r: &mut Results, x, y| match r.on(Event::Mouse(ButtonPressed(Button::Right)), x, y).0.pop() {
            Some(Action::OpenMenu { at, on }) => Some((at.x, at.y, on)),
            _ => None,
        };
        assert_eq!(right(&mut r, 50.0, 120.0), Some((50.0, 120.0, Some(5))));
        assert_eq!(right(&mut r, 50.0, 145.0), Some((50.0, 145.0, None)));
        assert_eq!(right(&mut r, 50.0, 50.0), None);
        r.scrolled = 60.0;
        assert_eq!(right(&mut r, 50.0, 120.0), Some((50.0, 120.0, Some(6))));
        // Not while a box is drawn
        r.press(50.0, 120.0);
        r.go(50.0, 180.0);
        assert_eq!(right(&mut r, 50.0, 180.0), None);
    }
}
