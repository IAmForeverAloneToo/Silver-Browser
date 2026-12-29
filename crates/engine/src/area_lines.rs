//! The lines of a text area as the layout made them, a line feed's and
//! those its width wraps alike: where the caret stands in each, which
//! place is nearest a point, and what of a selection is on each. A place
//! where a line wraps is the end of one line and the start of the next;
//! the caret is at the next's start but where it came there along the
//! line before ([`AreaCaret`]), as in the reference browser.

use dom::NodeId;
use layout::{DocumentLayout, Fragment, FragmentKind};
use paint::Rect;

use crate::scripts::{advances, alike, is_collapsible, is_hidden};

/// What the user's last move in a text area left to know of its caret,
/// while that stands at the byte `at`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AreaCaret {
    pub(crate) control: NodeId,
    pub(crate) at: usize,
    /// It is at the end of the line that wraps there, not the next's
    /// start.
    pub(crate) before_wrap: bool,
    /// The column Up and Down go by, over lines shorter than it.
    pub(crate) column: Option<f32>,
}

/// A text fragment of the control and its place from the content box's
/// corner, nothing scrolled.
struct Piece<'a> {
    x: f32,
    top: f32,
    fragment: &'a Fragment,
}

/// A character drawn: its piece, its number there, and the byte it
/// begins at, for the next to be found with no walk from the start.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Spot {
    piece: usize,
    number: usize,
    byte: usize,
}

impl Spot {
    fn start_of(piece: usize) -> Spot {
        Spot {
            piece,
            number: 0,
            byte: 0,
        }
    }
}

/// One line: its bytes of the value, without a line feed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) top: f32,
    pub(crate) height: f32,
    /// The next one goes on with its text.
    pub(crate) wraps: bool,
    /// The first character drawn on it; none where nothing is.
    from: Option<Spot>,
}

pub(crate) struct Lines<'a> {
    value: &'a str,
    pieces: Vec<Piece<'a>>,
    lines: Vec<Line>,
    width: f32,
    fonts: &'a text::FontCollection,
}

/// The walk over the characters drawn, next to those of the value.
struct Walk<'p, 'a> {
    pieces: &'p [Piece<'a>],
    at: Spot,
}

impl<'p, 'a> Walk<'p, 'a> {
    /// The character drawn next.
    fn next(&mut self) -> Option<char> {
        loop {
            let piece = self.pieces.get(self.at.piece)?;
            let text = match &piece.fragment.kind {
                FragmentKind::Text(text) => text.as_str(),
                _ => "",
            };
            if let Some(shown) = text[self.at.byte..].chars().next() {
                return Some(shown);
            }
            self.at = Spot::start_of(self.at.piece + 1);
        }
    }

    /// Where `ch` of the value is drawn, if it is: the next character
    /// drawn, or none for white space the layout took out and what takes
    /// no room.
    fn take(&mut self, ch: char) -> Option<Spot> {
        let shown = self.next()?;
        if !alike(ch, shown) && (is_collapsible(ch) || is_hidden(ch)) {
            return None;
        }
        let at = self.at;
        self.at.number += 1;
        self.at.byte += shown.len_utf8();
        Some(at)
    }
}

