> [!IMPORTANT]
> **Y900 / 8E (SM8750) fork modifications** — maintained by [KIDult2226](https://github.com/KIDult2226) · part of the [Y900 / TB522FU Linux porting hub](https://github.com/KIDult2226/y900-porting).
>
> **通用 / Universal**
> - Touch gesture suite (edge/corner/bottom gestures, finger-count discretes, hold-swipe resize, touch-stream cancellation/latch); fixed gesture table, live previews and edge rubber-band; touch + pen + mouse + keyboard parity.
> - Genie/OpenMorph window open/close/minimize animations, launch placeholders and launch hints, whole-screen rotation, HDR/10-bit SDR and panel state sync, text-input-v3 retap, half-resolution blur, native minimize, corner grips, `scroll-column-*`.
> - Touch drag-and-drop, nested-output touch coordinate integration, wlr output power management, screenshot/recording isolation and old-frame read protection.
>
> **Y900 / 8E (SM8750) 专用 / specific**
> - Validated for Y900 3x HiDPI 3840x2560@120Hz dual-DSI panel; Dux launch-placeholder handoff and Y900 touch/pen gestures; DSI handoff and gamma-ramp SDR shader tuning only on `lenovo,y900` / Y900 external DP.
> - Package `niri-dux-touch-26.04.r3181.g04c58655-1` (aarch64/x86_64).
>
> **Branch**: `main` (`04c58655`) · **Release**: [`desktop-2026.12.24.1`](https://github.com/KIDult2226/desktop-env-forks/releases/tag/desktop-2026.12.24.1) (`niri-dux-touch` dual-arch packages built on GitHub-hosted runners; older standalone aarch64 releases removed).

---

## 总览 / Overview

![Y900 niri 多工作区概览](docs/assets/y900/overview.png)

实机：Lenovo Y900 13"（TB522FU / SM8750）· Arch Linux ARM64 · niri 26.04 (`04c58655`) · 3840×2560 @120Hz 3× HiDPI。

### 一眼看懂有什么改变 / At a glance

| 方面 | 上游原版 | Y900 / 本 fork |
| --- | --- | --- |
| 触屏手势 | 无边缘/多指组合手势 | 触摸屏边缘滑动、3 指点击最大化列、4 指点击切换概览、3 指 hold 移动列/工作区，配合 Dux 手势 OSD；配置由 Dux Settings 生成 |
| 窗口动画/预览 | 基础开关动画 | Genie/OpenMorph 开/关/最小化动画、启动占位/launch hint、Recent Windows 缩略图切换器（Workspace / Output / All 范围） |
| 旋转/HDR | 手动配置 | 整屏旋转（`niri msg output transform`）与 HDR/SDR 状态同步；3× 平板适配 |
| 输入 | 基础 touch | 触摸/笔/键盘一致输入、text-input-v3 重触、touch-stream 取消/锁存、拖动取消 |
| 显示/截图 | 基础 | 半分辨率实时模糊、原生最小化、截图/录屏隔离（block-out-from）、旧帧读取防护 |
| 设备适配 | — | Y900 3× 3840×2560 @120 双 DSI，包名 `niri-dux-touch` |

### GIF 演示 / Demos

| 功能 | 演示 |
| --- | --- |
| 触屏手势（3 指最大化列 / 边缘列左移） | ![Touch gestures](docs/assets/y900/demo-touch-gestures.gif) |
| 窗口打开/关闭动画 | ![Window animations](docs/assets/y900/demo-window-animations.gif) |
| Recent Windows 缩略图切换器（切到 Workspace 范围） | ![Recent windows previews](docs/assets/y900/demo-window-previews.gif) |
| 整屏旋转（0°/90°/180°/270°） | ![Screen rotation](docs/assets/y900/demo-rotation.gif) |

---

<h1 align="center"><img alt="niri" src="https://github.com/user-attachments/assets/07d05cd0-d5dc-4a28-9a35-51bae8f119a0"></h1>
<p align="center">A scrollable-tiling Wayland compositor.</p>
<p align="center">
    <a href="https://matrix.to/#/#niri:matrix.org"><img alt="Matrix" src="https://img.shields.io/badge/matrix-%23niri-blue?logo=matrix"></a>
    <a href="https://github.com/niri-wm/niri/blob/main/LICENSE"><img alt="GitHub License" src="https://img.shields.io/github/license/niri-wm/niri"></a>
    <a href="https://github.com/niri-wm/niri/releases"><img alt="GitHub Release" src="https://img.shields.io/github/v/release/niri-wm/niri?logo=github"></a>
</p>

<p align="center">
    <a href="https://niri-wm.github.io/niri/Getting-Started.html">Getting Started</a> | <a href="https://niri-wm.github.io/niri/Configuration%3A-Introduction.html">Configuration</a> | <a href="https://github.com/niri-wm/niri/discussions/325">Setup&nbsp;Showcase</a>
</p>

<img width="1280" height="720" alt="niri with a few windows open" src="https://github.com/user-attachments/assets/dea5909e-1859-4aaa-9d88-d37f9663e00b" />

The [desktop fork](https://github.com/KIDult2226/desktop-env-forks) pairs touch gestures, rotation and launch animations with Dux Shell. A moving finger keeps the surface chosen at touch-down; drag-and-drop still tracks the target under the finger. Mouse and keyboard remain available alongside touch.

When a compositor gesture takes over a touch sequence, the client now receives cancellation rather than a synthetic release. Sliding up from a Dock icon opens the overview without also launching the application. An ordinary tap still reaches the icon.

Enable `touch-resize-handles` in the `layout` block for corner grips. Drag a grip horizontally to adjust the window width without changing its height. A tap still goes to the application.

With the paired Dux Shell, a launch from the Dock opens the window from the icon and closes it back along the same path. A slow application can claim its own launch origin even when it supplies the app ID with its first frame. Other applications do not consume that hint. Launches inside the window bounds keep the expanding rectangle. A short tap or primary click in an active text-input surface can request the on-screen keyboard again after dismissal; dragging and multi-touch do not request it.

For SDR displays, `max-bpc 10` without `hdr` requests a 10-bit ARGB buffer when the output is created. This does not enable HDR. Unsupported formats fall back to 8-bit. Reloading a configuration alone does not recreate a running output.

HDR is opt-in. Normal HDR output requires PQ display metadata, BT.2020 RGB signalling and a renderable 10-bit or wider scanout format. A rejected HDR transition keeps SDR composition; returning to SDR restores the client gamma ramp after the flip. These checks do not add HDR support to a panel driver.

During login, niri now tests scanout formats on the same output instead of switching the panel off between candidates. This keeps the Y900 display running when switching from the 8-bit greeter to a 10-bit desktop. It does not change system suspend or panel wake-up.

## About

Windows are arranged in columns on an infinite strip going to the right.
Opening a new window never causes existing windows to resize.

Every monitor has its own separate window strip.
Windows can never "overflow" onto an adjacent monitor.

Workspaces are dynamic and arranged vertically.
Every monitor has an independent set of workspaces, and there's always one empty workspace present all the way down.

The workspace arrangement is preserved across disconnecting and connecting monitors where it makes sense.
When a monitor disconnects, its workspaces will move to another monitor, but upon reconnection they will move back to the original monitor.

## Features

- Built from the ground up for scrollable tiling
- [Dynamic workspaces](https://niri-wm.github.io/niri/Workspaces.html) like in GNOME
- An [Overview](https://github.com/user-attachments/assets/379a5d1f-acdb-4c11-b36c-e85fd91f0995) that zooms out workspaces and windows
- Built-in screenshot UI
- Monitor and window screencasting through xdg-desktop-portal-gnome
    - You can [block out](https://niri-wm.github.io/niri/Configuration%3A-Window-Rules.html#block-out-from) sensitive windows from screencasts
    - [Dynamic cast target](https://niri-wm.github.io/niri/Screencasting.html#dynamic-screencast-target) that can change what it shows on the go
- [Touchpad](https://github.com/niri-wm/niri/assets/1794388/946a910e-9bec-4cd1-a923-4a9421707515) and [mouse](https://github.com/niri-wm/niri/assets/1794388/8464e65d-4bf2-44fa-8c8e-5883355bd000) gestures
- Group windows into [tabs](https://niri-wm.github.io/niri/Tabs.html)
- Configurable layout: gaps, borders, struts, window sizes
- [Gradient borders](https://niri-wm.github.io/niri/Configuration%3A-Layout.html#gradients) with Oklab and Oklch support
- [Background blur](https://niri-wm.github.io/niri/Window-Effects.html) for windows and layer-shell surfaces
- [Animations](https://github.com/niri-wm/niri/assets/1794388/ce178da2-af9e-4c51-876f-8709c241d95e) with support for [custom shaders](https://github.com/niri-wm/niri/assets/1794388/27a238d6-0a22-4692-b794-30dc7a626fad)
- Live-reloading config
- Works with [screen readers](https://niri-wm.github.io/niri/Accessibility.html)

## Video Demo

https://github.com/niri-wm/niri/assets/1794388/bce834b0-f205-434e-a027-b373495f9729

Also check out these videos that showcase a lot of the niri functionality:

- [Niri Is My New Favorite Wayland Compositor](https://www.youtube.com/watch?v=DeYx2exm04M) by Brodie Robertson
- [How Is niri This Good? Live Demo + Config](https://www.youtube.com/watch?v=7XmD5UyyhZQ) by Nick Janetakis

## Status

Niri is stable for day-to-day use and does most things expected of a Wayland compositor.
Many people are daily-driving niri, and are happy to help in our [Matrix channel].

Give it a try!
Follow the instructions on the [Getting Started](https://niri-wm.github.io/niri/Getting-Started.html) page.
Grab a desktop shell like [Dux Modular Shell] or [Noctalia] (or build a more traditional setup): niri by itself is not a complete desktop environment.
Also check out [awesome-niri], a list of niri-related links and projects.

Here are some points you may have questions about:

- **Multi-monitor**: yes, a core part of the design from the very start. Mixed DPI works.
- **Fractional scaling**: yes, plus all niri UI stays pixel-perfect.
- **NVIDIA**: seems to work fine.
- **Floating windows**: yes, starting from niri 25.01.
- **Input devices**: niri supports tablets, touchpads, and touchscreens.
You can map the tablet to a specific monitor, or use [OpenTabletDriver].
This fork also handles touchscreen gestures. A wake confirmation on an already active display no longer interrupts a tap or drag. Nested sessions deliver touch presses and releases in separate frames.
- **Wlr protocols**: yes, we have most of the important ones like layer-shell, gamma-control, screencopy.
You can check on [wayland.app](https://wayland.app) at the bottom of each protocol's page.
- **Performance**: while I run niri on beefy machines, I try to stay conscious of performance.
I've seen someone use it fine on an Eee PC 900 from 2008, of all things.
- **Xwayland**: [integrated](https://niri-wm.github.io/niri/Xwayland.html#using-xwayland-satellite) via xwayland-satellite starting from niri 25.08.

## Media

[niri: Making a Wayland compositor in Rust](https://youtu.be/Kmz8ODolnDg?list=PLRdS-n5seLRqrmWDQY4KDqtRMfIwU0U3T) · *December 2024*

My talk from the 2024 Moscow RustCon about niri, and how I do randomized property testing and profiling, and measure input latency.
The talk is in Russian, but I prepared full English subtitles that you can find in YouTube's subtitle language selector.

[An interview with Ivan, the developer behind Niri](https://www.trommelspeicher.de/podcast/special_the_developer_behind_niri) · *June 2025*

An interview by a German tech podcast Das Triumvirat (in English).
We talk about niri development and history, and my experience building and maintaining niri.

[A tour of the niri scrolling-tiling Wayland compositor](https://lwn.net/Articles/1025866/) · *July 2025*

An LWN article with a nice overview and introduction to niri.

[How to test a Wayland compositor?](https://youtu.be/w44fYK5z418?list=PLK4NE4dSsLlw) · *October 2026*

My talk about some testing techniques used in niri: property-based tests, snapshot tests, client-server tests.
The first half overlaps with my RustCon talk, the second half is new.
The talk is in Russian, but I prepared full English subtitles that you can find in YouTube's subtitle language selector.

## Contributing

If you'd like to help with niri, there are plenty of both coding- and non-coding-related ways to do so.
See [CONTRIBUTING.md](https://github.com/niri-wm/niri/blob/main/CONTRIBUTING.md) for an overview.

## Inspiration

Niri is heavily inspired by [PaperWM] which implements scrollable tiling on top of GNOME Shell.

One of the reasons that prompted me to try writing my own compositor is being able to properly separate the monitors.
Being a GNOME Shell extension, PaperWM has to work against Shell's global window coordinate space to prevent windows from overflowing.

## Tile Scrollably Elsewhere

Here are some other projects which implement a similar workflow:

- [PaperWM]: scrollable tiling on top of GNOME Shell.
- [karousel]: scrollable tiling on top of KDE.
- [scroll](https://github.com/dawsers/scroll) and [papersway]: scrollable tiling on top of sway/i3.
- [Hyprland](https://wiki.hypr.land/Configuring/Layouts/Scrolling-Layout/), [mango](https://mangowm.github.io/docs/wm/window-management/layouts#scroller-layout), [Umbriel](https://docs.noctalia.dev/umbriel/layout-scrolling/) have built-in scrolling layouts.
- [Paneru] and [PaperWM.spoon]: scrollable tiling on top of macOS.

## Contact

Our main communication channel is a Matrix chat, feel free to join and ask a question: https://matrix.to/#/#niri:matrix.org

We also have a community Discord server: https://discord.gg/vT8Sfjy7sx

[PaperWM]: https://github.com/paperwm/PaperWM
[waybar]: https://github.com/Alexays/Waybar
[fuzzel]: https://codeberg.org/dnkl/fuzzel
[awesome-niri]: https://github.com/niri-wm/awesome-niri
[karousel]: https://github.com/peterfajdiga/karousel
[papersway]: https://spwhitton.name/tech/code/papersway/
[Paneru]: https://github.com/karinushka/paneru
[PaperWM.spoon]: https://github.com/mogenson/PaperWM.spoon
[Matrix channel]: https://matrix.to/#/#niri:matrix.org
[OpenTabletDriver]: https://opentabletdriver.net/
[Dux Modular Shell]: https://duxlabs.dev/
[Noctalia]: https://noctalia.dev/
