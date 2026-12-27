# Redoing the README and its screenshots

How the README and the images in `.github/screenshots/` were made for 1.11.0 (2026-12-27),
written so that a later version can get a fresh set. The code at the end was used as is.

The order that worked: capture, write a draft, show it as a private preview page, and only
then change `README.md`.

## The images

Everything is captured at 2x and shown smaller. Corners are rounded with transparency, so
the images sit well on GitHub's light and dark pages.

| File | What it shows | Window (logical) | How |
| --- | --- | --- | --- |
| `live.webp` | The top picture: a recorded run, from the prompt being typed to the log's `done` line. No agent banner in it: that has its own section | 1600x1000 | `make_live.py`, 528 frames, 28 s, 1600 wide, 3.3 MB, radius 11 |
| `screenshot.png` | A still of the same run: Claude on Opus with three Fable sub-agents, activity log below; frontend, backend and the `arbiter` panel on the right; six workspaces. Shown instead of the recording to readers whose system asks for less motion | 1600x1000 | Whole window, radius 22 |
| `overview.png` | Overview window with one amber session waiting for an answer | 380x640 | Whole window, radius 22 |
| `notification.png` | "Claude needs your input", "Tests · api tests" | 320x60 | Whole card, radius 18 |
| `activity-log.png` | One whole turn, from its prompt line to the status line | 1200x3600 | Cropped from the left pane, radius 18 |
| `usage.png` | The three usage bars | 1600x1000 | Main shot cropped to x 1650 to 2560, y 12 to 68, radius 14 |
| `explorer.png` | Explorer with git colours, `OrderTable.vue` open in the editor | 1200x750 | Whole window, radius 22 |
| `panes.png` | Three panes: a git diff, passing tests, an API answer as a table | 1200x750 | Whole window, radius 22 |
| `banner.gif` | One sped-up day of the pixel art banner, helpers coming and going | 900x138 | `banner_frames.rs`, 140 frames at 10 fps |
| `social-preview.png` | Logo, name, one line and a crop of the main shot | 1280x640 | Composed; uploaded in GitHub's settings, not used by the README |

A tall window is the way to get a long activity log: the log keeps its share of the height.

## The demo material

Nothing of it is in this repository. Use dummy projects only, and look through every image
for names, e-mail addresses and paths before it is used. The computer's name and the home
folder show in the `arbiter` panel and in PowerShell prompts.

**The app, `dev-webapp`.** Vue 3 with Vite on port 5173, which proxies `/api` to a .NET
minimal API on port 5080 run with `dotnet watch`. An orders dashboard before it has search:

- `api/`: `Order.cs` (a record: id, customer, status, placed on, total), `OrderStore.cs`
  (48 generated orders for made-up customers such as Northwind and Contoso; status Pending,
  Paid, Shipped or Refunded), `Program.cs` (`/api/orders`, `/api/orders/{id}`, `/api/stats`, and a
  log line per request such as `GET /api/orders 200 in 0.1 ms`), `appsettings.json` with
  `Microsoft.AspNetCore` at Warning, or the backend pane fills with framework noise.
- `src/`: `types.ts`, `api.ts` (`fetchOrders`, `fetchStats`), `App.vue`,
  `components/StatCard.vue`, `components/OrderTable.vue`.
- Vite 8 needs `@vitejs/plugin-vue` 6 and `"type": "module"` in `package.json`.

It has to be in this state when the main shot is taken: the scene is Claude adding the search.

**Small git repositories** for the other workspaces, two commits each: `mobile-app` (with
`test/cache.test.mjs`, three small `node:test` cases), `infra` (a compose file and a backup
script) and `analytics` (two short Python files, one with an uncommitted change). Keep them
in one folder next to the data folder, so all of it can be deleted afterwards.

**Claude runs only in `dev-webapp`.** A folder Claude has not seen asks whether to trust it,
and the answer is saved in the user's Claude config. That is why the "api tests" and "docs"
workspaces point at `dev-webapp` too.

## Capturing

The capture build is a throwaway clone with a hook in it. The hook never goes into this
repository. With `ARBITER_SHOT` set it opens every window below all displays and without
focus, draws at 2x, reads commands from `<data dir>/shot.in` and saves windows as PNGs, so
the person at the computer can keep working.

1. Clone this repository to a temp folder, apply the diff below, add `src/bin/shot.rs` and
   `examples/banner_frames.rs`, and run `cargo build --release --bin arbiter`. The diff is
   against `1df944b`; on later code, place the same changes by hand.
2. Write the layout with `make-session.mjs` into an empty data folder.
3. Start the build with `start.sh`. It clears what the shell around it leaves in the
   environment, or the panel says `Shell bash` and Claude thinks it runs inside Claude.
4. Send `cls` to every pane, then the usage line, then start the programs:
   `dotnet watch`, `npm run dev`, `claude --model opus --effort medium` in Claude and
   `claude --model fable` in Tests and Writer. The effort holds for that session only, and
   medium keeps the run short: under two minutes, against eight at xhigh.
