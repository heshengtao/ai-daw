/**
 * Tauri 后端命令的类型化封装（与 `src-tauri/src/commands.rs` 一一对应）。
 * 命令名、参数名（camelCase，Tauri 会映射到 Rust 的 snake_case）必须与后端一致。
 *
 * 在浏览器里（非 Tauri）开发时回退到 `mock.ts`，方便无后端预览界面。
 */
import { invoke, listen, type UnlistenFn } from "./ipc";
import { isTauri } from "@/utils/platform";
import { mockApi, mockEnabled } from "./mock";
import type {
  HfTokenStatus,
  AgentConfig,
  AgentEvent,
  AgentProbe,
  AgentSession,
  AgentSessionSummary,
  AiModels,
  AiStatus,
  SingingArgs,
  SingingModels,
  SingingStatus,
  SvcModels,
  SvcStatus,
  SwapArgs,
  YueComposeArgs,
  YueEngineStatus,
  YueJobStatus,
  YueLora,
  ContinuableTrack,
  LyricsArgs,
  LyricsOutcome,
  TextProvider,
  TranscribeArgs,
  TranscribeOutcome,
  MidiScore,
  VoiceEntry,
  VoiceSaveArgs,
  AnalysisReport,
  AutomationPoint,
  BackendInfo,
  BackendParam,
  BackendPreference,
  RuntimeStatus,
  DiscoveredRuntime,
  RuntimeProgress,
  CatalogPlugin,
  CliStatus,
  DataDirInfo,
  DataDirProgress,
  ClipPlacement,
  ClipRef,
  FitMode,
  ForeignPlugin,
  HarmonyBar,
  HarmonyPolicy,
  HarmonyReport,
  HistoryDepths,
  HistoryState,
  ExportProgress,
  ImportProgress,
  InputDeviceInfo,
  MidiInputDeviceInfo,
  MidiInputEvent,
  OutputDeviceInfo,
  ManagerInstallRequest,
  ManagerInstalled,
  ManagerRegistry,
  ManagerProgress,
  MasterArgs,
  McpStatus,
  MeterSnapshot,
  MixerState,
  ModelProgress,
  ModelSourcePreference,
  ModelStatus,
  SourceProbe,
  Note,
  NoteEdit,
  NotePatch,
  NoteRange,
  NoteStats,
  NoteTag,
  MpeConfig,
  MidiEventAt,
  MidiEvent,
  ArticulationMapSummary,
  ArticulationSource,
  ArticulationSwitch,
  MidiCapabilities,
  OpRecord,
  OverlapReport,
  PitchRange,
  Preset,
  Project,
  ProjectHistoryEntry,
  ProxyMode,
  ProxyProbe,
  ProxyStatus,
  Section,
  Send,
  PluginScanDir,
  PluginScanStatus,
  SoundFontEntry,
  SoundfontStoreInstall,
  SoundfontStoreMatch,
  SoundMemorySummary,
  StoreNetwork,
  TransportSnapshot,
  VelocityShape,
} from "./types";

/** 引擎事件广播通道名，与后端 `state::EVENT_ENGINE` 保持一致。 */
export const EVENT_ENGINE = "engine://event";
/** 传输状态广播通道名，与后端 `state::EVENT_TRANSPORT` 保持一致。 */
export const EVENT_TRANSPORT = "engine://transport";
/** 本地 AI 状态广播通道名，与后端 `ai::EVENT_AI` 保持一致。 */
export const EVENT_AI = "engine://ai";
/** 歌声合成状态广播通道名，与后端 `singing::EVENT_SINGING` 保持一致。 */
export const EVENT_SINGING = "engine://singing";
/** 音色替换状态广播通道名，与后端 `svc::EVENT_SVC` 保持一致。 */
export const EVENT_SVC = "engine://svc";
/** MIDI 输入事件广播通道名，与后端 `midi_input::EVENT_MIDI` 保持一致。 */
export const EVENT_MIDI = "engine://midi";

/** 插件管理器进度广播通道名，与后端 `manager::EVENT_MANAGER` 保持一致。 */
export const EVENT_MANAGER = "engine://manager";
/** 模型下载进度广播通道名，与后端 `models::EVENT_MODEL` 保持一致。 */
export const EVENT_MODEL = "engine://model";
/** 音频导入解码进度广播通道名，与后端 `state::EVENT_IMPORT` 保持一致。 */
export const EVENT_IMPORT = "engine://import";/** 音频导出（渲染 + 编码）进度广播通道名，与后端 `state::EVENT_EXPORT` 保持一致。 */
export const EVENT_EXPORT = "engine://export";
/** 写歌智能体事件广播通道名，与后端 `agent::EVENT_AGENT` 保持一致。 */
export const EVENT_AGENT = "engine://agent";
/** 音色记忆库变更广播通道名，与后端 `state::EVENT_SOUND_MEMORIES` 保持一致。 */
export const EVENT_SOUND_MEMORIES = "engine://sound-memories";
/** ONNX Runtime 运行时下载进度通道名，与后端 `runtimes::EVENT_RUNTIME` 保持一致。 */
export const EVENT_RUNTIME = "engine://runtime";

/** 读取当前工程。 */
export function getProject(): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.getProject());
  return invoke<Project>("get_project");
}

/** 当前工程修订号：跨客户端同步轮询用（只返回一个数字，不拉整份工程）。 */
export function projectRevision(): Promise<number> {
  if (mockEnabled()) return Promise.resolve(0);
  return invoke<number>("project_revision");
}

// ---------------------------------------------------------------------------
// 工程与轨道
// ---------------------------------------------------------------------------

/** 新增一条轨道。 */
export function addTrack(name: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addTrack(name));
  return invoke<Project>("add_track", { name });
}

/** 删除一条轨道（含其片段与音符）。 */
export function removeTrack(track: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeTrack(track));
  return invoke<Project>("remove_track", { track });
}

/** 重命名一条轨道。 */
export function renameTrack(track: number, name: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.renameTrack(track, name));
  return invoke<Project>("rename_track", { track, name });
}

/** 为轨道设置乐器插件。 */
export function setTrackInstrument(track: number, pluginId: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setTrackInstrument(track, pluginId));
  return invoke<Project>("set_track_instrument", { track, pluginId });
}

/** 设置轨道乐器的某个参数。 */
export function setParam(track: number, param: string, value: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setParam(track, param, value));
  return invoke<Project>("set_param", { track, param, value });
}

/** 设置速度（BPM）。 */
export function setTempo(bpm: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setTempo(bpm));
  return invoke<Project>("set_tempo", { bpm });
}

/** 设置拍号；越界值由引擎归一化。 */
export function setTimeSignature(num: number, den: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setTimeSignature(num, den));
  return invoke<Project>("set_time_signature", { num, den });
}

/** 在第 beat 拍插入/更新关键点。 */
export function setKeyframe(beat: number, tempo: number, num: number, den: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setKeyframe(beat, tempo, num, den));
  return invoke<Project>("set_keyframe", { beat, tempo, num, den });
}

/** 删除第 beat 拍的关键点。 */
export function removeKeyframe(beat: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeKeyframe(beat));
  return invoke<Project>("remove_keyframe", { beat });
}

/** 新建工程（铺默认分轨模板）。`trackNames` 按模板顺序给出，用于按语言命名分轨。 */
export function newProject(trackNames?: string[], tempo?: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.newProject(trackNames, tempo));
  return invoke<Project>("new_project", { trackNames, tempo });
}

/** 重命名当前工程。 */
export function renameProject(name: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.renameProject(name));
  return invoke<Project>("rename_project", { name });
}

/** 当前工程对应的文件路径（尚未保存过时为 null）。 */
export function currentProjectPath(): Promise<string | null> {
  if (mockEnabled()) return Promise.resolve(mockApi.currentProjectPath());
  return invoke<string | null>("current_project_path");
}

/** 启动时是否从会话缓存还原了上次的工程（欢迎页据此推荐「打开上次工程」）。 */
export function sessionRestored(): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.sessionRestored());
  return invoke<boolean>("session_restored");
}

/** 把当前工程写入会话缓存（退出前 / 编辑过程中定期调用，供下次启动还原）。 */
export function cacheSession(path: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.cacheSession(path));
  return invoke<void>("cache_session", { path });
}

/** 历史工程列表（展示用元信息）。 */
export function projectHistory(): Promise<ProjectHistoryEntry[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.projectHistory());
  return invoke<ProjectHistoryEntry[]>("project_history");
}

/** 回到一份历史工程（当前工程会先被收进历史）。 */
export function restoreProjectHistory(id: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.restoreProjectHistory(id));
  return invoke<Project>("restore_project_history", { id });
}

/** 删除一份历史快照（只动历史目录，不影响磁盘上的工程文件）。 */
export function deleteProjectHistory(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.deleteProjectHistory(id));
  return invoke<void>("delete_project_history", { id });
}

/** 把启动时铺的默认分轨名改成当前语言的名字（仅当工程仍是默认模板）。 */
export function localizeStarterTracks(names: string[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.localizeStarterTracks(names));
  return invoke<Project>("localize_starter_tracks", { names });
}

// ---------------------------------------------------------------------------
// 片段与音符
// ---------------------------------------------------------------------------

/** 新增一个 MIDI 片段。 */
export function addClip(track: number, start: number, length: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addClip(track, start, length));
  return invoke<Project>("add_clip", { track, start, length });
}

/** 删除一个片段。 */
export function removeClip(track: number, clip: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeClip(track, clip));
  return invoke<Project>("remove_clip", { track, clip });
}

/** 把片段移动到新的起始拍。 */
export function moveClip(track: number, clip: number, start: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.moveClip(track, clip, start));
  return invoke<Project>("move_clip", { track, clip, start });
}

/** 批量移动片段（多选拖动）。 */
export function moveClips(items: ClipPlacement[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.moveClips(items));
  return invoke<Project>("move_clips", { items });
}

/** 改变片段长度（拍）。 */
export function resizeClip(track: number, clip: number, length: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.resizeClip(track, clip, length));
  return invoke<Project>("resize_clip", { track, clip, length });
}

/** 设置音频片段的播放速度 / 升降调（缺省 1 / 0）。 */
export function setClipRate(
  track: number,
  clip: number,
  rate: number,
  pitchSemitones: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setClipRate(track, clip, rate, pitchSemitones));
  return invoke<Project>("set_clip_rate", { track, clip, rate, pitchSemitones });
}

/** 裁剪 / 移动片段：新的起点与拍长（音频按采样率换算成读写窗口）。 */
export function trimClip(
  track: number,
  clip: number,
  start: number,
  length: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.trimClip(track, clip, start, length));
  return invoke<Project>("trim_clip", { track, clip, start, length });
}

