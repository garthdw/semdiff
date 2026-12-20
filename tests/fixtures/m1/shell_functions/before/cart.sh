add_item() {
  echo "$1" >> "$CART_FILE"
}

clear_cart() {
  : > "$CART_FILE"
}

count_items() {
  wc -l < "$CART_FILE"
}

total() {
  awk '{ sum += $2 } END { print sum }' "$CART_FILE"
}
