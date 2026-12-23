namespace Shop;

public class Stock
{
    public int Count(string name)
    {
        return counts[name] - reserved[name];
    }

    public bool Has(string name)
    {
        return Count(name > 0;
    }
}
