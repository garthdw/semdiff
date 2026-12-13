const taste = async (
): Promise<RecipeResult> => {
  const [flavour, sweetTaste, sourTaste] = await measureList(
    config
  )
  return !!flavour ? sweetTaste : sourTaste
}
