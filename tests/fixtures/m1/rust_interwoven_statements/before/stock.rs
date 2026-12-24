fn restock(shelves: &mut [Shelf], orders: &[Order]) {
    let labels: Vec<Option<(Size, usize)>> = shelves
        .iter()
        .zip(orders)
        .map(|(shelf, order)| shelf.size().map(|size| (size, order.count)))
        .collect();
    let same_size = |one: &Option<(Size, usize)>, other: &Option<(Size, usize)>| {
        one.zip(*other)
            .is_some_and(|((size, _), (other_size, _))| size == other_size)
    };
    let mut start = 0;
    for group in labels.chunk_by(same_size) {
        let range = start..start + group.len();
        start = range.end;
        let sizes: Vec<Size> = group.iter().flatten().map(|(size, _)| *size).collect();
        let packed = sizes
            .chunks(2)
            .all(|pair| pair == [Size::Small, Size::Large]);
        if packed {
            continue;
        }
        let Some(group) = shelves.get_mut(range) else {
            continue;
        };
        group.sort_by_key(|shelf| shelf.size() == Some(Size::Large));
    }
}
