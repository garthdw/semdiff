const handlers: Handlers = {
  name: "jobs",
  run: () => {
    go()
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
  return 1
}
