### Overview

<sup>Since: 25.02</sup>

The `gestures` config section contains gesture settings.
For an overview of all niri gestures, see the [Gestures](./Gestures.md) wiki page.

Here's a quick glance at the available settings along with their default values.

```kdl
gestures {
    dnd-edge-view-scroll {
        trigger-width 30
        delay-ms 100
        max-speed 1500
    }

    dnd-edge-workspace-switch {
        trigger-height 50
        delay-ms 100
        max-speed 1500
    }

    hot-corners {
        // off
        top-left
        // top-right
        // bottom-left
        // bottom-right
    }

    touchscreen-swipe {
        fingers 3
        // off
        // horizontal-swipe "resize-column"
        // tap { maximize-column; }
        // tap-more { toggle-overview; }
        // swipe-more-down { close-window; }
        // swipe-more-up { spawn-sh "on-screen-keyboard"; }
        // swipe-more-left { focus-column-left; }
        // swipe-more-right { focus-column-right; }
        // hold {
        //     left { move-column-left; }
        //     right { move-column-right; }
        // }
    }

    // touchscreen-edge-swipe {
    //     // bottom { toggle-overview; }
    //     // top { spawn-sh "panel-toggle"; }
    //     // left { focus-column-left; }
    //     // right { focus-column-right; }
    // }

    // touchscreen-corner-swipe {
    //     // top-left { ...; }
    //     // top-right { ...; }
    //     // bottom-left { ...; }
    //     // bottom-right { ...; }
    // }

    // debug-log
}
```

### `dnd-edge-view-scroll`

Scroll the tiling view when moving the mouse cursor against a monitor edge during drag-and-drop (DnD).
Also works on a touchscreen.

This will work for regular drag-and-drop (e.g. dragging a file from a file manager), and for window interactive move when targeting the tiling layout.

The options are:

- `trigger-width`: size of the area near the monitor edge that will trigger the scrolling, in logical pixels.
- `delay-ms`: delay in milliseconds before the scrolling starts.
Avoids unwanted scrolling when dragging things across monitors.
- `max-speed`: maximum scrolling speed in logical pixels per second.
The scrolling speed increases linearly as you move your mouse cursor from `trigger-width` to the very edge of the monitor.

```kdl
gestures {
    // Increase the trigger area and maximum speed.
    dnd-edge-view-scroll {
        trigger-width 100
        max-speed 3000
    }
}
```

### `dnd-edge-workspace-switch`

<sup>Since: 25.05</sup>

Scroll the workspaces up/down when moving the mouse cursor against a monitor edge during drag-and-drop (DnD) while in the overview.
Also works on a touchscreen.

The options are:

- `trigger-height`: size of the area near the monitor edge that will trigger the scrolling, in logical pixels.
- `delay-ms`: delay in milliseconds before the scrolling starts.
Avoids unwanted scrolling when dragging things across monitors.
- `max-speed`: maximum scrolling speed; 1500 corresponds to one screen height per second.
The scrolling speed increases linearly as you move your mouse cursor from `trigger-width` to the very edge of the monitor.

```kdl
gestures {
    // Increase the trigger area and maximum speed.
    dnd-edge-workspace-switch {
        trigger-height 100
        max-speed 3000
    }
}
```

### `hot-corners`

<sup>Since: 25.05</sup>

Put your mouse at the very top-left corner of a monitor to toggle the overview.
Also works during drag-and-dropping something.

`off` disables the hot corners.

```kdl
// Disable the hot corners.
gestures {
    hot-corners {
        off
    }
}
```

<sup>Since: 25.11</sup> You can choose specific hot corners by name: `top-left`, `top-right`, `bottom-left`, `bottom-right`.
If no corners are explicitly set, the top-left corner will be active by default.

```kdl
// Enable the top-right and bottom-right hot corners.
gestures {
    hot-corners {
        top-right
        bottom-right
    }
}
```

