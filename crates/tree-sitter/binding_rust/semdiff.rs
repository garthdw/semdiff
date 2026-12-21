//! semdiff's additions to the bindings. Not part of upstream tree-sitter.

use crate::{Tree, ffi};

/// One visible node of a flattened tree. Matches the C `TSFlatNode`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlatNode {
    pub start_byte: u32,
    pub end_byte: u32,
    /// The index of the nearest visible ancestor, `NO_PARENT` for the root.
    pub parent: u32,
    /// The index past the node's last descendant.
    pub end: u32,
    /// As `Node::kind_id`; tree-sitter's error symbol is `u16::MAX`.
    pub kind: u16,
    /// As `TreeCursor::field_id`, 0 for none.
    pub field: u16,
    pub is_named: bool,
    pub is_missing: bool,
}

impl FlatNode {
    pub const NO_PARENT: u32 = u32::MAX;
}

unsafe extern "C" {
    fn ts_semdiff_tree_flatten(
        tree: *const ffi::TSTree,
        errors_only: bool,
        out: *mut FlatNode,
        capacity: u32,
    ) -> u32;
}

impl Tree {
    /// The visible nodes in document order (each node before its
    /// descendants, which come before its next sibling), as a `TreeCursor`
    /// visits them, in one pass over the tree. With `errors_only`, a node
    /// without an error is kept but its descendants are not: the vector
    /// keeps room for the whole tree, so it is for short-lived use.
    #[must_use]
    pub fn flatten(&self, errors_only: bool) -> Vec<FlatNode> {
        // Exact for a whole tree, and an upper bound for errors only.
        let mut capacity = self.root_node().descendant_count();
        loop {
            let mut nodes = Vec::with_capacity(capacity);
            let bound = u32::try_from(capacity).unwrap_or(u32::MAX);
            // SAFETY: the C side writes at most `bound` nodes to `nodes`,
            // which has room for `capacity >= bound` of them, and says how
            // many it wrote.
            let written = unsafe {
                ts_semdiff_tree_flatten(self.0.as_ptr(), errors_only, nodes.as_mut_ptr(), bound)
            };
            if written != u32::MAX {
                // SAFETY: the first `written` nodes are initialised.
                unsafe { nodes.set_len(written as usize) };
                return nodes;
            }
            // The count tree-sitter keeps leaves out an alias of a zero
            // symbol, which the cursor still visits.
            capacity = capacity.saturating_mul(2);
        }
    }
}