/** 在片段中新增一个音符。 */
export function addNote(track: number, clip: number, note: Note): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addNote(track, clip, note));
  return invoke<Project>("add_note", { track, clip, note });
}

/** 改写片段内的某个音符（按片段内索引定位）。 */
export function setNote(track: number, clip: number, index: number, note: Note): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setNote(track, clip, index, note));
  return invoke<Project>("set_note", { track, clip, index, note });
}

/** 批量改写片段内的多个音符（多选拖动 / 属性面板一次改多个）。 */
export function setNotes(track: number, clip: number, entries: NoteEdit[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setNotes(track, clip, entries));
  return invoke<Project>("set_notes", { track, clip, entries });
}

/** 删除片段内的某个音符（按片段内索引定位）。 */
export function removeNote(track: number, clip: number, index: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeNote(track, clip, index));
  return invoke<Project>("remove_note", { track, clip, index });
}

/** 批量删除片段内的多个音符（框选后删除）。 */
export function removeNotes(track: number, clip: number, indices: number[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeNotes(track, clip, indices));
  return invoke<Project>("remove_notes", { track, clip, indices });
}

/** 批量删除片段（可跨轨道）。 */
export function removeClips(items: ClipRef[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeClips(items));
  return invoke<Project>("remove_clips", { items });
}

// ---------------------------------------------------------------------------
// 编曲：批量音符、律动与音域（一次调用 = 一个撤销步骤）
// ---------------------------------------------------------------------------

/** 一次写入一组音符。 */
export function addNotes(track: number, clip: number, notes: Note[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addNotes(track, clip, notes));
  return invoke<Project>("add_notes", { track, clip, notes });
}

/** 原子替换片段内的全部音符（空数组 = 清空）。 */
export function replaceNotes(track: number, clip: number, notes: Note[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.replaceNotes(track, clip, notes));
  return invoke<Project>("replace_notes", { track, clip, notes });
}

/** 按稳定 id 批量改写音符（只改给出的字段）。 */
export function updateNotes(track: number, clip: number, updates: NotePatch[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.updateNotes(track, clip, updates));
  return invoke<Project>("update_notes", { track, clip, updates });
}

/** 按稳定 id 批量删除音符。 */
export function removeNotesById(track: number, clip: number, ids: number[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeNotesById(track, clip, ids));
  return invoke<Project>("remove_notes_by_id", { track, clip, ids });
}

/** 批量移调（半音）。 */
export function transposeNotes(
  track: number,
  clip: number,
  semitones: number,
  range?: NoteRange,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.transposeNotes(track, clip, semitones, range));
  return invoke<Project>("transpose_notes", { track, clip, semitones, range: range ?? null });
}

/** 批量设置力度（固定 / 渐变 / 缩放）。 */
export function setNoteVelocity(
  track: number,
  clip: number,
  shape: VelocityShape,
  range?: NoteRange,
  beatFilter?: { grid: number; beat: number },
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setNoteVelocity(track, clip, shape, range));
  return invoke<Project>("set_note_velocity", {
    track,
    clip,
    shape,
    range: range ?? null,
    beatFilter: beatFilter ?? null,
  });
}

/** 量化：把起点吸到 grid 的整数倍。 */
export function quantizeNotes(
  track: number,
  clip: number,
  grid: number,
  strength = 1,
  range?: NoteRange,
  quantizeDuration?: boolean,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.quantizeNotes(track, clip, grid, strength, range));
  return invoke<Project>("quantize_notes", {
    track,
    clip,
    grid,
    strength,
    range: range ?? null,
    quantizeDuration: quantizeDuration ?? null,
  });
}

/** 扫弦：把**起点相同**的音符按音高依次错开（`stepMs = 0` = 回到同时发声）。 */
export function strumNotes(
  track: number,
  clip: number,
  stepMs: number,
  direction: "down" | "up" = "down",
  range?: NoteRange,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.strumNotes(track, clip));
  return invoke<Project>("strum_notes", { track, clip, stepMs, direction, range: range ?? null });
}

/** Swing：把指定子拍的第二个往后推。 */
export function applySwing(
  track: number,
  clip: number,
  subdivision = 0.5,
  ratio = 0.66,
  strength = 1,
  range?: NoteRange,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(mockApi.applySwing(track, clip, subdivision, ratio, strength, range));
  return invoke<Project>("apply_swing", {
    track,
    clip,
    subdivision,
    ratio,
    strength,
    range: range ?? null,
  });
}

/** 人性化：位置 / 力度的确定性抖动。 */
export function humanizeNotes(
  track: number,
  clip: number,
  timing = 0.02,
  velocity = 8,
  range?: NoteRange,
  seed?: number,
  minDuration?: number,
  groupByStart?: boolean,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(mockApi.humanizeNotes(track, clip, timing, velocity, range, seed));
  return invoke<Project>("humanize_notes", {
    track,
    clip,
    timing,
    velocity,
    range: range ?? null,
    seed: seed ?? null,
    minDuration: minDuration ?? null,
    groupByStart: groupByStart ?? null,
  });
}

/** 把音符收进目标音域（`fold` 八度折返 / `report` 只报告）。 */
export function fitNotesToRange(
  track: number,
  clip: number,
  minPitch: number,
  maxPitch: number,
  mode: FitMode = "fold",
  range?: NoteRange,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(mockApi.fitNotesToRange(track, clip, minPitch, maxPitch, mode, range));
  return invoke<Project>("fit_notes_to_range", {
    track,
    clip,
    minPitch,
    maxPitch,
    mode,
    range: range ?? null,
  });
}

/** 复制片段（缺省贴在原片段之后）。 */
export function duplicateClip(
  track: number,
  clip: number,
  toTrack?: number,
  start?: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.duplicateClip(track, clip, toTrack, start));
  return invoke<Project>("duplicate_clip", {
    track,
    clip,
    toTrack: toTrack ?? null,
    start: start ?? null,
  });
}

/** 合并同一轨道上的多个 MIDI 片段。 */
export function mergeClips(track: number, clips: number[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.mergeClips(track, clips));
  return invoke<Project>("merge_clips", { track, clips });
}

/** 只读：轨道的音域、密度、重叠统计。 */
export function getTrackNoteStats(track: number, clip?: number): Promise<NoteStats> {
  if (mockEnabled()) return Promise.resolve(mockApi.getTrackNoteStats(track, clip));
  return invoke<NoteStats>("get_track_note_stats", { track, clip: clip ?? null });
}

/** 只读：多条轨道之间的音区重叠与分工冲突。 */
export function analyzeTrackOverlap(tracks: number[], clip?: number): Promise<OverlapReport> {
  if (mockEnabled()) return Promise.resolve(mockApi.analyzeTrackOverlap(tracks, clip));
  return invoke<OverlapReport>("analyze_track_overlap", { tracks, clip: clip ?? null });
}

/** 只读：按小节和弦表检查和声（`bars` 缺省用工程里存的那份）。 */
export function analyzeHarmony(
  bars?: HarmonyBar[],
  tracks?: number[],
  policy?: Partial<HarmonyPolicy>,
  key?: string,
  scale?: string,
): Promise<HarmonyReport> {
  if (mockEnabled()) return Promise.resolve(mockApi.analyzeHarmony(bars, tracks));
  return invoke<HarmonyReport>("analyze_harmony", {
    bars: bars ?? null,
    tracks: tracks ?? null,
    allowExtensions: policy?.allow_extensions ?? null,
    allowApproachNotes: policy?.allow_approach_notes ?? null,
    allowNonChordToneDuration: policy?.allow_non_chord_tone_duration ?? null,
    timeTolerance: null,
    key: key ?? null,
    scale: scale ?? null,
  });
}

/** 写入工程的小节和弦表（整体替换；空数组 = 清除）。 */
export function setProjectHarmony(bars: HarmonyBar[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setProjectHarmony(bars));
  return invoke<Project>("set_project_harmony", { bars });
}

/** 写入工程的段落表（整体替换）。 */
export function setProjectSections(sections: Section[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setProjectSections(sections));
  return invoke<Project>("set_project_sections", { sections });
}

/** 设置轨道的编曲元数据（分工 / 目标音域 / 弯音范围）。 */
export function setTrackMeta(
  track: number,
  role?: string,
  pitchRange?: PitchRange,
  pitchBendRange?: number,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(mockApi.setTrackMeta(track, role, pitchRange, pitchBendRange));
  return invoke<Project>("set_track_meta", {
    track,
    role: role ?? null,
    minPitch: pitchRange?.min ?? null,
    maxPitch: pitchRange?.max ?? null,
    pitchBendRange: pitchBendRange ?? null,
  });
}

/** 设置轨道的 MPE 配置。 */
export function setMpe(
  track: number,
  config: MpeConfig | null,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMpe(track, config));
  return invoke<Project>("set_mpe", {
    track,
    zone: config?.zone ?? "off",
    channels: config?.channels ?? null,
  });
}

/** 写入 / 清除一个音符的装饰音、奏法标签（`tag = null` 表示清除）。 */
export function setNoteTag(
  track: number,
  clip: number,
  id: number,
  tag: NoteTag | null,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setNoteTag(track, clip, id, tag));
  return invoke<Project>("set_note_tag", {
    track,
    clip,
    id,
    ornament: tag?.ornament ?? null,
    articulation: tag?.articulation ?? null,
  });
}

/** 一次给多个音符写同一个奏法标签（多选切换 = 一个撤销步）。 */
export function setNoteTags(
  track: number,
  clip: number,
  ids: number[],
  tag: NoteTag | null,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setNoteTags(track, clip, ids, tag));
  return invoke<Project>("set_note_tags", {
    track,
    clip,
    ids,
    ornament: tag?.ornament ?? null,
    articulation: tag?.articulation ?? null,
  });
}

/** 整体替换轨道的通用 MIDI 事件表。 */
export function setMidiEvents(track: number, events: MidiEventAt[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMidiEvents(track, events));
  return invoke<Project>("set_midi_events", { track, events });
}

/** 整体替换轨道的奏法映射。 */
export function setArticulations(
  track: number,
  articulations: Record<string, ArticulationSwitch>,
  defaultArticulation?: string,
  source?: ArticulationSource,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(
      mockApi.setArticulations(track, articulations, defaultArticulation, source),
    );
  return invoke<Project>("set_articulations", {
    track,
    articulations,
    defaultArticulation: defaultArticulation ?? null,
    source: source ?? null,
  });
}

