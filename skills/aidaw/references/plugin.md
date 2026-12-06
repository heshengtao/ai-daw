# 域：乐器与效果器（plugin）

**两步走，别一次倒光**：

1. `list_plugins` —— **只看描述**：分类、一句话音色、推荐分工与建议音域。**不带参数、不带预设**。
2. `describe_plugin` —— **只看一件**：这件插件的**全部音色参数**（id / 名称 / 范围 / 默认值）+
   它的**用户预设**（名字 + 参数快照）。

插件名通常只是型号（`JC303`、`KR-106`），名字里没有「贝斯」「铺底」这些信息。所以**挑音色前先调
`list_plugins`，确定要用哪一件之后再 `describe_plugin`**——不要反过来，更不要凭名字猜。

**目录里没有合适的？先搜「可下载」，再考虑自己做一个**。不要硬凑音色，也不要凭名字猜插件：

1. `list_plugins(query=...)` / `find_instrument(query=...)` 确认本机与内置确实没有。
2. `search_plugin_store(query=..., kind=...)` 搜**插件管理器**里的可下载插件（中英文都行）。
   返回 `matches`（slug / 名称 / 作者 / 介绍 / 是否已装 / 格式 / 体积 / 匹配理由）与
   `alternatives`（不下载也能用的本机或内置方案）。
3. **把选项摆给用户**：说明候选是什么、多大、什么格式、是否已验证，以及不下载有哪些替代方案。
   **不要自己下载或安装。**
4. 用户明确同意后，才可调用 `install_plugin(slug, confirm=true)`（高风险，Harness 可能再弹一次审批）；
   **若 `matches[].needs_acknowledgement=true`**（下载源是第三方域名，`download_host` 里写着是哪个，
   例如 `ci.helio.fm`、`discodsp.com`），必须先把那个域名原样告诉用户，用户同意后
   再带上 `acknowledged_host="那个域名"`——不带或写错，后端会直接拒绝下载。
   或者让用户打开「插件管理器 → 可下载」自己点（界面会先亮出域名再让他确认）。装完会自动重扫，
   再用 `list_plugins` / `describe_plugin`。
5. 用户既不想装、替代方案也不够用时，再提议做一个 CLAP（Rust + nih-plug 最快），
   按 `clap-plugin-dev.md` 施工，打完包 `rescan_plugins` 就能像普通插件一样挂轨、调参、保存、导出。

> **安全边界**：`search_plugin_store` 是只读的；`install_plugin` 会真的从互联网下载并解压可执行插件。
> 只有用户在当前对话中明确说「装吧 / 可以下载」时才允许调用，且必须 `confirm=true`。

## 用户 SoundFont 音色库（SF2 / SF3）

内置采样乐器是固定的 18 件。**用户自己的 `.sf2` / `.sf3`** 走另一条路——它不是插件，是采样数据：

1. `list_soundfonts` —— 看本机已导入的库、每库多少预设、每个预设的插件 id
   （形如 `sf2.user.<库 id>.<bank>.<program>`）。**挑音色前先看这里**。
2. `import_soundfont(path=..., name=...)` —— 导入用户本机的一个文件：复制进托管目录、算哈希、
   解析出全部预设。几百 MB 的库要几秒。**不动网络**。
3. `search_soundfont_store(query=...)` —— 搜在线索引（`ai-daw-soundfont-registry`）：
   名称 / 许可 / 体积 / 能否一键装 / 不能装的原因（例如只提供 7z 包或只有下载页）。
   **只读，不下载。**
4. `install_soundfont(slug=..., confirm=true)` —— **高风险**：联网下载几十到几百 MB。

> **安全边界**：`install_soundfont` 会真的联网。只有用户明确同意后才可调用，且必须 `confirm=true`；
> 说明时一并告诉用户**许可**（NC / ND 系列仅限非商业使用）与体积。
> 索引里 `installable=false` 的条目（只提供下载页的库）**不要硬装**——把 URL 给用户，让他在浏览器下载。

一个库会展开成几十上百个音色条目，所以「换音色」时用 `set_track_instrument(track, plugin_id)`
传的是**具体预设的 id**，不是库本身。
> 永远不要为了「省事」自动安装，也不要把安装说成已经完成——没调用工具就是没装。

