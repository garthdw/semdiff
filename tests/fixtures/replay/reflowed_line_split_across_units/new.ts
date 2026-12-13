const taste = async (
): Promise<RecipeResult> => {
  const flavour = await measureSpoon(recipe.flavour, config)
  return !!flavour
    ? await measureSpoon(recipe.sweetTaste, config)
    : await measureSpoon(recipe.sourTaste, config)
}
