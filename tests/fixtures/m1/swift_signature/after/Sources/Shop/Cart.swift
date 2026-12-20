struct Cart {
    var items: [Item]
    let owner: String

    init(items: [Item], owner: String) {
        precondition(!owner.isEmpty, "a cart needs an owner")
        self.owner = owner
        self.items = items.filter { $0.price > 0 }
    }

    mutating func add(item: Item, quantity: Int) {
        for _ in 0..<quantity {
            items.append(item)
        }
    }

    mutating func add(contentsOf other: [Item], quantity: Int) {
        for item in other {
            add(item: item, quantity: quantity)
        }
    }
}
