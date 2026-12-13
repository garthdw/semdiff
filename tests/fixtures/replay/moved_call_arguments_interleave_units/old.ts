function summariseOpenOrders(orders: readonly OpenOrder[]): string[] {
  return orders.map((dish) => {
  })
  if (fromMenuText) {
  }
  if (fromMenuTitle) {
  }
  if (openOrder.repeats) {
    if (group) {
    }
  }
}
function renderOpenOrders(): void {
  if (dishes.length === 0) {
  }
  openOrders.innerHTML = dishes
    .map((dish) => {
    })
  kitchen.registerSoupDishes(menu, [
    {
      run({ notes }) {
        debug("waiter :focus", {
        })
        const seatName = notes[0]?.toLowerCase()
        const seats = new Map<string, HTMLElement>([
          ["alpha", alphaChair],
          ["beta", betaChair],
          ["stool", stoolCard],
        ])
        const seat = seatName ? seats.get(seatName) : undefined
      },
    },
  ])
  kitchen.registerBakerySubstitution(menu)
  menu.registerCourse({
    courses: [
      {
      },
      { key: ":", cmd: "menu-open", desc: "Open the menu" },
      { key: "<enter>s", cmd: "save-order", desc: "Keep a copy today" },
    ],
  })
}
orderInput.addEventListener("input", () => {
  debug("order input", {
    suggestions:
      getDishSuggestions()
  })
})
