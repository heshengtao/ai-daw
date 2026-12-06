<script setup lang="ts">
/**
 * 编辑视图：钢琴卷帘 + 下方控制器泳道。
 *
 * 编辑对象是「当前选中的片段」——音轨栏 / 编排视图选中什么，这里就编辑什么。
 *
 * **时间轴与编排视图完全共用**（`stores/timeline`）：同一缩放、同一横向滚动位置、
 * 同一套由拍号推导的网格。所以卷帘里的 x 坐标是**绝对时间**（片段起点偏移在内），
 * 两边的网格线逐像素对齐。顶部还有一条可点击的标尺，点击 / 拖动即定位播放头。
 *
 * 交互（一次拖拽只提交一次，因此只产生一条撤销记录）：
 * - 绘制模式（默认）：空白处左键拖动 → 画出等长的新音符；右键 → 复制 / 剪切 / 粘贴 / 删除菜单；
 * - 便捷模式：左键与绘制完全一致；**右键直接删掉指针下的音符**（选中多个时删整组），不出菜单；
 * - 框选模式：左键拖动 → 框选多个；**右键拖动 → 画出红色删除框，松手即批量删除**；
 * - 拖动音符本体 → 同时改音高与起点；多选时整组一起移动；
 * - 拖动音符右边缘 → 改时长（音符上**没有**删除按钮，删除走右键或 Delete）；
 * - 左键点击音符 → 选中；Ctrl/Cmd+点击 → 加入 / 移出选择；
 * - Shift/Alt + 左键拖动 → 临时框选（任何模式下都可用）；
 * - 分隔模式（快捷键 4）：左键点击 → 在该拍把当前片段切成两段（razor）；
 * - 歌词模式（快捷键 5）：点音符 → 就地输入歌词，Enter 提交并跳到下一个音；
 * - Ctrl/Cmd + 滚轮 → 缩放（锚点在指针下，两个视图同步）。
 */
import { computed, defineAsyncComponent, nextTick, onMounted, onUnmounted, reactive, ref, watch } from "vue";
import {
  ClipboardDocumentIcon,
  DocumentDuplicateIcon,
  ScissorsIcon,
  TrashIcon,
} from "@heroicons/vue/24/outline";
import { useProjectStore } from "@/stores/project";
import { useSelectionStore } from "@/stores/selection";
import { useClipboardStore } from "@/stores/clipboard";
import {
  useLayoutStore,
  gridStepFor,
  type EditLaneView,
  type LaneView,
  type RollScope,
} from "@/stores/layout";
import { useTimelineStore } from "@/stores/timeline";
import { useTransportStore } from "@/stores/transport";
import { usePluginsStore } from "@/stores/plugins";
import { useParamBindingsStore } from "@/stores/paramBindings";
import { useParamBrowserStore } from "@/stores/paramBrowser";
import Md3Select from "@/components/common/Md3Select.vue";
import ControllerLane from "@/components/workspace/ControllerLane.vue";
import MidiKeyboardPane from "@/components/workspace/MidiKeyboardPane.vue";
/**
 * 乐谱窗格按需加载：OSMD 的包有一兆多，不该进编辑视图的首包——用户不点「乐谱」就不下载。
 */
const ScorePane = defineAsyncComponent(() => import("@/components/workspace/ScorePane.vue"));
import PanelResizer from "@/components/workspace/PanelResizer.vue";
import TimelineRuler from "@/components/workspace/TimelineRuler.vue";
import ContextMenu from "@/components/common/ContextMenu.vue";
import type { ContextMenuItem } from "@/components/common/contextMenu";
import { capturePointer } from "@/utils/pointer";
import { isEditableTarget, shouldDeferToBrowser } from "@/utils/editable";
import { isMacOS } from "@/utils/platform";
import { automationTargetsFor, curateTargets, defaultBoundKeys } from "@/utils/automation";
import { auditionNote } from "@/api/tauri";
import { splitLyrics } from "@/utils/lyrics";
import { trackHue } from "@/utils/trackColor";
import { useI18n } from "@/i18n";
import type { AutomationPoint, Note, NoteEdit, NotePatch } from "@/api/types";

const store = useProjectStore();
const i18n = useI18n();
const selection = useSelectionStore();
const clipboard = useClipboardStore();
const layout = useLayoutStore();
const timeline = useTimelineStore();
const transport = useTransportStore();
const plugins = usePluginsStore();
const bindings = useParamBindingsStore();
const browser = useParamBrowserStore();

const LOW = 21; // A0 —— 88 键钢琴最低音
const HIGH = 108; // C8 —— 88 键钢琴最高音
const ROW_H = 14;
/** 新音符的最短时长（拍）：低于它视为「原地点击」。 */
const MIN_CREATE_BEATS = 1 / 32;

const rows = computed(() => {
  const out: number[] = [];
  for (let p = HIGH; p >= LOW; p--) out.push(p);
  return out;
});

function isBlack(p: number): boolean {
  return [1, 3, 6, 8, 10].includes(p % 12);
}

const NOTE_NAMES = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
function noteName(p: number): string {
  return `${NOTE_NAMES[p % 12]}${Math.floor(p / 12) - 1}`;
}

const clip = computed(() => selection.clip);
const trackId = computed(() => selection.trackId);
const clipStart = computed(() => clip.value?.start ?? 0);
/** 每小节拍数：按片段起点所在的拍号分段取；新建片段时用它作为默认长度。 */
const beatsPerBar = computed(() => timeline.barBeatsAt(clipStart.value));

const rollHeight = computed(() => `${rows.value.length * ROW_H}px`);
/** 卷帘内容宽度：与编排视图同一套时间轴。 */
const rollWidth = computed(() => timeline.widthStyle.width);
/** 片段在时间轴上占据的范围（在卷帘里高亮出来，避免把音符放到片段之外）。 */
const clipBand = computed(() => {
  const c = clip.value;
  if (!c) return null;
  return {
    left: `${c.start * timeline.zoom}px`,
    width: `${Math.max(2, c.length * timeline.zoom)}px`,
  };
});
/** 卷帘左上角的「可见范围」：整条轨道 / 全部轨道（后者的其他轨道画成只读 ghost）。 */
const scopeOptions = computed(() => [
  { id: "track", label: i18n.t("edit.scopeTrack") },
  { id: "all", label: i18n.t("edit.scopeAll") },
]);

function setRollScope(id: string): void {
  layout.rollScope = id as RollScope;
}

/** 一个 ghost 音符（只读参考层）在卷帘里的位置。 */
interface GhostNote {
  key: string;
  pitch: number;
  left: number;
  width: number;
  color: string;
}

/** ghost 上限：再多就不是「看上下文」而是「看雪花」了，也会拖慢滚动。 */
const MAX_GHOSTS = 3000;

/**
 * ghost 音符：当前片段**之外**的音符（同轨其他片段 / 其他轨道），只读参考。
 *
 * 按视口横向裁剪：滚动时只重算可见的一小段，几千个音的工程也不会卡。
 */
const ghostNotes = computed<GhostNote[]>(() => {
  const current = store.project;
  if (!current) return [];

  const fromBeat = (timeline.scrollLeft - 240) / timeline.zoom;
  const toBeat = (timeline.scrollLeft + timeline.viewportWidth + 240) / timeline.zoom;
  const out: GhostNote[] = [];

  for (let index = 0; index < current.tracks.length; index += 1) {
    const track = current.tracks[index]!;
    // 「整条轨道」只画当前轨道；「全部轨道」只画别的轨道——当前轨道的音符由活动片段自己画。
    if (layout.rollScope === "track" && track.id !== selection.trackId) continue;
    if (layout.rollScope === "all" && track.id === selection.trackId) continue;

    for (const clip of track.clips) {
      // 当前正在编辑的那个片段不画 ghost，否则会和真实音符叠在一起。
      if (track.id === selection.trackId && clip.id === selection.clipId) continue;
      if (clip.start + clip.length < fromBeat || clip.start > toBeat) continue;
      for (let ni = 0; ni < clip.notes.length; ni += 1) {
        const note = clip.notes[ni]!;
        const start = clip.start + note.start;
        if (start + note.duration < fromBeat || start > toBeat) continue;
        if (out.length >= MAX_GHOSTS) return out;
        out.push({
          key: `${track.id}:${clip.id}:${ni}`,
          pitch: note.pitch,
          left: start * timeline.zoom,
          width: Math.max(2, note.duration * timeline.zoom),
          color: `hsl(${trackHue(index)} 62% 52%)`,
        });
      }
    }
  }
  return out;
});

/**
 * 当前网格在 `beat` 处的一步（拍）；自由模式 = `null`（不吸附）。
 *
 * 「一拍」的长度取 `timeline.beatLengthAt`（关键点换拍号时步长跟着变），等分数由 `layout.noteGrid`
 * 决定——这份网格**同时**决定编排视图的全局吸附，所以两个视图的吸附手感始终一致。
 */
function stepAt(beat: number): number | null {
  return gridStepFor(layout.noteGrid, timeline.beatLengthAt(beat));
}

/** 按当前网格吸附一个绝对拍；自由模式原样返回（`floor` 到 0）。 */
function snapToGrid(beat: number): number {
  const step = stepAt(beat);
  if (step === null) return Math.max(0, beat);
  return Math.max(0, Math.round(beat / step) * step);
}

/**
 * 细分线（比拍线更淡）：只画到「网格这一层的格」，`free` 不画。
 *
 * 与 `timeline.gridStyle`（小节线 + 拍线）**拼成同一条 background 栈**：CSS 里靠前的层画在
 * 最上面，所以细分线放在最后 = 压在最底下。
 */
