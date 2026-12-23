namespace Shop;

public partial class Cart : IPriced
{
    private readonly List<decimal> prices = new();

    public void Add(decimal price, int count = 1)
    {
        prices.Add(price * count);
    }

    public string Label() => Money.Format(Total());
}
