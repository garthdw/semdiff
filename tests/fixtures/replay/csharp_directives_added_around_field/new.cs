public class Cart
{
#if NET9_0_OR_GREATER
    private readonly Lock gate = new();
#else
    private readonly object gate = new();
#endif

    public void Clear()
    {
    }
}