/** 搜索随包奏法映射库（厂商 / 产品 / patch）。 */
export function listArticulationMaps(
  query?: string,
  limit?: number,
): Promise<ArticulationMapSummary[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listArticulationMaps(query, limit));
  return invoke<ArticulationMapSummary[]>("list_articulation_maps", {
    query: query ?? null,
    limit: limit ?? null,
  });
}

/** 把映射库里的某一份映射导入轨道（替换或合并）。 */
export function importArticulationMap(
  track: number,
  id: string,
  mode: "replace" | "merge" = "replace",
  defaultArticulation?: string,
): Promise<Project> {
  if (mockEnabled())
    return Promise.resolve(mockApi.importArticulationMap(track, id, mode, defaultArticulation));
  return invoke<Project>("import_articulation_map", {
    track,
    id,
    mode,
    defaultArticulation: defaultArticulation ?? null,
  });
}

/** 读取轨道的 MIDI 能力与降级报告（会加载插件，可能需要一点时间）。 */
export function trackMidiCapabilities(track: number): Promise<MidiCapabilities> {
  if (mockEnabled())
    return Promise.resolve({
      track,
      plugin: null,
      transport: null,
      used: {},
      degraded: ["mock 模式不加载插件"],
    });
  return invoke<MidiCapabilities>("track_midi_capabilities", { track });
}

// ---------------------------------------------------------------------------
// 混音
// ---------------------------------------------------------------------------
/** 设置轨道增益（dB）。 */
export function setGain(track: number, gainDb: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setGain(track, gainDb));
  return invoke<Project>("set_gain", { track, gainDb });
}

/** 设置轨道声像（-1.0 最左，1.0 最右）。 */
export function setPan(track: number, pan: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setPan(track, pan));
  return invoke<Project>("set_pan", { track, pan });
}

/** 设置轨道静音。 */
export function setMute(track: number, mute: boolean): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMute(track, mute));
  return invoke<Project>("set_mute", { track, mute });
}

/** 设置轨道独奏。 */
export function setSolo(track: number, solo: boolean): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setSolo(track, solo));
  return invoke<Project>("set_solo", { track, solo });
}

/** 设置总输出增益（dB）。 */
export function setMasterGain(gainDb: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMasterGain(gainDb));
  return invoke<Project>("set_master_gain", { gainDb });
}

/** 设置轨道的发送列表（整体替换；空数组 = 清空）。 */
export function setSends(track: number, sends: Send[]): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setSends(track, sends));
  return invoke<Project>("set_sends", { track, sends });
}

/** 设置一条自动化车道（整体替换该参数的曲线；空 `points` = 删除）。 */
export function setAutomation(
  track: number,
  param: string,
  points: AutomationPoint[],
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setAutomation(track, param, points));
  return invoke<Project>("set_automation", { track, param, points });
}

/**
 * 实时监听用的混音预览：不写入工程、不进入撤销历史。
 * 拖动推子/声像时高频调用，松手时才发一条真正的编辑命令。
 */
export function monitorTrackMix(track: number, mix: MixerState): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("monitor_track_mix", {
    track,
    gainDb: mix.gain_db,
    pan: mix.pan,
    mute: mix.mute,
    solo: mix.solo,
  });
}

// ---------------------------------------------------------------------------
// 历史
// ---------------------------------------------------------------------------

/** 当前可撤销 / 可重做次数。 */
export function historyDepths(): Promise<HistoryDepths> {
  if (mockEnabled()) return Promise.resolve(mockApi.historyDepths());
  return invoke<HistoryDepths>("history_depths");
}

/** 撤销最后一次命令。 */
export function undo(): Promise<HistoryState> {
  if (mockEnabled()) return Promise.resolve(mockApi.undo());
  return invoke<HistoryState>("undo");
}

/** 重做上一次撤销。 */
export function redo(): Promise<HistoryState> {
  if (mockEnabled()) return Promise.resolve(mockApi.redo());
  return invoke<HistoryState>("redo");
}

/** 本次编辑会话的全部操作（含人工与 AI），按时间从旧到新。 */
export function listOperations(): Promise<OpRecord[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listOperations());
  return invoke<OpRecord[]>("ops_list");
}

/** 回撤到某条操作之前：该操作及其之后的改动都会被撤销（可以再重做回来）。 */
export function revertToOperation(id: number): Promise<HistoryState> {
  if (mockEnabled()) return Promise.resolve(mockApi.revertToOperation(id));
  return invoke<HistoryState>("ops_revert_to", { id });
}

/** 重做到某条被撤销的操作（包含该操作本身）。 */
export function reapplyToOperation(id: number): Promise<HistoryState> {
  if (mockEnabled()) return Promise.resolve(mockApi.reapplyToOperation(id));
  return invoke<HistoryState>("ops_reapply_to", { id });
}

// ---------------------------------------------------------------------------
// 传输（实时播放）
// ---------------------------------------------------------------------------

/** 读取当前传输状态。 */
export function transportStatus(): Promise<TransportSnapshot> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportStatus());
  return invoke<TransportSnapshot>("transport_status");
}

/** 开始播放。 */
export function transportPlay(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportPlay());
  return invoke<void>("transport_play");
}

/** 暂停（保留当前位置）。 */
export function transportPause(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportPause());
  return invoke<void>("transport_pause");
}

/** 停止并回到起点。 */
export function transportStop(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportStop());
  return invoke<void>("transport_stop");
}

/** 定位到指定帧。 */
export function transportSeek(frame: number): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportSeek(frame));
  return invoke<void>("transport_seek", { frame });
}

/** 开关循环播放。 */
export function transportSetLoop(on: boolean): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportSetLoop(on));
  return invoke<void>("transport_set_loop", { on });
}

/** 设定播放范围（帧）；`end <= start` = 取消范围。 */
export function transportSetLoopRange(start: number, end: number): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportSetLoopRange(start, end));
  return invoke<void>("transport_set_loop_range", { start, end });
}

/** 开关节拍器（按工程速度 / 拍号打点）。 */
export function transportSetMetronome(on: boolean): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.transportSetMetronome(on));
  return invoke<void>("transport_set_metronome", { on });
}

/** 重新探测输出设备并重建实时宿主（设备变化后无需重启）。 */
export function retryAudio(): Promise<void> {
  if (mockEnabled()) return mockApi.retryAudio();
  return invoke<void>("retry_audio");
}

// ---------------------------------------------------------------------------
// 文件与渲染
// ---------------------------------------------------------------------------

/** 把工程保存为 JSON 文件，返回写入路径。 */
export function saveProject(path: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.saveProject(path));
  // 浏览器里没有保存对话框：传空路径，服务端写进 <数据目录>/projects/ 并返回真实路径。
  return invoke<string>("save_project", { path });
}

/** 从 JSON 文件导入工程。 */
export function openProject(path: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.openProject());
  return invoke<Project>("open_project", { path });
}

/** 离线渲染当前工程，返回可播放的 WAV Blob（实时播放不可用时的回退路径）。 */
export async function renderPreview(sampleRate = 44100): Promise<Blob> {
  if (mockEnabled()) return mockApi.renderPreview();
  if (!isTauri()) {
    // 浏览器里没有 IPC 的二进制通道：这条命令回的是 `audio/wav` 原始字节。
    const response = await fetch("/rpc/render_preview", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ sampleRate }),
    });
    if (!response.ok) throw new Error(await response.text());
    return new Blob([await response.arrayBuffer()], { type: "audio/wav" });
  }
  const bytes = await invoke<ArrayBuffer>("render_preview", { sampleRate });
  return new Blob([bytes], { type: "audio/wav" });
}

/** 导出格式：与后端 `ExportFormat` 一一对应。 */
export type ExportFormat = "wav" | "mp3";

/**
 * 将当前工程导出为音频文件，返回写入路径。
 *
 * `format` 决定编码器（WAV = 16-bit PCM 无损；MP3 = LAME，有损）；`bitrateKbps` 只对 MP3 有意义。
 */
export function exportAudio(
  path: string,
  format: ExportFormat,
  sampleRate = 44100,
  bitrateKbps?: number,
  bitDepth?: "16" | "24" | "32f",
  dither?: boolean,
): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.exportAudio(path));
  return invoke<string>("export_audio", { path, sampleRate, format, bitrateKbps, bitDepth, dither });
}

/**
 * 把乐谱（MusicXML 文本）写到指定路径，返回写入路径。
 *
 * 乐谱内容由前端的 `src/score` 生成，后端只负责落盘——所以这条命令与采样率、插件、渲染
 * 全都无关，也不会改动工程状态。
 */
export function exportScore(path: string, xml: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.exportScore(path));
  return invoke<string>("export_score", { path, xml });
}

/**
 * 把当前工程导出为标准 MIDI 文件（`.mid`，SMF type 1），返回写入路径。
 *
 * 内容由后端从工程直接生成（每条 MIDI 轨一条 MIDI track + 指挥轨的速度/拍号图），
 * 与乐谱导出一样**不改工程、不进历史**。`tracks` 给定时只导出这些轨道。
 */
export function exportMidi(path: string, tracks?: number[]): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.exportMidi(path));
  return invoke<string>("export_midi", { path, tracks });
}

/**
 * 读取用户选中的导入文件（原始字节）。
 *
 * 解析放在前端（`src/import`）：MIDI 与 MusicXML 都是一次性的纯数据转换，没必要为了它
 * 在引擎里再加一套模型映射；后端只负责把文件读出来。
 */
export async function readImportFile(path: string): Promise<Uint8Array> {
  if (mockEnabled()) return mockApi.readImportFile();
  if (!isTauri()) {
    // 浏览器里没有 IPC 的二进制通道：走 HTTP，拿原始字节。
    const response = await fetch(`/rpc/read_import_file`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ path }),
    });
    if (!response.ok) {
      throw new Error(await response.text());
    }
    return new Uint8Array(await response.arrayBuffer());
  }
  const buffer = await invoke<ArrayBuffer>("read_import_file", { path });
  return new Uint8Array(buffer);
}

/**
 * 用一个解析好的工程**整体替换**当前工程（导入 MIDI / MusicXML）。
 *
 * 后端会把替换前的工程收进历史，所以这一步是「可找回」的；但撤销栈会重建，
 * 不能靠 Ctrl+Z 撤回。
 */
export function importProject(project: Project): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.importProject(project));
  return invoke<Project>("import_project", { project });
}

/** 离线分析当前工程：响度 / 频谱 / 峰值（AI 的「听感」入口）。 */export function analyzeProject(sampleRate = 44100): Promise<AnalysisReport> {
  if (mockEnabled()) return Promise.resolve(mockApi.analyzeProject());
  return invoke<AnalysisReport>("analyze_project", { sampleRate });
}