const rollGridStyle = computed(() => {
  const base = timeline.gridStyle;
  const step = stepAt(clipStart.value);
  if (step === null) return base;
  const cell = Math.max(3, step * timeline.zoom);
  const sub = `repeating-linear-gradient(to right, var(--grid-sub) 0 1px, transparent 1px ${cell}px)`;
  return {
    backgroundImage: `${base.backgroundImage}, ${sub}`,
    backgroundPosition: `${base.backgroundPosition}, 0 0`,
    backgroundSize: `${base.backgroundSize}, 100% 100%`,
    backgroundRepeat: `${base.backgroundRepeat}, no-repeat`,
  };
});

// ---------------------------------------------------------------------------
// 拖拽状态机
// ---------------------------------------------------------------------------

type DragMode = "create" | "move" | "resize" | "marquee" | "erase";

/** 右键菜单的快捷键提示前缀（与 App 的全局快捷键一致）。 */
/** 右键菜单的快捷键键帽前缀（与 App 的全局快捷键一致；键帽会自己加 `+`）。 */
const modKey = isMacOS() ? "⌘" : "Ctrl";
/** 当前右键菜单：位置 + 菜单项 + 选中后的动作。 */
const ctxMenu = ref<{
  x: number;
  y: number;
  items: ContextMenuItem[];
  run: (id: string) => void;
} | null>(null);

function closeMenu(): void {
  ctxMenu.value = null;
}

/** 菜单项被选中：执行当前菜单绑定的动作。 */
function runMenu(id: string): void {
  ctxMenu.value?.run(id);
}

interface MoveDrag {
  originBeat: number;
  originPitch: number;
  /** 拖动前的快照：片段内序号 + 原音符。 */
  base: { index: number; note: Note }[];
  baseMap: Map<number, Note>;
  deltaBeat: number;
  deltaPitch: number;
  moved: boolean;
}

const mode = ref<DragMode | null>(null);
/** 拖拽创建中的音符（**相对片段**的拍，行锁定在 pitch）。 */
const create = reactive({ pitch: 60, from: 0, to: 0 });
const moveDrag = ref<MoveDrag | null>(null);
const resizeDrag = ref<{ index: number; originBeat: number; base: number; next: number; moved: boolean } | null>(null);
/** 框选矩形（`rollEl` 内容区坐标，支持边缘自动滚屏与屏外音符命中）。 */
const marquee = reactive({ anchorX: 0, anchorY: 0, curX: 0, curY: 0 });
const pointerClient = { x: 0, y: 0 };
let autoScrollRaf: number | null = null;
let arrowAuditionTimer: number | null = null;

/**
 * 橡皮拖动：按下时的位置 / 是否真的拖动过 / 命中项。
 *
 * 手势与框选一致：**拖动 = 框选批量删除**；原地点击 = 删除指针下的那一个。
 */
const eraseDrag = ref<{ x: number; y: number; moved: boolean; target: number | null } | null>(null);
const ERASE_DRAG_PX = 4;

/** 开始一次橡皮框选（`target` = 按下的音符序号；空白处为 null）。 */
function startErase(e: PointerEvent, target: number | null): void {
  e.preventDefault();
  document.getSelection()?.removeAllRanges();
  if (rollEl.value) capturePointer(rollEl.value, e.pointerId);
  eraseDrag.value = { x: e.clientX, y: e.clientY, moved: false, target };
  const pt = contentPointOf(e.clientX, e.clientY);
  marquee.anchorX = marquee.curX = pt.x;
  marquee.anchorY = marquee.curY = pt.y;
  pointerClient.x = e.clientX;
  pointerClient.y = e.clientY;
  mode.value = "erase";
  ensureAutoScroll();
}

const scroller = ref<HTMLElement | null>(null);
const rollEl = ref<HTMLElement | null>(null);
/** 卷帘的纵向滚动（琴键列靠它同步）。 */
const scrollTop = ref(0);
let applyingScroll = false;
let resizeObserver: ResizeObserver | null = null;

/**
 * 把卷帘可视区宽度回报给共享时间轴：缩得很小时刻度要按它补足，右侧才不会留白。
 * 用 `offsetWidth` 而不是 `clientWidth`——标尺行比卷帘多出纵向滚动条那点宽度，
 * 刻度得铺满标尺本身。
 */
function reportViewportWidth(): void {
  const el = scroller.value;
  if (el) timeline.setViewportWidth(el.offsetWidth);
}

/** 客户端坐标 → 卷帘内容区坐标（夹紧到内容宽高内）。 */
function contentPointOf(clientX: number, clientY: number): { x: number; y: number } {
  const el = rollEl.value;
  if (!el) return { x: 0, y: 0 };
  const rect = el.getBoundingClientRect();
  return {
    x: Math.min(el.scrollWidth, Math.max(0, clientX - rect.left)),
    y: Math.min(el.scrollHeight, Math.max(0, clientY - rect.top)),
  };
}

/** 指针位置 → (绝对拍, 音高)；`rel` 是相对片段起点的拍。 */
function pointAt(clientX: number, clientY: number): { beat: number; pitch: number; rel: number } {
  const el = rollEl.value;
  if (!el) return { beat: 0, pitch: HIGH, rel: 0 };
  const rect = el.getBoundingClientRect();
  const beat = snapToGrid((clientX - rect.left) / timeline.zoom);
  const row = Math.floor((clientY - rect.top) / ROW_H);
  const pitch = Math.min(HIGH, Math.max(LOW, HIGH - row));
  return { beat, pitch, rel: Math.max(0, beat - clipStart.value) };
}

const marqueeStyle = computed(() => ({
  left: `${Math.min(marquee.anchorX, marquee.curX)}px`,
  top: `${Math.min(marquee.anchorY, marquee.curY)}px`,
  width: `${Math.abs(marquee.curX - marquee.anchorX)}px`,
  height: `${Math.abs(marquee.curY - marquee.anchorY)}px`,
}));

/** 返回当前框选矩形覆盖到的音符下标（基于内容区坐标，包含屏外音符）。 */
function notesInMarquee(c: NonNullable<typeof clip.value>): number[] {
  const boxLeft = Math.min(marquee.anchorX, marquee.curX);
  const boxRight = Math.max(marquee.anchorX, marquee.curX);
  const boxTop = Math.min(marquee.anchorY, marquee.curY);
  const boxBottom = Math.max(marquee.anchorY, marquee.curY);
  const out: number[] = [];
  for (let i = 0; i < c.notes.length; i += 1) {
    const n = c.notes[i]!;
    const nLeft = (clipStart.value + n.start) * timeline.zoom;
    const nRight = nLeft + Math.max(8, n.duration * timeline.zoom);
    const nTop = (HIGH - n.pitch) * ROW_H + 1;
    const nBottom = nTop + ROW_H - 2;
    if (!(nRight < boxLeft || nLeft > boxRight || nBottom < boxTop || nTop > boxBottom)) {
      out.push(i);
    }
  }
  return out;
}

// ---------------------------------------------------------------------------
// 渲染
// ---------------------------------------------------------------------------

/** 渲染用：拖动中的音符使用预览值。 */
function noteOf(index: number, original: Note): Note {
  const item = moveDrag.value?.baseMap.get(index);
  if (item) {
    const d = moveDrag.value!;
    return {
      ...item,
      start: Math.max(0, item.start + d.deltaBeat),
      pitch: Math.min(127, Math.max(0, item.pitch + d.deltaPitch)),
    };
  }
  const r = resizeDrag.value;
  if (r && r.index === index) return { ...original, duration: r.next };
  return original;
}

function noteStyle(note: Note): Record<string, string> {
  return {
    top: `${(HIGH - note.pitch) * ROW_H + 1}px`,
    left: `${(clipStart.value + note.start) * timeline.zoom}px`,
    width: `${Math.max(8, note.duration * timeline.zoom)}px`,
  };
}

// ---------------------------------------------------------------------------
// 歌词模式：点音符就地填词
// ---------------------------------------------------------------------------

/** 正在编辑的音符（内联输入框的位置与草稿）。 */
const lyricEdit = ref<{
  id: number;
  value: string;
  top: number;
  left: number;
  width: number;
} | null>(null);
const lyricInput = ref<HTMLInputElement | null>(null);

/** 打开某个音符的内联歌词输入框（`index` 是片段内序号）。 */
async function openLyricEditor(index: number): Promise<void> {
  const c = clip.value;
  if (!c) return;
  const note = c.notes[index];
  if (!note || typeof note.id !== "number") return;
  selection.selectNote(index);
  lyricEdit.value = {
    id: note.id,
    value: note.lyric ?? "",
    top: (HIGH - note.pitch) * ROW_H,
    left: (clipStart.value + note.start) * timeline.zoom,
    width: Math.max(72, note.duration * timeline.zoom),
  };
  await nextTick();
  lyricInput.value?.focus();
  lyricInput.value?.select();
}

/** 提交歌词；`advance` = 跳到下一个该填的音符（Enter 的行为）。
 *
 * 一个音只唱**一个记号**（汉字 + 可选声调 / 一个英文词）。一次输入了多个记号时，
 * 第一个留在这个音，剩下的**按起点顺序自动填到后面的音符上**——「一句歌词打进去」是
 * 最自然的操作。返回/跳转都停在最后一个被填的音符之后。
 */