5. Send the prompt for Tests below, as text first and Enter (`\r`) about 0.7 s later, and
   wait for its question, so that its tab is amber.
6. Record the main window (see "The recording") and take a few stills at full size while the
   three sub-agents run.
7. Take the overview, the card and the finished log. Then `quit`, and start again with a
   small layout without agents for the explorer and the split panes.
8. Check that ports 5173 and 5080 are free and that only the user's own Arbiter runs.

**The recording.** Start a loop that asks for a half-size frame (`"half":true`) every 250 ms,
each named by its time since the start. In the same loop call the API on port 5080 every few
seconds, so the backend's log moves (not through Vite, which prints an error while the backend
restarts), and send the usage line now and then, since the reset times count down. Then run
`arbiter` in Terminal and type the prompt three letters every 75 ms, and press Enter.

`make_live.py` turns the frames into one animated WebP, called with quality 85 and
`0:11:2.2 11:50:4 50:121:7 121:121:3`: the typing 2.2 times as fast, the start and the
sub-agents 4 times, the rest 7 times, and the last frame held for 3 seconds. The times are from
that recording; read new ones off the new frames.

The blue working bar must not be sped up with the rest: it is meant to be calm, and raced. The
script draws it again over every frame at the app's own pace, 25 positions a second. Its place in
the frame (`BAR`) belongs to this layout, and its look follows `working_bar` in
`iced_shell.rs`, so check both when either has changed.

GitHub does not play video files from a repository in a README,
and a GIF would be larger and has 256 colours.

**The prompts.** They run real Claude sessions on the user's plan. The best still came ten
seconds after the sub-agents had started.

- Tests: "I want tests for the frontend. Use your question tool to ask me which setup I
  prefer, with three options, and wait for my answer before you do anything." This gives the
  amber state. Asking for a file did not: Claude wrote it without a permission prompt.
- Writer: "Write docs/orders.md: one short page on the orders API, from api/Program.cs. Only
  that file."
- Claude: "Add search to the orders dashboard with three Fable sub-agents in parallel: text and
  status filters in the API, a SearchBar.vue, and loading and empty states in OrderTable.vue.
  Then wire it up in App.vue and type check. Keep it small. No browser checks, no commits."
  Without the part about browsers a sub-agent started a test page of its own.

**The second layout.** Three workspaces: `dev-webapp` with one Backend pane (`dotnet run`),
`review` with Changes on the left (54%) and Tests over Orders on the right, and `docs`. Turn
`show_fable_usage` off, so the tabs have room at 1200 wide. The panes run:

```powershell
git -c color.ui=always --no-pager diff src/App.vue
node --test
Invoke-RestMethod "http://localhost:5080/api/orders?status=Shipped" | Format-Table
```

**The commands**, one JSON object per line:

| Command | Does |
| --- | --- |
| `{"do":"type","pane":"Claude","text":"cls\r"}` | Types into the pane with that name |
| `{"do":"tab","n":2}` | Goes to a workspace, counted from 1 |
| `{"do":"usage","line":{...}}` | Sets the usage bars |
| `{"do":"shot","path":"C:/x/main.png"}` | Saves the main window; `"win":"overview"` or `"toast"` for the others, `"half":true` for half the size |
| `{"do":"overview"}` | Opens or closes the overview |
| `{"do":"notify","title":"...","body":"..."}` | Raises a card |
| `{"do":"explorer_toggle"}`, `{"do":"open","path":"..."}` | Shows the explorer, opens a file in the editor |
| `{"do":"resize","w":1200,"h":750}` | Sizes the main window, in logical pixels |
| `{"do":"dump","path":"..."}` | Writes each pane's rows, agent state and sub-agent count as JSON |
| `{"do":"quit"}` | Closes the app |

`shot.rs` has a few more: settings pages, the shortcuts dialog, the log's menu, the banner's
time of day.

The usage figures were sample values. The times are milliseconds since 1970, set to a few
hours and a few days from now:

```json
{"do":"usage","line":{"ok":true,"plan":"Max","five_hour":{"utilization":42,"resets_at_ms":0},"seven_day":{"utilization":61,"resets_at_ms":0},"seven_day_fable":{"utilization":37,"resets_at_ms":0}}}
```

**The banner GIF.** `cargo run --release --example banner_frames -- <out dir> 150` writes raw
RGBA frames, with the size in each file name. Scale them 3x with nearest neighbour, and use
one palette for the whole GIF (255 colours, taken from every tenth frame, no dithering), or
the sky flickers. The number is the scene's start time; 150 gave the best mix of work and
flying. It also writes six stills (`mood-*`): night, rain, snow, waiting and done.

**What went wrong the first time**

- The editor came out empty: iced drops the text editor's text from the last frame once a
  message has rebuilt the interface. The change in `iced_winit` draws a new frame first.
- Pillow through `uv run --with pillow` was enough for all image work; nothing was installed.

## Writing the README