/** 读取 MCP 服务器的配置与运行状态。 */
export function mcpStatus(): Promise<McpStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.mcpStatus());
  return invoke<McpStatus>("mcp_status");
}

/** 更新 MCP 配置（写盘并即时启停），返回最新状态。 */
export function setMcpConfig(enabled: boolean, port: number): Promise<McpStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMcpConfig(enabled, port));
  return invoke<McpStatus>("set_mcp_config", { enabled, port });
}

// ---------------------------------------------------------------------------
// 写歌智能体
// ---------------------------------------------------------------------------

/** 读取写歌智能体配置。 */
export function agentConfig(): Promise<AgentConfig> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentConfig());
  return invoke<AgentConfig>("agent_config");
}

/** 保存写歌智能体配置。 */
export function agentSetConfig(
  provider: string,
  baseUrl: string,
  apiKey: string,
  model: string,
): Promise<AgentConfig> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentSetConfig(provider, baseUrl, apiKey, model));
  return invoke<AgentConfig>("agent_set_config", { provider, baseUrl, apiKey, model });
}

/**
 * 文本模型的供应商列表（设置 →「文本生成」）。
 *
 * 无头端也实现了这条命令，所以浏览器里同样要真的发请求（不能像只读兜底那样返回空
 * 数组，否则设置页的供应商列表永远是空的）。智能体与它共用同一份配置：第一家启用的
 * 就是写歌智能体在用的那家。
 */
export function textProviders(): Promise<TextProvider[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.textProviders());
  return invoke<TextProvider[]>("text_providers");
}

/** 保存供应商列表；返回后端同步过镜像字段后的最新列表。 */
export function textSetProviders(providers: TextProvider[]): Promise<TextProvider[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.textSetProviders(providers));
  return invoke<TextProvider[]>("text_set_providers", { providers });
}

/** 拉取端点上的模型 id 列表（用传入的配置，不写盘）。 */
export function agentModels(baseUrl: string, apiKey: string, model: string): Promise<string[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentModels());
  return invoke<string[]>("agent_models", { baseUrl, apiKey, model });
}

/** 测试连通性（用传入的配置，不写盘）。 */
export function agentTest(baseUrl: string, apiKey: string, model: string): Promise<AgentProbe> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentTest());
  return invoke<AgentProbe>("agent_test", { baseUrl, apiKey, model });
}

/** 全部会话摘要（历史列表）。 */
export function agentSessions(): Promise<AgentSessionSummary[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentSessions());
  return invoke<AgentSessionSummary[]>("agent_sessions");
}

/** 载入一个会话（含完整节点树）。 */
export function agentSession(id: string): Promise<AgentSession> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentSession(id));
  return invoke<AgentSession>("agent_session", { id });
}

/** 删除一个会话。 */
export function agentDeleteSession(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentDeleteSession(id));
  return invoke<void>("agent_delete_session", { id });
}

/** 切换某会话的活跃分支（`head`）。 */
export function agentSetHead(id: string, nodeId: string): Promise<AgentSession> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentSetHead(id, nodeId));
  return invoke<AgentSession>("agent_set_head", { id, nodeId });
}

/** 发起一轮对话：返回会话 id（回答经 `engine://agent` 流式推回）。 */
export function agentSend(sessionId: string | null, parentId: string | null, text: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentSend(sessionId, parentId, text));
  return invoke<string>("agent_send", { sessionId, parentId, text });
}

/** 停止当前一轮。返回停下之前是否真的有一轮在跑。 */
export function agentCancel(): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentCancel() ?? false);
  return invoke<boolean>("agent_cancel");
}

/** 当前后端是否有轮次在跑（面板重新挂载后用它对齐状态）。 */
export function agentRunning(): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.agentRunning());
  return invoke<boolean>("agent_running");
}

/** 订阅写歌智能体事件。 */
export function onAgentEvent(handler: (event: AgentEvent) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return mockApi.onAgentEvent(handler);
  return listen<AgentEvent>(EVENT_AGENT, (e) => handler(e.payload));
}

/** 读取 `aidaw` 命令行工具的安装状态。 */
export function cliStatus(): Promise<CliStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.cliStatus());
  return invoke<CliStatus>("cli_status");
}

/** 把 `aidaw` 接进 PATH（macOS 会弹一次管理员授权）。 */
export function installCli(): Promise<CliStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.installCli());
  return invoke<CliStatus>("install_cli");
}

/** 撤掉本应用装的 `aidaw`。 */
export function uninstallCli(): Promise<CliStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.uninstallCli());
  return invoke<CliStatus>("uninstall_cli");
}

/** 导入一个音频文件为音频片段（自然时长会换算成拍，落在 `start` 处）。 */
export function importAudio(path: string, track: number, start: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.importAudio(path, track, start));
  return invoke<Project>("import_audio", { path, track, start });
}

/**
 * 把一个**已导入**的音频素材再放一份到轨道上（复制粘贴音频片段走它）。
 *
 * 与 `import_audio` 的区别：素材早就解码过、长度也由调用方给（粘贴要的是一模一样的副本），
 * 所以不重新解码、也不重新按素材量长度。
 */
export function addAudioClip(
  track: number,
  start: number,
  length: number,
  path: string,
  offsetFrames: number,
  frames?: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addAudioClip(track, start, length, path, offsetFrames, frames));
  return invoke<Project>("add_audio_clip", { track, start, length, path, offsetFrames, frames });
}

/** 在第 `beat` 拍切分片段（razor）：左半段沿用原 id，右半段是新片段。 */
export function splitClip(track: number, clip: number, beat: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.splitClip(track, clip, beat));
  return invoke<Project>("split_clip", { track, clip, beat });
}

/** 片段波形的数据：包络 + 素材采样率（用来把波形画在它真实的时间位置上）。 */
export interface WaveformSlice {
  peaks: number[];
  sample_rate: number;
  frames: number;
  offset_frames: number;
}

/**
 * 取某个音频文件的波形包络（每桶 min/max 各一个值，长度 = `buckets * 2`）。
 *
 * `offsetFrames` / `frames` 只取素材的**窗口**（片段引用窗口而不是整段素材）；缺省 = 整段。
 * 返回值带上采样率与夹紧后的窗口，界面据此把波形画在真实时间位置、并按方框裁切。
 */
export function audioWaveform(
  path: string,
  buckets: number,
  offsetFrames?: number,
  frames?: number,
): Promise<WaveformSlice> {
  if (mockEnabled())
    return Promise.resolve(mockApi.audioWaveform(path, buckets, offsetFrames, frames));
  return invoke<WaveformSlice>("audio_waveform", { path, buckets, offsetFrames, frames });
}

/** 片段可展开的范围（拍）：方框起点不能早于 `min_start`，末尾不能晚于 `max_end`。 */
export interface ClipBounds {
  min_start: number;
  max_end: number;
}

/**
 * 取片段可展开的范围（拍）。
 *
 * 左右拖拽据此把边缘**夹在素材之内**：「展开无法展开出原始的音频之外」。音频用素材首尾，
 * MIDI 用音符的实际跨度。
 */
export function clipBounds(track: number, clip: number): Promise<ClipBounds> {
  if (mockEnabled()) return Promise.resolve(mockApi.clipBounds(track, clip));
  return invoke<ClipBounds>("clip_bounds", { track, clip });
}

/** 订阅音频导入的解码进度（顶栏下边缘的进度条据此绘制）。 */
export function onImportEvent(handler: (p: ImportProgress) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<ImportProgress>(EVENT_IMPORT, (event) => handler(event.payload));
}

/** 订阅音频导出进度（返回取消订阅函数）。 */
export function onExportEvent(handler: (p: ExportProgress) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<ExportProgress>(EVENT_EXPORT, (event) => handler(event.payload));
}

// ---------------------------------------------------------------------------
// 录音（C2）
// ---------------------------------------------------------------------------

/** 本机可用的音频输入设备。 */
export function listInputDevices(): Promise<InputDeviceInfo[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listInputDevices());
  return invoke<InputDeviceInfo[]>("list_input_devices");
}

/** 选择输入设备（`null` = 关闭输入流）。选定后输入电平表即可工作。 */
export function setInputDevice(device: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.setInputDevice());
  return invoke<void>("set_input_device", { device });
}

/** 本机可用的音频输出设备。 */
export function listOutputDevices(): Promise<OutputDeviceInfo[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listOutputDevices());
  return invoke<OutputDeviceInfo[]>("list_output_devices");
}

/** 选择输出设备（`null` = 跟随系统默认设备）。 */
export function setOutputDevice(device: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.setOutputDevice());
  return invoke<void>("set_output_device", { device });
}

/** 输入电平表：最近 `points` 个采样。 */
export function inputLevel(points: number): Promise<number[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.inputLevel(points));
  return invoke<number[]>("input_level", { points });
}

/** 开始录音（从 `start` 拍起，后端同时走带播放）。 */
export function recordStart(track: number, start: number, device: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.recordStart());
  return invoke<void>("record_start", { track, start, device });
}

/** 结束录音；返回带新片段的工程，没录到内容则为 `null`。 */
export function recordStop(): Promise<Project | null> {
  if (mockEnabled()) return Promise.resolve(mockApi.recordStop());
  return invoke<Project | null>("record_stop");
}

// ---------------------------------------------------------------------------
// MIDI 输入 / MIDI 录音
// ---------------------------------------------------------------------------

/** 本机可用的 MIDI 输入端口。 */
export function listMidiInputs(): Promise<MidiInputDeviceInfo[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listMidiInputs());
  return invoke<MidiInputDeviceInfo[]>("list_midi_inputs");
}

/** 打开 / 替换 / 关闭 MIDI 输入（`null` = 关闭并释放端口）。 */
export function setMidiInput(device: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMidiInput());
  return invoke<void>("set_midi_input", { device });
}

/** 当前打开的 MIDI 输入端口（热重载 / 二次打开界面时用来同步状态）。 */
export function midiInputDevice(): Promise<string | null> {
  if (mockEnabled()) return Promise.resolve(mockApi.midiInputDevice());
  return invoke<string | null>("midi_input_device");
}

/** 订阅 MIDI 输入事件（返回取消订阅函数）。 */
export function onMidiEvent(handler: (p: MidiInputEvent) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<MidiInputEvent>(EVENT_MIDI, (event) => handler(event.payload));
}

/** 把一次 MIDI 录音落成「片段 + 全部音符」的一条原子编辑，返回新工程。 */
export function addMidiClip(
  track: number,
  start: number,
  length: number,
  notes: Note[],
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addMidiClip(track, start, length, notes));
  return invoke<Project>("add_midi_clip", { track, start, length, notes });
}

