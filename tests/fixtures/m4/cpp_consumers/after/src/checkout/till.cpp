#include "../shop/cart.h"

namespace checkout {

std::string receipt(shop::Cart& cart) {
    cart.add(1);
    return shop::format(cart.total());
}

std::string export_as(const shop::Cart* cart) {
    return shop::format(cart->total(), "USD");
}

int sum(const shop::Priced& item) {
    return item.total();
}

}  // namespace checkout
