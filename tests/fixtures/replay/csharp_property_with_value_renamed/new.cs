public class Cart
{
    /// <summary>The line limit.</summary>
    public int LineLimit { get; } =
        Limits.Read("LineLimit");
}