| 工具 | 参数 | 说明 |
| --- | --- | --- |
| `list_plugins` | `kind?`,`query?` | 全部可用乐器/效果器（内置 + 本机 VST3/CLAP），**只给描述**。`kind` = `instrument` / `effect` / `all`；`query` 按名字/厂商/分类/描述/标签过滤。 |
| `rescan_plugins` | — | 重新扫描本机插件目录（装完新插件后调用）。较慢。 |
| `search_plugin_store` | `query`,`kind?`,`limit?` | 搜**可下载**插件（注册表），返回候选 + 不下载的替代方案。**只读，不下载**。 |
| `install_plugin` | `slug`,`confirm`,`acknowledged_host?` | **高风险**：下载并安装注册表插件。必须用户明确同意且 `confirm=true`；**第三方下载域名**（`needs_acknowledgement=true`）还要把用户看过的域名传进 `acknowledged_host`，否则会被拒绝。 |
| `describe_plugin` | `plugin_id`,`query?`,`max_params?` | 单件的全部音色参数（含 `unit`、`step_count`、`value_labels`、`group`、`is_bypass`）+ 用户预设 + 用法提示。`query` 只在**这一件**内部缩小范围；MIDI CC 映射这类管道参数不返回（用 `param_hidden` 报个数）。 |
| `format_plugin_param` | `track`,`param`,`value`,`effect?` | 查询实时实例的参数显示文本（如 `"1.20 kHz"` / `"-6.0 dB"` / `"4:1"`），用于确认归一化值对应的真实工程量。 |
| `list_factory_presets` | `track`,`effect?` | 列出第三方 VST3 / CLAP / AU 插件实例自带的出厂预设索引与名称。 |
| `load_factory_preset` | `track`,`index`,`effect?` | 加载第三方插件的指定出厂预设，并把快照回写工程（可撤销）。 |
| `list_preset_files` | `query?`,`plugin_id?`,`dir?`,`limit?` | 扫描本地 `.vstpreset` / `.nksf` 预设文件以及 Native Instruments 内容库（`.nki` / `.nkm` / `.nkl`）。 |
| `load_preset_file` | `path`,`track?`,`effect_index?`,`master?` | 解析并加载 `.vstpreset` 或 `.nksf` 二进制状态块到插件实例（无界面直读）。 |
| `open_plugin_window` / `close_plugin_window` | `track`,`effect_index?` | 打开或关闭插件原生界面窗口（关闭前自动抓回内部状态）。 |
| `capture_plugin_window` | `track`,`effect_index?`,`path?`,`quality?`,`include_base64?` | 截取插件原生窗口为 JPEG，供视觉定位库浏览器/控件坐标。 |
| `interact_plugin_window` | `track`,`action`,`x?`,`y?`,`delta?`,`text?`,`key?`,`file_path?`,`wait_ms?` | 发送局部坐标点击/双击/右键/滚轮、Unicode 文本、按键或 `drop_file` 拖放，并返回 `state_bytes` 变化。 |
| `sync_plugin_state` | `track`,`effect_index?`,`wait_stable_ms?` | 轮询等待插件加载稳定后同步二进制状态回工程，再配合 `save_sound_memory` 永久缓存。 |
| `list_synth_presets` | `category?`,`query?` | **内置合成器的 36 条出厂音色**：id / 中文名 / 分类 / 描述 / 完整参数补丁。捏音色从它开始，不用猜。 |
| `set_track_instrument` | `track`,`plugin_id` | 挂/换乐器；`plugin_id` 可以是 id 或名字（`JC303`）。回执里会说明这件乐器是什么、建议怎么用。 |
| `set_param` | `track`,`param`,`value` | 调**一个**乐器参数（`param` 用 `describe_plugin` 查）。 |
| `set_params` | `track`,`params`,`reset?` | **一次写入整组**乐器参数（一个撤销步）；`reset: true` 先复位到默认再写。捏音色/切音色用它，不要循环 `set_param`。 |
| `preview_synth` | `params`,`reset?`,`track?`,`note?`,`duration_ms?` | 离线试听**内置乐器**：渲染一个音，返回响度 + 音色指纹（频谱重心 / 平坦度 / 波峰因数 / 分段能量）与生效后的完整参数。不写工程。 |
| `add_effect` | `track`,`plugin_id` | 效果器追加到链尾（id 或名字）。 |
| `remove_effect` | `track`,`index` | 移除效果链上第 `index` 个（0 起，链头是 0）。 |
| `move_effect` | `track`,`from`,`to` | 调整效果器在链中的顺序（0 起）。 |
| `set_effect_param` | `track`,`index`,`param`,`value` | 调**一个**效果器参数（`param` 用 `describe_plugin` 查）。 |
| `set_effect_params` | `track`,`index`,`params` | **一次写入**一个效果器的整组参数（一个撤销步）——调混响/延迟/压缩的主入口。 |
| `set_effect_enabled` | `track`,`index`,`enabled` | 开关轨道效果器旁通（不删除参数与侧链连线）。 |
| `set_effect_sidechain` | `track`,`index`,`source_track?` | 为效果器指定外置侧链触发源轨（支持 `builtin.compressor` 及带多输入总线/辅助端口的 VST3 / CLAP / AU 压缩器/动态插件）；`null` 清除。 |
| `add_master_effect` / `remove_master_effect` / `move_master_effect` / `set_master_effect_param` / `set_master_effect_params` / `set_master_effect_enabled` / `set_master_effect_sidechain` | `plugin_id` / `index` / `params` / `enabled` / `source_track` | **主总线效果链管理**：在总加之后、Master 推子之前挂接参数 EQ / 总线压缩 / 真峰值限幅器等。 |
| `apply_preset` | `track`,`params`,`effects` | 一次写整组乐器参数 + 整条效果链（`effects` 是**替换**，不是追加）。 |
| `list_presets` | — | 全部**用户预设**（跨工程）：id / 名字 / 归属插件 / 参数快照。 |
| `save_preset` | `name`,`plugin_id`,`params` | 把一组参数快照存成新的用户预设。 |
| `update_preset` | `id`,`name`,`params` | 覆盖一条用户预设（参数快照整体替换）。 |
| `delete_preset` | `id` | 删除一条用户预设。 |

