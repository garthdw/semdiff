namespace Shop;

public class Cart
{
    private readonly List<Item> items = [];

    public Task Save(string owner, bool async)
    {
        return Store(owner, items, async);
    }

    public decimal Total() => items.Sum(item => item.Price);
}
