//! A title cut to a number of lines, with an ellipsis. iced's own text cannot do this.

use super::state::Action;
use super::theme;
use iced::advanced::text::{self, Alignment, LineHeight, Paragraph as _, Shaping, Wrapping};
use iced::advanced::widget::{Tree, tree};
use iced::advanced::{Layout, Text, Widget, layout, mouse, renderer};
use iced::{Element, Fill, Length, Pixels, Rectangle, Renderer, Shrink, Size, Theme, alignment};

const SIZE: f32 = theme::BODY;

type Paragraph = <Renderer as text::Renderer>::Paragraph;

pub fn title<'a>(title: &'a str, lines: usize) -> Element<'a, Action> {
    Element::new(Title { title, lines })
}

struct Title<'a> {
    title: &'a str,
    lines: usize,
}

/// The title as it was last laid out, at which width
#[derive(Default)]
struct State {
    title: String,
    width: f32,
    shown: Paragraph,
}

impl Widget<Action, Theme, Renderer> for Title<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Fill, Shrink)
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        let state = tree.state.downcast_mut::<State>();
        let width = limits.max().width;
        if state.title != self.title || state.width != width {
            let font = text::Renderer::default_font(renderer);
            let lay_out = |content: &str| {
                Paragraph::with_text(Text {
                    content,
                    bounds: Size::new(width, f32::INFINITY),
                    size: Pixels(SIZE),
                    line_height: LineHeight::default(),
                    font,
                    align_x: Alignment::Default,
                    align_y: alignment::Vertical::Top,
                    shaping: Shaping::default(),
                    wrapping: Wrapping::WordOrGlyph,
                })
            };
            // Half a line more, against rounding
            let most = LineHeight::default().to_absolute(Pixels(SIZE)).0 * (self.lines as f32 + 0.5);
            state.shown = lay_out(&clamp(self.title, |part| lay_out(part).min_height() <= most));
            (state.title, state.width) = (self.title.to_string(), width);
        }
        layout::Node::new(Size::new(width, state.shown.min_height()))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let shown = &tree.state.downcast_ref::<State>().shown;
        text::Renderer::fill_paragraph(renderer, shown, layout.position(), style.text_color, *viewport);
    }
}

/// `title`, or as many of its words as fit with an ellipsis, or of its letters if not
/// even one word does
fn clamp(title: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(title) {
        return title.to_string();
    }
    let cut = |end: usize| format!("{}…", title[..end].trim_end_matches([' ', '–', '-', ',', ':', '(']));
    let longest = |ends: Vec<usize>| ends[..ends.partition_point(|&end| fits(&cut(end)))].last().copied();
    let words = title.match_indices(' ').map(|(i, _)| i).filter(|&i| i > 0).collect();
    let letters = || title.char_indices().skip(1).map(|(i, _)| i).collect();
    cut(longest(words).or_else(|| longest(letters())).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_cut_between_words() {
        let within = |max: usize| move |part: &str| part.chars().count() <= max;
        assert_eq!(clamp("Saga #1", within(7)), "Saga #1");
        assert_eq!(clamp("Saga #1 (2012)", within(13)), "Saga #1…");
        // No dash or bracket is left hanging
        assert_eq!(clamp("Venom – Behind the Masque", within(9)), "Venom…");
        assert_eq!(clamp("Éclairéééé 2", within(5)), "Écla…");
        assert_eq!(clamp("Saga", within(0)), "…");
        assert_eq!(clamp("", within(0)), "");
    }
}
