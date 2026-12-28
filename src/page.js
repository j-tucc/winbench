// What a script can ask for from inside the page. The agent does it, so keys and clicks are real ones.
;(() => {
  if (window !== top || window.winbench) return
  const agent = window.__winbench
  delete window.__winbench
  const waiting = new Map()
  let last = 0
  const ask = (verb) =>
    new Promise((done, failed) => {
      waiting.set(++last, { done, failed })
      agent(JSON.stringify({ id: last, verb }))
    })
  Object.defineProperty(window, 'winbench', {
    value: Object.freeze({
      key: Object.freeze({
        down: (key) => ask({ key_down: key }),
        up: (key) => ask({ key_up: key }),
        press: async (key) => {
          await ask({ key_down: key })
          await ask({ key_up: key })
        },
      }),
      mouse: Object.freeze({
        move: (x, y) => ask({ mouse_move: { x, y } }),
        down: (x, y, button = 'left') => ask({ mouse_down: { x, y, button } }),
        up: (x, y, button = 'left') => ask({ mouse_up: { x, y, button } }),
        wheel: (x, y, dx, dy) => ask({ wheel: { x, y, dx, dy } }),
      }),
      /** Send a picture of the page. */
      picture: (name) => ask({ picture: String(name) }),
      /** Say something while the benchmark runs. */
      log: (...what) => ask({ log: what.map((one) => (typeof one === 'string' ? one : JSON.stringify(one))).join(' ') }),
      /** The time between frames, for this many of them, in milliseconds. */
      frames: (count) =>
        new Promise((done) => {
          const times = []
          let before
          const frame = (now) => {
            if (before !== undefined) times.push(now - before)
            before = now
            if (times.length < count) requestAnimationFrame(frame)
            else done(times)
          }
          requestAnimationFrame(frame)
        }),
      settle(id, error) {
        const one = waiting.get(id)
        waiting.delete(id)
        if (error) one?.failed(Error(error))
        else one?.done()
      },
    }),
  })
})()
