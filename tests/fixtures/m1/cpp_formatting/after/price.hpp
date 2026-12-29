#pragma once

struct Price
{
    int amount;
    const char* currency;
};

inline bool same(const Price& left, const Price& right)
{
    return left.amount == right.amount
        && left.currency == right.currency;
}

inline int rounded(const Price& price)
{
    return price.amount / 100 * 100;
}
