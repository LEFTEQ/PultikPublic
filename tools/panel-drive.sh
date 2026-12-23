#!/usr/bin/env bash
# Drive a running DEBUG Pultík panel without touching the mouse, keyboard or
# focus. Talks to Apps/Pultik/Sources/Support/PanelDriver.swift over a distributed
# notification; the Release app has no listener.
#
#   tools/panel-drive.sh open [screen]             # the named screen, else Toolkit's qa display (or the menu-bar one, with its warning); never takes the keyboard
#   tools/panel-drive.sh close
#   tools/panel-drive.sh size 1240x720             # pin the frame (AC 13's 1240/1600 pt captures); '' resets
#   tools/panel-drive.sh query '<text>'            # set the palette text
#   tools/panel-drive.sh paste                     # clipboard through the field editor (a real ⌘V; makes the panel key)
#   tools/panel-drive.sh key enter [cmd,opt,shift] # enter|tab|up|down|left|right|esc|backspace|space|1-9|a|b|c|e|f|i|k|l|m|n|r|s|z|minus|equal (key 3 cmd = CI)
#   tools/panel-drive.sh key left "" 5            # the same key 5× at key-repeat speed (50 ms apart, in the app)
#   tools/panel-drive.sh capture /tmp/panel.png    # the panel window (+ any open popover) as PNG
#   tools/panel-drive.sh state [/tmp/state.json]   # palette + shell state as JSON (module, selection, detailOpen, strip…)
#   tools/panel-drive.sh diff-fixture /tmp/big.diff # show a `git diff --full-index` file in the open PR's Files tab ('' clears)
#   tools/panel-drive.sh scroll-bench [pt/s]       # the shown code canvas, top to bottom on the display link: frame p50/p99/max (AC 4)
#   tools/panel-drive.sh timeline-demo [small|busiest|<page.json>|clear] # Debug: hold CI's timeline on a synthetic set or a recorded page; clear returns to Semafor's
#   tools/panel-drive.sh timeline-bench [s/phase] [page.json] [vsync]  # CI's Timeline on the recorded busiest day (2,876 jobs): a scripted pan, then a pinch (2 s each): frame interval + cost p50/p95/p99/max, scene builds (vt-7781 AC 8)
#   tools/panel-drive.sh timeline-scrub [s]        # drag the shown timeline's playhead (CI, Estate or Backups) along the axis for s seconds, then release: replay sends, min gap, settled instant, its /ci/at · /estate/map?at · /estate/backups?at reads (AC 10)
#   tools/panel-drive.sh gutter 2:14[+]            # a gutter click on file 2's line 14 (+ = ⇧, extends): a review comment starts
#   tools/panel-drive.sh pr-verb 'comment:Hi'      # a verb on the open PR through performPRVerb — THROWAWAY PRs ONLY
#                                                  #   (inline:<path>:<line>:<text>, review:<event>:<text>, resolve, merge:<method>, close, reopen)
#   tools/panel-drive.sh metrics [/tmp/mem.json]   # footprint + summon time, also hidden
#   tools/panel-drive.sh github-pause             # simulate a GitHub breaker pause (Debug only)
#   tools/panel-drive.sh github-resume            # clear that Debug pause
#   tools/panel-drive.sh summon-bench '[rounds] [cold|warm]' # a summon's cost, cold (tree dropped first) and warm: its frame, until idle, the work after it
#   tools/panel-drive.sh stalls start|stop        # main-thread busy stretches between the two: p50/p95/max, stalls > 8.3 ms, hitches > 50 ms
#   tools/panel-drive.sh frame                     # any build: window inside its screen? exit 1 if not
#   tools/panel-drive.sh firing 'DiskFull,warning:Slow'  # inject firing alerts (critical unless prefixed); '' clears
#   tools/panel-drive.sh mac-stop '<finding id>'      # open a .mac finding's Stop… confirm (never confirms it)
#   tools/panel-drive.sh mark '<object id>|all|none'  # ⌘-click a row's mark, ⌘A, or unmark (bulk actions)
#   tools/panel-drive.sh home-toggle '<owner/repo>'   # open/close a Home PR-tile ready line ('fold' = drafts · stale)
#
# Launch the app first, e.g.
#   PULTIK_KEEP_PANEL_OPEN=1 /tmp/pultik-dd/Build/Products/Debug/Pultik.app/Contents/MacOS/Pultik &
set -euo pipefail