async function commitLyric(advance: boolean): Promise<void> {
  const edit = lyricEdit.value;
  lyricEdit.value = null;
  if (!edit) return;
  const t = trackId.value;
  const c0 = clip.value;
  if (t === null || !c0) return;
  const clipId = c0.id;

  const tokens = splitLyrics(edit.value);
  const first = tokens[0] ?? "";
  const patches: NotePatch[] = [];
  const before = c0.notes.find((n) => n.id === edit.id);
  if (before && (before.lyric ?? "") !== first) patches.push({ id: edit.id, lyric: first });

  // 溢出：按起点（同起点按音高）排序，接在当前音后面依次填。
  let lastFilled = edit.id;
  if (tokens.length > 1) {
    const order = [...c0.notes]
      .filter((n) => typeof n.id === "number")
      .sort((a, b) => a.start - b.start || a.pitch - b.pitch);
    const at = order.findIndex((n) => n.id === edit.id);
    for (let k = 1; k < tokens.length; k += 1) {
      const target = order[at + k];
      const targetId = target?.id;
      if (!target || typeof targetId !== "number") break;
      lastFilled = targetId;
      if ((target.lyric ?? "") === tokens[k]) continue;
      patches.push({ id: targetId, lyric: tokens[k] });
    }
  }

  if (patches.length > 0) {
    try {
      await store.updateNotes(t, clipId, patches);
    } catch (err) {
      layout.notify(i18n.t("error.updateNotes", { error: String(err) }));
      return;
    }
  }
  if (!advance) return;

  const c = clip.value;
  if (!c) return;
  const order = [...c.notes]
    .filter((n) => typeof n.id === "number")
    .sort((a, b) => a.start - b.start || a.pitch - b.pitch);
  const at = order.findIndex((n) => n.id === lastFilled);
  const nextNote = order[at + 1];
  if (!nextNote) return;
  const nextIndex = c.notes.findIndex((n) => n.id === nextNote.id);
  if (nextIndex >= 0) await openLyricEditor(nextIndex);
}

// 切走鼠标模式时收起内联输入（避免浮框留在别的工具上）。
watch(
  () => layout.tool,
  (tool) => {
    if (tool !== "lyric") lyricEdit.value = null;
  },
);

/** Enter：输入法组词中的回车不算提交。 */
function onLyricEnter(e: KeyboardEvent): void {
  if (e.isComposing) return;
  e.preventDefault();
  void commitLyric(true);
}

/**
 * 音符的悬浮说明：基础信息 + 扫弦偏移 / 连奏（都只在非缺省时才写出来）。
 *
 * 扫弦在卷帘里**不挪位置**——音符画在记谱位置上（网格保持诚实），偏移靠这行文字与检查器读数。
 */
function noteTitle(note: Note): string {
  const parts = [
    i18n.t("edit.noteTitle", {
      name: noteName(note.pitch),
      start: note.start.toFixed(2),
      velocity: note.velocity,
      volume: note.volume,
    }),
  ];
  if (note.offset) parts.push(i18n.t("edit.noteOffset", { beats: note.offset.toFixed(3) }));
  if (note.legato) parts.push(i18n.t("edit.noteLegato"));
  if (note.channel != null) parts.push(i18n.t("edit.noteChannel", { n: note.channel + 1 }));
  if (note.pressure != null) parts.push(i18n.t("edit.notePressure", { value: note.pressure }));
  if (note.lyric) parts.push(i18n.t("edit.noteLyric", { text: note.lyric }));
  const expr = note.expr;
  if (expr) {
    const bits: string[] = [];
    if (expr.bend || expr.bend_to) {
      bits.push(`bend ${expr.bend ?? 0}→${expr.bend_to ?? expr.bend ?? 0}¢`);
    }
    if (expr.vibrato) {
      bits.push(`vib ±${expr.vibrato}¢ @${(expr.vibrato_rate || 5.5).toFixed(1)}Hz`);
    }
    if (bits.length > 0) parts.push(i18n.t("edit.notePitchExpr", { expr: bits.join(", ") }));
  }
  return parts.join(" · ");
}

// ---------------------------------------------------------------------------
// 指针按下
// ---------------------------------------------------------------------------

/** 分隔模式：在指针处切分当前片段（点音符或空白都算）。 */
async function splitCurrentAt(clientX: number, clientY: number): Promise<void> {
  const c = clip.value;
  const t = trackId.value;
  if (!c || t === null) return;
  const beat = pointAt(clientX, clientY).beat;
  if (!(beat > c.start + 1e-6 && beat < c.start + c.length - 1e-6)) return;
  try {
    await store.splitClip(t, c.id, beat);
    layout.notify(i18n.t("arrange.clipSplit"));
  } catch (err) {
    layout.notify(i18n.t("error.splitClip", { error: String(err) }));
  }
}

function onNotePointerDown(e: PointerEvent, index: number): void {
  // 右键：便捷模式交给 contextmenu 直接删；框选模式在这里起一个「删除框」——
  // 拖出去就批量删框里的音符，原地松手只删指针下这一个。
  if (e.button === 2) {
    if (layout.tool === "marquee") {
      e.stopPropagation();
      startErase(e, index);
    }
    return;
  }
  if (e.button !== 0) return;
  e.stopPropagation();

  // 歌词模式：点音符 → 就地输入；不进入拖动。
  if (layout.tool === "lyric") {
    e.preventDefault();
    void openLyricEditor(index);
    return;
  }

  // 分隔模式：点音符也按「切开片段」处理。
  if (layout.tool === "split") {
    void splitCurrentAt(e.clientX, e.clientY);
    return;
  }

  if (e.metaKey || e.ctrlKey) {
    selection.toggleNote(index);
    return;
  }
  if (!selection.isNoteSelected(index)) {
    selection.selectNote(index);
  }

  e.preventDefault();
  document.getSelection()?.removeAllRanges();
  capturePointer(e.currentTarget, e.pointerId);
  const p = pointAt(e.clientX, e.clientY);
  const indices = selection.noteIndices.length > 0 ? selection.noteIndices : [index];
  const c = clip.value;
  if (!c) return;
  const base = indices
    .map((i) => (i >= 0 && i < c.notes.length ? { index: i, note: { ...c.notes[i] } } : null))
    .filter((x): x is { index: number; note: Note } => x !== null);

  const baseMap = new Map(base.map((b) => [b.index, b.note]));
  moveDrag.value = { originBeat: p.beat, originPitch: p.pitch, base, baseMap, deltaBeat: 0, deltaPitch: 0, moved: false };
  pointerClient.x = e.clientX;
  pointerClient.y = e.clientY;
  mode.value = "move";
  ensureAutoScroll();
}

function onResizePointerDown(e: PointerEvent, index: number, note: Note): void {
  if (e.button !== 0 || layout.tool === "lyric") return;
  e.stopPropagation();
  e.preventDefault();
  document.getSelection()?.removeAllRanges();
  selection.selectNote(index);
  e.preventDefault();
  document.getSelection()?.removeAllRanges();
  capturePointer(e.currentTarget, e.pointerId);
  const p = pointAt(e.clientX, e.clientY);
  resizeDrag.value = { index, originBeat: p.beat, base: note.duration, next: note.duration, moved: false };
  pointerClient.x = e.clientX;
  pointerClient.y = e.clientY;
  mode.value = "resize";
  ensureAutoScroll();
}

/** 卷帘空白处按下：右键在框选模式 = 框选删除；Shift/Alt 或「框选模式」→ 框选；否则左键拖拽创建音符。 */
function onRollPointerDown(e: PointerEvent): void {
  const c = clip.value;
  const t = trackId.value;
  if (!c || t === null) return;

  // 右键：只有框选模式有含义——起一个删除框（拖出去批量删，原地松手什么也不删）。
  // 便捷模式的右键删除由音符自己的 contextmenu 处理，绘制模式右键仍是菜单。
  if (e.button === 2) {
    if (layout.tool === "marquee") startErase(e, null);
    return;
  }
  if (e.button !== 0) return;

  // 分隔模式：在点击处切分当前片段。
  if (layout.tool === "split") {
    void splitCurrentAt(e.clientX, e.clientY);
    return;
  }

  // 歌词模式：点空白 = 收起输入框。
  if (layout.tool === "lyric") {
    void commitLyric(false);
    return;
  }

  // 顶栏的鼠标模式决定左键的默认含义；Shift/Alt 随时可以临时切到框选。
  const wantsMarquee = e.shiftKey || e.altKey || layout.tool === "marquee";
  if (wantsMarquee) {
    e.preventDefault();
    document.getSelection()?.removeAllRanges();
    capturePointer(e.currentTarget, e.pointerId);
    const pt = contentPointOf(e.clientX, e.clientY);
    mode.value = "marquee";
    marquee.anchorX = marquee.curX = pt.x;
    marquee.anchorY = marquee.curY = pt.y;
    pointerClient.x = e.clientX;
    pointerClient.y = e.clientY;
    ensureAutoScroll();
    return;
  }

  e.preventDefault();
  document.getSelection()?.removeAllRanges();
  capturePointer(e.currentTarget, e.pointerId);
  const p = pointAt(e.clientX, e.clientY);
  selection.clearNotes();
  create.pitch = p.pitch;
  create.from = p.rel;
  create.to = p.rel;
  pointerClient.x = e.clientX;
  pointerClient.y = e.clientY;
  mode.value = "create";
  ensureAutoScroll();
  // 落笔就响：画音符的人要立刻听到这个音高。
  audition(p.pitch);
}

/** 右键空白处：只给「粘贴」（在指针所在的拍位落音符）。 */
function onRollContextMenu(e: MouseEvent): void {
  e.preventDefault();
  // 便捷 / 框选模式里右键不是「菜单」：便捷的删除由音符自己处理，框选是拖删除框。
  if (layout.tool === "quick" || layout.tool === "marquee") return;
  if ((e.target as HTMLElement).closest(".roll-note")) return;
  const c = clip.value;
  if (!c) return;
  const rel = Math.max(0, pointAt(e.clientX, e.clientY).rel);
  const hasNote = clipboard.payload?.kind === "note";
  ctxMenu.value = {
    x: e.clientX,
    y: e.clientY,
    items: [
      {
        id: "paste",
        label: i18n.t("common.paste"),
        icon: ClipboardDocumentIcon,
        keys: [modKey, "V"],
        disabled: !hasNote,
      },
    ],
    run: (id) => {
      if (id === "paste") void pasteNoteAt(rel);
    },
  };
}

