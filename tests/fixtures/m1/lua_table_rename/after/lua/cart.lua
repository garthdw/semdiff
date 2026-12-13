local Cart = {}

function Cart.total(items)
  return #items
end

function Cart:name()
  return "cart"
end

return Cart
