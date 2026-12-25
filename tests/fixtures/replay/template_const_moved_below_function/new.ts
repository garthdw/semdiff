export function greeting(name: string): string {
  return `Hello ${name},
  thanks for your order.
  It ships today.`;
}

export const ordersQuery = `
  SELECT id, total
  FROM orders
  WHERE customer_id = $1
`;

