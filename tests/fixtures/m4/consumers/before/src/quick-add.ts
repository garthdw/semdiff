import { formatPrice } from "./cart";

export function submit(price: number): string {
  return formatPrice(price);
}
