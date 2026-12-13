import type { RecipeSubstitute } from 'recipe-substitutes'

export function useRecipeSubstitute(recipeName: ValueOrGetter<string>) {
  return useSlowFetch<RecipeSubstitute | null>(() => `/api/substitutes/${readValue(recipeName)}`)
}
