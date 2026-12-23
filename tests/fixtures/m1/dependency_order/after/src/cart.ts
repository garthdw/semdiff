import { formatPrice } from "./money";

export function totalLabel(prices: number[], currency: string): string {
  const total = prices.reduce((sum, price) => sum + price, 0);
  return formatPrice(total, currency);
}
