// semdiff's additions to the runtime. Not part of upstream tree-sitter.

#include <stdbool.h>
#include <stdint.h>

#include "./array.h"
#include "./language.h"
#include "./subtree.h"
#include "./tree.h"

// One visible node, as `ts_semdiff_tree_flatten` writes it. Matches the
// Rust `FlatNode`.
typedef struct {
  uint32_t start_byte;
  uint32_t end_byte;
  // The index of the nearest visible ancestor, UINT32_MAX for the root.
  uint32_t parent;
  // The index past the node's last descendant.
  uint32_t end;
  // As `ts_node_symbol`.
  TSSymbol kind;
  // As `ts_tree_cursor_current_field_id`, 0 for none.
  TSFieldId field;
  bool is_named;
  bool is_missing;
} TSFlatNode;

// The children of one node being written, hidden or visible.
typedef struct {
  const Subtree *children;
  uint32_t child_count;
  uint32_t child_index;
  uint32_t structural_child_index;
  // Where the next child starts, past its padding.
  uint32_t position;
  const TSSymbol *alias_sequence;
  const TSFieldMapEntry *field_map;
  const TSFieldMapEntry *field_map_end;
  // The index of the nearest visible node: this one, if it is visible.
  // Its `end` is set as each frame below it closes, the last time by its own.
  uint32_t parent;
  // The field a hidden node fills or inherits, which a child that fills
  // none of its own takes, as the cursor's lookup walks up through hidden
  // nodes. 0 for a visible node.
  TSFieldId field;
} Frame;

static Frame frame_of(
  const TSLanguage *language,
  Subtree subtree,
  uint32_t position,
  uint32_t parent,
  TSFieldId field
) {
  uint32_t production_id = subtree.ptr->production_id;
  Frame frame = {
    .children = ts_subtree_children(subtree),
    .child_count = subtree.ptr->child_count,
    .child_index = 0,
    .structural_child_index = 0,
    .position = position,
    .alias_sequence = ts_language_alias_sequence(language, production_id),
    .parent = parent,
    .field = field,
  };
  ts_language_field_map(language, production_id, &frame.field_map, &frame.field_map_end);
  return frame;
}

// Writes `subtree`, at `start`, as node `index`, and says whether to write
// its children.
static bool write_node(
  const TSLanguage *language,
  TSFlatNode *out,
  uint32_t index,
  Subtree subtree,
  uint32_t start,
  uint32_t parent,
  TSFieldId field,
  TSSymbol alias,
  bool errors_only
) {
  TSSymbol kind = ts_language_public_symbol(language, alias ? alias : ts_subtree_symbol(subtree));
  out[index] = (TSFlatNode) {
    .start_byte = start,
    .end_byte = start + ts_subtree_size(subtree).bytes,
    .parent = parent,
    .end = index + 1,
    .kind = kind,
    .field = field,
    .is_named = alias
      ? ts_language_symbol_metadata(language, alias).named
      : ts_subtree_named(subtree),
    .is_missing = ts_subtree_missing(subtree),
  };
  bool has_error = kind == ts_builtin_sym_error || ts_subtree_error_cost(subtree) > 0;
  return ts_subtree_child_count(subtree) > 0 && (has_error || !errors_only);
}

// Writes the visible nodes of `tree` to `out` in document order, each node
// before its descendants, which come before its next sibling: the nodes a
// `TSTreeCursor` visits, in the order it visits them. With `errors_only`,
// a node without an error is written but its descendants are not.
//
// Returns how many nodes it wrote, or UINT32_MAX when there are more than
// `capacity`.
uint32_t ts_semdiff_tree_flatten(
  const TSTree *tree,
  bool errors_only,
  TSFlatNode *out,
  uint32_t capacity
) {
  if (capacity == 0) return UINT32_MAX;
  const TSLanguage *language = tree->language;
  Subtree root = tree->root;
  uint32_t root_start = ts_subtree_padding(root).bytes;
  uint32_t count = 1;
  if (!write_node(language, out, 0, root, root_start, UINT32_MAX, 0, 0, errors_only)) {
    return count;
  }

  Array(Frame) stack = array_new();
  array_push(&stack, frame_of(language, root, root_start, 0, 0));
  while (stack.size > 0) {
    Frame *frame = array_back(&stack);
    if (frame->child_index == frame->child_count) {
      out[frame->parent].end = count;
      array_pop(&stack);
      continue;
    }

    // The step the cursor's child iterator takes.
    Subtree child = frame->children[frame->child_index];
    uint32_t start = frame->position;
    TSSymbol alias = 0;
    TSFieldId field = 0;
    if (!ts_subtree_extra(child)) {
      uint32_t structural_child_index = frame->structural_child_index++;
      if (frame->alias_sequence) alias = frame->alias_sequence[structural_child_index];
      for (const TSFieldMapEntry *map = frame->field_map; map < frame->field_map_end; map++) {
        if (!map->inherited && map->child_index == structural_child_index) {
          field = map->field_id;
          break;
        }
      }
      if (!field) field = frame->field;
    }
    frame->position += ts_subtree_size(child).bytes;
    frame->child_index++;
    if (frame->child_index < frame->child_count) {
      frame->position += ts_subtree_padding(frame->children[frame->child_index]).bytes;
    }
    uint32_t parent = frame->parent;

    if (ts_subtree_visible(child) || alias) {
      if (count == capacity) {
        array_delete(&stack);
        return UINT32_MAX;
      }
      uint32_t index = count++;
      if (write_node(language, out, index, child, start, parent, field, alias, errors_only)) {
        array_push(&stack, frame_of(language, child, start, index, 0));
      }
    } else if (ts_subtree_visible_child_count(child) > 0) {
      array_push(&stack, frame_of(language, child, start, parent, field));
    }
  }
  array_delete(&stack);
  return count;
}