/** 右键音符：绘制模式出菜单；便捷模式直接删除；框选模式的删除框已经在 pointerdown 里起手。 */
function onNoteContextMenu(e: MouseEvent, index: number): void {
  e.preventDefault();
  e.stopPropagation();
  if (layout.tool === "marquee") return;
  if (layout.tool === "quick") {
    const target = clip.value?.notes[index];
    if (!target) return;
    const indices =
      selection.isNoteSelected(index) && selection.noteIndices.length > 1
        ? [...selection.noteIndices]
        : [index];
    void deleteNotes(indices);
    return;
  }
  const c = clip.value;
  const note = c?.notes[index];
  if (!c || !note) return;
  const wasSelected = selection.isNoteSelected(index);
  if (!wasSelected) selection.selectNote(index);
  const indices = wasSelected ? [...selection.noteIndices] : [index];
  const single = indices.length === 1;
  const rel = Math.max(0, pointAt(e.clientX, e.clientY).rel);
  const hasNote = clipboard.payload?.kind === "note";
  ctxMenu.value = {
    x: e.clientX,
    y: e.clientY,
    items: [
      {
        id: "copy",
        label: i18n.t("common.copy"),
        icon: DocumentDuplicateIcon,
        keys: [modKey, "C"],
        disabled: !single,
      },
      {
        id: "cut",
        label: i18n.t("common.cut"),
        icon: ScissorsIcon,
        keys: [modKey, "X"],
        disabled: !single,
      },
      {
        id: "paste",
        label: i18n.t("common.paste"),
        icon: ClipboardDocumentIcon,
        keys: [modKey, "V"],
        disabled: !hasNote,
        divided: true,
      },
      {
        id: "delete",
        label:
          indices.length > 1
            ? i18n.t("menu.withCount", { label: i18n.t("common.delete"), count: indices.length })
            : i18n.t("common.delete"),
        icon: TrashIcon,
        keys: ["Del"],
        danger: true,
        divided: true,
      },
    ],
    run: (id) => {
      if (id === "copy") clipboard.copyNote(note);
      else if (id === "cut") {
        clipboard.copyNote(note);
        void deleteNotes(indices);
      } else if (id === "paste") void pasteNoteAt(rel);
      else if (id === "delete") void deleteNotes(indices);
    },
  };
}

// ---------------------------------------------------------------------------
// 试听（画音符 / 拖音符 / 点左侧琴键都会出声）
// ---------------------------------------------------------------------------

/**
 * 同一时刻只响一个音。
 *
 * 画音符时鼠标一路扫过很多行，如果每个音都留着会叠成噪音；所以记住当前响的那个，
 * 换音高时先把上一个松开。走的是插件的试听通道：不写工程、不进撤销历史、不等传输。
 */
const auditioning = ref<number | null>(null);

function audition(pitch: number): void {
  const t = trackId.value;
  if (t === null || pitch === auditioning.value) return;
  if (auditioning.value !== null) void auditionNote(t, auditioning.value, 0, false);
  auditioning.value = pitch;
  void auditionNote(t, pitch, 100, true);
}

function stopAudition(): void {
  const t = trackId.value;
  if (auditioning.value === null) return;
  if (t !== null) void auditionNote(t, auditioning.value, 0, false);
  auditioning.value = null;
}

/** 左侧琴键：按住即响，划过去换音高。 */
const keyDragging = ref(false);

function onKeyPointerDown(pitch: number, e: PointerEvent): void {
  keyDragging.value = true;
  audition(pitch);
  (e.currentTarget as HTMLElement).releasePointerCapture?.(e.pointerId);
}

function onKeyPointerEnter(pitch: number): void {
  if (keyDragging.value) audition(pitch);
}

/** MIDI 音高夹到合法范围。 */
function clampPitch(pitch: number): number {
  return Math.min(127, Math.max(0, pitch));
}

// ---------------------------------------------------------------------------
// 指针移动
// ---------------------------------------------------------------------------

const AUTO_SCROLL_EDGE_X = 56;
const AUTO_SCROLL_EDGE_Y = 40;

function edgeScrollStep(coord: number, min: number, max: number, edge: number): number {
  if (coord > max - edge) return Math.min(36, Math.max(4, (coord - (max - edge)) * 0.4));
  if (coord < min + edge) return -Math.min(36, Math.max(4, (min + edge - coord) * 0.4));
  return 0;
}

function updateDragAt(clientX: number, clientY: number): void {
  switch (mode.value) {
    case "create": {
      const p = pointAt(clientX, clientY);
      create.to = p.rel;
      // 划到哪一行就试听哪一行——「画出音符的瞬间也该听到音高」。
      if (p.pitch !== create.pitch) audition(p.pitch);
      break;
    }
    case "move": {
      const d = moveDrag.value;
      if (!d) break;
      const p = pointAt(clientX, clientY);
      const step = stepAt(p.beat);
      const raw = p.beat - d.originBeat;
      const snapped = step === null ? raw : Math.round(raw / step) * step;

      let minStart = Number.POSITIVE_INFINITY;
      let minPitch = 127;
      let maxPitch = 0;
      for (const b of d.base) {
        if (b.note.start < minStart) minStart = b.note.start;
        if (b.note.pitch < minPitch) minPitch = b.note.pitch;
        if (b.note.pitch > maxPitch) maxPitch = b.note.pitch;
      }
      if (!Number.isFinite(minStart)) minStart = 0;
      const db = Math.max(snapped, -minStart);
      const dp = Math.min(127 - maxPitch, Math.max(-minPitch, p.pitch - d.originPitch));

      if (db !== d.deltaBeat || dp !== d.deltaPitch) {
        d.deltaBeat = db;
        d.deltaPitch = dp;
        d.moved = true;
        // 拖音符时听到「到达的那个音高」。
        audition(clampPitch(d.originPitch + dp));
      }
      break;
    }
    case "resize": {
      const r = resizeDrag.value;
      if (!r) break;
      const p = pointAt(clientX, clientY);
      const next = Math.max(MIN_CREATE_BEATS, snapToGrid(r.base + (p.beat - r.originBeat)));
      if (next !== r.next) {
        r.next = next;
        r.moved = true;
      }
      break;
    }
    case "marquee": {
      const pt = contentPointOf(clientX, clientY);
      marquee.curX = pt.x;
      marquee.curY = pt.y;
      break;
    }
    case "erase": {
      const pt = contentPointOf(clientX, clientY);
      marquee.curX = pt.x;
      marquee.curY = pt.y;
      const drag = eraseDrag.value;
      if (
        drag &&
        !drag.moved &&
        (Math.abs(clientX - drag.x) > ERASE_DRAG_PX || Math.abs(clientY - drag.y) > ERASE_DRAG_PX)
      ) {
        drag.moved = true;
      }
      break;
    }
    default:
      break;
  }
}

function stepAutoScroll(): void {
  autoScrollRaf = null;
  if (!mode.value) return;
  const el = scroller.value;
  if (el) {
    const r = el.getBoundingClientRect();
    const dx = edgeScrollStep(pointerClient.x, r.left, r.right, AUTO_SCROLL_EDGE_X);
    const dy = edgeScrollStep(pointerClient.y, r.top, r.bottom, AUTO_SCROLL_EDGE_Y);
    let scrolled = false;
    if (dx !== 0) {
      const maxX = Math.max(0, el.scrollWidth - el.clientWidth);
      const nextX = Math.min(maxX, Math.max(0, el.scrollLeft + dx));
      if (Math.abs(nextX - el.scrollLeft) >= 0.5) {
        applyingScroll = true;
        el.scrollLeft = nextX;
        timeline.scrollLeft = nextX;
        applyingScroll = false;
        scrolled = true;
      }
    }
    if (dy !== 0) {
      const maxY = Math.max(0, el.scrollHeight - el.clientHeight);
      const nextY = Math.min(maxY, Math.max(0, el.scrollTop + dy));
      if (Math.abs(nextY - el.scrollTop) >= 0.5) {
        el.scrollTop = nextY;
        scrollTop.value = nextY;
        scrolled = true;
      }
    }
    if (scrolled) updateDragAt(pointerClient.x, pointerClient.y);
  }
  autoScrollRaf = requestAnimationFrame(stepAutoScroll);
}

function ensureAutoScroll(): void {
  if (autoScrollRaf === null) autoScrollRaf = requestAnimationFrame(stepAutoScroll);
}

function stopAutoScroll(): void {
  if (autoScrollRaf !== null) {
    cancelAnimationFrame(autoScrollRaf);
    autoScrollRaf = null;
  }
}

function onPointerMove(e: PointerEvent): void {
  pointerClient.x = e.clientX;
  pointerClient.y = e.clientY;
  updateDragAt(e.clientX, e.clientY);
}

function onWindowPointerMove(e: PointerEvent): void {
  if (!mode.value) return;
  onPointerMove(e);
}

// ---------------------------------------------------------------------------
// 指针松开
// ---------------------------------------------------------------------------

