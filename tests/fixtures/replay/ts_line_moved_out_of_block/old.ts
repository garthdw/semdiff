export function register(on: On) {
  let known = new Map<string, string>()

  on('session.start', async (cart, event, next) => {
    const prices = await cart.prices().catch(() => undefined)
    known = prices ? parsePrices(prices) : new Map()
    const level = await readLevel(cart)
    const session = await cart.session()
    const total = await cart.total().catch(() => undefined)
    await update(cart, { level, session, total })

    return next(event)
  }).catch((cart, event, next) => next(event))

  on('session.end', async (cart, event, next) => next(event))
}
