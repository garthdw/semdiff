export const ordersQuery = `
  SELECT id, total
  FROM orders
  WHERE customer_id = $1 AND status = $2
  ORDER BY created_at DESC
`;

export function greeting(name: string): string {
  return `Hello ${name.trim()},
  thanks for your order.
  It ships tomorrow.`;
}

export const label = "Total amount due";