async function onPointerUp(): Promise<void> {
  stopAutoScroll();
  // 试听收尾放在最前面：无论这次手势是画、是拖、还是点琴键，都要松开那个音。
  keyDragging.value = false;
  stopAudition();

  const current = mode.value;
  mode.value = null;
  const c = clip.value;
  const t = trackId.value;
  if (!c || t === null) return;

  if (current === "create") {
    const from = Math.min(create.from, create.to);
    const span = Math.abs(create.to - create.from);
    // 拖动距离即音符时长；原地点击用「上一次选中的时长」。
    const duration = span >= MIN_CREATE_BEATS ? span : selection.lastNoteLength;
    const index = c.notes.length;
    try {
      await store.addNote(t, c.id, {
        pitch: create.pitch,
        start: from,
        duration,
        velocity: 100,
        volume: 127,
      });
      selection.selectNote(index);
      selection.rememberNoteLength(duration);
    } catch (err) {
      layout.notify(i18n.t("error.addNote", { error: String(err) }));
    }
    return;
  }

  if (current === "move") {
    const d = moveDrag.value;
    moveDrag.value = null;
    if (!d || !d.moved) return;
    const entries: NoteEdit[] = d.base.map((b) => ({
      index: b.index,
      note: {
        ...b.note,
        start: Math.max(0, b.note.start + d.deltaBeat),
        pitch: Math.min(127, Math.max(0, b.note.pitch + d.deltaPitch)),
      },
    }));
    try {
      await store.setNotes(t, c.id, entries);
    } catch (err) {
      layout.notify(i18n.t("error.moveNote", { error: String(err) }));
    }
    return;
  }

  if (current === "resize") {
    const r = resizeDrag.value;
    resizeDrag.value = null;
    if (!r || !r.moved) return;
    const note = c.notes[r.index];
    if (!note) return;
    try {
      await store.setNote(t, c.id, r.index, { ...note, duration: r.next });
    } catch (err) {
      layout.notify(i18n.t("error.resizeNote", { error: String(err) }));
    }
    return;
  }

  if (current === "erase") {
    const drag = eraseDrag.value;
    eraseDrag.value = null;
    if (!drag) return;
    // 原地点击：指针下的音符在框选集合里就删整组（和便捷模式一致），否则只删它一个；
    // 拖动过：删掉框内所有音符（含滚屏外音符）。
    if (!drag.moved) {
      if (drag.target !== null) {
        const selected = selection.noteIndices;
        const batch = selected.length > 1 && selected.includes(drag.target);
        await deleteNotes(batch ? [...selected] : [drag.target]);
      }
      return;
    }
    await deleteNotes(notesInMarquee(c));
    return;
  }

  if (current === "marquee") {
    selection.setNoteSelection(notesInMarquee(c));
    return;
  }
}

async function deleteNotes(indices: number[]): Promise<void> {
  const c = clip.value;
  const t = trackId.value;
  if (!c || t === null || indices.length === 0) return;
  try {
    await store.removeNotes(t, c.id, indices);
    // 序号会因删除而位移，选择必须清空（不能指向错位的音符）。
    selection.clearNotes();
    layout.notify(
      indices.length === 1
        ? i18n.t("edit.noteRemoved")
        : i18n.t("edit.notesRemoved", { count: indices.length }),
    );
  } catch (err) {
    layout.notify(i18n.t("error.removeNote", { error: String(err) }));
  }
}

// ---------------------------------------------------------------------------
// 参数车道（卷帘下方泳道）
// ---------------------------------------------------------------------------

/**
 * 下窗口当前显示哪个视图：控制器 / 乐谱 / MIDI 键盘。
 *
 * 视图与参数目标是**两个独立状态**：视图切换在表头左侧的三格图标里，参数下拉只负责
 * 力度 / 压力 / 通道 / 自动化参数。持久化在 layout store，切走再回来不丢。
 */
const controllerView = computed({
  get: () => layout.controllerView,
  set: (value: LaneView) => {
    if (value === "lane" || value === "score" || value === "keyboard") {
      layout.controllerView = value as EditLaneView;
    }
  },
});

/** 控制器泳道当前选中的参数目标（不再包含 `score` / `keyboard`）。 */
const controllerTargetKey = computed({
  get: () => layout.controllerTarget,
  set: (value: string) => (layout.controllerTarget = value),
});
/** 该轨道可自动化的**全部**目标（轨道混音 / 乐器 / 效果器）——与编排视图的自动化车道同一份列表。 */
const controllerAllTargets = computed(() =>
  automationTargetsFor(selection.track, plugins.paramsOf, i18n.t),
);
/** 显式绑定的键；`null` = 没有记录 → 用默认精选（`[]` = 用户显式全解绑，不回落）。 */
const controllerBound = computed(() =>
  selection.trackId === null ? null : bindings.explicit(selection.trackId),
);
/** 默认绑定集（精选表拼上 `inst:` / `fx<i>:` 前缀）：没有显式记录时用它。 */
const controllerFallback = computed(() => defaultBoundKeys(selection.track));
/** 已经有曲线的键（已用但可能已解绑）——这些必须一直留在下拉里。 */
const controllerUsed = computed(() =>
  (selection.track?.automation ?? []).filter((l) => l.points.length > 0).map((l) => l.param),
);
/**
 * 泳道下拉里实际看到的收窄结果：增益 / 声像 + 已绑定 + 已有曲线（`力度` 由 `ControllerLane`
 * 自己加在最前面，不在这里）。
 */
const controllerTargets = computed(() =>
  curateTargets(controllerAllTargets.value, {
    bound: controllerBound.value,
    fallbackBound: controllerFallback.value,
    usedKeys: controllerUsed.value,
  }),
);
/** 选中目标当前的曲线点（就是 `Track.automation` 里那条，与编排视图共用）。 */
const controllerCurvePoints = computed<AutomationPoint[]>(() => {
  const key = controllerTargetKey.value;
  const lane = selection.track?.automation?.find((l) => l.param === key);
  return lane?.points ?? [];
});

/** 提交曲线（一次拖拽 = 一条撤销记录）。 */
async function applyControllerCurve(points: AutomationPoint[]): Promise<void> {
  const t = selection.trackId;
  if (t === null) return;
  try {
    await store.setAutomation(t, controllerTargetKey.value, points);
  } catch (err) {
    layout.notify(i18n.t("error.setAutomation", { error: String(err) }));
  }
}

/** 泳道表头的「＋ 添加参数…」：打开参数页，作用域是当前轨道（没有轨道就什么也不做）。 */
function onBrowseLane(): void {
  const t = selection.trackId;
  if (t === null) return;
  browser.open({ trackId: t });
}

// 进视图 / 换轨道时确保**乐器与整条效果链**的参数表已在（外部插件懒加载；
// `ensureParams` 对已缓存的表是空操作）。外部效果器的参数表也要在，否则目标下拉里会缺项。
watch(
  () => [
    selection.track?.instrument?.plugin_id,
    ...(selection.track?.effects ?? []).map((fx) => fx.plugin_id),
  ],
  (ids) => {
    for (const id of ids) if (id) void plugins.ensureParams(id);
  },
  { immediate: true },
);
// 参数目标消失（乐器 / 效果器被删）时回落到力度。逐音符属性（力度 / 压力 / 通道）不在
// 曲线列表里，但它们是一直可用的参数目标，不能被这条兜底逻辑踢掉。
watch(
  controllerTargets,
  (list) => {
    const keep = new Set(["velocity", "pressure", "channel"]);
    if (!keep.has(controllerTargetKey.value) && !list.some((t) => t.key === controllerTargetKey.value)) {
      controllerTargetKey.value = "velocity";
    }
  },
  { immediate: true },
);

/** 把属性改动应用到全部所选音符（一次提交 = 一条撤销记录）。 */
async function applyToSelection(patch: Partial<Note>): Promise<void> {
  const c = clip.value;
  const t = trackId.value;
  if (!c || t === null) return;
  const entries: NoteEdit[] = selection.noteIndices
    .map((i) => (i >= 0 && i < c.notes.length ? { index: i, note: { ...c.notes[i], ...patch } } : null))
    .filter((x): x is NoteEdit => x !== null);
  if (entries.length === 0) return;
  try {
    await store.setNotes(t, c.id, entries);
  } catch (err) {
    layout.notify(i18n.t("error.editNote", { error: String(err) }));
  }
}

// ---------------------------------------------------------------------------
// 轨道切换：尽量切到「同一时刻」的片段；空轨道留在本视图
// ---------------------------------------------------------------------------

/** 某轨道里覆盖指定拍位置的片段。 */
function clipCovering(track: number, beats: number) {
  const t = store.project?.tracks.find((x) => x.id === track);
  if (!t) return null;
  return t.clips.find((c) => beats >= c.start && beats < c.start + c.length) ?? null;
}

/** 某轨道里离指定拍最近的片段（按区间到该拍的距离）。 */
function nearestClip(track: number, beats: number) {
  const t = store.project?.tracks.find((x) => x.id === track);
  if (!t || t.clips.length === 0) return null;
  let best = t.clips[0]!;
  let bestDistance = Number.POSITIVE_INFINITY;
  for (const c of t.clips) {
    const distance =
      beats < c.start ? c.start - beats : beats > c.start + c.length ? beats - (c.start + c.length) : 0;
    if (distance < bestDistance) {
      bestDistance = distance;
      best = c;
    }
  }
  return best;
}

/**
 * 在钢琴卷帘界面点左侧音轨栏换轨道时：
 * 1. 该轨道在**当前播放头位置**有片段 → 直接切到那个片段（"同一时刻的片段"）；
 * 2. 没有，但这条轨道有别的片段 → 切到时间上最近的那个，别让卷帘空着；
 * 3. 真·空轨道 → **留在本视图**显示空态（那里有「新建片段」入口），
 *    绝不弹回编排——用户可能就是想在这条空轨道上直接开一段。
 *
 * 从编排双击片段进来时 `trackId` 不变，所以不会误触发。
 */
/**
 * 把编辑焦点落到某条轨道的片段上：
 * 1. 播放头位置有片段 → 那个；
 * 2. 没有但有别的片段 → 时间上最近的；
 * 3. 真·空轨道 → 不选片段（卷帘显示空态，那里有「新建片段」入口）。
 */
function focusClip(track: number): void {
  const target = clipCovering(track, transport.positionBeats) ?? nearestClip(track, transport.positionBeats);
  selection.selectClip(track, target ? target.id : null);
}

watch(
  () => selection.trackId,
  (id, prev) => {
    if (id === null || id === prev) return;
    focusClip(id);
  },
);

// ---------------------------------------------------------------------------
// 空状态：轨道上没有片段时给一个直接可用的入口
// ---------------------------------------------------------------------------

