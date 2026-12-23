## Configuration
- `RATE_SOURCE`: where the shop reads its rates, which may be older than the cart. For a rate the shop uses it only as a last resort, after an explicit value, a `[eu]` marker, and a guess from the items in the cart.

> The order is: `RATE_SOURCE`, then the `[eu]` marker, a known large shop, the items in the cart, and the default. Set `RATE_SOURCE` when you know the rate and the shop has no marker.

The summary mail lists each rate the shop used. It uses the earlier of the cart and the marker.
