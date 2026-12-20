import SwiftUI

struct CartView: View {
    @State var cart: Cart

    var body: some View {
        VStack(alignment: .leading) {
            Text("Cart")
                .font(.title)
            List(cart.items, id: \.name) { item in
                Text(item.name)
            }
            Button("Clear") {
                cart.removeAll()
            }
        }
    }
}
