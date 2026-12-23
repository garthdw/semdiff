using System;

namespace Shop
{
    /// <summary>A price in one currency.</summary>
    public readonly struct Money
    {
        public Money(decimal amount, string currency)
        {
            Amount = amount;
            Currency = currency;
        }

        public decimal Amount { get; }

        public string Currency { get; }
    }

    public enum Size
    {
        Small,
        Large,
    }

    public static class Discounts
    {
        public static decimal Apply(decimal price, int percent)
        {
            return price - price * percent / 100;
        }
    }
}
