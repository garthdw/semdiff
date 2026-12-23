public class Cart
{
    /// <summary>The item limit.</summary>
    public int ItemLimit { get; } =
        Limits.Read("ItemLimit");
}
