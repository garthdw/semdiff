struct Cart {
    var items: [Item] = []

    mutating func add(item: Item) {
        items.append(item)
    }

    mutating func add(contentsOf other: [Item]) {
        items.append(contentsOf: other)
    }

    func count(of item: Item) -> Int {
        items.filter { $0 == item }.count
    }
}
