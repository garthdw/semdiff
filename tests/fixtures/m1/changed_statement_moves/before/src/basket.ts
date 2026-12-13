import { RegularShopBasketSchema } from '#common/schemas/regularShopBasket'
import { checkItem } from 'checker'

export default requestHandlerWithUserBasket(async (order, _, currentBasket) => {
  const result = checkItem(RegularShopBasketSchema, currentBasket.data.retail)
  if (!result.success) {
    return null
  }

  // A one time discount to replace the previous vouchers.
  // Can delete in 2 weeks from today if they like
  if (currentBasket.data.legacyBasket && currentBasket.data?.retail?.sku) {
    await currentBasket.update({
      legacyBasket: undefined,
    })
    return {
      ...result.output,
      reprice: true,
    }
  }

  return result.output
})
