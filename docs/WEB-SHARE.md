# Web access: a terminal shared to a browser

A pane's terminal can be opened in a browser on the same network: the same output, and
(unless the share is read-only) typing that lands in the same terminal. Off by default.
Everything is behind the cargo feature `web-share` and can be taken out; see "Removing
it" at the end.

## What the user sees

- **Settings, Web access.** A password (required before the feature can be switched
  on), the toggle, the port (7443), the certificate's SHA-256 fingerprint and expiry with
  "Generate new certificate", and two fields for an own certificate and key.
- **A share button in each terminal's header** while the toggle is on. Its menu starts a
  share ("Share", "Share read-only") or, for a shared pane, copies the link, opens it,
  says how many browsers are connected and stops the share.
- **Two colours, used for nothing else:** violet `#a78bfa` for shared, magenta `#f062c0`
  for a browser connected. The header button is an outline icon in violet, a filled one
  in magenta; a globe for a typing share, an eye for a read-only one. A workspace's tab
  gets a dot of its own left of its icon (magenta if any of its panes is connected, else
  violet), and the overview a small icon per shared pane. None of it pulses: a share can
  stand all day, and waiting is not moving.
- **In the browser:** the certificate warning once (unless an own certificate is used),
  then the password, then the terminal. The session lasts until Arbiter quits or the
  password changes.

## How it works

```
PTY reader -> VtTerm::feed --tap--> broadcast queue --> one task per browser --> wss
browser key -> wss -> event sink -> Message::Web(Input) -> type_into -> PTY
```

- **The tap (`term::TermTap`).** `VtTerm` holds an optional tap. `feed` hands it the
  bytes the grid was fed; `resize`, and `feed` when the program leaves the alternate
  screen, tell it to resync. Both run under the terminal's lock, which is the whole
  design: the reader loop and the renderer are untouched, and the frame counter
  (`web_share::Tap::seq`) only moves under that lock.
- **A snapshot starts every browser (`VtTerm::snapshot_ansi`).** The live grid as escape
  sequences: up to `SNAPSHOT_HISTORY` lines of scrollback, the screen, the cursor and
  the input modes. A browser's task subscribes to the queue, then takes a snapshot under
  the terminal's lock together with the frame number it covers, and skips queued frames
  up to that number. So nothing is lost and nothing doubled, without the server ever
  holding the terminal's lock for longer than one snapshot.
- **Falling behind.** The queue is a `tokio::sync::broadcast` of `BACKLOG_FRAMES`. The
  PTY reader's send never blocks. A browser that lags is given a new snapshot, not the
  backlog; one that takes no bytes for `SEND_TIMEOUT` is dropped.
- **Size.** The browser never resizes the PTY. The snapshot carries the pane's columns
  and rows; the page sets xterm.js to that and fits the font size to the window.
- **Input goes through the UI thread.** `Message::Input`'s body is `type_into`, which
  the keyboard and the browser both use, so a browser's Enter does everything a typed
  one does (`note_typed`, `on_remote_enter`, `note_interrupt`, scroll to bottom). It
  matches whole chunks, so the page sends one key event per frame. A paste is a frame
  type of its own and goes through `paste_into`, bracketed by the mode of Arbiter's
  terminal. Mouse reports are written straight to the PTY, as local ones are.
- **xterm.js must not answer the program's queries.** Arbiter's terminal already has; a
  second answer would be typed into the program. The page swallows the queries with
  parser hooks (`swallowQueries` in `page/app.js`) and drops anything shaped like an
  answer, and the server drops them again (`auth::is_terminal_reply`). Focus reports go
  the same way. Checked with headless Chrome: `printf '\033[c\033[6n'` gets one answer.
- **No clock, no polling.** The server is one thread with a current-thread tokio
  runtime, started with the first share and parked in the OS while nothing happens.
  Output to a browser never wakes the UI. A browser coming or going is one event through
  `Hub::set_event_sink` (the `explorer::set_change_sink` shape) and one redraw. The only
  timer is a 30 s WebSocket ping per connected browser, on the server's thread.

### The wire

One WebSocket, `wss://<host>/ws/<token>`. The first message is JSON text: `readonly`,
`fg`, `bg`, `ansi` (16 colours) and `intense` (how SGR 1 is drawn). Everything after is
binary, first byte the tag:

| Direction | Tag | Rest |
|---|---|---|
| to browser | 0 | output bytes |
| to browser | 1 | columns `u16` LE, rows `u16` LE, snapshot bytes: reset, resize, write |
| to Arbiter | 0 | one key event's bytes |
| to Arbiter | 1 | pasted text, UTF-8 |

## Security

A shared terminal is a shell as the user. The rules, and where each lives:

