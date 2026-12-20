#!/usr/bin/env bash
set -euo pipefail

SHOP_DIR=${SHOP_DIR:-/srv/shop}
CART_PORT=8081

# Build the cart service.
build() {
  local target=$1
  local profile=${2:-release}
  cargo build --profile "$profile" --bin "$target"
}

check() {
  curl -fsS --retry 3 "http://localhost:$CART_PORT/health"
}

function install {
  mkdir -p "$SHOP_DIR"
  cp target/release/cart "$SHOP_DIR/"
}

# Point the shop at the new build.
switch() {
  ln -sfn "$SHOP_DIR/cart" "$SHOP_DIR/current"
}

build cart
install
switch
check