// ---------------------------------------------------------------------------
// 本地 AI（音频转 MIDI / 降噪）
// ---------------------------------------------------------------------------

/** 当前 AI 任务状态。 */
export function aiStatus(): Promise<AiStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiStatus());
  return invoke<AiStatus>("ai_status");
}

/** 查询两个本地 AI 模型（ONNX 权重）是否已就位。 */
export function aiModels(): Promise<AiModels> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiModels());
  return invoke<AiModels>("ai_models");
}

/** 开始一个本地 AI 任务：`kind` 为 `"to_midi"` / `"enhance"` 等，作用于 `track` 的音频片段。
 *
 * `kind === "master"` 时作用于**整个工程的离线混音**，`master` 参数才有效（`track` 被忽略）。
 * `clip` 指定这块轨道上的哪一个音频片段；省略 = 第一个音频片段（老行为）。 */
export function aiStart(
  kind: string,
  track: number,
  master?: MasterArgs,
  model?: string,
  clip?: number,
): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiStart(kind));
  return invoke<void>("ai_start", {
    kind,
    track,
    master: master ?? null,
    model: model ?? null,
    clip: clip ?? null,
  });
}

/** 停止当前 AI 任务。 */
export function aiCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiCancel());
  return invoke<void>("ai_cancel");
}

// ---------------------------------------------------------------------------
// 人声音色库（跨工程）
// ---------------------------------------------------------------------------

/** 列出人声音色库。 */
export function voiceList(): Promise<VoiceEntry[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.voiceList());
  return invoke<VoiceEntry[]>("voice_list");
}

/** 把一条参考声线存进音色库（从工程内轨道或音频文件）。 */
export function voiceSave(args: VoiceSaveArgs): Promise<VoiceEntry> {
  if (mockEnabled()) return Promise.resolve(mockApi.voiceSave(args));
  return invoke<VoiceEntry>("voice_save", { args });
}

/** 改名字 / 描述 / 标签。 */
export function voiceUpdate(
  id: string,
  patch: { name?: string; description?: string; tags?: string[] },
): Promise<VoiceEntry> {
  if (mockEnabled()) return Promise.resolve(mockApi.voiceUpdate(id, patch));
  return invoke<VoiceEntry>("voice_update", {
    id,
    name: patch.name ?? null,
    description: patch.description ?? null,
    tags: patch.tags ?? null,
  });
}

/** 删除一条音色。 */
export function voiceDelete(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.voiceDelete(id));
  return invoke<void>("voice_delete", { id });
}

// ---------------------------------------------------------------------------
// 歌声合成（SoulX-Singer ONNX）
// ---------------------------------------------------------------------------

/** 歌声合成模型是否就位。 */
export function singingModels(): Promise<SingingModels> {
  if (mockEnabled()) return Promise.resolve(mockApi.singingModels());
  return invoke<SingingModels>("singing_models");
}

/** 当前歌声合成任务状态。 */
export function singingStatus(): Promise<SingingStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.singingStatus());
  return invoke<SingingStatus>("singing_status");
}

/**
 * 开始合成：MIDI 轨 + 歌词 + 参考音色 → 新音频轨（插在源轨下面，一次撤销）。
 *
 * 渲染是离线的：10 秒大约 40–90 秒 CPU 时间；进度走 `onSingingEvent`。
 */
export function singingRender(args: SingingArgs): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.singingRender());
  return invoke<void>("singing_render", { args });
}

/** 停止当前合成（还没落地的结果直接丢弃）。 */
export function singingCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.singingCancel());
  return invoke<void>("singing_cancel");
}

/** 订阅歌声合成状态。 */
export function onSingingEvent(handler: (status: SingingStatus) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<SingingStatus>).detail);
    window.addEventListener("ai-daw-mock-singing", onMock);
    const off = mockApi.onSingingEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-singing", onMock);
      off();
    });
  }
  return listen<SingingStatus>(EVENT_SINGING, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// 音色替换（SoulX-Singer-SVC ONNX）
// ---------------------------------------------------------------------------

/** 音色替换模型是否就位。 */
export function svcModels(): Promise<SvcModels> {
  if (mockEnabled()) return Promise.resolve(mockApi.svcModels());
  return invoke<SvcModels>("svc_models");
}

/** 当前音色替换任务状态。 */
export function svcStatus(): Promise<SvcStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.svcStatus());
  return invoke<SvcStatus>("svc_status");
}

/**
 * 开始替换：目标人声轨 + 参考声线 → 新音频轨（插在源轨下面，一次撤销）。
 *
 * 渲染是离线的：10 秒大约 1–2 分钟 CPU 时间；进度走 `onSvcEvent`。
 */
export function svcRender(args: SwapArgs): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.svcRender());
  return invoke<void>("svc_render", { args });
}

/** 停止当前替换（还没落地的结果直接丢弃）。 */
export function svcCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.svcCancel());
  return invoke<void>("svc_cancel");
}

/** 订阅音色替换状态。 */
export function onSvcEvent(handler: (status: SvcStatus) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<SvcStatus>).detail);
    window.addEventListener("ai-daw-mock-svc", onMock);
    const off = mockApi.onSvcEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-svc", onMock);
      off();
    });
  }
  return listen<SvcStatus>(EVENT_SVC, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// YuE2 写歌：引擎子进程 + 生成任务（进度走 `engine://yue-engine` / `engine://yue-job`）
// ---------------------------------------------------------------------------

/** 引擎状态广播通道名，与后端 `yue_engine::EVENT_ENGINE` 一致。 */
export const EVENT_YUE_ENGINE = "engine://yue-engine";
/** 生成任务广播通道名，与后端 `yue_engine::EVENT_JOB` 一致。 */
export const EVENT_YUE_JOB = "engine://yue-job";

/** 当前引擎状态。 */
export function yueEngineStatus(): Promise<YueEngineStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueEngineStatus());
  return invoke<YueEngineStatus>("ai_yue_engine_status");
}

/** 引擎日志最后若干行（界面轮询；服务端只写文件，没有 SSE）。 */
export function yueEngineLog(lines = 80): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueEngineLog(lines));
  return invoke<string>("ai_yue_engine_log", { lines });
}

/** audio.cpp 引擎的 CUDA `cuda_perf` 预设开关（下次启动引擎生效）。 */
export function yueCudaPerf(): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueCudaPerf());
  return invoke<boolean>("ai_yue_cuda_perf");
}

export function yueSetCudaPerf(enabled: boolean): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueSetCudaPerf(enabled));
  return invoke<void>("ai_yue_set_cuda_perf", { enabled });
}

/** 从本地目录安装引擎后端（目录里放清单要求的归档；仍校验 sha256）。 */
export function yueImport(id: string, dir: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("ai_yue_import", { id, dir });
}

/** 把生成时落盘的 ABC 谱导入工程，写成 MIDI 轨（乐谱视图可看）。 */
export function yueImportAbc(path: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueImportAbc(path));
  return invoke<string>("ai_yue_import_abc", { path });
}

/** 把生成好的音频导入工程，新建一条音频轨；返回最终使用的轨道名。 */
export function yueImportAudio(path: string, name?: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueImportAudio(path, name));
  return invoke<string>("ai_yue_import_audio", { path, name });
}

/**
 * 把生成结果另存到本地。
 *
 * 桌面端 `dest` 是保存对话框给的路径；浏览器客户端没有对话框，传空串，由后端落到数据目录的
 * `exports/`，前端再走 `/download` 拉下来。返回最终落地的绝对路径。
 */
export function yueSaveAudio(src: string, dest: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(dest || src);
  return invoke<string>("ai_yue_save_audio", { src, dest });
}

/** 读回生成时落盘的 ABC 谱文本（「载入刚生成的谱」再改）。 */
export function yueScore(path: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueScore());
  return invoke<string>("ai_yue_score", { path });
}

/** 读一份生成记录 `.json`（界面把参数填回表单 = 重放）。 */
export function yueRecord(path: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueRecord());
  return invoke<string>("ai_yue_record", { path });
}

/** 当前的 LoRA 设置。 */
export function yueLora(): Promise<YueLora> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueLora());
  return invoke<YueLora>("ai_yue_lora");
}

/** 写 LoRA 设置（下次启动引擎生效）。 */
export function yueSetLora(lora: YueLora): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueSetLora(lora));
  return invoke<void>("ai_yue_set_lora", { lora });
}

/** 录音转谱（SheetSage2）：分钟级，会先停写歌引擎腾显存。 */
export function yueTranscribe(args: TranscribeArgs): Promise<TranscribeOutcome> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueTranscribe(args));
  return invoke<TranscribeOutcome>("ai_yue_transcribe", { args });
}

/** 取消正在跑的转谱（一次性引擎进程直接杀掉）。 */
export function yueTranscribeCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueTranscribeCancel());
  return invoke<void>("ai_yue_transcribe_cancel");
}

/** 抓歌词：参考音频（轨道 / 文件）→ 文本（翻唱的「获取歌词」，默认先分离人声）。 */
export function yueLyrics(args: LyricsArgs): Promise<LyricsOutcome> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueLyrics(args));
  return invoke<LyricsOutcome>("ai_yue_lyrics", { args });
}

/** 取消正在跑的抓歌词（一次性引擎进程直接杀掉）。 */
export function yueLyricsCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueLyricsCancel());
  return invoke<void>("ai_yue_lyrics_cancel");
}

/** 把工程里的 MIDI 片段写成 ABC 谱（翻唱的 MIDI 参考：零推理，顺带带回歌词）。 */
export function yueMidiAbc(
  track: number,
  clip: number | null = null,
): Promise<MidiScore> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueMidiAbc(track, clip));
  return invoke<MidiScore>("ai_yue_midi_abc", { track, clip });
}

/**
 * 能续写的轨道（本机有语义码的那些）：续写下拉只列它们。
 *
 * 续写只吃语义码（不是音频），而语义码只在本机生成时落盘，所以外部导入的音频不在列表里。
 */
export function yueContinuable(): Promise<ContinuableTrack[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueContinuable());
  return invoke<ContinuableTrack[]>("ai_yue_continuable");
}

/** 拉起引擎（首次要加载几 GB 权重，分钟级；状态走 `onYueEngineEvent`）。换权重会重新加载。 */
export function yueEngineStart(model: string | null = null): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueEngineStart(model));
  return invoke<void>("ai_yue_engine_start", { model });
}

