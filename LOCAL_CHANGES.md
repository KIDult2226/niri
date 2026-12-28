# 本地改动说明（KIDult2226/niri）

上游：`niri-wm/niri`（原 `YaLTeR/niri`）  
完整汇总：<https://github.com/KIDult2226/desktop-env-forks>

## 工作分支

- 构建分支 [`integration/desktop`](https://github.com/KIDult2226/niri/tree/integration/desktop)，整屏旋转见 [`545cd9ec`](https://github.com/KIDult2226/niri/commit/545cd9ecadb86671289ba373cd1a52baf118dfba)。下列两个分支仅供追溯。
- `niri-local`（`fc306534`）：原生窗口最小化 + 可配置 Genie 最小化效果。
- `touch-rebase`（`33077419`）：在 `niri-local` 之上的 31 个提交，包含触摸手势补丁集和 AOSP 开窗/关窗动画。

## 目标

让 niri 在触摸屏/二合一设备上可用，并把开窗、关窗、最小化做成从触发点连续过渡的原生动画，而不是均匀缩放或纯淡入。

## 已实现

- `integration/desktop` 整合 HDR、触摸、拖动取消与 text-input-v3 编辑状态。方向改变时，合成器在一个矩形内旋转窗口、顶栏与软键盘，默认 380 ms。中途反转从屏上画面继续，按下鼠标、触摸或落笔立即完成该屏的过渡。截图与录屏使用各自的遮挡规则，不显示转屏快照。可用 `animations { screen-rotation { off; }; }` 关闭此动画。
- `83e11951`：Dock 图标在目标窗口外时由合成器做 Genie 展开与反向关闭，窗口内的起点继续用 OpenMorph。配套 Dux `a226402a` 不再同时铺开一张大卡片。可请求 10 位 SDR；这不会把 SDR 面板变成 HDR 显示器。
- 在已激活 text-input-v3 的窗口再次轻触或左击，可通过无参数 `TextInputRetapped` 重新呼出手动收起的软键盘；不切换焦点、不传入键内容。`66462f44` 固定 Smithay `d57eae74`，让嵌套矩形屏上的按下、移动和松手采用一致的坐标。真机 DRM 路径不依赖 winit。
- [`4e8da863`](https://github.com/KIDult2226/niri/commit/4e8da863ff329993dfedfd7c9a9be5c095d86d54) 在启动前设置 `NIRI_HALF_RES_LIVE_BLUR=1` 可用半分辨率中间图处理较强的实时模糊。应用内容、截图分辨率和壁纸模糊不变；背景细纹可能略有变化。取消变量后下次启动恢复。同步 Smithay `4d8e9d9a` 修复截图后旧帧和放大串色。
- 原生窗口最小化与 Genie 最小化：`b61ac603`、`30f3d947`、`5c222b99`、`47212ed5`、`99bf0d8f`、`67660c1b`、`fc306534`。
- xdg / 输入法弹窗几何动画：`animations { popup { ... } }`（默认 180 ms ease-out-cubic，受 `animations.off`/`slowdown` 控制）。位置做补间，尺寸变化通过裁切露出目标内容而不拉伸 surface 纹理，字形/Emoji 不变形（缩小则直接采用新尺寸）；不触发客户端 resize 或离屏重建；窗口和 layer-shell 的弹窗共用同一路径。焦点边框/焦点环颜色在 160 ms 内平滑过渡，不增加离屏层。
- 实时模糊 ROI：仅收窄中间层写入范围，保留原采样网格与精度；`background_effect` 全尺寸模糊路径在全屏透明层（如原生键盘）上不再处理未使用区域。与 `NIRI_HALF_RES_LIVE_BLUR=1` 的半分辨率中间图兼容：ROI 按实际模糊纹理尺寸映射，不再被全尺寸尺寸相等检查跳过；framebuffer 捕获 blit 也收窄到首级模糊所需的 ROI，避免每帧整屏拷贝。
- 拖拽通知中转站：`WaylandDndGrabHandler::dnd_requested` 对非 Dux Shell 的 Wayland 拖拽源异步调用 `dms ipc call transferShelf dragBegin`，在 `DndGrabHandler::dropped`/`cancelled` 调用 `dragEnd`，覆盖 Chromium/Thorium、Electron、Flutter/GTK 与 `xwayland-satellite` 转发的 X11 拖拽；Dux Shell 自身拖拽仍由其自行通知，避免重复显示边缘待命。
- 触摸手势（GGEZUS 原作，本机 rebase/适配）：单指边缘/角落滑动、点击、3/4 指离散滑动、hold-swipe 移动窗口、横向列宽调整、触摸流归属/闩锁、触摸点可视化、配置/文档/测试。
- 开窗/关窗动画：从最近一次指针按下的位置长出窗口（`b71ce6de`）、Genie 与容器变形两条路径（`dfd4499f`）、关闭反向折回（`4340f6dc`）、Dux 占位 + niri initial configure 预测目标（`5b071fd3`、`db1d4f4b`）、对称二维 AOSP OpenMorph（`ecd6ca23`、`33077419`）。

## 验证

- x86_64：`cargo test -p niri --lib -- screen_rotation::` 覆盖 90°、180°、270°、中途反转、缩放、输入、锁屏与截图遮挡。另在隔离的 Wayland 会话验证 Dux、GTK 4 和虚拟键盘一起旋转。
- Y900，1536×1024 逻辑分辨率，2.5 倍缩放，隔离 Wayland 会话：分别用合成触点和鼠标验证 Dock 开关动画、关闭动效和 GTK 同窗重触。键盘自身的按键没有触发重开，测试编辑窗没有失焦。
- 两种模糊模式各通过 45 项渲染和动画测试，3 项忽略；在 2.5 倍缩放下检查连续截图之间背景是否跟随色块移动、两侧边缘是否串色。Y900 已确认 3840×2560@120 Hz，冷启动有加速度读数，四个方向的模拟触点通过 Qt 回读。
- 历史安装记录：`niri-edge-touch-git 26.04.r389.g33077419-1` 对应 `touch-rebase`，不包含整屏旋转。
- 仓库内 `egl_export_open_origin_sequence` headless 测试覆盖开窗起点、关窗回原点、Genie bbox 与 morph 矩形（该系列在 r383 验证过；r389 未重跑 headless 套件）。

## TODO

- Y900 实测物理转动过程中的笔坐标、HDR 面板与外接屏；对比实际合成帧间隔，不能用面板刷新率代替。
- 多 output 下用真实点击验证 Dux 启动占位；合成指针定位不可靠。
- 把手势补丁集与动画系列拆成上游可评审的 PR。
- `niri-local` 基线是 2026-11-06，后续修改前先 rebase 到当前上游。

## 复现

```bash
git clone -b integration/desktop https://github.com/KIDult2226/niri.git
```

## Frame-budget uclamp 与 LPM bias（2026-12-28）

- 合成器在每次渲染前/后根据是否有排队重绘或进行中的动画，为自身线程设置 `sched_setattr(SCHED_FLAG_UTIL_CLAMP_MIN)`：活跃帧 `NIRI_FRAME_UCLAMP_ACTIVE`（默认 300），渲染耗时超过刷新预算 70% 或 6ms 时提高到 `NIRI_FRAME_UCLAMP_RISK`（默认 400）；静止时立即归 0。可在环境变量中覆盖或设 `NIRI_LPM_BIAS=0` 关闭 LPM bias 通知。
- 活跃渲染期间按不超过 4ms 间隔向 `/run/y900-lpm-bias/sock` 发送小数据报，配合 y900-porting-services 的 `y900-lpm-bias` root helper 在短尾窗（默认 50ms）内保持 10us `/dev/cpu_dma_latency` 约束，静止即释放恢复整簇 `cluster-sleep-0`。
