# 本地改动说明（KIDult2226/niri）

上游：`niri-wm/niri`（原 `YaLTeR/niri`）  
完整汇总：<https://github.com/KIDult2226/desktop-env-forks>

## 工作分支

- `niri-local`（`fc306534`）：原生窗口最小化 + 可配置 Genie 最小化效果。
- `touch-rebase`（`33077419`）：在 `niri-local` 之上的 31 个提交，包含触摸手势补丁集和 AOSP 开窗/关窗动画。

## 目标

让 niri 在触摸屏/二合一设备上可用，并把开窗、关窗、最小化做成从触发点连续过渡的原生动画，而不是均匀缩放或纯淡入。

## 已实现

- 原生窗口最小化与 Genie 最小化：`b61ac603`、`30f3d947`、`5c222b99`、`47212ed5`、`99bf0d8f`、`67660c1b`、`fc306534`。
- 触摸手势（GGEZUS 原作，本机 rebase/适配）：单指边缘/角落滑动、点击、3/4 指离散滑动、hold-swipe 移动窗口、横向列宽调整、触摸流归属/闩锁、触摸点可视化、配置/文档/测试。
- 开窗/关窗动画：从最近一次指针按下的位置长出窗口（`b71ce6de`）、Genie 与容器变形两条路径（`dfd4499f`）、关闭反向折回（`4340f6dc`）、Dux 占位 + niri initial configure 预测目标（`5b071fd3`、`db1d4f4b`）、对称二维 AOSP OpenMorph（`ecd6ca23`、`33077419`）。

## 验证

- 已安装 `niri-edge-touch-git 26.04.r389.g33077419-1`，当前运行的 `niri --version` 即 `v26.04-389-g33077419`，与 `touch-rebase` 头一致。
- 仓库内 `egl_export_open_origin_sequence` headless 测试覆盖开窗起点、关窗回原点、Genie bbox 与 morph 矩形（该系列在 r383 验证过；r389 未重跑 headless 套件）。

## TODO

- 多 output 下用真实点击验证 Dux 启动占位；合成指针定位不可靠。
- niri 在 `xdg_toplevel` 初始 configure 时通过 IPC 暴露 pending geometry，Dux 才能把占位精确画到目标矩形。
- 把手势补丁集与动画系列拆成上游可评审的 PR。
- `niri-local` 基线是 2026-11-06，后续修改前先 rebase 到当前上游。

## 复现

```bash
git clone -b niri-local   https://github.com/KIDult2226/niri.git
git clone -b touch-rebase https://github.com/KIDult2226/niri.git
```