You can also customize hot corners per-output [in the output config](./Configuration:-Outputs.md#hot-corners).

### `touchscreen-swipe`

<sup>Since: 26.04</sup>

Multi-finger swipe gestures on a touchscreen, replicating the touchpad behavior:
- Vertical swipe to switch workspaces (continuous carousel).
- Horizontal swipe to move the view.

The gesture uses the same continuous animation and inertia as the touchpad swipe.

On top of the animated swipes, discrete actions can be bound to taps and specific
swipe shapes, and the horizontal swipe can be switched to resize the focused
window. Anything left unbound falls back to the animated gesture (or, for taps
with more fingers than `fingers`, to the regular `tap` action).

The options are:

- `fingers`: number of fingers required to trigger the gesture; must be 3 or 4
  (default: 3).
- `off`: disable touchscreen swipe gestures entirely.
- `horizontal-swipe`: what a quick horizontal swipe does (default:
  `"move-view"`). `"resize-column"` makes the swipe resize the focused
  window's width, tracking the fingers 1:1: dragging right widens it, dragging
  left narrows it, and the width stays where the fingers leave it. Tiled: the
  focused column; floating: the focused window. Without a focused window the
  swipe falls back to moving the view.
- `tap`: action for a quick tap with `fingers` fingers (default:
  `maximize-column`). All fingers down and up within a short window, without
  enough movement to become a swipe.
- `tap-more`: action for taps with one finger more than `fingers` (4 by
  default); overrides `tap` for those.
- `swipe-more-down` / `swipe-more-up`: discrete action for a quick vertical
  swipe with one finger more than `fingers` (4 by default). Unset, such swipes
  drive the workspace carousel.
- `swipe-more-left` / `swipe-more-right`: discrete action for a quick horizontal
  swipe with one finger more than `fingers` (4 by default). Unset, such swipes
  keep the `horizontal-swipe` behavior (move the view, or resize the focused
  column).
- `hold { left/right/up/down { ... } }`: discrete actions for held swipes:
  fingers resting still for a moment (~400ms) before swiping. A direction left
  unset falls back to the animated swipe.

```kdl
gestures {
    touchscreen-swipe {
        // Example: horizontal swipes resize the focused window, a tap with
        // one finger more opens the overview, an extra-finger flick down
        // closes the window.
        horizontal-swipe "resize-column"
        tap-more { toggle-overview; }
        swipe-more-down { close-window; }
    }
}
```

```kdl
gestures {
    // Disable touchscreen swipe gestures.
    touchscreen-swipe {
        off
    }
}
```

### `touchscreen-edge-swipe`

<sup>Since: 26.04</sup>

Single-finger swipes that start at a screen edge: a finger starting within ~48 logical
pixels of an edge and swiping inward past ~40 pixels (with the inward direction dominant)
runs the action bound to that edge. Each of `bottom` (swipe up), `top` (swipe down),
`left` (swipe right) and `right` (swipe left) takes any niri action.

Touches in an edge strip deliver to applications normally until the trigger distance is
crossed — plain taps and short drags on shell bars and app content keep working — and the
compositor cancels the touch (and swallows the rest of the stroke) only when the gesture
fires. A second finger landing cancels the gesture.

The zones follow the output the touch lands on, including its transform, so edges stay in
the visual orientation on rotated tablets and per-output on multi-monitor setups.

Zones left unbound are inert. Avoid binding edges occupied by swipe-driven shell surfaces
(e.g. a pull-down notification panel along the top): the bound gesture would fire mid-drag.

```kdl
gestures {
    touchscreen-edge-swipe {
        bottom { toggle-overview; }
        top { spawn-sh "panel-toggle"; }
    }
}
```

#### Continuous bottom Overview

The bottom edge can drive the Overview continuously instead of firing once: after ~10
logical pixels of upward travel the gesture takes the touch, begins
`overview_gesture_begin()`, and feeds every further motion through
`overview_gesture_update()`. The Overview then follows the finger — pulling further opens
it more, dragging back closes it again — and releasing lets the existing inertia and
rubber-band decide whether to settle open or snap back. A mostly-horizontal start is a
surface drag and never begins the gesture.

On by default. It applies only while `bottom` is unbound or bound to `toggle-overview`;
binding any other action keeps the discrete 40-pixel trigger.

```kdl
gestures {
    touchscreen-edge-swipe {
        // Turn the continuous Overview gesture back into the one-shot trigger.
        continuous-overview false
    }
}
```

Shells can reserve part of the bottom edge (for example a hidden dock's peek strip) with
`Request::SetDockEdgeZones`. Touches starting inside a zone are never treated as edge
swipes, so the surface under the finger keeps receiving them. The shell gets
`Event::EdgeGestureProgress` (`output`, `zone`, `progress`, `velocity`, `phase`) while the
compositor drives the gesture, which is enough to animate a dock or a panel along with it.

### `touchscreen-corner-swipe`

<sup>Since: 26.04</sup>

Single-finger diagonal swipes that start at a screen corner: the corner zones are the
~48 logical pixel squares where two edge strips meet. A swipe must move inward by ~20
pixels on both axes — a mostly-straight swipe starting in a corner zone deliberately
triggers nothing, so the adjacent edges stay usable right up to the corner.

Corners win over edges when the touch starts within range of both. Each of `top-left`,
`top-right`, `bottom-left` and `bottom-right` takes any niri action; unbound corners are
inert.

```kdl
gestures {
    touchscreen-corner-swipe {
        top-left { focus-column-left; }
        bottom-right { close-window; }
    }
}
```

### `debug-log`

Log touchscreen gesture events for debugging: every finger down/up/motion with slot ids, positions and timestamps, gesture recognition (finger count, direction, hold vs quick), and the action dispatched for taps, discrete swipes and edge/corner swipes.

The lines are prefixed `gesture-debug:` and written at info level, so they show up wherever niri's stderr goes (the journal for systemd sessions) without touching `RUST_LOG`. Off by default; the option can be toggled live, it takes effect on the next touch event.

```kdl
gestures {
    debug-log
}
```

To capture a reproduction:

```bash
journalctl --user -u niri.service --since -10m | grep gesture-debug
```
