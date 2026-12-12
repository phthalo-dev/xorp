//! Parser for tmux layout strings (`%layout-change` payloads) and divider
//! geometry. Pure data: no GPUI, no I/O.

use crate::protocol::PaneId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutNode {
    Pane {
        pane: PaneId,
        rect: Rect,
    },
    /// `{...}`: children side by side.
    Row {
        rect: Rect,
        children: Vec<LayoutNode>,
    },
    /// `[...]`: children stacked.
    Column {
        rect: Rect,
        children: Vec<LayoutNode>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Divider {
    pub vertical: bool,
    pub at: u16,
    pub from: u16,
    pub to: u16,
    /// How `resize-pane` moves this divider; `None` if no single pane can.
    pub resize: Option<ResizeTarget>,
}

/// `resize-pane -t {pane} -x/-y N` sets the width (vertical divider) or
/// height of the layout cell on one side of the divider to N.
///
/// tmux resizes the child, of the pane's nearest ancestor split the same
/// way, that holds the pane; if that child is the last one, the border
/// before it moves, else the one after it. So a pane inside a same-axis
/// nested split (`{{A,B},C}`) moves its inner border, and the outer one is
/// reached through the cell after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeTarget {
    pub pane: PaneId,
    /// The size of the cell that N replaces, in cells, as laid out now.
    pub current: u16,
    /// The cell is after the divider (right of or below it): moving the
    /// divider toward it shrinks it.
    pub after: bool,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error("unexpected end of layout string")]
    Eof,
    #[error("unexpected {found:?} at offset {at}, expected {expected}")]
    Unexpected {
        at: usize,
        found: char,
        expected: &'static str,
    },
    #[error("number out of range at offset {0}")]
    Number(usize),
    #[error("rect overflows u16 at offset {0}")]
    Overflow(usize),
    #[error("trailing input at offset {0}")]
    Trailing(usize),
}

pub fn parse_layout(s: &str) -> Result<LayoutNode, LayoutError> {
    let s = s.trim();
    let b = s.as_bytes();
    let start = if b.len() > 5 && b[4] == b',' && b[..4].iter().all(u8::is_ascii_hexdigit) {
        5
    } else {
        0
    };
    let mut p = Parser { s: b, i: start };
    let node = p.node()?;
    if p.i != b.len() {
        return Err(LayoutError::Trailing(p.i));
    }
    Ok(node)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn expect(&mut self, c: u8, expected: &'static str) -> Result<(), LayoutError> {
        match self.peek() {
            Some(x) if x == c => {
                self.i += 1;
                Ok(())
            }
            Some(x) => Err(LayoutError::Unexpected {
                at: self.i,
                found: x as char,
                expected,
            }),
            None => Err(LayoutError::Eof),
        }
    }

    fn num<T: TryFrom<u64>>(&mut self) -> Result<T, LayoutError> {
        let start = self.i;
        let mut v: u64 = 0;
        while let Some(c @ b'0'..=b'9') = self.peek() {
            v = v
                .checked_mul(10)
                .and_then(|v| v.checked_add(u64::from(c - b'0')))
                .ok_or(LayoutError::Number(start))?;
            self.i += 1;
        }
        if self.i == start {
            return Err(match self.peek() {
                Some(x) => LayoutError::Unexpected {
                    at: start,
                    found: x as char,
                    expected: "a number",
                },
                None => LayoutError::Eof,
            });
        }
        T::try_from(v).map_err(|_| LayoutError::Number(start))
    }

    fn node(&mut self) -> Result<LayoutNode, LayoutError> {
        let width: u16 = self.num()?;
        self.expect(b'x', "'x'")?;
        let height: u16 = self.num()?;
        self.expect(b',', "','")?;
        let x: u16 = self.num()?;
        self.expect(b',', "','")?;
        let y: u16 = self.num()?;
        if x.checked_add(width).is_none() || y.checked_add(height).is_none() {
            return Err(LayoutError::Overflow(self.i));
        }
        let rect = Rect {
            x,
            y,
            width,
            height,
        };
        match self.peek() {
            Some(b',') => {
                self.i += 1;
                let id: u32 = self.num()?;
                Ok(LayoutNode::Pane {
                    pane: PaneId(id),
                    rect,
                })
            }
            Some(open @ (b'{' | b'[')) => {
                self.i += 1;
                let close = if open == b'{' { b'}' } else { b']' };
                let mut children = vec![self.node()?];
                while self.peek() == Some(b',') {
                    self.i += 1;
                    children.push(self.node()?);
                }
                self.expect(close, "closing bracket")?;
                Ok(if open == b'{' {
                    LayoutNode::Row { rect, children }
                } else {
                    LayoutNode::Column { rect, children }
                })
            }
            Some(x) => Err(LayoutError::Unexpected {
                at: self.i,
                found: x as char,
                expected: "',', '{' or '['",
            }),
            None => Err(LayoutError::Eof),
        }
    }
}

