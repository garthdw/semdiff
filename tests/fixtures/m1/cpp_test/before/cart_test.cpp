#include <gtest/gtest.h>

TEST(CartTest, StartsEmpty) {
    Cart cart("Ada");
    EXPECT_EQ(cart.total(), 0);
}

TEST_CASE("adds items", "[cart]") {
    Cart cart("Ada");
    SECTION("once") {
        cart.add(tea);
        REQUIRE(cart.total() == 3);
    }
}