**预设怎么用**：`describe_plugin` 返回的 `presets.items[].params` 就是「这条音色怎么调」，
可以原样喂给 `set_params(track, params, reset=true)` 复用；`id` 只用于引用，不能直接当 `preset_id` 传。
只有确实要**连效果链一起换**时才用 `apply_preset`——它的 `effects` 是整体替换，不传会清空现有链。

**目录里每条的含义**

- `category`：用途分类（`bass` / `drums` / `reverb` / `dynamics` …），`description` 是这件东西的性格与用法。
- `roles`：适合的编曲分工（与 `set_track_meta` 的 `role` 同一套词：`bass` / `chords` / `lead` / `pad` / `drums` / `fx`）。
- `pitch_range`：建议写作音域（MIDI 音高）。**乐器挂上后建议用 `set_track_meta` 写进轨道**，之后
  `fit_notes_to_range` 不给参数时会照它折返。
- `mono: true`：单音乐器——**同一时刻只发一个音，不要叠和弦**（叠了会被抢占或吞掉）。

**几个常见误区**

- 名字里没有分类：`JC303` 是 TB-303 克隆（**单音酸性贝斯**），不是「一台普通合成器」；`KR-106` 是
  Juno-106 克隆（复音，pad / 贝斯 / 主音）；`RdPiano` 是 Rhodes 电钢。这类判断交给 `list_plugins`。
- 「未收录」不是错误：外部插件没被收录时，描述会明说「未收录具体型号」并给出类别兜底。这时用
  `describe_plugin` 看参数表，或挂上后 `analyze_project` 确认听感——**不要自己补一个音色描述**。
- 内置合成器只有一个：`builtin.synth`。界面上的 36 条音色是它的参数补丁，用 `set_params(track, params, reset=true)` 调出；
  MCP 侧先 `list_synth_presets` 取完整参数，或直接读界面选中后的 `track.instrument.params`；
  `builtin.synth.lead/.bass/.drums/.strings/.pad` 是老 id，仍可直接挂。
- **捏音色的完整知识在 `sound-design.md`**：参数的实际映射（cutoff 是归一值不是 Hz）、预听指标怎么读、
  各风格配方、以及这台合成器做不到的事（没有调制矩阵 / 波表 / 真正的每副本立体声 unison）。
  调音色前先 `aidaw_help("sound-design")`，不要靠猜。
