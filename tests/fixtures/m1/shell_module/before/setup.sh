#!/bin/sh
set -e

# Tools the shop needs.
apt-get update
apt-get install -y curl jq

if [ ! -d /srv/shop ]; then
  mkdir -p /srv/shop
fi

for service in cart orders; do
  systemctl enable "$service"
done

echo "setup done"