/** 停掉引擎（释放显存；下次生成时重新拉起）。 */
export function yueEngineStop(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueEngineStop());
  return invoke<void>("ai_yue_engine_stop");
}

/** 提交一次写歌（分钟级；进度与结果走 `onYueJobEvent`）。 */
export function yueCompose(args: YueComposeArgs): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueCompose(args));
  return invoke<void>("ai_yue_compose", { args });
}

/** 取消当前生成。 */
export function yueComposeCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.yueComposeCancel());
  return invoke<void>("ai_yue_compose_cancel");
}

/** 订阅引擎状态。 */
export function onYueEngineEvent(
  handler: (status: YueEngineStatus) => void,
): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<YueEngineStatus>).detail);
    window.addEventListener("ai-daw-mock-yue-engine", onMock);
    const off = mockApi.onYueEngineEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-yue-engine", onMock);
      off();
    });
  }
  return listen<YueEngineStatus>(EVENT_YUE_ENGINE, (e) => handler(e.payload));
}

/** 订阅生成任务状态。 */
export function onYueJobEvent(handler: (status: YueJobStatus) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<YueJobStatus>).detail);
    window.addEventListener("ai-daw-mock-yue-job", onMock);
    const off = mockApi.onYueJobEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-yue-job", onMock);
      off();
    });
  }
  return listen<YueJobStatus>(EVENT_YUE_JOB, (e) => handler(e.payload));
}

/** 订阅 AI 任务状态。 */
export function onAiEvent(handler: (status: AiStatus) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<AiStatus>).detail);
    window.addEventListener("ai-daw-mock-ai", onMock);
    const off = mockApi.onAiEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-ai", onMock);
      off();
    });
  }
  return listen<AiStatus>(EVENT_AI, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// 订阅
// ---------------------------------------------------------------------------

/** 订阅引擎事件流（原始 payload，供开发者抽屉与 AI 可视化消费）。 */
export function onEngineEvent(handler: (payload: unknown) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    // 预览里轮流放几种**代理**动作，用于演示 AI 胶囊与轨道高亮。
    const samples: unknown[] = [
      { ClipAdded: { actor: { Agent: "mcp" }, track: 1, clip: 1, start: 0, length: 2 } },
      { GainChanged: { actor: { Agent: "mcp" }, track: 2, gain_db: -3 } },
      { NoteAdded: { actor: { Agent: "mcp" }, track: 1, clip: 1, note: { pitch: 60, start: 0, duration: 1, velocity: 100, volume: 127 } } },
    ];
    let i = 0;
    const onMock = (): void => {
      handler(samples[i % samples.length]);
      i += 1;
    };
    window.addEventListener("ai-daw-mock-event", onMock);
    const off = mockApi.onEngineEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-event", onMock);
      off();
    });
  }
  return listen(EVENT_ENGINE, (event) => handler(event.payload));
}

/** 订阅实时传输状态（位置/播放态）。 */
export function onTransportEvent(handler: (snapshot: TransportSnapshot) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => {
      handler((e as CustomEvent<TransportSnapshot>).detail);
    };
    window.addEventListener("ai-daw-mock-transport", onMock);
    const off = mockApi.onTransportEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-transport", onMock);
      off();
    });
  }
  return listen(EVENT_TRANSPORT, (event) => handler(event.payload as TransportSnapshot));
}

// ---------------------------------------------------------------------------
// 插件
// ---------------------------------------------------------------------------

/** 插件扫描完成广播通道名，与后端 `state::EVENT_PLUGINS` 保持一致。 */
export const EVENT_PLUGINS = "engine://plugins";

/** 已扫描到的外部插件目录。 */
export function listPlugins(): Promise<CatalogPlugin[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listPlugins());
  return invoke<CatalogPlugin[]>("list_plugins");
}

/** 重新扫描本机插件（每个 VST3 都起一个探针子进程，较慢）。 */
export function rescanPlugins(): Promise<CatalogPlugin[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.rescanPlugins());
  return invoke<CatalogPlugin[]>("rescan_plugins");
}

/** 用户 SoundFont 库变化广播通道名，与后端 `state::EVENT_SOUNDFONTS` 保持一致。 */
export const EVENT_SOUNDFONTS = "engine://soundfonts";

/** 已导入的用户 SoundFont（SF2 / SF3）库。 */
export function listSoundfonts(): Promise<SoundFontEntry[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listSoundfonts());
  return invoke<SoundFontEntry[]>("soundfonts_list");
}

/**
 * 导入一个 `.sf2` / `.sf3`。
 *
 * 后端会把它复制进托管目录、算 sha256、枚举预设，几百 MB 的库要几秒——所以这条命令是异步的，
 * 期间界面不要禁用整块面板。
 */
export function importSoundfont(path: string, name?: string, source?: string): Promise<SoundFontEntry> {
  if (mockEnabled()) return Promise.resolve(mockApi.importSoundfont(path, name));
  return invoke<SoundFontEntry>("soundfont_import", { path, name: name ?? null, source: source ?? null });
}

/** 删除一件已导入的库，返回删除后的清单。 */
export function removeSoundfont(id: string): Promise<SoundFontEntry[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeSoundfont(id));
  return invoke<SoundFontEntry[]>("soundfont_remove", { id });
}

/** 在线音色库：按关键词搜索索引（空串 = 全部）。 */
export function searchSoundfontStore(query = ""): Promise<SoundfontStoreMatch[]> {
  if (mockEnabled()) return Promise.resolve([]);
  return invoke<SoundfontStoreMatch[]>("soundfont_store_search", { query });
}

/** 从在线索引安装一件音色库（下载 + 校验 + 解压 + 导入）。 */
export function installSoundfontFromStore(slug: string): Promise<SoundfontStoreInstall> {
  if (mockEnabled()) return Promise.reject(new Error("浏览器预览模式不能安装音色库"));
  return invoke<SoundfontStoreInstall>("soundfont_store_install", { slug });
}

/** 订阅用户 SoundFont 库变化事件（导入 / 删除后推送一次）。 */
export function onSoundfontsEvent(handler: (fonts: SoundFontEntry[]) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<SoundFontEntry[]>(EVENT_SOUNDFONTS, (event) => handler(event.payload));
}

/** 最近一次插件扫描的结果摘要（被跳过的插件 + 扫描器错误）。 */
export function pluginScanStatus(): Promise<PluginScanStatus> {
  if (mockEnabled()) return Promise.resolve({ skipped: [], error: null });
  return invoke<PluginScanStatus>("plugin_scan_status");
}

/** 用户额外挂载的插件扫描目录。 */
export function pluginScanDirs(): Promise<PluginScanDir[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.pluginScanDirs());
  return invoke<PluginScanDir[]>("plugin_scan_dirs");
}

/** 覆盖保存额外扫描目录（只接受绝对路径）；返回保存后的列表。 */
export function setPluginScanDirs(dirs: string[]): Promise<PluginScanDir[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.setPluginScanDirs(dirs));
  return invoke<PluginScanDir[]>("plugin_set_scan_dirs", { dirs });
}

/** 取某个插件的参数表（内置插件直接给，外部插件按目录加载）。 */
export function pluginParams(pluginId: string): Promise<BackendParam[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.pluginParams(pluginId));
  return invoke<BackendParam[]>("plugin_params", { pluginId });
}

/** 在轨道效果链末尾追加一个效果器。 */
export function addEffect(track: number, pluginId: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addEffect(track, pluginId));
  return invoke<Project>("add_effect", { track, pluginId });
}

/** 从轨道效果链移除一个效果器（按链内序号）。 */
export function removeEffect(track: number, index: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeEffect(track, index));
  return invoke<Project>("remove_effect", { track, index });
}

/** 调整效果器在链中的位置。 */
export function moveEffect(track: number, from: number, to: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.moveEffect(track, from, to));
  return invoke<Project>("move_effect", { track, from, to });
}

/** 设置效果器参数（参数 id 由插件自身定义）。 */
export function setEffectParam(
  track: number,
  index: number,
  param: string,
  value: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setEffectParam(track, index, param, value));
  return invoke<Project>("set_effect_param", { track, index, param, value });
}

/** 订阅插件扫描完成事件（启动时后台扫描结束会推送一次）。 */
export function onPluginsEvent(handler: (plugins: CatalogPlugin[]) => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<CatalogPlugin[]>(EVENT_PLUGINS, (event) => handler(event.payload));
}

// ---------------------------------------------------------------------------
// 插件原生界面（独立窗口，仅桌面端）
// ---------------------------------------------------------------------------

/**
 * 为某条轨道打开插件的原生界面（插件自己的窗口）。
 *
 * `title` 是插件展示名（按当前语言）；后端会拼成「轨道名 - 插件名」作为窗口标题。
 * 已经开着就把它带到最前面，不再开新窗。
 */
/**
 * 打开插件原生界面。
 *
 * - 桌面壳：真的弹出插件自己的窗口，返回 `null`。
 * - 容器 / 无头：没有窗口系统，插件在虚拟显示上开窗，后端把整块屏编码成帧流，
 *   返回 `{streamId, width, height, url}`，页面用 canvas 显示（见 `RemotePluginView`）。
 */
export function openPluginWindow(track: number, title: string): Promise<PluginGuiStream | null> {
  if (mockEnabled()) {
    return mockApi.openPluginWindow().then(() => null);
  }
  return invoke<PluginGuiStream | null>("open_plugin_window", { track, title }).then(
    (value) => value ?? null,
  );
}

/** 远程插件界面的帧流信息（只有无头后端才会给）。 */
export interface PluginGuiStream {
  streamId: string;
  width: number;
  height: number;
  /** 同源 WebSocket 路径，例如 `/plugin-gui/ab12…`。 */
  url: string;
}

/** 关闭某条轨道的插件窗口。 */
export function closePluginWindow(track: number): Promise<void> {
  if (mockEnabled()) return mockApi.closePluginWindow();
  return invoke<void>("close_plugin_window", { track });
}

/** 该轨道是否开着插件窗口（用户自己关掉后会变回 false）。 */
export function pluginWindowOpen(track: number): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.pluginWindowOpen());
  return invoke<boolean>("plugin_window_open", { track });
}

/** 打开内置合成器的独立窗口（已经开着就聚焦）。`title` = 插件展示名。 */
export function openSynthWindow(track: number, title: string): Promise<void> {
  if (mockEnabled()) return mockApi.openSynthWindow();
  return invoke<void>("open_synth_window", { track, title });
}

/**
 * 打开某条轨道上某个效果器的独立界面（已经开着就聚焦）。
 *
 * 传的是 **plugin id**，序号由后端在**权威的**效果链里现算——调用方可能拿着一条过时的链
 * （别的窗口刚改过），按序号开窗会开到不存在的槽位上。
 */
