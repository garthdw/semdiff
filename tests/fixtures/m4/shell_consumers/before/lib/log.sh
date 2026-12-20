log() {
  echo "[shop] $*"
}

warn() {
  log "warning: $*" >&2
}
