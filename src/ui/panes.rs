//! Recursive split-pane tree for tabbed multi-session terminal layouts.

use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    Horizontal, // side-by-side (left | right)
    Vertical,   // stacked (top / bottom)
}

#[derive(Clone, Debug)]
pub enum PaneNode {
    Leaf(Uuid),
    Split {
        id: Uuid,
        axis: SplitAxis,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    pub fn contains(&self, session_id: Uuid) -> bool {
        match self {
            PaneNode::Leaf(id) => *id == session_id,
            PaneNode::Split { first, second, .. } => {
                first.contains(session_id) || second.contains(session_id)
            }
        }
    }

    pub fn first_session(&self) -> Uuid {
        match self {
            PaneNode::Leaf(id) => *id,
            PaneNode::Split { first, .. } => first.first_session(),
        }
    }

    pub fn collect_sessions(&self, out: &mut Vec<Uuid>) {
        match self {
            PaneNode::Leaf(id) => out.push(*id),
            PaneNode::Split { first, second, .. } => {
                first.collect_sessions(out);
                second.collect_sessions(out);
            }
        }
    }

    /// Replace the leaf matching `target` with a split containing `[target, new_session]`.
    pub fn split_leaf(&mut self, target: Uuid, axis: SplitAxis, new_session: Uuid) -> bool {
        match self {
            PaneNode::Leaf(id) if *id == target => {
                let existing = *id;
                *self = PaneNode::Split {
                    id: Uuid::new_v4(),
                    axis,
                    ratio: 0.5,
                    first: Box::new(PaneNode::Leaf(existing)),
                    second: Box::new(PaneNode::Leaf(new_session)),
                };
                true
            }
            PaneNode::Split { first, second, .. } => {
                first.split_leaf(target, axis, new_session)
                    || second.split_leaf(target, axis, new_session)
            }
            _ => false,
        }
    }

    /// Remove `target` from the tree, collapsing its parent split. Returns `None` if tree becomes empty.
    pub fn remove_leaf(self, target: Uuid) -> Option<PaneNode> {
        match self {
            PaneNode::Leaf(id) => {
                if id == target {
                    None
                } else {
                    Some(PaneNode::Leaf(id))
                }
            }
            PaneNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let f = first.remove_leaf(target);
                let s = second.remove_leaf(target);
                match (f, s) {
                    (Some(a), Some(b)) => Some(PaneNode::Split {
                        id,
                        axis,
                        ratio,
                        first: Box::new(a),
                        second: Box::new(b),
                    }),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorkspaceTab {
    pub id: Uuid,
    pub root: PaneNode,
    pub focused_session: Uuid,
}

impl WorkspaceTab {
    pub fn new(session_id: Uuid) -> Self {
        Self {
            id: Uuid::new_v4(),
            root: PaneNode::Leaf(session_id),
            focused_session: session_id,
        }
    }
}
