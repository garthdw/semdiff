#include "money.h"

namespace shop {

std::string format(int amount) {
    return "EUR " + std::to_string(amount);
}

std::string format(int amount, const std::string& currency) {
    return currency + " " + std::to_string(amount);
}

}  // namespace shop