/**
 * 当前轨道还没有片段时，一键建一个 1 小节片段并选中它。
 *
 * 起点取**播放头吸附到网格**的位置，而不是 0：用户切到空轨道往往就是想在当前听到的地方
 * 接着写，建到曲首等于让他再拖一次。
 */
async function createClipHere(): Promise<void> {
  const t = trackId.value;
  if (t === null) return;
  try {
    const start = Math.max(0, timeline.snapBeats(transport.positionBeats));
    await store.addClip(t, start, beatsPerBar.value);
    const track = store.project?.tracks.find((x) => x.id === t);
    const created = track?.clips[track.clips.length - 1];
    if (created) selection.selectClip(t, created.id);
  } catch (err) {
    layout.notify(i18n.t("error.addClip", { error: String(err) }));
  }
}

// ---------------------------------------------------------------------------
// 滚动 / 缩放
// ---------------------------------------------------------------------------

/** 自己滚动：横向写回共享时间轴，纵向留给琴键列同步。 */
function onScroll(): void {
  const el = scroller.value;
  if (!el) return;
  scrollTop.value = el.scrollTop;
  if (!applyingScroll && Math.abs(timeline.scrollLeft - el.scrollLeft) >= 1) {
    timeline.scrollLeft = el.scrollLeft;
  }
}

// 共享时间轴的滚动位置变了（另一个视图滚的、或者播放头跟随）→ 跟随。
watch(
  () => timeline.scrollLeft,
  (v) => {
    const el = scroller.value;
    if (!el || Math.abs(el.scrollLeft - v) < 1) return;
    applyingScroll = true;
    el.scrollLeft = v;
    requestAnimationFrame(() => {
      applyingScroll = false;
    });
  },
);

/** 滚轮的一格折算成多少像素（`deltaMode` 为行 / 页时 `deltaY` 不是像素）。 */
function wheelPixels(e: WheelEvent, pageSize: number): number {
  if (e.deltaMode === 1) return e.deltaY * 16;
  if (e.deltaMode === 2) return e.deltaY * pageSize;
  return e.deltaY;
}

/** Ctrl/Cmd + 滚轮缩放：锚点在指针下，两个视图同步。 */
function onWheel(e: WheelEvent): void {
  if (!(e.ctrlKey || e.metaKey)) return;
  e.preventDefault();
  const el = scroller.value;
  if (!el) return;
  const rect = el.getBoundingClientRect();
  el.scrollLeft = timeline.zoomAt(e.clientX - rect.left, e.deltaY < 0 ? 1.15 : 1 / 1.15);
}

/**
 * 卷帘**四周的固定栏**（左侧 60px 的标尺留白 + 琴键列、顶部标尺）上的滚轮。
 *
 * 这几块都在卷帘的滚动容器**之外**：它们不参与横向滚动（纵向靠 `scrollTop` 平移、横向靠
 * `translateX`），所以滚轮落在上面时浏览器找不到可滚的祖先，什么都不发生——鼠标从卷帘上
 * 移过来，就会觉得「左边 / 上面滚不动」。这里把滚轮显式转发给卷帘：纵向滚 `scrollTop`，
 * Ctrl/Cmd 与卷帘内一致地缩放（锚点落在卷帘左边缘，因为指针本就在它左边）。
 */
function onChromeWheel(e: WheelEvent): void {
  const el = scroller.value;
  if (!el) return;
  e.preventDefault();
  if (e.ctrlKey || e.metaKey) {
    const rect = el.getBoundingClientRect();
    el.scrollLeft = timeline.zoomAt(
      Math.max(0, e.clientX - rect.left),
      e.deltaY < 0 ? 1.15 : 1 / 1.15,
    );
    return;
  }
  el.scrollTop += wheelPixels(e, el.clientHeight);
}

const playheadPx = computed(() => transport.positionBeats * timeline.zoom);

/** 播放时让播放头保持在可视范围内。 */
watch(
  () => transport.positionBeats,
  (beats) => {
    if (!transport.playing) return;
    const el = scroller.value;
    if (!el) return;
    const x = beats * timeline.zoom;
    if (x < el.scrollLeft + 40 || x > el.scrollLeft + el.clientWidth - 80) {
      timeline.scrollLeft = Math.max(0, x - el.clientWidth * 0.25);
    }
  },
);

/**
 * 纵向滚到「这个片段的音符所在的地方」。
 *
 * 卷帘铺满整个钢琴音域 A0..C8（88 行 ≈ 1232px），可视窗远小于内容——
 * 不做这件事，进任意片段的卷帘都可能停在空白处，用户以为音符丢了。
 */
function revealNotes(): void {
  const el = scroller.value;
  if (!el) return;
  const pitches = clip.value?.notes.map((n) => n.pitch) ?? [];
  const center =
    pitches.length > 0 ? pitches.reduce((a, b) => a + b, 0) / pitches.length : (HIGH + LOW) / 2;
  const y = (HIGH - center) * ROW_H;
  el.scrollTop = Math.max(0, y - el.clientHeight / 2);
  scrollTop.value = el.scrollTop;
}

// 换片段 / 首次进入时都对准一次；外部替换音符导致全部音符落到当前视口外时也重新对准。
watch(() => `${selection.trackId}:${selection.clipId}`, () => {
  requestAnimationFrame(revealNotes);
});

watch(
  () => clip.value?.notes,
  (notes) => {
    if (mode.value || !notes || notes.length === 0) return;
    const el = scroller.value;
    if (!el || el.clientHeight <= 0) return;
    const top = el.scrollTop;
    const bottom = top + el.clientHeight;
    const anyVisible = notes.some((n) => {
      const y = (HIGH - n.pitch) * ROW_H;
      return y + ROW_H >= top && y <= bottom;
    });
    if (!anyVisible) requestAnimationFrame(revealNotes);
  },
);

// ---------------------------------------------------------------------------
// 键盘
// ---------------------------------------------------------------------------

function onKey(e: KeyboardEvent): void {
  const mod = e.metaKey || e.ctrlKey;
  if (mod && !e.shiftKey && !e.altKey && (e.code === "KeyA" || e.key.toLowerCase() === "a")) {
    if (isEditableTarget(e.target)) return;
    e.preventDefault();
    e.stopPropagation();
    document.getSelection()?.removeAllRanges();
    const c = clip.value;
    if (c && c.notes.length > 0) {
      selection.setNoteSelection(c.notes.map((_, i) => i));
    }
    return;
  }
  // 焦点在输入框/文本域里，或用户选了一段文字：其余按键归浏览器（见 `utils/editable.ts`）。
  if (shouldDeferToBrowser(e)) return;
  if (!mod && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
    const c = clip.value;
    const t = trackId.value;
    const indices = selection.noteIndices;
    if (!c || t === null || indices.length === 0) return;
    e.preventDefault();
    const rawStep = (e.key === "ArrowUp" ? 1 : -1) * (e.shiftKey ? 12 : 1);
    const valid = indices
      .map((i) => (i >= 0 && i < c.notes.length ? { index: i, note: c.notes[i]! } : null))
      .filter((x): x is { index: number; note: Note } => x !== null);
    if (valid.length === 0) return;
    let minPitch = 127;
    let maxPitch = 0;
    for (const v of valid) {
      if (v.note.pitch < minPitch) minPitch = v.note.pitch;
      if (v.note.pitch > maxPitch) maxPitch = v.note.pitch;
    }
    const dp = Math.min(127 - maxPitch, Math.max(-minPitch, rawStep));
    if (dp === 0) return;
    const entries: NoteEdit[] = valid.map((v) => ({
      index: v.index,
      note: { ...v.note, pitch: v.note.pitch + dp },
    }));
    const previewPitch = clampPitch(valid[valid.length - 1]!.note.pitch + dp);
    audition(previewPitch);
    if (arrowAuditionTimer !== null) window.clearTimeout(arrowAuditionTimer);
    arrowAuditionTimer = window.setTimeout(() => {
      arrowAuditionTimer = null;
      if (!mode.value && !keyDragging.value) stopAudition();
    }, 180);
    void store.setNotes(t, c.id, entries).catch((err) => {
      layout.notify(i18n.t("error.moveNote", { error: String(err) }));
    });
    return;
  }
  if (mod && e.key.toLowerCase() === "c") {
    const c = clip.value;
    const idx = selection.noteIndices;
    if (!c || idx.length !== 1) return;
    const note = c.notes[idx[0]!];
    if (note) {
      e.preventDefault();
      clipboard.copyNote(note);
    }
    return;
  }
  if (mod && e.key.toLowerCase() === "x") {
    const c = clip.value;
    const idx = selection.noteIndices;
    if (!c || idx.length !== 1) return;
    const note = c.notes[idx[0]!];
    if (!note) return;
    e.preventDefault();
    clipboard.copyNote(note);
    void deleteNotes([idx[0]!]);
    return;
  }
  if (mod && e.key.toLowerCase() === "v") {
    // 没有可粘贴的音符就别吞按键。
    if (clipboard.payload?.kind !== "note") return;
    e.preventDefault();
    void pasteNote();
    return;
  }
  if (e.key !== "Delete" && e.key !== "Backspace") return;
  if (selection.noteIndices.length === 0) return;
  e.preventDefault();
  void deleteNotes([...selection.noteIndices]);
}

/** 粘贴：`at` 省略时副本落在该片段最后一个音符之后（右键菜单则落在指针处）。 */
async function pasteNote(): Promise<void> {
  await pasteNoteAt(null);
}

async function pasteNoteAt(at: number | null): Promise<void> {
  const p = clipboard.payload;
  const c = clip.value;
  const t = trackId.value;
  if (!p || p.kind !== "note" || !c || t === null) return;
  const start =
    at === null ? c.notes.reduce((m, n) => Math.max(m, n.start + n.duration), 0) : Math.max(0, at);
  try {
    const index = c.notes.length;
    await store.addNote(t, c.id, { ...p.note, start });
    selection.selectNote(index);
  } catch (err) {
    layout.notify(i18n.t("error.addNote", { error: String(err) }));
  }
}

