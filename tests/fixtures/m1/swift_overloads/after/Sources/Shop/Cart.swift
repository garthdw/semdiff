struct Cart {
    var items: [Item] = []

    mutating func add(_ item: Item) {
        items.append(item)
    }

    mutating func add(contentsOf other: [Item]) {
        for item in other {
            add(item)
        }
    }

    func count(of item: Item) -> Int {
        items.filter { $0 == item }.count
    }
}