impl<'a> Lines<'a> {
    /// The lines of the text area `control`, whose value is `value` and
    /// whose content box is `content` from its border box's corner; a
    /// line with nothing drawn on it is `line_height` tall.
    pub(crate) fn of(
        layout: &'a DocumentLayout,
        control: NodeId,
        value: &'a str,
        (content, line_height): (Rect, f32),
        fonts: &'a text::FontCollection,
    ) -> Option<Lines<'a>> {
        let area = layout.iter().find(|f| {
            f.node == control && f.generated.is_none() && matches!(f.kind, FragmentKind::Box)
        })?;
        // A value of nothing shows the placeholder, which is no line of
        // its own.
        let pieces: Vec<Piece<'a>> = layout::placed(&area.children)
            .filter(|p| matches!(p.fragment.kind, FragmentKind::Text(_)) && !value.is_empty())
            .map(|p| Piece {
                x: p.x - content.x,
                top: p.top() - content.y,
                fragment: p.fragment,
            })
            .collect();
        let mut lines: Vec<Line> = Vec::new();
        let mut walk = Walk {
            pieces: &pieces,
            at: Spot::start_of(0),
        };
        let mut start = 0;
        for text in value.split('\n') {
            let below = lines.last().map_or(0.0, |line| line.top + line.height);
            let mut line = Line {
                start,
                end: start + text.len(),
                top: below,
                height: line_height,
                wraps: false,
                from: None,
            };
            for (at, ch) in text.char_indices() {
                let Some(place) = walk.take(ch) else {
                    continue;
                };
                let piece = &pieces[place.piece];
                if line.from.is_none() {
                    (line.top, line.height) = (piece.top, piece.fragment.h);
                    line.from = Some(place);
                } else if piece.top > line.top + line.height / 2.0 {
                    let next = Line {
                        start: start + at,
                        top: piece.top,
                        height: piece.fragment.h,
                        from: Some(place),
                        ..line.clone()
                    };
                    (line.end, line.wraps) = (start + at, true);
                    lines.push(std::mem::replace(&mut line, next));
                }
            }
            // A character the layout added, as a hyphen, is of no other
            // paragraph.
            if line.from.is_some() && walk.at.number > 0 {
                walk.at = Spot::start_of(walk.at.piece + 1);
            }
            lines.push(line);
            start += text.len() + 1;
        }
        Some(Lines {
            value,
            pieces,
            lines,
            width: content.w,
            fonts,
        })
    }

    pub(crate) fn all(&self) -> &[Line] {
        &self.lines
    }

    /// The number of the line the byte `at` is on; `before_wrap` where a
    /// line wraps there, that one.
    pub(crate) fn line_of(&self, at: usize, before_wrap: bool) -> usize {
        let next = self.lines.partition_point(|line| line.start <= at);
        let line = next.saturating_sub(1);
        match line.checked_sub(1) {
            Some(before)
                if before_wrap && self.lines[before].wraps && self.lines[line].start == at =>
            {
                before
            }
            _ => line,
        }
    }

    /// The caret places of line `line`, from the content box's left: one
    /// before each character, and the one after the last.
    fn stops(&self, line: usize) -> Vec<(usize, f32)> {
        let line = &self.lines[line];
        let Some(from) = line.from else {
            return vec![(line.start, 0.0), (line.end, 0.0)];
        };
        let mut walk = Walk {
            pieces: &self.pieces,
            at: from,
        };
        let mut out = Vec::new();
        // The advances of the piece the walk is in.
        let mut of: Option<(usize, Vec<f32>)> = None;
        let mut x = self.pieces[from.piece].x;
        for (at, ch) in self.value[line.start..line.end].char_indices() {
            let place = walk.take(ch);
            let Some(Spot {
                piece: number,
                number: n,
                ..
            }) = place
            else {
                out.push((line.start + at, x));
                continue;
            };
            let piece = &self.pieces[number];
            if of.as_ref().is_none_or(|(known, _)| *known != number) {
                of = Some((number, advances(piece.fragment, self.fonts)));
            }
            let stops = of.as_ref().map_or(&[][..], |(_, stops)| stops);
            let stop = |n: usize| piece.x + stops.get(n).copied().unwrap_or(0.0);
            out.push((line.start + at, stop(n)));
            x = stop(n + 1);
        }
        out.push((line.end, x));
        out
    }

    /// How far from the content box's left the byte `at` of line `line`
    /// is.
    pub(crate) fn x(&self, line: usize, at: usize) -> f32 {
        let stops = self.stops(line);
        let stop = stops.iter().find(|(byte, _)| *byte >= at);
        stop.or(stops.last()).map_or(0.0, |(_, x)| *x)
    }

    /// Where the caret is drawn at the byte `at` of line `line`: white
    /// space past the line's width hangs, and the caret stays in the box.
    pub(crate) fn caret_x(&self, line: usize, at: usize) -> f32 {
        self.x(line, at).min((self.width - 1.0).max(0.0))
    }

    /// The caret place of line `line` nearest `x`, and whether it is the
    /// end of a line that wraps.
    pub(crate) fn at_x(&self, line: usize, x: f32) -> (usize, bool) {
        let stops = self.stops(line);
        let nearest = stops
            .iter()
            .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()));
        let at = nearest.map_or(self.lines[line].start, |(at, _)| *at);
        let line = &self.lines[line];
        (at, line.wraps && at == line.end)
    }

    /// The line across `y`, from the content box's top, or the last above
    /// it.
    pub(crate) fn at_y(&self, y: f32) -> usize {
        let below = self.lines.partition_point(|line| line.top <= y);
        below.saturating_sub(1)
    }
}