/** 切换片段后清空音符选择（序号属于旧片段）。 */
watch(
  () => `${selection.trackId}:${selection.clipId}`,
  () => selection.clearNotes(),
);

// 记住当前选中音符的时长：单击空白新建音符时复用它。
watch(
  () => selection.note,
  (n) => {
    if (n) selection.rememberNoteLength(n.duration);
  },
  { immediate: true },
);

onMounted(() => {
  // 从别的视图回来时，`selection` 可能停在「有轨道、没片段」的状态（乐谱视图里切轨道不会选片段）。
  // 不补这一步，卷帘会显示「新建片段」空态——看起来就像轨道的片段凭空没了。
  if (selection.clip === null && selection.trackId !== null) focusClip(selection.trackId);
  window.addEventListener("keydown", onKey, true);
  window.addEventListener("pointermove", onWindowPointerMove);
  window.addEventListener("pointerup", onPointerUp);
  window.addEventListener("pointercancel", onPointerUp);
  // 可视区变宽 / 变窄（窗口缩放、面板拖动）都要重新补足刻度。
  resizeObserver = new ResizeObserver(reportViewportWidth);
  if (scroller.value) resizeObserver.observe(scroller.value);
  // 进视图时对齐共享时间轴的横向位置（从编排切过来时视角不变），纵向对准音符。
  requestAnimationFrame(() => {
    const el = scroller.value;
    if (el) el.scrollLeft = timeline.scrollLeft;
    revealNotes();
    reportViewportWidth();
  });
});
onUnmounted(() => {
  stopAutoScroll();
  if (arrowAuditionTimer !== null) {
    window.clearTimeout(arrowAuditionTimer);
    arrowAuditionTimer = null;
  }
  window.removeEventListener("keydown", onKey, true);
  window.removeEventListener("pointermove", onWindowPointerMove);
  window.removeEventListener("pointerup", onPointerUp);
  window.removeEventListener("pointercancel", onPointerUp);
  resizeObserver?.disconnect();
  resizeObserver = null;
});
</script>

<template>
  <div class="editor" dir="ltr">
    <!-- 顶部标尺：左侧 60px 与琴键列对齐；其余与卷帘内容同一横坐标原点。
         两块都在卷帘的滚动容器之外，滚轮要显式转发给卷帘（见 onChromeWheel）。 -->
    <div class="ruler-row">
      <div class="ruler-gutter" @wheel="onChromeWheel">
        <div class="scope-mini">
          <Md3Select
            :model-value="layout.rollScope"
            :options="scopeOptions"
            :label="i18n.t('edit.rollScope')"
            @select="setRollScope"
          />
        </div>
      </div>
      <div class="ruler-view" @wheel="onChromeWheel">
        <div class="ruler-inner" :style="{ width: rollWidth, transform: `translateX(${-timeline.scrollLeft}px)` }">
          <TimelineRuler />
        </div>
      </div>
    </div>

    <!-- 主体：琴键列（不随横向滚动）+ 卷帘 -->
    <div class="body-row">
      <div
        class="keys"
        role="group"
        :aria-label="i18n.t('edit.auditionKeys')"
        @wheel="onChromeWheel"
      >
        <div class="keys-inner" :style="{ transform: `translateY(${-scrollTop}px)` }">
          <div
            v-for="p in rows"
            :key="p"
            class="key"
            :class="[isBlack(p) ? 'black' : 'white', { on: auditioning === p }]"
            :title="i18n.t('edit.auditionKey', { name: noteName(p) })"
            @pointerdown="onKeyPointerDown(p, $event)"
            @pointerenter="onKeyPointerEnter(p)"
          >
            <span v-if="isBlack(p)" class="key-cap" />
            <span class="key-label" :class="{ octave: p % 12 === 0, black: isBlack(p) }">
              {{ noteName(p) }}
            </span>
          </div>
        </div>
      </div>

      <div ref="scroller" class="piano" @scroll="onScroll" @wheel="onWheel">
        <div
          ref="rollEl"
          class="roll"
          :class="{ 'quick-mode': layout.tool === 'quick' }"
          :style="{ width: rollWidth, height: rollHeight, ...rollGridStyle }"
          @pointerdown="onRollPointerDown"
          @pointermove="onPointerMove"
          @contextmenu="onRollContextMenu"
        >
          <!-- 黑键行的暗色带：让八度结构在网格里也看得见 -->
          <div v-for="p in rows" :key="p" class="roll-row" :class="{ black: isBlack(p) }" />

          <!-- 片段范围：音符该待的地方 -->
          <div v-if="clipBand" class="clip-band" :style="clipBand" />

          <!-- 拖拽创建的预览 -->
          <div
            v-if="mode === 'create'"
            class="note-ghost"
            :style="{
              top: `${(HIGH - create.pitch) * ROW_H + 1}px`,
              left: `${(clipStart + Math.min(create.from, create.to)) * timeline.zoom}px`,
              width: `${Math.max(2, Math.abs(create.to - create.from) * timeline.zoom)}px`,
            }"
          />

          <!-- ghost 参考层：当前片段之外的音符（同轨其他片段 / 其他轨道），只读、不参与命中 -->
          <div
            v-for="g in ghostNotes"
            :key="g.key"
            class="roll-note ghost"
            :style="{
              top: `${(HIGH - g.pitch) * ROW_H + 1}px`,
              left: `${g.left}px`,
              width: `${g.width}px`,
              backgroundColor: g.color,
            }"
          />

          <div
            v-for="(n, i) in clip?.notes ?? []"
            :key="i"
            class="roll-note"
            :class="{
              selected: selection.isNoteSelected(i),
              dragging: moveDrag?.baseMap.has(i),
              legato: !!noteOf(i, n).legato,
              'erase-cursor': layout.tool === 'quick',
            }"
            :style="noteStyle(noteOf(i, n))"
            :data-index="i"
            :title="noteTitle(noteOf(i, n))"
            @pointerdown="onNotePointerDown($event, i)"
            @contextmenu="onNoteContextMenu($event, i)"
          >
            <span v-if="noteOf(i, n).lyric" class="note-lyric" aria-hidden="true">
              {{ noteOf(i, n).lyric }}
            </span>
            <span
              class="note-handle"
              aria-hidden="true"
              @pointerdown="onResizePointerDown($event, i, n)"
            />
          </div>

          <!-- 歌词模式的内联输入：浮在音符上方，Enter 提交并跳到下一个音 -->
          <input
            v-if="lyricEdit"
            ref="lyricInput"
            v-model="lyricEdit.value"
            class="lyric-edit"
            type="text"
            maxlength="24"
            spellcheck="false"
            :title="i18n.t('edit.lyricInputHint')"
            :style="{
              top: `${lyricEdit.top - 6}px`,
              left: `${lyricEdit.left}px`,
              width: `${lyricEdit.width}px`,
            }"
            @pointerdown.stop
            @blur="commitLyric(false)"
            @keydown.enter="onLyricEnter"
            @keydown.esc.stop="lyricEdit = null"
          />

          <!-- 框选 / 橡皮框选：随卷帘内容一起滚屏与延伸 -->
          <div
            v-if="mode === 'marquee' || mode === 'erase'"
            class="marquee"
            :class="{ danger: mode === 'erase' }"
            :style="marqueeStyle"
          />

          <div class="playhead" :style="{ left: `${playheadPx}px` }" />
        </div>
      </div>

      <!-- 没有片段时的入口：覆盖整块卷帘、垂直居中。放在滚动容器**外**，
           否则遮罩会跟着内容滚走，只盖住可见区顶部、提示也会偏上。
           遮罩本身 `pointer-events: none`（滚轮穿透到卷帘），只有按钮会截住事件，
           所以滚轮也要在按钮上转发一次，否则停在按钮上就滚不动了。 -->
      <div v-if="!clip" class="roll-blank" @wheel="onChromeWheel">
        <p class="text-body-md">{{ i18n.t("edit.noClip") }}</p>
        <button v-if="trackId !== null" class="btn-filled" @click="createClipHere">
          {{ i18n.t("edit.createBarClip") }}
        </button>
      </div>
    </div>

    <!-- 底部窗格（顶栏开关控制，默认打开）：分隔线 + 控制器泳道。
         视图切换独立在表头左侧（控制器 / 乐谱 / 键盘），参数目标留在控制器表头里。 -->
    <template v-if="layout.showControllerLane">
      <!-- 卷帘与控制器泳道之间可拖拽 -->
      <PanelResizer side="bottom" @resize="layout.resizeLane($event)" />

      <!-- 乐谱窗格：视图切换器在最左，不再和参数下拉混在一起 -->
      <ScorePane
        v-if="controllerView === 'score'"
        context="edit"
        @update:view="controllerView = $event"
      />

      <!-- 虚拟 MIDI 键盘：同一个视图切换器里的第三格 -->
      <MidiKeyboardPane
        v-else-if="controllerView === 'keyboard'"
        context="edit"
        @update:view="controllerView = $event"
      />

      <!-- 控制器泳道：力度 = 逐音符直角条；其余目标 = 编排视图那条自动化曲线。
           本体高度比 `laneHeight` 少 6px（条形上下各 3px 留白），于是「顶边框 + 表头 + 本体」
           的总高与编排视图的自动化车道完全相等，浮动工具岛切视图时不会上下跳。 -->
      <ControllerLane
        v-else
        :notes="clip?.notes ?? []"
        :selected-indices="selection.noteIndices"
        :target-key="controllerTargetKey"
        :targets="controllerTargets"
        :offset-beats="clipStart"
        :content-height="layout.laneHeight - 6"
        :curve-points="controllerCurvePoints"
        @update:view="controllerView = $event"
        @update:target-key="(k: string) => (controllerTargetKey = k)"
        @select="selection.setNoteSelection($event)"
        @apply="applyToSelection"
        @delete="deleteNotes"
        @apply-curve="applyControllerCurve"
        @browse="onBrowseLane"
      />
    </template>

    <!-- 右键菜单：复制 / 剪切 / 粘贴 / 删除 -->
    <ContextMenu
      :open="ctxMenu !== null"
      :x="ctxMenu?.x ?? 0"
      :y="ctxMenu?.y ?? 0"
      :items="ctxMenu?.items ?? []"
      @select="runMenu($event)"
      @close="closeMenu"
    />
  </div>
