export function setup(garden: Garden) {
  garden.addBeds({
    raised: true,
  });

  garden.addPlants(...springVegetablePlants);

  waterSeedlings(garden);
}
