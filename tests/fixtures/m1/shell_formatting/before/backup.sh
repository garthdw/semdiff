backup() {
    local stamp=$(date +%F)
    tar -czf "orders-$stamp.tgz"   orders/
    echo "saved orders-$stamp.tgz"
}

prune() { find . -name 'orders-*.tgz' -mtime +30 -delete; }
