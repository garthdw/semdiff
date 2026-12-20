struct Cart {
    var items: [Item]

    init(items: [Item]) {
        self.items = items
    }

    mutating func add(item: Item) {
        items.append(item)
    }

    mutating func add(contentsOf other: [Item]) {
        items.append(contentsOf: other)
    }
}
