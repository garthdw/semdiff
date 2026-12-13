import type { RecipeSubstitute, RecipeSubstituteTable } from 'recipe-substitutes'

export function useRecipeSubstitute(recipeName: ValueOrGetter<string>) {
  return useSlowFetch<{ table: RecipeSubstituteTable; substitute: RecipeSubstitute } | null>(
    () => `/api/substitutes/${readValue(recipeName)}`,
  )
}
