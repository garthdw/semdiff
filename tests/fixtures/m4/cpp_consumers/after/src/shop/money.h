#pragma once

#include <string>

namespace shop {

class Priced {
public:
    virtual ~Priced() = default;
    virtual int total() const = 0;
};

std::string format(int amount);
std::string format(int amount, const std::string& currency);

}  // namespace shop
