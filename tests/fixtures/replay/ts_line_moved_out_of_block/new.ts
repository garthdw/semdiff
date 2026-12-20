export function register(on: On) {
  let known = new Map<string, string>()

  on('session.start', async (cart, event, next) => {
    known = await start(cart)
    return next(event)
  }).catch((cart, event, next) => next(event))

  // A command can move the cart to another session.
  on('command.run', async (cart, event, next) => {
    const session = await cart.session()
    const result = await next(event)
    if ((await cart.session()) !== session) known = await start(cart).catch(() => known)
    return result
  }).catch((cart, event, next) => next(event))

  on('session.end', async (cart, event, next) => next(event))
}
