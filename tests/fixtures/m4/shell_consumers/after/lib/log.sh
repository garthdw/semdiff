log() {
  echo "[shop $(date +%T)] $*"
}

warn() {
  log "warning: $*" >&2
}