cmd="${1:-}"; shift || true
case "$cmd" in
  open)
    # A preference, never a gate: the named screen, else the one Toolkit's qa
    # role resolves to — its first connected screen, else the menu-bar one,
    # whose DISPLAY_FALLBACK warning stays on stderr for the session to see.
    # A failed call sends no name: the app uses the focused screen when the
    # name is empty or not connected.
    PD_TEXT="${1-}"
    if [[ -z "$PD_TEXT" ]] && command -v toolkit >/dev/null; then
      if out="$(toolkit displays resolve --role qa --app pultik)"; then PD_TEXT="$out"; else printf '%s\n' "$out" >&2; fi
    fi ;;
  close|github-pause|github-resume) ;;
  query|size|mac-stop|home-toggle|mark|diff-fixture|gutter|timeline-demo) PD_TEXT="${1-}" ;;
  scroll-bench) PD_TEXT="${1-}"; PD_PATH=/tmp/pultik-scroll-bench.json ;;
  summon-bench) PD_TEXT="${1:-10}"; PD_PATH=/tmp/pultik-summon-bench.json ;;
  timeline-bench)
    # The recorded busiest CI day (2026-10-13, build-server) unless another page is named.
    fixture="${2:-$(cd "$(dirname "$0")/.." && pwd)/Apps/Pultik/Tests/Fixtures/semafor/build-server-ci-busiest-day.json}"
    # A third argument `vsync` presents in step with the display for the run (Immediate, as shipped, otherwise).
    PD_TEXT="${1:-2} $fixture"; PD_MODS="${3-}"; PD_PATH=/tmp/pultik-timeline-bench.json ;;
  timeline-scrub) PD_TEXT="${1-}"; PD_PATH=/tmp/pultik-timeline-scrub.json ;;
  pr-verb) PD_TEXT="${1:?verb}"; PD_PATH=/tmp/pultik-pr-verb.json ;;
  stalls) PD_TEXT="${1:?start|stop}"; PD_PATH=/tmp/pultik-stalls.json ;;
  paste) ;;
  key) PD_KEY="${1:?key name}"; PD_MODS="${2-}"; PD_TEXT="${3-}" ;;
  capture) PD_PATH="${1:?png path}" ;;
  state) PD_PATH="${1:-/tmp/pultik-panel-state.json}" ;;
  metrics) PD_PATH="${1:-/tmp/pultik-panel-metrics.json}" ;;
  frame) ;;
  firing) PD_TEXT="${1-}" ;;
  *) sed -n '2,37p' "$0"; exit 2 ;;
esac

post() {
  PD_CMD="$cmd" PD_TEXT="${PD_TEXT-}" PD_KEY="${PD_KEY-}" PD_MODS="${PD_MODS-}" PD_PATH="${PD_PATH-}" \
  osascript -l JavaScript -e '
    ObjC.import("Foundation");
    const env = $.NSProcessInfo.processInfo.environment;
    const get = k => ObjC.unwrap(env.objectForKey(k)) || "";
    const info = { cmd: get("PD_CMD") };
    for (const k of ["text", "key", "mods", "path"]) { const v = get("PD_" + k.toUpperCase()); if (v) info[k] = v; }
    $.NSDistributedNotificationCenter.defaultCenter
      .postNotificationNameObjectUserInfoDeliverImmediately("dev.example.pultik.debug", $(), $(info), true);
  '
}

case "$cmd" in
  scroll-bench|summon-bench|pr-verb|timeline-bench|timeline-scrub)
    # The bench runs for seconds: a 5,000-line diff at 5,000 pt/s takes ~20.
    rm -f "$PD_PATH"
    post
    for _ in $(seq 1 1200); do [ -s "$PD_PATH" ] && break; sleep 0.1; done
    [ -s "$PD_PATH" ] || { echo "panel-drive: no bench result at $PD_PATH" >&2; exit 1; }
    cat "$PD_PATH"
    ;;
  stalls)
    rm -f "$PD_PATH"
    post
    if [ "$PD_TEXT" = stop ]; then
      for _ in $(seq 1 40); do [ -s "$PD_PATH" ] && break; sleep 0.1; done
      [ -s "$PD_PATH" ] || { echo "panel-drive: no stall report at $PD_PATH" >&2; exit 1; }
      cat "$PD_PATH"
    fi
    ;;
  capture|state|metrics)
    rm -f "$PD_PATH"
    post
    for _ in $(seq 1 40); do [ -s "$PD_PATH" ] && break; sleep 0.1; done
    [ -s "$PD_PATH" ] || { echo "panel-drive: no response at $PD_PATH (is a Debug Pultík running with the panel open?)" >&2; exit 1; }
    if [ "$cmd" = state ] || [ "$cmd" = metrics ]; then cat "$PD_PATH"; fi
    ;;
  frame)
    # No driver needed, any build: the panel window against the visibleFrame of
    # the screen its top edge sits on. `capture` grabs the whole window even
    # where it runs offscreen, so this — not a PNG — proves the panel fits
    # (2026-09-23: a capture looked right while the panel ran 313 pt past the bottom).
    out="$(osascript -l JavaScript -e '
      ObjC.import("CoreGraphics"); ObjC.import("AppKit");
      const primary = $.NSScreen.screens.objectAtIndex(0).frame.size.height;
      const screens = [];
      for (let i = 0; i < $.NSScreen.screens.count; i++) {
        const screen = $.NSScreen.screens.objectAtIndex(i), v = screen.visibleFrame;
        screens.push({ name: ObjC.unwrap(screen.localizedName), left: v.origin.x, right: v.origin.x + v.size.width,
                       top: primary - (v.origin.y + v.size.height), bottom: primary - v.origin.y });
      }
      JSON.stringify(ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(1, 0)))
        .filter(w => /pult/i.test(w.kCGWindowOwnerName || "") && w.kCGWindowBounds.Height > 80)
        .map(w => {
          const b = w.kCGWindowBounds, cx = b.X + b.Width / 2;
          const s = screens.find(s => cx >= s.left && cx < s.right && b.Y >= s.top && b.Y < s.bottom) || screens[0];
          return { left: b.X, right: b.X + b.Width, top: b.Y, bottom: b.Y + b.Height,
                   screen: { name: s.name, left: s.left, right: s.right, top: s.top, bottom: s.bottom },
                   inside: b.X >= s.left && b.X + b.Width <= s.right
                       && b.Y >= s.top && b.Y + b.Height <= s.bottom };
        }));
    ')"
    echo "$out"
    case "$out" in
      "[]") echo "panel-drive: no Pultík panel window on screen (is the panel open?)" >&2; exit 1 ;;
      *'"inside":false'*) exit 1 ;;
    esac
    ;;
  *)
    post
    sleep 0.35   # let the view settle before the next command
    ;;
esac
