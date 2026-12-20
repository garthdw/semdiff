receipt() {
  cat <<EOF
Order $1
    Items: $2
  Total: $3
Thanks for shopping with us.
EOF
}

usage() {
  cat <<'EOF'
  usage: receipt ORDER ITEMS TOTAL
EOF
  echo "Columns: order  items  total"
}

banner() {
		cat <<-EOF
		Cart shop
		EOF
}
