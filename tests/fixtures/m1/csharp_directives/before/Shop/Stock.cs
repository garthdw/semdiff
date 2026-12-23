namespace Shop;

public class Stock
{
    #region Counting

    public int Count(string name)
    {
#if DEBUG
        log.Write(name);
#else
        metrics.Increment("count");
#endif
        return counts[name];
    }

    #endregion

#if NET8_0_OR_GREATER
    public void Reset() => counts.Clear();
#endif

    public bool Has(string name)
    {
        return counts.ContainsKey(name);
    }
}
