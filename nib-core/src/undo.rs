//! Branching undo tree.
//!
//! Each node stores one edit (a group of replacements, applied in stored
//! order) plus the selection state before/after it. `undo` applies the
//! inverse edit and moves to the parent; `redo` re-applies the *most recent*
//! child (Emacs-style). Editing after an undo creates a sibling branch —
//! nothing is ever discarded, so no edit is unrecoverable.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    /// Byte offset in the buffer state this replacement was applied to.
    pub start: usize,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Debug)]
pub struct EditGroup {
    /// In application order (descending offsets for multi-cursor edits):
    /// coordinates of each entry refer to the buffer state when it ran.
    pub replacements: Vec<Replacement>,
}

struct Node<S> {
    parent: Option<usize>,
    children: Vec<usize>,
    /// Most recently visited/created child — redo follows this edge.
    last_child: Option<usize>,
    edit: Option<EditGroup>,
    sel_before: Option<S>,
    sel_after: Option<S>,
}

pub struct UndoTree<S> {
    nodes: Vec<Node<S>>,
    current: usize,
}

impl<S> UndoTree<S> {
    pub fn new() -> Self {
        Self {
            nodes: vec![Node {
                parent: None,
                children: Vec::new(),
                last_child: None,
                edit: None,
                sel_before: None,
                sel_after: None,
            }],
            current: 0,
        }
    }

    /// Record a new edit as a child of the current node and descend into it.
    pub fn record(&mut self, edit: EditGroup, sel_before: S, sel_after: S) {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: Some(self.current),
            children: Vec::new(),
            last_child: None,
            edit: Some(edit),
            sel_before: Some(sel_before),
            sel_after: Some(sel_after),
        });
        let cur = &mut self.nodes[self.current];
        cur.children.push(id);
        cur.last_child = Some(id);
        self.current = id;
    }

    pub fn revision(&self) -> usize {
        self.current
    }

    pub fn can_undo(&self) -> bool {
        self.nodes[self.current].parent.is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.nodes[self.current].last_child.is_some()
    }

    pub fn branch_count(&self) -> usize {
        self.nodes[self.current].children.len()
    }

    /// If undo is possible, returns the edit to invert plus the selection
    /// state to restore, and moves to the parent. The caller applies the
    /// inverse replacements (in reverse order) to its buffer.
    pub fn step_back(&mut self) -> Option<(EditGroup, S)>
    where
        S: Clone,
    {
        let node = &self.nodes[self.current];
        let edit = node.edit.clone()?;
        let sel = node.sel_before.clone()?;
        self.current = node.parent?;
        Some((edit, sel))
    }

    /// If redo is possible, returns the child edit to apply plus the
    /// selection state to restore, and descends.
    pub fn step_forward(&mut self) -> Option<(EditGroup, S)>
    where
        S: Clone,
    {
        let next = self.nodes[self.current].last_child?;
        let node = &self.nodes[next];
        let edit = node.edit.clone()?;
        let sel = node.sel_after.clone()?;
        self.current = next;
        Some((edit, sel))
    }
}

impl<S> Default for UndoTree<S> {
    fn default() -> Self {
        Self::new()
    }
}