export function openEffectWindow(track: number, pluginId: string, title: string): Promise<void> {
  if (mockEnabled()) return mockApi.openEffectWindow();
  return invoke<void>("open_effect_window", { track, pluginId, title });
}

/**
 * 为某条轨道上的某个**外部效果器**打开它**自带的**原生界面（已经开着就聚焦）。
 *
 * 与 {@link openEffectWindow}（内置面板窗口）不同：这条开的是插件自己的窗口。
 * 传 **plugin id**，序号由后端在权威效果链里现算，避免开到过时的槽位。
 */
export function openEffectPluginWindow(
  track: number,
  pluginId: string,
  title: string,
): Promise<PluginGuiStream | null> {
  if (mockEnabled()) {
    return mockApi.openEffectPluginWindow().then(() => null);
  }
  return invoke<PluginGuiStream | null>("open_effect_plugin_window", {
    track,
    pluginId,
    title,
  }).then((value) => value ?? null);
}

/** 关闭某条轨道上某个外部效果器的原生界面。 */
export function closeEffectPluginWindow(track: number, pluginId: string): Promise<void> {
  if (mockEnabled()) return mockApi.closeEffectPluginWindow();
  return invoke<void>("close_effect_plugin_window", { track, pluginId });
}

/** 某条轨道上某个外部效果器的原生界面是否开着（用户自己关掉后会变回 false）。 */
export function effectPluginWindowOpen(track: number, pluginId: string): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(mockApi.effectPluginWindowOpen());
  return invoke<boolean>("effect_plugin_window_open", { track, pluginId });
}

/** 一次设置效果器的多个参数（「恢复默认值」走它：一次事务，一个撤销步骤）。 */
export function setEffectParams(
  track: number,
  index: number,
  params: Record<string, number>,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setEffectParams(track, index, params));
  return invoke<Project>("set_effect_params", { track, index, params });
}

/** 启用 / 旁通轨道上的一个效果器（不重建播放器，出声不断）。 */
export function setEffectEnabled(
  track: number,
  index: number,
  enabled: boolean,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setEffectEnabled(track, index, enabled));
  return invoke<Project>("set_effect_enabled", { track, index, enabled });
}

/** 设置轨道效果器的侧链来源（`null` = 不接）。 */
export function setEffectSidechain(
  track: number,
  index: number,
  source: number | null,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setEffectSidechain(track, index, source));
  return invoke<Project>("set_effect_sidechain", { track, index, source });
}

/** 在主总线插入链末尾追加一个效果器。 */
export function addMasterEffect(pluginId: string): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.addMasterEffect(pluginId));
  return invoke<Project>("add_master_effect", { pluginId });
}

/** 从主总线插入链移除一个效果器（按链内序号）。 */
export function removeMasterEffect(index: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.removeMasterEffect(index));
  return invoke<Project>("remove_master_effect", { index });
}

/** 调整主总线效果器在链中的位置。 */
export function moveMasterEffect(from: number, to: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.moveMasterEffect(from, to));
  return invoke<Project>("move_master_effect", { from, to });
}

/** 设置主总线效果器参数。 */
export function setMasterEffectParam(
  index: number,
  param: string,
  value: number,
): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMasterEffectParam(index, param, value));
  return invoke<Project>("set_master_effect_param", { index, param, value });
}

/** 启用 / 旁通主总线上的一个效果器。 */
export function setMasterEffectEnabled(index: number, enabled: boolean): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMasterEffectEnabled(index, enabled));
  return invoke<Project>("set_master_effect_enabled", { index, enabled });
}

/** 设置主总线效果器的侧链来源（`null` = 不接）。 */
export function setMasterEffectSidechain(index: number, source: number | null): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setMasterEffectSidechain(index, source));
  return invoke<Project>("set_master_effect_sidechain", { index, source });
}

/** 读一次通道电平表（取走峰值并清零）。 */
export function mixerMeters(): Promise<MeterSnapshot> {
  if (mockEnabled()) return Promise.resolve(mockApi.mixerMeters());
  return invoke<MeterSnapshot>("mixer_meters");
}

/** 清掉所有削波锁存（点表头时调用）。 */
export function clearMeterClip(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.clearMeterClip());
  return invoke<void>("clear_meter_clip");
}

/** 取最近的输出采样，供界面画实时波形。 */
export function scopeData(points: number): Promise<number[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.scopeData(points));
  return invoke<number[]>("scope_data", { points });
}

/** 试听一个音（合成器界面里的键盘）。 */
export function auditionNote(
  track: number,
  note: number,
  velocity: number,
  on: boolean,
): Promise<void> {
  if (mockEnabled()) return mockApi.auditionNote();
  return invoke<void>("audition_note", { track, note, velocity, on });
}

/** 试听一组 MIDI 事件（奏法切换序列）。 */
export function auditionMidiEvents(track: number, events: MidiEvent[]): Promise<void> {
  if (mockEnabled()) return mockApi.auditionMidiEvents();
  return invoke<void>("audition_midi_events", { track, events });
}

// ---------------------------------------------------------------------------
// 用户预设（快速切音色）
// ---------------------------------------------------------------------------

/** 全部用户预设（跨工程，存在应用配置目录的 presets.json）。 */
export function listPresets(): Promise<Preset[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listPresets());
  return invoke<Preset[]>("list_presets");
}

/** 把「当前参数快照」存成一条预设。 */
export function savePreset(
  name: string,
  pluginId: string,
  params: Record<string, number>,
): Promise<Preset> {
  if (mockEnabled()) return Promise.resolve(mockApi.savePreset(name, pluginId, params));
  return invoke<Preset>("save_preset", { name, pluginId, params });
}

/** 覆盖一条已存在的预设（改名 / 更新参数）。 */
export function updatePreset(
  id: string,
  name: string,
  params: Record<string, number>,
): Promise<Preset> {
  if (mockEnabled()) return Promise.resolve(mockApi.updatePreset(id, name, params));
  return invoke<Preset>("update_preset", { id, name, params });
}

/** 删除一条预设。 */
export function deletePreset(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.deletePreset(id));
  return invoke<void>("delete_preset", { id });
}

// ---------------------------------------------------------------------------
// 音色记忆库（跨工程）
// ---------------------------------------------------------------------------

/** 全部音色记忆的摘要。 */
export function listSoundMemories(): Promise<SoundMemorySummary[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.listSoundMemories());
  return invoke<SoundMemorySummary[]>("list_sound_memories");
}

/** 只修改元数据（名称 / 描述 / 标签 / 分工）。 */
export function updateSoundMemory(
  id: string,
  patch: { name?: string; description?: string; tags?: string[]; role?: string },
): Promise<SoundMemorySummary> {
  if (mockEnabled()) return Promise.resolve(mockApi.updateSoundMemory(id, patch));
  return invoke<SoundMemorySummary>("update_sound_memory", {
    id,
    name: patch.name ?? null,
    description: patch.description ?? null,
    tags: patch.tags ?? null,
    role: patch.role ?? null,
  });
}

/** 删除一条音色记忆。 */
export function deleteSoundMemory(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.deleteSoundMemory(id));
  return invoke<void>("delete_sound_memory", { id });
}

/** 把一条音色记忆应用到轨道（一次事务）。 */
export function applySoundMemory(id: string, track: number): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.applySoundMemory(id, track));
  return invoke<Project>("apply_sound_memory", { id, track });
}

/** 订阅音色记忆库变更（AI 保存/删除后前端自动刷新）。 */
export function onSoundMemoriesEvent(handler: () => void): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen(EVENT_SOUND_MEMORIES, () => handler());
}

/**
 * 一次性写回一整组参数（切换**音色**预设走它：一次事务，只占一个撤销步骤）。
 *
 * 预设只改乐器参数，**不碰效果链**——音色与效果解耦。
 */
export function setParams(track: number, params: Record<string, number>): Promise<Project> {
  if (mockEnabled()) return Promise.resolve(mockApi.setParams(track, params));
  return invoke<Project>("set_params", { track, params });
}

// ---------------------------------------------------------------------------
// 插件管理器（E1：浏览 / 安装 / 导入 / 更新 / 删除）
// ---------------------------------------------------------------------------

/** 拉取插件注册表（带缓存；`force` 强制联网刷新）。 */
export function managerRegistry(force = false): Promise<ManagerRegistry> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerRegistry(force));
  return invoke<ManagerRegistry>("plugin_manager_registry", { force });
}

/** 本管理器装过的插件清单。 */
export function managerInstalled(): Promise<ManagerInstalled[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerInstalled());
  return invoke<ManagerInstalled[]>("plugin_manager_installed");
}

/** 用户自己装的插件（扫描到但不在托管库里；只读）。 */
export function managerForeign(): Promise<ForeignPlugin[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerForeign());
  return invoke<ForeignPlugin[]>("plugin_manager_foreign");
}

/** 按当前网络配置解析出**实际会请求**的下载地址（「复制下载链接」用）。 */
export function managerResolveUrl(url: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(url);
  return invoke<string>("plugin_manager_resolve_url", { url });
}

/** 订阅插件管理器的安装/下载进度。 */
export function onManagerEvent(handler: (p: ManagerProgress) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void => handler((e as CustomEvent<ManagerProgress>).detail);
    window.addEventListener("ai-daw-mock-manager", onMock);
    const off = mockApi.onManagerEvent();
    return Promise.resolve(() => {
      window.removeEventListener("ai-daw-mock-manager", onMock);
      off();
    });
  }
  return listen<ManagerProgress>(EVENT_MANAGER, (e) => handler(e.payload));
}

/** 从注册表下载并安装（也是更新：先替换旧文件）。 */
export function managerInstall(req: ManagerInstallRequest): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerInstall(req));
  return invoke<void>("plugin_manager_install", { req });
}

/** 导入本地 `.vst3` / `.clap` 到托管库。 */
export function managerImport(path: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerImport(path));
  return invoke<void>("plugin_manager_import", { path });
}

/** 删除一条托管安装。 */
export function managerRemove(key: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerRemove(key));
  return invoke<void>("plugin_manager_remove", { key });
}

/** 在系统浏览器里打开下载页（安装器类型用）。 */
export function managerOpen(url: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerOpen(url));
  return invoke<void>("plugin_manager_open", { url });
}

/** 读取插件源的网络配置（镜像 / 下载代理）。 */
export function managerNetwork(): Promise<StoreNetwork> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerNetwork());
  return invoke<StoreNetwork>("plugin_manager_network");
}

