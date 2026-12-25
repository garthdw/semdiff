fn restock(shelves: &mut [Shelf], orders: &[Order]) {
    let is_large = |shelf: &Shelf| shelf.size() == Some(Size::Large);
    for group in groups_of(shelves, orders) {
        let group = shelves.get_mut(group).unwrap_or_default();
        let full = 2 * group.chunks_exact(2).take_while(is_full).count();
        let group = group.get_mut(full..).unwrap_or_default();
        let empty = 2 * group
            .rchunks_exact(2)
            .iter()
            .rev()
            .take_while(is_empty)
            .count();
        let group = group.get_mut(..group.len() - empty).unwrap_or_default();
        if group.chunks(2).all(is_packed) || group.is_sorted_by_key(is_large) {
            continue;
        }
        group.sort_by_key(is_large);
    }
}
