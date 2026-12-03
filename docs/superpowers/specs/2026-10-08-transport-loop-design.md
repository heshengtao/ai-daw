# 循环播放按钮 — 设计文档

- 日期：2026-10-08
- 状态：**已完成（2026-10-10 校准；2026-11-30 重做回卷路径）**（`SetLoop` / `SharedTransport.looping` /
  底栏按钮 / i18n 均已落地；回卷改成块内采样级切换 + 跨过循环点的音补发，见 §3.3）
- 主题：底栏新增「循环」按钮；开启后播到工程结尾**无缝**回到起点继续播放

## 1. 背景

当前传输到工程结尾就**暂停**（`crates/engine/src/realtime.rs` 的音频回调里那段
「`position >= end_frame` → `Pause`」策略，注释写着「宿主策略：播放到工程结尾即暂停」）。
离线试听模式（`src/stores/transport.ts` 的 `<audio>`）到结尾则 `ended` → 停止并归零。

新手拿着一个 8 小节的 loop 想反复听，现在每次都要手动按播放。需要一个「循环」开关。

## 2. 目标与非目标

**目标**

- 底栏有一个**循环**按钮（MD3 图标按钮，有 `on` 状态）。
- 开启后：播到工程结尾**无缝**回到起点继续播放（中间没有静音间隙）。
- 实时播放与离线试听（浏览器预览）两种模式行为一致。

**非目标**

- 不做「循环区间 / in-out 点」——本期循环范围就是**整首工程内容**（第 0 拍 → 最后片段结束）。
- 循环开关**不写入工程、不持久化**（属于运行时传输状态，和播放位置同类）。
- 不做循环次数的预渲染/无缝拼接 DSP（真实音频的拼接点若有波形跳变本来就会有咔哒声，那是素材问题）。

## 3. 引擎改动

### 3.1 `TransportCommand`

`crates/engine/src/transport.rs` 新增：

```rust
/// 开关循环播放。属于运行时传输状态，不写入工程。
SetLoop(bool),
```

### 3.2 `Player`

- 新增字段 `looping: bool`（默认 `false`）与 `pub fn is_looping(&self) -> bool`。
- `apply_command` 处理 `TransportCommand::SetLoop(on) => self.looping = on`。
- **`Player` 自身仍然不会自动停止或自动回卷**（保持现有契约，离线渲染不受影响）；循环的「到点回到起点」由宿主执行（见 3.3）。

### 3.3 实时宿主策略（`realtime.rs`）

回卷在**同一块音频里**完成（`RenderCore::render`）：块长取「设备块 / 剩下的帧 / 到边界还有几帧」
的最小值，走到边界就执行结尾策略并**继续填这一块**。

- 开循环 → `Seek { frame: loop_start }`（保持播放，接着填）；不循环 → `Pause`（位置精确停在边界，其余帧静音）。
- 因此接缝是**采样级精确**的：既不会把边界之后的内容多放出来（接缝处多一跳 / 漏音），
  也不会留下块长的空档（停顿）。2026-11-30 之前是「先渲完整块 → 再判断边界 → Seek」，
  边界之后最多一整块的内容会被放出来再硬切。
- `Seek` 会重置各插件（清空悬挂声部），并**补发跨过新播放头的音**（`Player::fill_chase`）：
  起点在新的播放头之前、还没收尾的音在新位置的第 0 帧重新起音。没有这一步，它们的
  `NoteOn` 已经算「过去」（事件游标只认 `frame >= 位置` 的事件），循环之后那个音**每一圈**
  都不会响——听感就是「循环播放时开头的第一个音听不到」。
- 跨度的配对在构造播放器时一次算完（`note_spans`），补发只读表、往预分配 `chase` 里写，
  音频线程不分配。
- 前端拍 → 帧用 `floor`（`src/stores/transport.ts::beatsToFrames`），与引擎的
  `ScheduledEvents::to_frame`（`as u64`）一致；两边取整方向不同会差 1 帧，于是区间起点比
  区间内第一个音符晚一个采样，同样会把它吞掉。

### 3.4 循环状态跨重建保留（`SharedTransport` / `audio.rs`）

