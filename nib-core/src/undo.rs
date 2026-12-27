//! Branching undo history with stable revision IDs and a per-buffer budget.
//! Pruning history never mutates the live document. The current revision and
//! its immediate parent are always retained, even for one very large edit.

use std::collections::BTreeMap;
use std::sync::Arc;

const DEFAULT_BUDGET: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub start: usize,
    pub old: String,
    pub new: String,
}

#[derive(Clone, Debug)]
pub struct EditGroup {
    /// In application order; coordinates refer to the state at application.
    pub replacements: Vec<Replacement>,
}

impl EditGroup {
    fn bytes(&self) -> usize {
        self.replacements.iter().fold(
            self.replacements
                .capacity()
                .saturating_mul(std::mem::size_of::<Replacement>()),
            |bytes, r| {
                bytes
                    .saturating_add(r.old.capacity())
                    .saturating_add(r.new.capacity())
            },
        )
    }
}

struct Node<S> {
    parent: Option<usize>,
    children: Vec<usize>,
    last_child: Option<usize>,
    edit: Option<Arc<EditGroup>>,
    sel_before: Option<S>,
    sel_after: Option<S>,
    payload_bytes: usize,
}

impl<S> Node<S> {
    fn root() -> Self {
        Self {
            parent: None,
            children: Vec::new(),
            last_child: None,
            edit: None,
            sel_before: None,
            sel_after: None,
            payload_bytes: 0,
        }
    }
    fn base_bytes() -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of::<usize>() * 4
    }
}

pub struct UndoTree<S> {
    nodes: BTreeMap<usize, Node<S>>,
    current: usize,
    next_id: usize,
    bytes: usize,
    budget: usize,
}

impl<S> UndoTree<S> {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::from([(0, Node::root())]),
            current: 0,
            next_id: 1,
            bytes: Node::<S>::base_bytes(),
            budget: DEFAULT_BUDGET,
        }
    }

    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        self.prune();
    }

    /// Approximate allocated edit/selection/node bytes, not whole process RSS.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn record(&mut self, edit: EditGroup, sel_before: S, sel_after: S, selection_bytes: usize) {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).expect("revision ID exhausted");
        let payload_bytes = edit.bytes().saturating_add(selection_bytes);
        self.bytes = self
            .bytes
            .saturating_add(Node::<S>::base_bytes())
            .saturating_add(payload_bytes);
        self.nodes.insert(
            id,
            Node {
                parent: Some(self.current),
                children: Vec::new(),
                last_child: None,
                edit: Some(Arc::new(edit)),
                sel_before: Some(sel_before),
                sel_after: Some(sel_after),
                payload_bytes,
            },
        );
        let cur = self.nodes.get_mut(&self.current).unwrap();
        cur.children.push(id);
        cur.last_child = Some(id);
        self.current = id;
        self.prune();
    }

    fn prune(&mut self) {
        while self.bytes > self.budget {
            let parent = self.nodes[&self.current].parent;
            let Some(id) = self
                .nodes
                .keys()
                .copied()
                .find(|&id| id != self.current && Some(id) != parent)
            else {
                break;
            };
            let node = self.nodes.remove(&id).unwrap();
            self.bytes = self
                .bytes
                .saturating_sub(Node::<S>::base_bytes() + node.payload_bytes);
            if let Some(parent) = node.parent.and_then(|parent| self.nodes.get_mut(&parent)) {
                parent.children.retain(|&child| child != id);
                if parent.children.capacity() > 128
                    && parent.children.capacity() > parent.children.len().saturating_mul(2)
                {
                    parent.children.shrink_to_fit();
                }
                if parent.last_child == Some(id) {
                    parent.last_child = parent.children.last().copied();
                }
            }
            // Children become new history roots. The edit that referenced the
            // now-unavailable parent cannot be replayed and is freed.
            for child in node.children {
                if let Some(child) = self.nodes.get_mut(&child) {
                    child.parent = None;
                    child.edit = None;
                    child.sel_before = None;
                    child.sel_after = None;
                    self.bytes = self.bytes.saturating_sub(child.payload_bytes);
                    child.payload_bytes = 0;
                }
            }
        }
    }

    pub fn revision(&self) -> usize {
        self.current
    }
    pub fn can_undo(&self) -> bool {
        self.nodes[&self.current].parent.is_some()
    }
    pub fn can_redo(&self) -> bool {
        self.nodes[&self.current].last_child.is_some()
    }
    pub fn branch_count(&self) -> usize {
        self.nodes[&self.current].children.len()
    }

    pub fn step_back(&mut self) -> Option<(Arc<EditGroup>, S)>
    where
        S: Clone,
    {
        let node = &self.nodes[&self.current];
        let edit = node.edit.clone()?;
        let sel = node.sel_before.clone()?;
        self.current = node.parent?;
        Some((edit, sel))
    }

    pub fn step_forward(&mut self) -> Option<(Arc<EditGroup>, S)>
    where
        S: Clone,
    {
        let next = self.nodes[&self.current].last_child?;
        let node = &self.nodes[&next];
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
