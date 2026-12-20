list_orders() {
  ls orders/
}

show_order() {
  if [ -f "orders/$1" ]; then
    cat "orders/$1"
}
