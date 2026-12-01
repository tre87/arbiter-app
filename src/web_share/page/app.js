// The browser side of Arbiter's web access. One WebSocket carries everything; the
// server (src/web_share/server.rs) defines the frames. See docs/WEB-SHARE.md.
;(() => {
  'use strict'

  // First byte of every binary frame.
  const OUT_OUTPUT = 0,
    OUT_SNAPSHOT = 1
  const IN_KEYS = 0,
    IN_PASTE = 1

  const FONT = 'Menlo, "Cascadia Mono", Consolas, "DejaVu Sans Mono", ui-monospace, monospace, "Arbiter Symbols"'
  const MIN_FONT = 5,
    MAX_FONT = 28
  const RETRY_MS = [1000, 2000, 5000, 10000]

  const token = location.pathname.split('/')[2]
  const stage = document.getElementById('stage')
  const status = document.getElementById('status')
  const encoder = new TextEncoder()

  let term = null
  let ws = null
  let readonly = true
  let attempts = 0
  // Writes and snapshots are applied strictly in arrival order: a snapshot resets the
  // terminal, which must not happen while earlier output is still being parsed.
  let queue = Promise.resolve()

  function say(text) {
    status.textContent = text || ''
    status.hidden = !text
  }

  function send(tag, bytes) {
    if (readonly || !ws || ws.readyState !== WebSocket.OPEN) return
    const frame = new Uint8Array(bytes.length + 1)
    frame[0] = tag
    frame.set(bytes, 1)
    ws.send(frame)
  }

  // The terminal in Arbiter has already answered every query the program sent. An
  // answer from this one as well would arrive in the program as typed text, so the
  // queries are swallowed before xterm.js sees them, and anything shaped like an answer
  // is dropped on the way out too. Focus reports go the same way: the pane in Arbiter
  // has a focus of its own.
  function swallowQueries(t) {
    const yes = () => true
    const p = t.parser
    p.registerCsiHandler({ final: 'c' }, yes)
    p.registerCsiHandler({ prefix: '>', final: 'c' }, yes)
    p.registerCsiHandler({ prefix: '=', final: 'c' }, yes)
    p.registerCsiHandler({ final: 'n' }, yes)
    p.registerCsiHandler({ prefix: '?', final: 'n' }, yes)
    p.registerCsiHandler({ intermediates: '$', final: 'p' }, yes)
    p.registerCsiHandler({ prefix: '?', intermediates: '$', final: 'p' }, yes)
    p.registerCsiHandler({ prefix: '>', final: 'q' }, yes)
    p.registerCsiHandler({ prefix: '?', final: 'u' }, yes)
    p.registerCsiHandler({ final: 't' }, yes)
    p.registerDcsHandler({ intermediates: '$', final: 'q' }, yes)
    p.registerDcsHandler({ intermediates: '+', final: 'q' }, yes)
    for (const osc of [4, 10, 11, 12]) {
      p.registerOscHandler(osc, (data) => data.includes('?'))
    }
  }

  const REPLY = /^\x1b(\[[IO]$|\[[?>=].*[cynuSt]$|[\]P].*(\x1b\\|\x07)$)/s

  function build(hello) {
    readonly = hello.readonly
    document.getElementById('badge').hidden = !readonly
    const a = hello.ansi
    term = new Terminal({
      fontFamily: FONT,
      fontSize: 14,
      scrollback: 1000,
      cursorBlink: false,
      disableStdin: readonly,
      drawBoldTextInBrightColors: hello.intense === 2 || hello.intense === 3,
      fontWeightBold: hello.intense === 1 || hello.intense === 3 ? 'bold' : 'normal',
      theme: {
        foreground: hello.fg,
        background: hello.bg,
        cursor: hello.fg,
        black: a[0],
        red: a[1],
        green: a[2],
        yellow: a[3],
        blue: a[4],
        magenta: a[5],
        cyan: a[6],
        white: a[7],
        brightBlack: a[8],
        brightRed: a[9],
        brightGreen: a[10],
        brightYellow: a[11],
        brightBlue: a[12],
        brightMagenta: a[13],
        brightCyan: a[14],
        brightWhite: a[15],
      },
    })
    document.body.style.background = hello.bg
    swallowQueries(term)
    const el = document.getElementById('term')
    term.open(el)
    if (!readonly) {
      term.onData((data) => {
        if (!REPLY.test(data)) send(IN_KEYS, encoder.encode(data))
      })
      // Legacy mouse reports are raw bytes above 0x7f, handed over one byte per char.
      term.onBinary((data) =>
        send(
          IN_KEYS,
          Uint8Array.from(data, (c) => c.charCodeAt(0)),
        ),
      )
      // A paste goes to Arbiter as text: Arbiter brackets it by the mode of its own
      // terminal, the way it does for a paste made there.
      el.addEventListener(
        'paste',
        (e) => {
          e.preventDefault()
          e.stopPropagation()
          const text = e.clipboardData ? e.clipboardData.getData('text/plain') : ''
          if (text) send(IN_PASTE, encoder.encode(text))
        },
        true,
      )
      term.focus()
    }
    window.addEventListener('resize', fit)
  }

  // The grid's size is the pane's in Arbiter and is never changed from here. What is
  // fitted to the window is the font size.
  function fit() {
    if (!term) return
    const room = stage.getBoundingClientRect()
    const size = () => {
      const screen = term.element.querySelector('.xterm-screen')
      return screen ? screen.getBoundingClientRect() : { width: 0, height: 0 }
    }
    let s = size()
    if (!s.width || !s.height) return
    const scale = Math.min(room.width / s.width, room.height / s.height)
    let px = Math.max(MIN_FONT, Math.min(MAX_FONT, Math.floor(term.options.fontSize * scale)))
    term.options.fontSize = px
    // Cell sizes are rounded per font size, so the estimate can come out a little large.
    for (s = size(); px > MIN_FONT && (s.width > room.width || s.height > room.height); s = size()) {
      term.options.fontSize = --px
    }
  }

  function apply(frame) {
    const tag = frame[0]
    if (tag === OUT_OUTPUT) {
      const data = frame.subarray(1)
      queue = queue.then(() => new Promise((done) => term.write(data, done)))
    } else if (tag === OUT_SNAPSHOT) {
      const view = new DataView(frame.buffer, frame.byteOffset)
      const cols = view.getUint16(1, true),
        rows = view.getUint16(3, true)
      const data = frame.subarray(5)
      queue = queue.then(
        () =>
          new Promise((done) => {
            term.reset()
            if (cols && rows) term.resize(cols, rows)
            fit()
            term.write(data, done)
          }),
      )
    }
  }

  function connect() {
    ws = new WebSocket(`wss://${location.host}/ws/${token}`)
    ws.binaryType = 'arraybuffer'
    ws.onopen = () => {
      attempts = 0
      say('')
    }
    ws.onmessage = (e) => {
      if (typeof e.data === 'string') {
        if (!term) build(JSON.parse(e.data))
      } else if (term) {
        apply(new Uint8Array(e.data))
      }
    }
    ws.onclose = retry
  }

  // The socket's close says nothing about why. The page's own address does: gone when
  // the share was stopped, a login when Arbiter was restarted.
  async function retry() {
    say('Disconnected. Reconnecting…')
    const wait = RETRY_MS[Math.min(attempts++, RETRY_MS.length - 1)]
    await new Promise((r) => setTimeout(r, wait))
    let code = 0
    try {
      code = (await fetch(location.pathname, { cache: 'no-store', credentials: 'same-origin' })).status
    } catch (_) {
      /* Arbiter is not reachable: keep trying. */
    }
    if (code === 404) {
      say('This terminal is no longer shared.')
    } else if (code === 401) {
      location.reload()
    } else {
      connect()
    }
  }

  connect()
})()
