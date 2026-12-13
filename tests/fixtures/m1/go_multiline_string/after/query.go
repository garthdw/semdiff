package store

const ordersQuery = `
SELECT id, total
FROM orders
WHERE customer_id = ?
  AND status = 'open'
ORDER BY created_at
`
