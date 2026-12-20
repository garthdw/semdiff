#!/usr/bin/env bash
source "$(dirname "$0")/lib/log.sh"

release() {
  log "releasing cart"
  ./build.sh cart
}

release
