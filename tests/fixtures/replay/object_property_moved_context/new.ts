function collectGardenBeds(
): Array<{ planted: number; value: number; hasWeeds: boolean }> {
  if (
    (season === 'summer' && isSummerGarden(garden))
  ) {
  }
  return (options.garden ?? []).map(bed => {
    const flowers = applyWateringPlan(
      {
    })
  })
}
export function buildGardenPlanConfig(
  options: GardenPlanConfigOptions & {
  },
): GardenPlanConfig {
  return {
    watering: {
      litres: 5000,
      bedOptions: {
        borders: {
          plantLabels: {
            seasonFormatter: {
            },
            spacing: Math.max(1, Math.round(options.seeds.length / PLANT_LABELS_GAP_LIMIT)),
          },
        },
      },
    },
  }
}
