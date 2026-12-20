#!/bin/sh
set -e

# Tools the shop needs.
apt-get update
apt-get install -y curl jq sqlite3

if [ ! -d /srv/shop ]; then
  mkdir -p /srv/shop
  chown shop:shop /srv/shop
fi

for service in cart orders payments; do
  systemctl enable "$service"
  systemctl start "$service"
done

echo "setup done"
