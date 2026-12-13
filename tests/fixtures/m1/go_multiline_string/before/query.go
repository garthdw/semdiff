package store

const ordersQuery = `
SELECT id, total
FROM orders
WHERE customer_id = ?
`
