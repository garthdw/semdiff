#!/usr/bin/env bash
set -eu

SHOP_DIR=${SHOP_DIR:-/srv/shop}
CART_PORT=8080

# Build the cart service.
build() {
  local target=$1
  cargo build --release --bin "$target"
}

check() {
  curl -fsS "http://localhost:$CART_PORT/health"
}

legacy_restart() {
  systemctl restart cart
}

function install {
  mkdir -p "$SHOP_DIR"
  cp target/release/cart "$SHOP_DIR/"
}

build cart
install
check
