export default requestHandlerWithUserBasket(async (order, _, currentBasket) => {
  if (!result.success) {
    return null
  }
  const result = checkItem(RegularShopBasketSchema, currentBasket.data.retail)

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
import { checkItem } from 'checker'

import { RegularShopBasketSchema } from '#common/schemas/regularShopBasket'
