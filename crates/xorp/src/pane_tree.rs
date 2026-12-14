//! A binary tree of panes, for splitting the centre. GPUI-free.

/// Which way a split divides its space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Side by side.
    Horizontal,
    /// Stacked.
    Vertical,
}

/// Either one pane or a split of two subtrees.
#[derive(Clone, Debug, PartialEq)]
pub enum PaneTree<T> {
    Leaf(T),
    Split {
        axis: Axis,
        /// The first child's share of the space, 0..1.
        ratio: f32,
        first: Box<PaneTree<T>>,
        second: Box<PaneTree<T>>,
    },
}

impl<T> PaneTree<T> {
    /// The leaves, first child before second, depth first.
    pub fn leaves(&self) -> Vec<&T> {
        match self {
            PaneTree::Leaf(t) => vec![t],
            PaneTree::Split { first, second, .. } => {
                let mut out = first.leaves();
                out.extend(second.leaves());
                out
            }
        }
    }

    /// The only leaf, when the tree is unsplit.
    pub fn leaf_mut(&mut self) -> Option<&mut T> {
        match self {
            PaneTree::Leaf(t) => Some(t),
            PaneTree::Split { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(a: PaneTree<i32>, b: PaneTree<i32>) -> PaneTree<i32> {
        PaneTree::Split {
            axis: Axis::Horizontal,
            ratio: 0.5,
            first: Box::new(a),
            second: Box::new(b),
        }
    }

    #[test]
    fn leaves_in_order() {
        let t = split(
            PaneTree::Leaf(1),
            split(PaneTree::Leaf(2), PaneTree::Leaf(3)),
        );
        assert_eq!(t.leaves(), vec![&1, &2, &3]);
    }

    #[test]
    fn leaf_mut_only_when_unsplit() {
        let mut t = PaneTree::Leaf(1);
        *t.leaf_mut().unwrap() = 5;
        assert_eq!(t.leaves(), vec![&5]);
        let mut s = split(PaneTree::Leaf(1), PaneTree::Leaf(2));
        assert!(s.leaf_mut().is_none());
    }
}