/** 写入网络配置（落 `store.json`）。 */
export function managerSetNetwork(
  registryMirrors: string[],
  downloadPrefix: string,
  proxyMode: ProxyMode,
  proxyUrl: string,
  modelMirrors: string[] = [],
  modelSourcePreference: ModelSourcePreference = "auto",
): Promise<StoreNetwork> {
  if (mockEnabled()) {
    return Promise.resolve(
      mockApi.managerSetNetwork(
        registryMirrors,
        downloadPrefix,
        proxyMode,
        proxyUrl,
        modelMirrors,
        modelSourcePreference,
      ),
    );
  }
  return invoke<StoreNetwork>("plugin_manager_set_network", {
    registryMirrors,
    downloadPrefix,
    proxyMode,
    proxyUrl,
    modelMirrors,
    modelSourcePreference,
  });
}

/** 保存 / 清除 Hugging Face read token（传空串 = 清除）。 */
export function modelSaveHfToken(token: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("model_save_hf_token", { token });
}

/** 当前是否配了 HF token（只回状态与掩码，不回 token 本身）。 */
export function modelHfTokenStatus(): Promise<HfTokenStatus> {
  if (mockEnabled()) return Promise.resolve({ set: false, hint: "" });
  return invoke<HfTokenStatus>("model_hf_token_status");
}

/** 当前配置会解析成什么代理（不联网，用于设置页显示）。 */
export function managerProxyStatus(): Promise<ProxyStatus> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerProxyStatus());
  return invoke<ProxyStatus>("plugin_manager_proxy_status");
}

/** 用**给定**的代理设置实际发一次请求，验证通不通（不会写盘）。 */
export function managerProbeProxy(proxyMode: ProxyMode, proxyUrl: string): Promise<ProxyProbe> {
  if (mockEnabled()) return Promise.resolve(mockApi.managerProbeProxy(proxyMode, proxyUrl));
  return invoke<ProxyProbe>("plugin_manager_probe_proxy", { proxyMode, proxyUrl });
}

// ---------------------------------------------------------------------------
// 模型下载器（Stage G：大模型按需下载，与插件共用同一份网络配置）
// ---------------------------------------------------------------------------

/** 列出全部本地 AI 模型与本地状态。 */
export function modelCatalog(): Promise<ModelStatus[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelCatalog());
  return invoke<ModelStatus[]>("model_catalog");
}

/** 开始下载某个模型（后台线程；进度走 `engine://model`）。 */
export function modelDownload(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelDownload(id));
  return invoke<void>("model_download", { id });
}

/** 取消正在进行的模型下载。 */
export function modelCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelCancel());
  return invoke<void>("model_cancel");
}

/** 删除已下载的模型文件。 */
export function modelRemove(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelRemove(id));
  return invoke<void>("model_remove", { id });
}

/** 在系统文件管理器里显示模型文件。 */
export function modelReveal(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("model_reveal", { id });
}

/** 按当前网络配置解析出模型**实际会先请求**的下载地址（「复制下载链接」用）。 */
export function modelResolveUrl(id: string): Promise<string> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelResolveUrl(id));
  return invoke<string>("model_resolve_url", { id });
}

/**
 * 逐源探测「这个模型能从哪下、各自多快」。
 *
 * 每源只发一个 `Range: bytes=0-0`，不会真的拉权重；慢/不可达的源会带 `error` 回来。
 */
export function modelProbe(id: string): Promise<SourceProbe[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.modelProbe(id));
  return invoke<SourceProbe[]>("model_probe", { id });
}

/**
 * 数据目录所在磁盘的剩余字节（下载前预检用）。
 *
 * 后端读不到时返回 `null`——界面当作「不知道」放行，不拿一个猜出来的数字拦用户。
 */
export function diskFreeBytes(): Promise<number | null> {
  if (mockEnabled()) return Promise.resolve(64 * 1024 * 1024 * 1024);
  return invoke<number | null>("disk_free_bytes");
}

/** 订阅模型下载进度。 */
export function onModelEvent(handler: (p: ModelProgress) => void): Promise<UnlistenFn> {
  if (mockEnabled()) {
    // 预览里由 mock 自己挂/摘监听（它还要顺带清掉下载定时器）。
    return Promise.resolve(mockApi.onModelEvent(handler));
  }
  return listen<ModelProgress>(EVENT_MODEL, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// 执行后端（Execution Provider）：只是「选哪个」，没有下载
// ---------------------------------------------------------------------------

/** 当前后端选择 + 本机可用项（设置页加载时调用）。 */
export function aiBackendInfo(): Promise<BackendInfo> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiBackendInfo());
  return invoke<BackendInfo>("ai_backend_info");
}

/** 保存执行后端偏好（写 `store.json`；运行时已加载时需重启才生效）。 */
export function aiSetBackend(preference: BackendPreference): Promise<BackendInfo> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiSetBackend(preference));
  return invoke<BackendInfo>("ai_set_backend", { preference });
}

// ---------------------------------------------------------------------------
// ONNX Runtime 运行时：下载 / 删除（进度走 `engine://runtime`）
// ---------------------------------------------------------------------------

/** 全部运行时的本地状态。 */
export function aiRuntimeCatalog(): Promise<RuntimeStatus[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeCatalog());
  return invoke<RuntimeStatus[]>("ai_runtime_catalog");
}

/** 开始下载并安装一个运行时（装完需重启才生效）。 */
export function aiRuntimeInstall(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeInstall(id));
  return invoke<void>("ai_runtime_install", { id });
}

/** 取消正在进行中的运行时下载。 */
export function aiRuntimeCancel(): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("ai_runtime_cancel");
}

/** 当前是否有运行时正在下载（界面挂载时用来纠正卡住的状态）。 */
export function aiRuntimeBusy(): Promise<boolean> {
  if (mockEnabled()) return Promise.resolve(false);
  return invoke<boolean>("ai_runtime_busy");
}

/** 删除一个已下载的运行时（当前加载中的那份要重启后才会真正释放）。 */
export function aiRuntimeRemove(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeRemove(id));
  return invoke<void>("ai_runtime_remove", { id });
}

/** 在系统文件管理器里显示运行时目录。 */
export function aiRuntimeReveal(id: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeReveal(id));
  return invoke<void>("ai_runtime_reveal", { id });
}

/** 扫描本机已有的 CUDA 版 ONNX Runtime（pip / conda / 官方解压目录）。 */
export function aiRuntimeDiscover(): Promise<DiscoveredRuntime[]> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeDiscover());
  return invoke<DiscoveredRuntime[]>("ai_runtime_discover");
}

/**
 * 挑 YuE2 引擎用哪个后端（`null` = 按显卡自动挑：CUDA 13 → CUDA 12 → Vulkan → CPU）。
 *
 * 引擎后端和 ONNX Runtime 共用「运行时」那张列表，所以不在 Settings 另开一处。
 */
export function aiYueSelect(id: string | null): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("ai_yue_select", { id });
}

/** 把发现的那一份复制进应用自己的运行时目录。 */
export function aiRuntimeImport(dir: string): Promise<void> {
  if (mockEnabled()) return Promise.resolve(mockApi.aiRuntimeImport(dir));
  return invoke<void>("ai_runtime_import", { dir });
}
/** 订阅运行时下载进度（组件挂载时调用，返回取消订阅函数）。 */
export function onRuntimeEvent(
  handler: (p: RuntimeProgress) => void,
): Promise<UnlistenFn> {
  if (mockEnabled()) {
    const onMock = (e: Event): void =>
      handler((e as CustomEvent<RuntimeProgress>).detail);
    window.addEventListener("ai-daw-mock-runtime", onMock);
    return Promise.resolve(() =>
      window.removeEventListener("ai-daw-mock-runtime", onMock),
    );
  }
  return listen<RuntimeProgress>(EVENT_RUNTIME, (e) => handler(e.payload));
}

/**
 * 首帧已经上屏：让后端显示主窗口并开始装载音频宿主。
 *
 * 后端不在「页面加载完成」时装载工程：那一步要解码全部音频素材（实测 4–21 秒），
 * 和首次绘制抢资源会拖出十几秒的黑屏。只有前端知道自己真的画完了。
 */
export function appReady(): Promise<void> {
  if (mockEnabled()) return Promise.resolve();
  return invoke<void>("app_ready");
}

// ---------------------------------------------------------------------------
// 数据目录：查看 / 一键迁移 / 清理旧目录（进度走 `app://data-dir`）
// ---------------------------------------------------------------------------

/** 数据目录迁移进度的事件名（与后端 `paths::EVENT_PROGRESS` 一致）。 */
export const EVENT_DATA_DIR = "app://data-dir";

/** 当前数据目录概况（路径 / 来源 / 占用）。 */
export function dataDirInfo(): Promise<DataDirInfo> {
  if (mockEnabled()) return Promise.resolve(mockApi.dataDirInfo());
  return invoke<DataDirInfo>("data_dir_info");
}

/** 把当前数据目录整体复制到 `target`，返回写指针后的新概况（重启后生效）。 */
export function dataDirMigrate(target: string): Promise<DataDirInfo> {
  if (mockEnabled()) return Promise.resolve(mockApi.dataDirMigrate(target));
  return invoke<DataDirInfo>("data_dir_migrate", { target });
}

/** 清理上一次迁移留下的旧目录；返回被清掉的路径（没有则 `null`）。 */
export function dataDirCleanupPrevious(): Promise<string | null> {
  if (mockEnabled()) return Promise.resolve(mockApi.dataDirCleanupPrevious());
  return invoke<string | null>("data_dir_cleanup_previous");
}

/** 订阅数据目录迁移进度（迁移期间挂载，返回取消订阅函数）。 */
export function onDataDirProgress(
  handler: (p: DataDirProgress) => void,
): Promise<UnlistenFn> {
  if (mockEnabled()) return Promise.resolve(() => {});
  return listen<DataDirProgress>(EVENT_DATA_DIR, (e) => handler(e.payload));
}

// ---------------------------------------------------------------------------
// 扩展插件（Extensions）
// ---------------------------------------------------------------------------

/**
 * 扩展的唯一入口：`op` 见后端 `extensions::api`（list / market / install / …）。
 *
 * 一个入口而不是十几个命令：Tauri 的 `invoke_handler`、`/rpc` 的命令表、CLI 的命令表
 * 是三份手工清单，每加一个能力要改三处；这里只加一个 `op` 分支。
 */
export function extensionsRpc<T>(op: string, args?: Record<string, unknown>): Promise<T> {
  if (mockEnabled()) return Promise.resolve(mockApi.extensionsRpc(op, args) as T);
  return invoke<T>("extensions_rpc", { op, args: args ?? {} });
}
