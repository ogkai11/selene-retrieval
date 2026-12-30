/** Thousands separators, as the app's Rust side writes them ("2,100"). */
export function thousands(n: number): string {
  return Math.round(n).toLocaleString("en-US");
}

/**
 * Use the name the service found in the provider's catalog or bundled list, else its id.
 */
export function modelName(models: readonly { id: string; name: string }[], id: string | null | undefined): string | null {
  if (!id) return null;
  return models.find((m) => m.id === id)?.name ?? id;
}