**Where the facts are.** `CHANGELOG.md` since the last version for what is new,
`src/bin/shortcuts.rs` for the keys (the README's table must agree with it), `Settings` in
`src/persist.rs` for what is on by default, `.github/workflows/release.yml` for the names of
the downloads, and the other files in `docs/`.

**The order of it.** Logo, one bold line, badges, links; the main screenshot; what Arbiter
is; highlights; features with a picture each; download; shortcuts, with the full list folded
away; build from source; FAQ; built with; license.

**For search.** The words people type go into the title, the headings, the first paragraph,
the image texts and the FAQ's questions: "terminal for Claude Code", "run several Claude Code
sessions", "parallel", "tmux for Claude Code", "Windows and macOS". Every image has an alt
text that says what is in it.

**On GitHub, set by hand.**

- Description: "Run many Claude Code sessions side by side. A native, GPU accelerated
  terminal for Windows and macOS with live agent status, an activity log, usage limits and
  full session restore."
- Topics: `claude-code` `claude` `terminal` `terminal-emulator` `ai-agents` `coding-agent`
  `developer-tools` `multiplexer` `session-manager` `gpu` `rust` `iced` `wgpu` `windows`
  `macos`
- Social preview: Settings, General, Social preview.

**Keep.** The credit "Co-developed with Claude Code, running Opus and Fable" (check that the
models are still right), the licences of the fonts and the notification sound, and the line
about the trademarks. No em or en dashes.

**Check again each time**, since these were true for 1.11.0:

- Copilot and Codex are experimental and not tried against the real CLIs.
- Web access has been checked on macOS and never run on Windows. The README does not say so.
- The builds are not signed, and there is none for Linux.
- The explorer, the banner, notifications, web access and Wake on LAN are off by default.
- The version badge and the download link follow the latest release on GitHub, so they are
  behind until the new version is tagged and built.

**Before it goes in:** every image and section link resolves, the web links answer (crates.io
and Pixabay refuse scripts with a 403), and the page reads well at phone width.

## The code

### `do.mjs`: sends commands

```js
// node do.mjs <data dir> <JSON object>...    {"wait":ms} pauses
import { appendFileSync } from 'node:fs'
import { join } from 'node:path'

const [data, ...commands] = process.argv.slice(2)
for (const text of commands) {
  const command = JSON.parse(text)
  if (command.wait) await new Promise((done) => setTimeout(done, command.wait))
  else appendFileSync(join(data, 'shot.in'), JSON.stringify(command) + '\n')
}
```

### `start.sh`: starts the capture build

```bash
#!/usr/bin/env bash
# start.sh <exe> <data dir> <folder to start in>
for v in $(compgen -e | grep -E '^(ARBITER_|CLAUDE|ANTHROPIC_|LC_|WGPU_|AI_AGENT|SHELL$|MSYSTEM|EXEPATH|PLINK|TERM$|GIT_)'); do
  unset "$v"
done
PATH=$(printf %s "$PATH" | tr ':' '\n' | grep -v 'agent-shim' | awk '!s[$0]++' | paste -sd:)
export PATH ARBITER_SHOT=1 ARBITER_DATA_DIR="$2"
rm -f "$2/shot.in" "$2/shot.out"
cd "$3" && exec "$1"
```

### `make_live.py`: the top picture

Run it with `uv run --no-project --with pillow python make_live.py ...`.

```python
"""Makes the README's animated picture from recorded frames.

Usage: make_live.py <frames dir> <out.webp> <quality> <from:to:speed>... (seconds of the recording)
Each part is played at its own speed; a:a:s holds the frame at a for s seconds. The working bar is
drawn again at the app's own pace, or it would race along with the rest.
"""
import re
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

STEP = 100  # ms between recorded frames of the result, at least
BAR_STEP = 40  # ms between positions of the working bar

# The bar in a 1600 wide frame: the left pane's columns and the strip's three rows.
BAR = (6, 75, 934, 78)
# From working_bar in src/bin/iced_shell.rs.
GLOW_HALF, SPEED, GLOW, TRACK = 130.0, 450.0, (0x33, 0x99, 0xFF), (0x12, 0x12, 0x12)
PERIOD = 2000 * (BAR[2] - BAR[0]) / SPEED


def to_linear(c):
    c /= 255
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def to_srgb(c):
    return round(255 * (c * 12.92 if c <= 0.0031308 else 1.055 * c ** (1 / 2.4) - 0.055))


# The renderer blends in linear light.
RAMP = [tuple(to_srgb(to_linear(t) + (to_linear(g) - to_linear(t)) * a / 512) for g, t in zip(GLOW, TRACK)) for a in range(513)]


def glow_at(x, peak, width):
    """The glow's alpha: the app's gradient stops, and iced's smoothstep from one to the next."""
    stops = sorted({0.0, float(width), peak, max(0.0, peak - GLOW_HALF), min(float(width), peak + GLOW_HALF)})
    left = max(s for s in stops[:-1] if s <= x)
    right = stops[stops.index(left) + 1]
    a, b = (max(0.0, 1 - abs(s - peak) / GLOW_HALF) for s in (left, right))
    t = (x - left) / (right - left)
    return a + (b - a) * t * t * (3 - 2 * t)


def bar_at(peak):
    """The strip with the glow's middle `peak` pixels from the left."""
    w, h = BAR[2] - BAR[0], BAR[3] - BAR[1]
    row = [RAMP[round(512 * glow_at(x + 0.5, peak, w))] for x in range(w)]
    strip = Image.new("RGB", (w, h))
    strip.putdata(row * h)
    return strip


def bar_after(ms):
    t = ms % PERIOD / PERIOD
    return bar_at((BAR[2] - BAR[0]) * (t * 2 if t < 0.5 else 2 - t * 2))


def has_bar(im):
    """The strip's darkest colour is the bar's track; without the bar it is the darker terminal."""
    return all(abs(low - t) <= 3 for (low, _), t in zip(im.crop(BAR).getextrema(), TRACK))


def recorded(folder):
    return sorted((int(re.search(r"f-(\d+)", p.stem).group(1)) / 1000, p) for p in Path(folder).glob("f-*.png"))


def main(src, out, quality, *parts):
    shots = recorded(src)
    picks = []  # (path, ms on screen)
    for part in parts:
        a, b, speed = map(float, part.split(":"))
        if a == b:
            picks.append((min(shots, key=lambda s: abs(s[0] - a))[1], int(speed * 1000)))
            continue
        inside = [s for s in shots if a <= s[0] < b]
        due = 0.0
        for i, (t, p) in enumerate(inside):
            end = inside[i + 1][0] if i + 1 < len(inside) else b
            due += (end - t) * 1000 / speed
            if due >= STEP:
                picks.append((p, round(due)))
                due = 0.0

    with ThreadPoolExecutor(8) as pool:
        images = list(pool.map(lambda pick: Image.open(pick[0]).convert("RGB"), picks))

    k, size = 4, images[0].size
    mask = Image.new("L", (size[0] * k, size[1] * k), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, size[0] * k - 1, size[1] * k - 1), 11 * k, fill=255)
    mask = mask.resize(size, Image.LANCZOS)

    frames, times, last, worked, bars = [], [], None, 0, []

    def add(im, ms):
        nonlocal last
        if last is not None and ImageChops.difference(im, last).getbbox() is None:
            times[-1] += ms
            return
        last = im
        rgba = im.convert("RGBA")
        rgba.putalpha(mask)
        frames.append(rgba)
        times.append(ms)

    for im, (_, ms) in zip(images, picks):
        bars.append(has_bar(im))
        if not bars[-1]:
            add(im, ms)
            continue
        n = max(1, round(ms / BAR_STEP))
        for i in range(n):
            part = ms * (i + 1) // n - ms * i // n
            moved = im.copy()
            moved.paste(bar_after(worked), BAR[:2])
            add(moved, part)
            worked += part

    # kmax=0: no key frames, or every fifth frame would be a whole picture again.
    frames[0].save(out, save_all=True, append_images=frames[1:], duration=times, loop=0, quality=int(quality),
                   method=4, minimize_size=False, allow_mixed=True, kmin=0, kmax=0)
    edges = [round(sum(ms for _, ms in picks[:i]) / 1000, 1) for i in range(1, len(bars)) if bars[i] != bars[i - 1]]
    print(len(frames), "frames", sum(times) / 1000, "s", Path(out).stat().st_size // 1024, "KB", size, "bar on and off at", edges)


if __name__ == "__main__":
    main(*sys.argv[1:])
```

### `make-session.mjs`: the main shot's layout

```js
// node make-session.mjs <data dir> <folder with dev-webapp> <folder with the small repositories>
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const [data, source, repos] = process.argv.slice(2)
const web = join(source, 'dev-webapp')
const demo = (name) => join(repos, name)
const leaf = (name, cwd, extra = {}) => ({
  Leaf: { name, shell: 'PowerShell', cwd, history_id: `demo-${name.toLowerCase()}`, ...extra },
})
const split = (vertical, ratio, a, b) => ({ Split: { vertical, ratio, a, b } })
const ws = (name, layout, extra = {}) => ({ name, layout, focus: 0, ...extra })

const state = {
  active: 0,
  main_window: { width: 3200, height: 2000, x: 200, y: 6000 },
  overview_window: { width: 380, height: 640, x: 200, y: 6000 },
  overview_visible: false,
  settings: {
    show_fable_usage: true, hide_sonnet_usage: true, scrollback: 5000, font_size: 12, background: '#0a0a0c',
    notifications: false, notification_sound: false, confirm_on_quit: false, show_file_explorer: true,
    show_agent_banner: false, banner_hide_idle: true, debug_log: false, overview_claude_only: false,
  },
  workspaces: [
    ws('dev-webapp', split(true, 0.585,
      split(false, 0.7, leaf('Claude', web), leaf('Activity', web, { activity_log: { follows: 'demo-claude', color: 0 } })),
      split(false, 0.31, leaf('Frontend', web), split(false, 0.5, leaf('Backend', join(web, 'api')), leaf('Terminal', web)))),
      { explorer: { root: web, width: 230, shown: false, expanded: [join(web, 'api'), join(web, 'src'), join(web, 'src', 'components')] } }),
    ws('api tests', split(true, 0.6, leaf('Tests', web), leaf('Git', web))),
    ws('docs', split(true, 0.6, leaf('Writer', web), leaf('Preview', web))),
    ws('mobile-app', split(true, 0.5, leaf('Metro', demo('mobile-app')), split(false, 0.5, leaf('Device', demo('mobile-app')), leaf('Shell', demo('mobile-app'))))),
    ws('infra', split(true, 0.5, leaf('Compose', demo('infra')), leaf('Logs', demo('infra')))),
    ws('analytics', leaf('Reports', demo('analytics'))),
  ],
}
mkdirSync(data, { recursive: true })
writeFileSync(join(data, 'session.json'), JSON.stringify(state, null, 2))
```

### Changes in the clone

```diff
diff --git a/build.rs b/build.rs
index ca6b01b..dd19735 100644
--- a/build.rs
+++ b/build.rs
@@ -32,10 +32,7 @@ fn build_facts() {
             .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
             .filter(|s| !s.is_empty())
     };
-    let mut sha = git(&["rev-parse", "--short=9", "HEAD"]).unwrap_or_else(|| "unknown".into());
-    if git(&["status", "--porcelain", "--untracked-files=no"]).is_some() {
-        sha.push('+');
-    }
+    let sha = git(&["rev-parse", "--short=9", "HEAD"]).unwrap_or_else(|| "unknown".into());
     let date = git(&["log", "-1", "--format=%cs"]).unwrap_or_else(|| "unknown".into());
     let rustc = std::env::var("RUSTC")
         .ok()
diff --git a/src/bin/iced_shell.rs b/src/bin/iced_shell.rs
index e8c68ea..cdad834 100644
--- a/src/bin/iced_shell.rs
+++ b/src/bin/iced_shell.rs
@@ -55,6 +55,7 @@ mod pane_banner;
 mod presize;
 /// The dialog that lists the keys and mouse actions.
 mod shortcuts;
+mod shot;
 /// The titlebar's workspace tabs: those that fit, then the arrow for the rest.
 mod tab_strip;
 /// Web access in the UI (see docs/WEB-SHARE.md); a do-nothing stand-in without the feature.
@@ -682,6 +683,7 @@ enum Message {
     Files(files_pane::Msg),
     /// Opening, linking and showing activity log panes (see `activity_log::Msg`).
     ActivityLog(activity_log::Msg),
+    Shot(String),
     Tick,
     /// No-op whose only purpose is to make iced redraw — sent by the terminal-output
     /// wake (a PTY reader produced output) so the grid renders without polling.
@@ -1632,6 +1634,12 @@ fn open_overview(
     pos: Option<iced::Point>,
     topmost: bool,
 ) -> (iced::window::Id, Task<Message>) {
+    let (size, pos, topmost) = if shot::on() {
+        iced_winit::conversion::NEXT_WINDOW_INACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
+        (iced::Size::new(size.width * shot::K, size.height * shot::K), Some(shot::away(1.0)), false)
+    } else {
+        (size, pos, topmost)
+    };
     let (id, open) = iced::window::open(overview_settings(size, pos, topmost));
     let mut task = open.map(|_| Message::Noop);
     if let Some(p) = pos {
@@ -1678,6 +1686,9 @@ fn move_workspace(state: &mut State, from: usize, to: usize) {
 /// a window saved on a monitor that is not connected opens on the primary one
 /// (`notify::place_on_screen`).
 fn on_current_screens(size: iced::Size, pos: Option<iced::Point>) -> (iced::Size, Option<iced::Point>) {
+    if shot::on() {
+        return (size, Some(shot::away(0.0)));
+    }
     use arbiter_native::notify;
     let ((w, h), pos) = notify::place_on_screen(
         (size.width, size.height),
@@ -1915,6 +1926,7 @@ fn update_app(state: &mut State, message: Message) -> Task<Message> {
     match message {
         Message::Files(m) => return files_pane::update(state, m),
         Message::ActivityLog(m) => return activity_log::update(state, m),
+        Message::Shot(line) => return shot::handle(state, line),
         Message::Banner(m) => return banner_preview::update(state, m),
         Message::Web(m) => return web_share_ui::update(state, m),
         // A no-op: processing any message makes iced redraw, which is the whole point
@@ -3134,7 +3146,7 @@ fn update_app(state: &mut State, message: Message) -> Task<Message> {
             if id == state.main_window {
                 // Re-check the display scale (the window may have moved to a
                 // different-DPI monitor) so the logo re-rasterizes 1:1.
-                let scale = iced::window::get_scale_factor(state.main_window).map(Message::ScaleChanged);
+                let scale = iced::window::get_scale_factor(state.main_window).map(|s| Message::ScaleChanged(s * shot::scale()));
                 // Maximize/restore always produces a resize — refresh the caption
                 // glyph (maximize ↔ restore). Catches button/double-click/Win+Up/snap.
                 #[cfg(target_os = "windows")]
@@ -3194,9 +3206,13 @@ fn update_app(state: &mut State, message: Message) -> Task<Message> {
                     // Intercept Cmd+Q / Dock-Quit now the app delegate exists.
                     trafficlights::install_quit_hook();
                 }
+                if shot::on() {
+                    return Task::none();
+                }
                 return iced::window::gain_focus(state.main_window);
             }
         }
+        Message::WindowFocusChanged(..) if shot::on() => {}
         Message::WindowFocusChanged(id, focused) => {
             if id == state.main_window {
                 state.main_focused = focused;
@@ -7069,6 +7085,9 @@ fn main_view(state: &State) -> Element<'_, Message> {
 /// corner of the main monitor's work area. None where the desktop cannot say where that
 /// is, and the window manager places the card.
 fn toast_position(i: usize) -> Option<iced::Point> {
+    if shot::on() {
+        return Some(shot::away(2.0 + i as f32));
+    }
     let area = arbiter_native::notify::primary_work_area()?;
     let x = area.right - TOAST_MARGIN - TOAST_W;
     let y = area.bottom - TOAST_MARGIN - (i as f32 + 1.0) * TOAST_H - i as f32 * TOAST_GAP;
@@ -7083,7 +7102,7 @@ fn raise_notification(state: &mut State, title: String, body: String, target: Op
     }
     // A game or video in full screen, a presentation: the chime is all it gets. A
     // card would sit on top of it, or knock it out of full screen.
-    if !arbiter_native::notify::desktop_accepts_notifications() {
+    if !shot::on() && !arbiter_native::notify::desktop_accepts_notifications() {
         return Task::none();
     }
     let id = state.next_toast_id;
@@ -7208,7 +7227,7 @@ const TOAST_TITLE: &str = "Arbiter · Notification";
 
 fn open_toast_window(pos: Option<iced::Point>) -> (iced::window::Id, Task<Message>) {
     let mut settings = iced::window::Settings {
-        size: iced::Size::new(TOAST_W, TOAST_H),
+        size: iced::Size::new(TOAST_W * shot::scale(), TOAST_H * shot::scale()),
         resizable: false,
         decorations: false,
         level: iced::window::Level::AlwaysOnTop,
@@ -9607,7 +9626,7 @@ fn subscription(state: &State) -> Subscription<Message> {
         keys,
         closes,
         geom,
-        usage_subscription(),
+        if shot::on() { shot::subscription() } else { usage_subscription() },
         term_wake_subscription(),
         explorer_fs_subscription(),
         web_share_ui::subscription(),
@@ -10639,6 +10658,7 @@ fn main() -> iced::Result {
     };
 
     iced::daemon(title, update, view)
+        .scale_factor(|_, _| shot::scale() as f64)
         .subscription(subscription)
         .theme(|s: &State, id| {
             if s.toasts.iter().any(|t| t.window == Some(id)) {
@@ -10730,7 +10750,10 @@ fn main() -> iced::Result {
                     settings.position = iced::window::Position::Specific(p);
                 }
             }
-            let main_size = settings.size;
+            let main_size = iced::Size::new(settings.size.width / shot::scale(), settings.size.height / shot::scale());
+            if shot::on() {
+                iced_winit::conversion::NEXT_WINDOW_INACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
+            }
             let (main_id, open) = iced::window::open(settings);
             let _ = MAIN_WINDOW.set(main_id);
 
@@ -10768,7 +10791,7 @@ fn main() -> iced::Result {
             };
 
             // Learn the real display scale so the logo is rasterized 1:1 for it.
-            tasks.push(iced::window::get_scale_factor(main_id).map(Message::ScaleChanged));
+            tasks.push(iced::window::get_scale_factor(main_id).map(|s| Message::ScaleChanged(s * shot::scale())));
 
             // Restored connections are held rather than run (see `spawn_restored`).
             // Those that will prompt are asked about once, up front, before anything
diff --git a/src/bin/pane_banner.rs b/src/bin/pane_banner.rs
index 9185831..474e91b 100644
--- a/src/bin/pane_banner.rs
+++ b/src/bin/pane_banner.rs
@@ -114,6 +114,12 @@ impl PaneBanner {
     }
 }
 
+pub fn set_time(state: &mut State, t: f32) {
+    for b in state.banners.values_mut() {
+        b.t = t;
+    }
+}
+
 // What the banner of pane `d` should show, or None for no banner.
 fn wanted(
     settings: &persist::Settings,
diff --git a/vendor/iced_winit/src/program.rs b/vendor/iced_winit/src/program.rs
index 96f7f9b..6fa6d64 100644
--- a/vendor/iced_winit/src/program.rs
+++ b/vendor/iced_winit/src/program.rs
@@ -1709,6 +1709,16 @@ fn run_action<P, C>(
             }
             window::Action::Screenshot(id, channel) => {
                 if let Some(window) = window_manager.get_mut(id) {
+                    // The last frame's text editor text is gone once a message has rebuilt the
+                    // interface, so a capture draws its own frame.
+                    if let Some(ui) = interfaces.get_mut(&id) {
+                        let _ = ui.draw(
+                            &mut window.renderer,
+                            window.state.theme(),
+                            &core::renderer::Style { text_color: window.state.text_color() },
+                            window.state.cursor(),
+                        );
+                    }
                     let bytes = compositor.screenshot(
                         &mut window.renderer,
                         &mut window.surface,
```

### `src/bin/shot.rs`

```rust
//! Capture hook for the README screenshots. Lives only in the throwaway clone.
//!
//! With `ARBITER_SHOT` set, every window opens off every display and without focus, drawn
//! at `K` times its logical size, and JSON lines appended to `<data dir>/shot.in` drive
//! the app: typing into a named pane, switching workspace, saving a window as a PNG.

use super::*;

pub const K: f32 = 2.0;

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ARBITER_SHOT").is_some())
}

pub fn scale() -> f32 {
    if on() { K } else { 1.0 }
}

pub fn away(slot: f32) -> iced::Point {
    iced::Point::new(200.0 + slot * 40.0, 6000.0 + slot * 40.0)
}

pub fn subscription() -> Subscription<Message> {
    if on() { Subscription::run(worker) } else { Subscription::none() }
}

fn dir() -> std::path::PathBuf {
    arbiter_native::shell::app_data_dir().unwrap_or_default()
}

fn worker() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(64, |mut out| async move {
        use iced::futures::SinkExt;
        let path = dir().join("shot.in");
        let mut at = 0usize;
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let Ok(all) = std::fs::read_to_string(&path) else { continue };
            while let Some(n) = all.get(at..).and_then(|r| r.find('\n')) {
                let line = all[at..at + n].trim().to_string();
                at += n + 1;
                if !line.is_empty() {
                    let _ = out.send(Message::Shot(line)).await;
                }
            }
        }
    })
}

fn log(line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir().join("shot.out")) {
        let _ = writeln!(f, "{line}");
    }
}

fn find(state: &State, name: &str) -> Option<(usize, pane_grid::Pane)> {
    state.workspaces.iter().enumerate().find_map(|(i, ws)| {
        ws.panes.iter().find(|(_, d)| d.name == name).map(|(p, _)| (i, *p))
    })
}

// Each 2x2 block averaged: the recording's frames, a quarter of the bytes to encode.
fn halved(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (hw, hh) = (w / 2, h / 2);
    let mut out = Vec::with_capacity(hw * hh * 4);
    for y in 0..hh {
        for x in 0..hw {
            let at = (y * 2 * w + x * 2) * 4;
            for c in 0..4 {
                let sum = [at, at + 4, at + w * 4, at + w * 4 + 4].iter().map(|i| rgba[i + c] as u32).sum::<u32>();
                out.push(((sum + 2) / 4) as u8);
            }
        }
    }
    out
}

fn save(id: iced::window::Id, path: String, half: bool) -> Task<Message> {
    iced::window::screenshot(id).map(move |mut s| {
        let mut rgba = s.bytes.to_vec();
        rgba.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        if half {
            rgba = halved(&rgba, s.size.width as usize, s.size.height as usize);
            s.size = iced::Size::new(s.size.width / 2, s.size.height / 2);
        }
        let done = tiny_skia::IntSize::from_wh(s.size.width, s.size.height)
            .and_then(|size| tiny_skia::Pixmap::from_vec(rgba, size))
            .map(|p| p.save_png(&path).is_ok());
        log(&format!("shot {path} {}x{} {done:?}", s.size.width, s.size.height));
        Message::Noop
    })
}

fn dump(state: &State, path: &str) {
    let panes: Vec<serde_json::Value> = state
        .workspaces
        .iter()
        .flat_map(|ws| ws.panes.iter().map(move |(_, d)| (ws, d)))
        .map(|(ws, d)| {
            let term = d.term();
            let status = term.map(|s| s.agent_status());
            serde_json::json!({
                "ws": ws.name,
                "pane": d.name,
                "agent": term.is_some_and(|s| s.agent_running()),
                "lifecycle": status.as_ref().map(|s| format!("{:?}", s.lifecycle)),
                "subagents": status.as_ref().map(|s| s.subagents),
                "rows": term.and_then(|s| s.term().lock().ok().map(|t| t.visible_rows())),
            })
        })
        .collect();
    let _ = std::fs::write(path, serde_json::to_vec_pretty(&panes).unwrap_or_default());
    log(&format!("dump {path}"));
}

pub fn handle(state: &mut State, line: String) -> Task<Message> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
        log(&format!("bad line {line}"));
        return Task::none();
    };
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let f = |k: &str| v[k].as_f64().unwrap_or_default() as f32;
    match s("do").as_str() {
        "type" => {
            if let Some((i, pane)) = find(state, &s("pane")) {
                type_into(&mut state.workspaces[i], pane, s("text").as_bytes(), false);
            } else {
                log(&format!("no pane {}", s("pane")));
            }
        }
        "focus" => {
            if let Some((i, pane)) = find(state, &s("pane")) {
                state.workspaces[i].focus = pane;
            }
        }
        "tab" => return update_app(state, Message::SelectWorkspaceNum(f("n") as usize)),
        "usage" => {
            if let Some(data) = parse_usage_line(&v["line"].to_string()) {
                return update_app(state, Message::UsageUpdated(data));
            }
        }
        "overview" => return update_app(state, Message::ToggleOverview),
        "notify" => return raise_notification(state, s("title"), s("body"), None),
        "settings" => {
            let tab = match s("tab").as_str() {
                "agents" => SettingsTab::Agents,
                "display" => SettingsTab::Display,
                "web" => SettingsTab::WebAccess,
                "wol" => SettingsTab::WakeOnLan,
                "notifications" => SettingsTab::Notifications,
                _ => SettingsTab::General,
            };
            return Task::batch([
                update_app(state, Message::OpenSettings),
                update_app(state, Message::SettingsSelectTab(tab)),
            ]);
        }
        "settings_close" => return update_app(state, Message::CloseSettings),
        "shortcuts" => return update_app(state, Message::OpenShortcuts),
        "shortcuts_close" => return update_app(state, Message::CloseShortcuts),
        "open" => {
            return update_app(state, Message::Files(files_pane::Msg::EditorOpen(s("path").into())));
        }
        "editor_toggle" => return update_app(state, Message::Files(files_pane::Msg::EditorToggle)),
        "explorer_toggle" => return update_app(state, Message::Files(files_pane::Msg::Toggle)),
        "log_menu" => {
            if let Some((_, pane)) = find(state, &s("pane")) {
                stash_cursor(iced::Point::new(f("x"), f("y")));
                return update_app(state, Message::ActivityLog(activity_log::Msg::Menu(pane)));
            }
        }
        "log_menu_close" => {
            return update_app(state, Message::ActivityLog(activity_log::Msg::ClosePopup));
        }
        "banner_time" => pane_banner::set_time(state, f("t")),
        "resize" => {
            let size = iced::Size::new(f("w") * K, f("h") * K);
            return iced::window::resize(state.main_window, size);
        }
        "dump" => dump(state, &s("path")),
        "shot" => {
            let id = match s("win").as_str() {
                "overview" => state.overview_window,
                "toast" => state.toasts.last().and_then(|t| t.window),
                _ => Some(state.main_window),
            };
            match id {
                Some(id) => return save(id, s("path"), v["half"].as_bool().unwrap_or_default()),
                None => log("no such window"),
            }
        }
        "quit" => return iced::exit(),
        other => log(&format!("unknown {other}")),
    }
    Task::none()
}
```

### `examples/banner_frames.rs`

```rust
// Renders agent banner frames as raw RGBA for the README images. Usage: banner_frames <out dir>
use arbiter_native::agent_banner::*;

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).unwrap());
    let save = |b: &Buf, name: String| std::fs::write(dir.join(format!("{name}_{}x{}.rgba", b.w, b.h)), &b.px).unwrap();

    // One sped-up day; helpers join and leave as sub-agents would.
    const W: i32 = 300;
    let t0: f32 = std::env::args().nth(2).unwrap().parse().unwrap();
    const FPS: f32 = 10.0;
    const FRAMES: usize = 140;
    let mut troupe = Troupe::default();
    let at = |i: usize| {
        let p = i as f32 / FRAMES as f32;
        let helpers = match p {
            p if p < 0.12 => 1,
            p if p < 0.30 => 3,
            p if p < 0.72 => 4,
            p if p < 0.88 => 2,
            _ => 1,
        };
        Scene { state: State::Working, helpers: helper_slots(helpers), weather: Weather::Clear, day: (0.16 + p) % 1.0 }
    };
    for i in 0..30 {
        troupe.render(&at(0), W, t0 - 3.0 + i as f32 / FPS, 1.0 / FPS);
    }
    for i in 0..FRAMES {
        save(&troupe.render(&at(i), W, t0 + i as f32 / FPS, 1.0 / FPS), format!("day-{i:03}"));
    }

    // Still moods.
    let still = |name: &str, state, n, weather, day: Daytime, t| {
        save(&render(&Scene { state, helpers: helper_slots(n), weather, day: day.phase() }, 220, t), name.to_string())
    };
    still("mood-1-working", State::Working, 3, Weather::Clear, Daytime::Day, 13.3);
    still("mood-2-night", State::Working, 3, Weather::Clear, Daytime::Night, 9.0);
    still("mood-3-rain", State::Working, 2, Weather::Rain, Daytime::Dusk, 4.1);
    still("mood-4-snow", State::Working, 2, Weather::Snow, Daytime::Day, 21.0);
    still("mood-5-attention", State::Attention, 0, Weather::Clear, Daytime::Day, 0.0);
    still("mood-6-done", State::Done, 0, Weather::Clear, Daytime::Dawn, 1.0);
}
```
