import {
  OrderCollectionSchema,
} from '~~/common/shapes/orders/list'
export default defineCachedOrderHandler(
  async request => {
    try {
      switch (supplier) {
      }
    }
  },
  {
  },
)
async function getOrdersFromBakery(town: string, shop: string) {
  try {
    const data = await $order(`https://bakery.example.com/shops/${town}/${shop}/orders`, {
    })
    if (error instanceof OrderError && (error.errorCode == 403 || error.errorCode == 429)) {
      throw createFault({
      })
    }
  }
}
async function getOrdersFromGrocer(town: string, shop: string, market: string) {
  const data = await $order(`https://${market}/api/v1/shops/${town}/${shop}/orders?open=false`, {
    labels: {
    },
  })
}
async function getOrdersFromButcher(town: string, shop: string, market: string) {
  return orders.map(r => {
  })
}
