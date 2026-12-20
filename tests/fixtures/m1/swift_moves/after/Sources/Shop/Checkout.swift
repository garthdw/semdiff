enum CheckoutError: Error {
    case emptyCart
}

enum PaymentMethod {
    case card(number: String)
    case cash
}

actor Checkout {
    private let cart: Cart

    init(cart: Cart) {
        self.cart = cart
    }

    func pay(with method: PaymentMethod) async throws {
        guard !cart.isEmpty else { throw CheckoutError.emptyCart }
        try await submit(method)
    }

    private func submit(_ method: PaymentMethod) async throws {}

    func receipt() -> String {
        "Total: \(cart.total)"
    }
}
