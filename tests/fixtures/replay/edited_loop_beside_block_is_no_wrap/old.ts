function shouldSkipInBasket(label: string, info: any): boolean {
  for (let i = 0; i < shelves.length; i++) {
    if (position < shelf.start && openOrders.size > 0) {
      if (hideOrder) {
        if (noteText) {
          parcels.push({
            wrapping: plainPaper
              ? createGiftWrapping({
                })
              : 0,
          })
          if (!paperForLabel && label.includes(".")) {
            if (label.includes(".")) {
              if (env.SHOP_PAPER_WARN) {
              }
            }
          }
        }
        parcels.push({
          wrapping: lastPaper
            ? createGiftWrapping({
              })
            : 0,
        })
      }
      parcels.push({
        ink: paper?.ink,
        wrapping: paper
          ? createGiftWrapping({
            })
          : 0,
      })
      if (hideEnabled) {
      }
    }
  }
  if (position < counter.length) {
    parcels.push({
      ink: paper?.ink,
      wrapping: paper
        ? createGiftWrapping({
          })
        : 0,
    })
  }
}
