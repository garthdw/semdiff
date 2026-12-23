namespace Shop;

public class Stock
{
    #region Queries

    public int Count(string name)
    {
#if DEBUG
        log.Write(name, counts[name]);
#else
        metrics.Increment("lookup");
#endif
        return counts[name];
    }

    #endregion

#if NET9_0_OR_GREATER
    public void Reset() => counts.Clear();
#endif

    public bool Has(string name)
    {
        return Count(name) > 0;
    }
}