impl LayoutNode {
    pub fn rect(&self) -> Rect {
        match self {
            LayoutNode::Pane { rect, .. }
            | LayoutNode::Row { rect, .. }
            | LayoutNode::Column { rect, .. } => *rect,
        }
    }

    /// Panes in layout order.
    pub fn panes(&self) -> Vec<(PaneId, Rect)> {
        let mut out = Vec::new();
        self.collect_panes(&mut out);
        out
    }

    fn collect_panes(&self, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            LayoutNode::Pane { pane, rect } => out.push((*pane, *rect)),
            LayoutNode::Row { children, .. } | LayoutNode::Column { children, .. } => {
                for c in children {
                    c.collect_panes(out);
                }
            }
        }
    }

    pub fn size(&self) -> (u16, u16) {
        let r = self.rect();
        (r.width, r.height)
    }

    pub fn dividers(&self) -> Vec<Divider> {
        let mut out = Vec::new();
        self.collect_dividers(&mut out);
        out
    }

    /// A pane in this cell whose nearest ancestor split along `vertical`'s
    /// axis (`Row` for a vertical divider) is this cell's parent: one not
    /// inside a split of that kind within this cell.
    fn resizable_pane(&self, vertical: bool) -> Option<PaneId> {
        match self {
            LayoutNode::Pane { pane, .. } => Some(*pane),
            LayoutNode::Row { .. } if vertical => None,
            LayoutNode::Column { .. } if !vertical => None,
            LayoutNode::Row { children, .. } | LayoutNode::Column { children, .. } => {
                children.iter().find_map(|c| c.resizable_pane(vertical))
            }
        }
    }

    fn collect_dividers(&self, out: &mut Vec<Divider>) {
        let (rect, children, vertical) = match self {
            LayoutNode::Pane { .. } => return,
            LayoutNode::Row { rect, children } => (*rect, children, true),
            LayoutNode::Column { rect, children } => (*rect, children, false),
        };
        for pair in children.windows(2) {
            let prev = pair[0].rect();
            let (at, from, to) = if vertical {
                (prev.x + prev.width, rect.y, rect.y + rect.height)
            } else {
                (prev.y + prev.height, rect.x, rect.x + rect.width)
            };
            let extent = |n: &LayoutNode| {
                let r = n.rect();
                if vertical { r.width } else { r.height }
            };
            let last = children.last().map(|c| std::ptr::eq(c, &pair[1])) == Some(true);
            let resize = pair[0]
                .resizable_pane(vertical)
                .map(|pane| ResizeTarget {
                    pane,
                    current: extent(&pair[0]),
                    after: false,
                })
                .or_else(|| {
                    last.then(|| pair[1].resizable_pane(vertical))
                        .flatten()
                        .map(|pane| ResizeTarget {
                            pane,
                            current: extent(&pair[1]),
                            after: true,
                        })
                });
            out.push(Divider {
                vertical,
                at,
                from,
                to,
                resize,
            });
        }
        for c in children {
            c.collect_dividers(out);
        }
    }
}