编辑工程会重建宿主（`AudioMessage::Load` → 重新 `start_host`），播放器随之重建。若开关只存在播放器里就会丢。做法：

- `SharedTransport` 增加 `looping: Arc<AtomicBool>`；回调里像 `position`/`playing` 一样，每块把 `player.is_looping()` 写回该原子量。
- `AudioHost::start_with` 创建 `Player` 后，用 `shared.is_looping()` 初始化它的 `looping`。
- 于是重建后开关状态自动延续。

### 3.5 状态快照

`src-tauri/src/audio.rs` 的 `TransportSnapshot` 增加 `pub loop_: bool`（JSON 名 `loop`）；`AudioEngine::snapshot()` 填入 `self.shared.is_looping()`。

## 4. Tauri 命令

- 新增 `transport_set_loop(state, on: bool) -> Result<(), String>` → `state.audio.send(TransportCommand::SetLoop(on))`，并在 `lib.rs` 的 `generate_handler!` 注册。

## 5. 前端改动

- `src/api/types.ts`：`TransportSnapshot` 增加 `loop: boolean`。
- `src/api/tauri.ts`：新增 `transportSetLoop(on)` → invoke `transport_set_loop`。
- `src/api/mock.ts`：`transport.loop` 加入快照；`transportSetLoop` 设置它；`tick()` 在到达工程结尾时若 `loop` 为真则把 `position_frames` 回绕到 0（而不是停止）。
- `src/stores/transport.ts`：
  - `loop` ref，随快照更新（`applySnapshot`）。
  - `setLoop(on)`：实时模式调用 `api.transportSetLoop`；预览模式设置 `audio.loop = on`（并让 `startPreview` 建元素时就带上该值）。
  - 预览模式的 `onended` 在 `loop` 为真时不再触发（`<audio>.loop` 本身就不会触发 `ended`）。
- `src/components/layout/BottomBar.vue`：在中间传输组里（Stop 右侧）加一个循环图标按钮（`ArrowPathIcon`），`on` 时用主色/toggle 样式；`aria-pressed` 反映状态；无内容（工程为空）时禁用。点击 → `transport.setLoop(!transport.loop)`。
- `src/i18n/zh.ts` / `en.ts`：加 `bottom.loop` / `bottom.loopLabel` / `bottom.loopOn` 等文案。

## 6. 验收标准

1. 底栏有循环按钮，开启后高亮。
2. 开启后播放到结尾会**立即**从起点继续，听不到静音间隙。
3. 关闭后行为与现在一致（到结尾暂停 / 归零）。
4. 循环开关在编辑工程（重建宿主）后仍保持。
5. 浏览器预览（离线试听）里同样能循环。
6. 区间起点**之前**起音、还没收尾的音在每一圈都要重新发声（回归：
   `realtime::tests::loop_wraps_inside_one_callback_without_dropping_the_first_note`、
   `player::tests::seek_retriggers_notes_that_straddle_the_new_position`）。

## 7. 验证方式

- Rust：`cargo test -p ai-daw-engine --features realtime`
  - `Player`：`SetLoop(true)` 后 `is_looping()`；`Seek` 不改变 `playing`；`Player` 仍不自动停止（离线渲染回归不变）；
    跨过新播放头的音补发、已收尾的音不补发。
  - `RenderCore`：块内回卷（位置精确、边界之后静音、回卷点上的音重新起音）。
- 前端：`npm run build`（`vue-tsc`）通过；浏览器预览里点循环、听见（看得见播放头）回绕。
- 手动（桌面端）：有内容时开循环播放，确认无缝；编辑工程后开关仍在。

## 8. 风险

- **循环点的咔哒声**：合成/音频在拼接点若波形不连续会有瞬态，这是素材/包络问题；回卷本身已经采样级，
  不再额外制造台阶。真要抹掉可以后续给接缝加等功率短交叉淡化（需要预渲染循环起点的一小段）。
- **边界对齐**：回卷在块内按帧精确切分（不再是块边界，也不再越界渲染）。
- **与动态 BPM 的关系**：`end_frame` 由分段计时算出（见动态 BPM/节拍 spec），循环点因此自动跟随拍号/速度分段，无需额外处理。