- **内置采样乐器**（随包内嵌，立即可用，不需要扫描/安装）：

  | id | 名称 | 特点 | 建议音域 |
  | --- | --- | --- | --- |
  | `builtin.piano` | 原声钢琴 | FreePats Upright Piano KW · SF3 · mono | 21–108 |
  | `builtin.nylon_guitar` | 尼龙弦木吉他 | Spanish classical guitar · SF3 · 48 半音采样 | 40–88 |
  | `builtin.electric_guitar` | 电吉他（清音） | FSBS clean · SF3 · 13 键位采样 | 35–86 |
  | `builtin.bass` | 指弹贝斯 | Finger Bass YR · SF3 · 12 半音采样 | 28–48 |
  | `builtin.drums` | 原声鼓组 | MuldjordKit lite · SF2 · **GM 35–59** · 3 层力度 | 35–59 |
  | `builtin.strings` | 弦乐群奏 | Florestan Strings · SF3 · 真实录音合奏 | 28–100 |
  | `builtin.slow_strings` | 慢弦乐 | Florestan Strings 的 Slow 预设 · SF3 | 28–100 |
  | `builtin.violin` | 小提琴 | Florestan String Quartet · SF3 · program 40 | 55–100 |
  | `builtin.viola` | 中提琴 | Florestan String Quartet · SF3 · program 41 | 48–88 |
  | `builtin.cello` | 大提琴 | Florestan String Quartet · SF3 · program 42 | 36–81 |
  | `builtin.contrabass` | 低音提琴 | Florestan String Quartet · SF3 · program 43 | 28–67 |
  | `builtin.pizzicato` | 弦乐拨奏 | Florestan Pizzicato · SF3 | 28–100 |
  | `builtin.trumpet` | 小号 | Florestan Trumpet Metallic · SF3 | 55–82 |
  | `builtin.french_horns` | 圆号齐奏 | Florestan French Horns · SF3 | 41–77 |
  | `builtin.synth_strings_1` | 合成弦乐 1 | FreePats Synth Strings 1 · SF3 | 36–96 |
  | `builtin.synth_strings_2` | 合成弦乐 2 | FreePats Synth Strings 2 · SF3 · 更厚 | 36–96 |
  | `builtin.synth_brass_1` | 合成铜管 1 | FreePats Synth Brass 1 · SF3 | 36–84 |
  | `builtin.synth_brass_2` | 合成铜管 2（DX7） | FreePats Synth Brass 2 · SF3 | 36–84 |

  采样乐器的参数只有两个：`gain`（0..4，默认按乐器校准）与 `tone`（0..1 一阶低通，1 = 旁通）。
  它们输出**单声道**（仍可复音演奏）；要宽度用 `builtin.chorus` / `builtin.reverb` / 声像。
  `builtin.drums` 是完整的原声鼓组，**直接在一轨里按 GM 音高写 kick/snare/hat/tom/cymbal**；
  `builtin.synth.drums` 只是旧的底鼓预设，不要拿它当鼓组。
  独奏弦乐（violin / viola / cello / contrabass）与小号按**单声部**写；圆号齐奏、弦乐群奏可以叠和弦。
  `builtin.strings` 的长音采样偏短，需要持续长音时用 `builtin.slow_strings` 或 `builtin.synth_strings_2`。
- 内置效果器：`builtin.delay` / `builtin.reverb` / `builtin.chorus` / `builtin.drive` / `builtin.eq`（简易两段）/ **`builtin.parametric_eq`（6 段 64-bit 参数均衡器：`hpf_on`/`hpf_freq`/`hpf_q` + `low_*` + `mid1_*` + `mid2_*` + `high_*` + `lpf_on`/`lpf_freq`/`lpf_q` + `output_db`/`mix`）** / `builtin.compressor` / `builtin.limiter`（含真峰值保护与 lookahead PDC）。
- 效果链是**有序**的：`add_effect` 追加到末尾；`apply_preset` 的 `effects` 整体替换（想保留的现有效果器
  要一并写回，否则会被清掉）。
- 插件原生界面只在桌面端点得开；MCP 侧只负责参数与状态。

## 音高表达（推弦 / 揉弦）在不同插件上的路径

- **先查能力**：`get_midi_capabilities(track)` 会列出插件声明的触后 / 复音压力 / 逐音音高 /
  MPE，以及工程里哪些表达会被降级。写表达前先看它。
- **VST3**：插件若声明 Tuning note expression，引擎走逐音表达；否则自动退化成通道弯音。
- **CLAP / AU / 内置采样乐器**：走通道弯音（MIDI 1.0）。同一轨同时有多个表达音符时，
  以「最晚起音」的音符为主；单音旋律（吉他 solo、二胡）没有这个问题。
- **MPE**：`set_track_meta(track, mpe_zone="lower", mpe_channels=15)`。宿主能逐音分通道，
  但插件自己要开 MPE 才会按 MPE 解释。
- **内置合成器**：逐音表达，复音也能各自弯曲。
- 弯音范围默认 ±2 半音；音源不是这个范围时，用 `set_track_meta(track, pitch_bend_range=<半音>)`
  改（0.01–48，支持 MPE ±48 半音）。首帧渲染/重置时播放器会自动向插件下发 RPN 0,0（及 MPE 下 Master/Member 的 RPN 0,6 + RPN 0,0），不需要重新挂乐器。
- 这些技法写在音符的 `expr` 上，不是插件参数：见 `note.md`。
- 奏法（泛音 / 闷音 / 击勾弦）优先用 `list_articulation_maps` 查随包映射库，再
  `import_articulation_map` 导入；只有库里没有时才用 `set_articulations` + `set_note_tag`
  按手册手填，不要猜键位。见 `expression.md`。