- **No socket unless something is shared.** The first share binds `0.0.0.0:<port>`, the
  last one stopping closes it and every connection (`serve` owns them in a `JoinSet`).
- **TLS only** (rustls with ring). The self-signed certificate (`cert::generate`, ECDSA
  P-256, one year, in `<data>/web-share/`, key `0600` on unix) names the host name,
  `<host>.local`, `localhost` and the LAN address at the time. An own certificate that
  does not load is an error in Settings, never a silent return to the self-signed one.
- **The password** is kept as an Argon2id PHC string in the settings (`session.json`),
  at least 8 characters. Changing it ends every browser session.
- **The link** carries a 256-bit random token per share. An unknown token is a 404
  before any password is looked at. Typing and read-only are different shares: a
  read-only link cannot be turned into a typing one.
- **Logins** are checked one at a time, and failures lock an address out with a doubling
  wait (`auth::Lockout`), with a cap across all addresses.
- **The session cookie** is `__Host-arbiter-web`, `Secure; HttpOnly; SameSite=Strict`,
  256 bits, in memory only.
- **The WebSocket and the login form require `Origin` to be this host** (`same_origin`),
  so another site open in the same browser cannot use the session. `Referrer-Policy` is
  `same-origin`, not `no-referrer`: under the latter Chrome posts the form with
  `Origin: null`.
- **Read-only is enforced in `server::typed`**, whatever page the browser runs.
- **The page loads nothing from elsewhere.** xterm.js is vendored in `assets/web/`; the
  content security policy allows this server alone.
- **Nothing is logged**: not the password, tokens, cookies or typed bytes. What rides
  through `Message` is wrapped so `Debug` prints nothing (`Typed`, `SecretText`).
- **Shares are never saved.** A restart shares nothing.

Not defended: a machine on the network holding all 64 connection slots open (web access
stops answering; Arbiter itself is unaffected), and another account on this computer
reading the password hash from `session.json`.

## Limits

- The browser draws with its own fonts and glyph fallback; icons come from the bundled
  symbols font. Content matches, pixels do not.
- A snapshot does not carry scroll margins, a saved cursor, character sets, hyperlinks
  or the kitty keyboard modes; xterm.js has no kitty keyboard protocol at all.
- While the alternate screen is up a snapshot cannot carry the primary one, so every
  browser is resynced when the program leaves it.
- The wheel-freeze nudge for Claude is not run for scrolling done in the browser.
- The link names the default route's address at the time. On another network make a
  new link; the certificate's names are as old as the certificate.

## Testing

- `cargo test --lib web_share` and `cargo test --lib term::tests::a_snapshot`: the
  snapshot round trip, and a real TLS and WebSocket client against the server on
  127.0.0.1 (login, lockout, origin, read-only, resync, lag, stop).
- `cargo test --lib web_share::tests::live -- --ignored --nocapture` shares a real shell
  on this machine alone and prints two links and the password, for a browser by hand.
- The app's own button, menu and Settings section were confirmed working by the user on
  macOS (2026-12-01). Not yet run: anything on Windows, and idle CPU with a share open.
- The Windows compile check from macOS needs a C compiler for the target because of
  ring (`brew install mingw-w64`); without one, check with
  `--no-default-features --features usage-helper`, which leaves web access out.

## Where the rest of the app touches it

- `src/term.rs`: `TermTap`, `VtTerm::set_tap`, the calls in `feed` and `resize`,
  `snapshot_ansi`, `theme`. Not behind the feature: plain terminal code.
- `src/persist.rs`: `Settings::web_share`. Not behind the feature, so the file reads the
  same in either build.
- `src/lib.rs`: `pub mod web_share`.
- `src/bin/iced_shell.rs`, every call into `web_share_ui`: the module declaration,
  `State::web`, `Message::Web` and its arm, `sync` in the `update` wrapper,
  `subscription`, `header_button` (and `pane_header`'s `web_share` parameter),
  `tab_dot` in `tab_pill` and `overflow_row`, `overview_chip`, `SettingsTab::WebAccess`
  and `settings_view`, `menu_view` / `menu_open` / `dismiss`, `shutdown` on quit. Also
  `type_into`, which stays either way.
- `Cargo.toml`: the `web-share` feature and its optional dependencies.

## Removing it

For one build: `--no-default-features --features usage-helper`. `web_share_off.rs`
stands in for the UI module and nothing of the server is compiled.

For good: delete `src/web_share/`, `src/bin/web_share_ui.rs`, `src/bin/web_share_off.rs`,
`assets/web/` and this file; remove the feature and its dependencies from `Cargo.toml`
and the module line from `src/lib.rs`; then remove each `web_share_ui::` call in
`iced_shell.rs` (the compiler lists them). The tap in `term.rs` and
`Settings::web_share` can stay or go.
