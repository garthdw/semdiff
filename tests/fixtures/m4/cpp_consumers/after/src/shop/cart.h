#pragma once

#include <string>
#include <vector>

#include "money.h"

namespace shop {

class Cart : public Priced {
public:
    void add(int price, int count = 1);
    int total() const override;
    std::string label() const;

private:
    std::vector<int> prices_;
};

}  // namespace shop