</template>

<style scoped>
.editor {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  background-color: transparent;
  user-select: none;
  -webkit-user-select: none;
}
.editor ::selection {
  background: transparent;
}

/* ---- 顶部标尺 ---- */
.ruler-row {
  flex: 0 0 auto;
  display: flex;
  min-width: 0;
}
/* 与琴键列同宽：让标尺的横坐标原点与卷帘一致 */
.ruler-gutter {
  flex: 0 0 60px;
  /* 关键：flex item 默认 `min-width: auto`，内容一宽就会把这个槽位撑大——
     槽位一变宽，标尺的横坐标原点就和卷帘错开，播放头立刻对不上线。 */
  min-width: 0;
  overflow: hidden;
  height: 40px;
  display: flex;
  align-items: center;
  justify-content: flex-end;
  padding-right: 7px;
  background-color: var(--app-inset);
  border-bottom: 1px solid var(--grid-line-strong);
  border-right: 1px solid var(--grid-line-row);
}
/* 左上角的「可见范围」下拉：60px 的槽位要和琴键列等宽，所以只能塞一颗很小的药丸。
   用「外层包一层 + :deep」的写法（和 `GridSelect` 一样）：类加在组件**根元素**上时，
   `.scope-select :deep(.md3-select)` 是找后代、永远匹配不到——这是前面踩过的坑。 */
.scope-mini {
  flex: 0 0 auto;
  display: inline-flex;
  min-width: 0;
}
.scope-mini :deep(.md3-select) {
  /* 44 + 6(padding) + 2(边框) = 52 < 53 的可用宽度，字号压到 9.5px 才塞得下两个字 */
  width: 44px;
  height: 18px;
  padding: 0 2px 0 4px;
  gap: 1px;
  font-size: 9.5px;
  letter-spacing: 0;
}
.scope-mini :deep(.caret) {
  width: 8px;
  height: 8px;
}
.ruler-view {
  position: relative;
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
}
.ruler-inner {
  height: 40px;
}

/* ---- 主体 ---- */
.body-row {
  position: relative;
  flex: 1;
  min-height: 0;
  display: flex;
  min-width: 0;
}
/* 琴键列：不参与横向滚动，纵向由 scrollTop 同步 */
.keys {
  flex: 0 0 60px;
  overflow: hidden;
  background-color: var(--piano-white);
  border-right: 1px solid rgb(var(--md-outline-variant) / 0.65);
  box-shadow: 1px 0 0 rgb(var(--md-on-surface) / 0.06);
}
.keys-inner {
  will-change: transform;
}
.key {
  position: relative;
  height: 14px;
  display: flex;
  align-items: center;
  cursor: pointer;
  touch-action: none;
}
/* 白键：整行浅色，底部一条缝 */
.key.white {
  background-color: var(--piano-white);
  border-bottom: 1px solid var(--piano-edge);
}
/* 黑键：左侧一段深色短键，右侧露出下面的白键 */
.key.black {
  background-color: var(--piano-white);
}
/* 正在试听的那一行：整行点亮，一眼看得出在响哪个音。
   放在白/黑键规则**之后**，否则同特异度下会被它们盖掉。 */
.key.on {
  background-color: rgb(var(--md-primary) / 0.45);
}
.key.on .key-cap {
  background-color: rgb(var(--md-primary) / 0.75);
}
.key.on .key-label {
  color: rgb(var(--md-on-primary));
}
.key-cap {
  position: absolute;
  left: 0;
  top: 0;
  bottom: 0;
  width: 62%;
  background-color: var(--piano-black);
  border-bottom: 1px solid var(--piano-edge);
  border-top-right-radius: 3px;
  border-bottom-right-radius: 3px;
}
.key-label {
  position: relative;
  padding-left: 6px;
  font-size: 8.5px;
  line-height: 1;
  letter-spacing: -0.02em;
  color: rgb(var(--md-on-surface-muted));
  pointer-events: none;
  white-space: nowrap;
}
/* 黑键的音名让到深色键帽右侧，压在白键区域上 */
.key-label.black {
  margin-left: 38px;
  padding-left: 0;
  font-size: 8px;
}
/* 每个 C 加粗：八度分界一眼可辨，其余音名保持轻量 */
.key-label.octave {
  font-weight: 700;
  color: rgb(var(--md-on-surface));
}

/* 卷帘：横向滚动容器，内容原点 = 工程起点 */
.piano {
  position: relative;
  flex: 1 1 auto;
  min-width: 0;
  overflow: auto;
  background-color: var(--app-card);
  scrollbar-width: thin;
}
.roll {
  position: relative;
  min-width: 100%;
  cursor: crosshair;
}
.roll-row {
  height: 14px;
  border-bottom: 1px solid var(--grid-line-row);
}
/* 黑键行整行压暗：八度结构一眼可辨（这是钢琴卷帘的通用语言） */
.roll-row.black {
  background-color: var(--roll-black-tint);
}
/* 片段范围高亮 */
.clip-band {
  position: absolute;
  top: 0;
  bottom: 0;
  background-color: rgb(var(--md-primary) / 0.06);
  border-left: 1px solid rgb(var(--md-primary) / 0.45);
  border-right: 1px solid rgb(var(--md-primary) / 0.45);
  pointer-events: none;
}
/* 拖拽创建预览：虚线框 + 主色淡填充 */
.note-ghost {
  position: absolute;
  height: 12px;
  border-radius: 4px;
  border: 1px dashed rgb(var(--md-primary));
  background-color: rgb(var(--md-primary) / 0.25);
  pointer-events: none;
}
.roll-note {
  position: absolute;
  height: 12px;
  border-radius: 4px;
  background-color: rgb(var(--md-primary));
  cursor: grab;
  touch-action: none;
}
.roll-note.dragging {
  cursor: grabbing;
  opacity: 0.9;
}
/* ghost 参考层：别的片段 / 轨道的音符，只读。低透明度 + 不接事件，
   既看得见上下文，又不会挡住真实音符的拖拽。 */
.roll-note.ghost {
  opacity: 0.28;
  pointer-events: none;
  cursor: default;
}
/* 选中：只加一圈同色系描边，不做任何「蓝色高亮」 */
.roll-note.selected {
  box-shadow: 0 0 0 2px rgb(var(--md-surface)), 0 0 0 3px rgb(var(--md-primary));
}
/* 连奏：右边缘画成虚线——表示「这个音的 NoteOff 会一直延到下一个同音高」 */
.roll-note.legato {
  border-right: 3px dashed rgb(var(--md-surface) / 0.75);
}
/* 音符上的歌词：12px 高的音符里塞 9px 字，放不下就截断（完整内容在 tooltip 里）。
   用 `pointer-events: none` 保证点音符、拖时长的手势都不受影响。 */
.note-lyric {
  position: absolute;
  inset: 0;
  padding: 0 4px 0 3px;
  font-size: 9px;
  line-height: 12px;
  color: rgb(var(--md-on-primary));
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  pointer-events: none;
}
/* 歌词模式的内联输入框：压在音符上方，带一点阴影好跟网格分开。 */
.lyric-edit {
  position: absolute;
  z-index: 30;
  height: 22px;
  box-sizing: border-box;
  padding: 0 8px;
  border: none;
  border-radius: 7px;
  outline: none;
  font-family: inherit;
  font-size: 12px;
  color: rgb(var(--md-on-surface));
  background-color: rgb(var(--md-surface-container-highest));
  box-shadow: 0 0 0 1px rgb(var(--md-primary)), var(--md-elevation-2);
}
/* 右边缘的时长热区 */
.note-handle {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  width: 7px;
  cursor: ew-resize;
}
.roll-note:hover .note-handle {
  background-color: rgb(var(--md-on-primary) / 0.35);
}
.playhead {
  position: absolute;
  top: 0;
  bottom: 0;
  width: 2px;
  margin-left: -1px;
  background-color: rgb(var(--md-primary) / 0.9);
  pointer-events: none;
  z-index: 2;
}
/* 没有片段时的空状态：居中在可见区域，并给出一个可点的入口 */
.roll-blank {
  position: absolute;
  /* 只盖卷帘区（琴键列右侧 60px 起），横向保持原样；纵向铺满整块卷帘 */
  left: 60px;
  right: 0;
  top: 0;
  bottom: 0;
  z-index: 4;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  color: rgb(var(--md-on-surface-muted));
  background-color: rgb(var(--md-surface) / 0.55);
  pointer-events: none;
}
.roll-blank button {
  pointer-events: auto;
}
.marquee {
  position: absolute;
  z-index: 15;
  border: 1px solid rgb(var(--md-primary));
  background-color: rgb(var(--md-primary) / 0.16);
  pointer-events: none;
}
/* 便捷模式：光标提示「左键照常画，右键就是删除」 */
.roll-note.erase-cursor {
  cursor: cell;
}
/* 便捷模式：空白处右键不出菜单，给一个「可操作」的光标 */
.roll.quick-mode {
  cursor: cell;
}
.marquee.danger {
  border-color: rgb(var(--md-error));
  background-color: rgb(var(--md-error) / 0.16);
}
/* ---- 底部网格栏已并入控制器泳道表头（见 `ControllerLane`） ---- */
</style>
