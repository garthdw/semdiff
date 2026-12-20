import SwiftUI

struct CartView: View {
    @State var cart: Cart

    var body: some View {
        VStack(alignment: .leading) {
            Text("Cart")
                .font(.title)
                .padding(.bottom)
            List(cart.items, id: \.name) { item in
                HStack {
                    Text(item.name)
                    Spacer()
                    Text("$\(item.price)")
                }
            }
            Text("Total: $\(cart.total)")
            Button("Clear", role: .destructive) {
                cart.removeAll()
            }
        }
    }
}
