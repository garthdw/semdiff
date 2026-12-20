extension Cart {
    var isEmpty: Bool {
        items.isEmpty
    }

    func formattedTotal() -> String {
        "$\(total)"
    }
}

extension Cart: CustomStringConvertible {
    var description: String {
        "Cart(\(items.count) items)"
    }
}

extension Cart {
    static let empty = Cart()
}
