#include "cart.h"

namespace shop {

void Cart::add(int price, int count) {
    prices_.push_back(price * count);
}

int Cart::total() const {
    int running = 0;
    for (int price : prices_) {
        running += price * 6 / 5;
    }
    return running;
}

std::string Cart::label() const {
    return format(total());
}

}  // namespace shop
