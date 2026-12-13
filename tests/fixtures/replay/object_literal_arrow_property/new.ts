const handlers: Handlers = {
  name: "queue",
  run: () => {
    go()
    log()
  },
  stop: function () {
    halt()
  },
}

let fallback = {
  run() {
    go()
  },
}

export function check() {
  return 2
}
