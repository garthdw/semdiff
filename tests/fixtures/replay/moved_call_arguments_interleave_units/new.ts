function summariseOpenOrders(orders: readonly OpenOrder[]): string[] {
  return orders.map((dish) => {
  })
}
function getTableBell(tableOrder: number, now: number): number {
  for (const bell of tableBells) {
  }
  for (const bell of tableBells) {
  }
  for (const bell of tableBells) {
    if (bell.waiter !== waiter.name) {
    }
  }
}
function scheduleTableBellRound(): void {
  if (tableBellRound !== 0) {
  }
  tableBellRound = window.requestAnimationFrame(() => {
    })
  kitchen.registerSoupDishes(menu)
  kitchen.registerBakerySubstitution(menu)
  menu.registerCourse({
    name: "Courses",
    courses: [
      {
        run({ ticket }) {
          const seatName = ticket.notes[0]?.toLowerCase()
          const seats = new Map<string, HTMLElement>([
            ["alpha", alphaChair],
            ["stool", stoolCard],
          ])
          const seat = seatName ? seats.get(seatName) : undefined
        },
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
