
interface WoodKitchen {
  cook(dish: string | null, spices: Record<string, WoodSpice>): WoodMeal
}
export function createGasKitchen(gas: GasKitchen): Kitchen {
  return {
    cook(dish, spices) {
      return {
        createTimer(ring, length) {
          try {
          }
        },
      }
    },
  }
}
export function createWoodKitchen(wood: WoodKitchen): Kitchen {
  return {
    cook(dish, spices) {
      return {
        createTimer(ring, length) {
        },
      }
      if (SpiceRack.isOpen(value)) {
      }
    },
  }
}
