namespace Shop;

public class Discount {
    public int Percent
    {
        get;
        set;
    }

    public decimal Apply(
        decimal price,
        decimal minimum) {
        if (price < minimum)
        {
            return price;
        }
        return price
            - price * Percent / 100;
    }
}
