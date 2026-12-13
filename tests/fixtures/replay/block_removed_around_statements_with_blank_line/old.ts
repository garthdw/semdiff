export function setup(garden: Garden) {
  garden.addBeds({
    raised: true,
  });

  if (!garden.tenant) {
    garden.addPlants(...springVegetablePlants);

    waterSeedlings(garden);
  }
}
