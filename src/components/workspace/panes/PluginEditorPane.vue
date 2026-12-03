<script setup lang="ts">
/**
 * 插件界面：把当前轨道音色的编辑区放进右侧面板（一个独立标签页）。
 *
 * - **内置合成器**：直接由它自报的参数表渲染控件——这就是内置音色的「界面」。
 * - **外部插件（VST3 / CLAP）**：同样渲染参数表。插件**自带的原生界面**是原生窗口，没法嵌进
 *   网页视图，所以每个卡片给一个「打开界面」入口：有原生界面就开原生窗口（对着正在发声的
 *   实例），没有就开我们自己的参数窗口。
 *
 * 之所以占一个标签页（而不是塞进检查器）：复杂插件参数动辄几十上百个，
 * 侧边栏可以拖到很宽，正好用来慢慢调。
 */
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import PluginParamList from "@/components/common/PluginParamList.vue";
import RemotePluginView from "@/components/common/RemotePluginView.vue";
import PresetBar from "@/components/common/PresetBar.vue";
import SynthPanel from "@/components/workspace/panes/SynthPanel.vue";
import { canonicalPluginId, EFFECT_DEFAULTS, effectiveParams, SYNTH_ID } from "@/data/plugins";
import { useProjectStore } from "@/stores/project";
import { useSelectionStore } from "@/stores/selection";
import { useLayoutStore } from "@/stores/layout";
import { usePluginsStore } from "@/stores/plugins";
import { useI18n } from "@/i18n";
import { usePluginInterface } from "@/composables/usePluginInterface";
import type { PluginGuiStream } from "@/api/tauri";
import {
  closeEffectPluginWindow,
  closePluginWindow,
  effectPluginWindowOpen,
  openPluginWindow,
  pluginWindowOpen,
} from "@/api/tauri";

const store = useProjectStore();
const selection = useSelectionStore();
const layout = useLayoutStore();
const plugins = usePluginsStore();
const pluginInterface = usePluginInterface();

const track = computed(() => selection.track);
const i18n = useI18n();
const info = computed(() => plugins.info(track.value?.instrument?.plugin_id));

/** 当前音色是不是内置合成器（老工程里的预设 id 也算）。 */
const isBuiltinSynth = computed(
  () => canonicalPluginId(track.value?.instrument?.plugin_id ?? "") === SYNTH_ID,
);

/** 面板上显示的参数：老预设音色把出厂补丁摊平后再叠加工程里存过的值。 */
const instrumentParams = computed(() =>
  effectiveParams(track.value?.instrument?.plugin_id, track.value?.instrument?.params ?? {}),
);

/** 该插件的原生界面是否开着（独立窗口）。 */
const editorOpen = ref(false);
/** 正在开关原生界面（避免 Kontakt 等慢插件开窗期间重复点击并发派发）。 */
const editorBusy = ref(false);

/**
 * 容器里的"远程界面"：没有窗口系统时后端会把插件界面编码成帧流，
 * 这里拿到 `{streamId,url,...}` 就在面板里画一块 canvas（见 `RemotePluginView`）。
 * 桌面壳打开的是真窗口，这里保持 `null`。
 */
const editorStream = ref<PluginGuiStream | null>(null);
const effectStreams = ref<Record<number, PluginGuiStream | null>>({});

function onRemoteClose(): void {
  editorStream.value = null;
  editorOpen.value = false;
}

function onRemoteError(message: string): void {
  layout.notify(`插件界面：${message}`);
}
let statusTimer: number | null = null;

async function refreshEditorOpen(): Promise<void> {
  const t = track.value;
  if (!t) {
    editorOpen.value = false;
    return;
  }
  try {
    editorOpen.value = await pluginWindowOpen(t.id);
  } catch {
    editorOpen.value = false;
  }
}

async function toggleEditorWindow(): Promise<void> {
  const t = track.value;
  if (!t || editorBusy.value) return;
  editorBusy.value = true;
  try {
    if (editorOpen.value || editorStream.value) {
      await closePluginWindow(t.id);
      editorOpen.value = false;
      editorStream.value = null;
      return;
    }
    const stream = await openPluginWindow(t.id, plugins.name(t.instrument?.plugin_id));
    if (stream) {
      // 容器：界面上这块 canvas 就是插件原生界面。
      editorStream.value = stream;
      editorOpen.value = true;
    } else {
      // 桌面：真的弹出一扇原生窗口。
      editorOpen.value = true;
    }
  } catch (err) {
    layout.notify(`插件界面：${String(err)}`);
  } finally {
    editorBusy.value = false;
  }
}

// ---- 效果器链的原生窗口 ----

/** 每个效果器的原生窗口是否开着（按链内下标记）。只有自带界面的外部效果器才会有值。 */
const effectOpen = ref<Record<number, boolean>>({});

/** 这个效果器有没有**自带**的原生界面（内置效果器与无界面的外部效果器都走参数窗口）。 */
function fxHasNative(fx: { plugin_id: string }): boolean {
  const info = plugins.info(fx.plugin_id);
  return !!info && !info.builtin && !!info.hasEditor;
}

async function refreshEffectOpen(fx: { plugin_id: string }, i: number): Promise<void> {
  const t = track.value;
  if (!t || !fxHasNative(fx)) {
    effectOpen.value[i] = false;
    return;
  }
  try {
    effectOpen.value[i] = await effectPluginWindowOpen(t.id, fx.plugin_id);
  } catch {
    effectOpen.value[i] = false;
  }
}

/** 打开 / 关闭某个效果器的界面（有原生界面就开原生，否则开参数窗口）。 */
async function toggleEffectWindow(fx: { plugin_id: string }, i: number): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    if (effectOpen.value[i]) {
      await closeEffectPluginWindow(t.id, fx.plugin_id);
      effectOpen.value[i] = false;
      delete effectStreams.value[i];
      return;
    }
    const stream = await pluginInterface.openEffect(t.id, fx.plugin_id);
    if (stream) {
      effectStreams.value = { ...effectStreams.value, [i]: stream };
      effectOpen.value[i] = true;
      return;
    }
    // 原生窗口是异步打开的，稍后再对齐状态；参数窗口没有可查的开合状态，保持 false 即可。
    await refreshEffectOpen(fx, i);
  } catch (err) {
    layout.notify(`插件界面：${String(err)}`);
  }
}

/** 对齐所有链上效果器的原生窗口状态（用 `track.effects` 的当前下标，与按钮一致）。 */
async function refreshEffectOpens(): Promise<void> {
  const t = track.value;
  if (!t) return;
  for (let i = 0; i < t.effects.length; i += 1) {
    await refreshEffectOpen(t.effects[i], i);
  }
}

onMounted(() => {
  void refreshEditorOpen();
  void refreshEffectOpens();
  // 用户可能自己关掉那些窗口，定期对齐一下状态。
  statusTimer = window.setInterval(() => {
    void refreshEditorOpen();
    void refreshEffectOpens();
  }, 1000);
});
onUnmounted(() => {
  if (statusTimer !== null) window.clearInterval(statusTimer);
});

// ---- 效果器链 ----

/**
 * 效果器的**完整**参数集：链上的实例可能只存了改过的那些（刚加进来时甚至是空的），
 * 比对预设与「另存为」都要补齐，否则永远匹配不上出厂预设。
 */
function fxParams(fx: { plugin_id: string; params: Record<string, number> }): Record<string, number> {
  return { ...(EFFECT_DEFAULTS[canonicalPluginId(fx.plugin_id)] ?? {}), ...fx.params };
}

/** 参数表懒加载：乐器 + 链上每个效果器。 */
watch(
  () =>
    [track.value?.instrument?.plugin_id, ...(track.value?.effects ?? []).map((f) => f.plugin_id)].join(
      "|",
    ),
  () => {
    void plugins.ensureParams(track.value?.instrument?.plugin_id);
    for (const fx of track.value?.effects ?? []) void plugins.ensureParams(fx.plugin_id);
  },
  { immediate: true },
);

async function commitInstrument(id: string, value: number): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    await store.setParam(t.id, id, value);
  } catch (err) {
    layout.notify(i18n.t("error.setParam", { error: String(err) }));
  }
}

/** 包络控制点这类「一次改多个参数」的提交：必须合成**一个**撤销步骤。 */
async function commitInstrumentMany(params: Record<string, number>): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    await store.setParams(t.id, params);
  } catch (err) {
    layout.notify(i18n.t("error.setParam", { error: String(err) }));
  }
}

/**
 * 切换**音色**预设：整组乐器参数一次写回（只占一个撤销步骤）。
 *
 * **不碰效果链**：音色与效果解耦，切音色不该动轨道上用户自己搭的效果器。
 */
async function applyPreset(params: Record<string, number>): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    await store.setParams(t.id, params);
  } catch (err) {
    layout.notify(i18n.t("error.applyPreset", { error: String(err) }));
  }
}

async function commitEffect(index: number, id: string, value: number): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    await store.setEffectParam(t.id, index, id, value);
  } catch (err) {
    layout.notify(i18n.t("error.setEffectParam", { error: String(err) }));
  }
}

/** 「恢复默认值」这类一次改多个：后端合成一次事务，只占一个撤销步骤。 */
async function commitEffectMany(index: number, params: Record<string, number>): Promise<void> {
  const t = track.value;
  if (!t) return;
  try {
    await store.setEffectParams(t.id, index, params);
  } catch (err) {
    layout.notify(i18n.t("error.setEffectParam", { error: String(err) }));
  }
}
</script>

<template>
  <div class="pane">
    <template v-if="track">
      <section v-if="track.instrument" class="group">
        <div class="group-head">
          <span class="group-title">{{ i18n.t("editor.timbre") }}</span>
          <span v-if="info && !info.builtin && info.format" class="badge">
            {{ info.format.toUpperCase() }}
          </span>
          <span v-if="info && !info.builtin" class="badge muted">
            {{ info.hasEditor ? i18n.t("editor.hasNative") : i18n.t("editor.noEditor") }}
          </span>
        </div>

        <!-- 容器里的插件界面：后端把插件原生窗口编码成帧流，这里就是那扇"窗口"。 -->
        <RemotePluginView
          v-if="editorStream"
          :stream="editorStream"
          :title="plugins.name(track.instrument.plugin_id)"
          @close="onRemoteClose"
          @error="onRemoteError"
        />

        <div v-else class="card">
          <div class="name-row">
            <span class="plugin-name">{{ plugins.name(track.instrument.plugin_id) }}</span>
            <button
              v-if="info && !info.builtin && info.hasEditor"
              class="editor-btn"
              :class="{ on: editorOpen }"
              :disabled="editorBusy"
              @click="toggleEditorWindow"
            >
              {{ editorOpen ? i18n.t("editor.closeWindow") : i18n.t("editor.openWindow") }}
            </button>
          </div>
          <!-- 内置合成器的预设控件在面板内部（垫子 + 预设条）；只有外部插件在这里用共用预设条。 -->
          <PresetBar
            v-if="!isBuiltinSynth"
            :plugin-id="track.instrument.plugin_id"
            :params="instrumentParams"
            @apply="applyPreset"
          />
          <!-- 内置合成器有完整的合成器面板；其余插件渲染参数表。 -->
          <SynthPanel
            v-if="isBuiltinSynth"
            :params="instrumentParams"
            :track="track.id"
            @commit="commitInstrument"
            @commit-many="commitInstrumentMany"
            @apply-preset="applyPreset"
          />
          <PluginParamList
            v-else
            :plugin-id="track.instrument.plugin_id"
            :values="track.instrument.params"
            resettable
            @commit="commitInstrument"
            @commit-many="commitInstrumentMany"
          />
        </div>

        <p v-if="info && !info.builtin" class="hint">{{ i18n.t("editor.nativeHint") }}</p>
      </section>

      <section v-if="track.effects.length > 0" class="group">
        <div class="group-title">{{ i18n.t("inspector.fxChain") }}</div>
        <div v-for="(fx, i) in track.effects" :key="i" class="card">
          <div class="name-row">
            <span class="plugin-name">{{ i + 1 }} · {{ plugins.name(fx.plugin_id) }}</span>
            <button
              class="editor-btn"
              :class="{ on: effectOpen[i] }"
              @click="toggleEffectWindow(fx, i)"
            >
              {{ effectOpen[i] ? i18n.t("editor.closeWindow") : i18n.t("editor.openWindow") }}
            </button>
          </div>
          <!-- 容器里的效果器界面：与乐器一样，后端把插件窗口编码成帧流显示在这里。 -->
          <RemotePluginView
            v-if="effectStreams[i]"
            :stream="effectStreams[i]!"
            :title="plugins.name(fx.plugin_id)"
            @close="() => { effectStreams = { ...effectStreams }; delete effectStreams[i]; effectOpen[i] = false; }"
            @error="onRemoteError"
          />
          <PresetBar
            :plugin-id="fx.plugin_id"
            :params="fxParams(fx)"
            @apply="(p: Record<string, number>) => commitEffectMany(i, p)"
          />
          <PluginParamList
            :plugin-id="fx.plugin_id"
            :values="fx.params"
            resettable
            @commit="(id: string, v: number) => commitEffect(i, id, v)"
            @commit-many="(p: Record<string, number>) => commitEffectMany(i, p)"
          />
        </div>
      </section>

      <p v-if="!track.instrument" class="hint">{{ i18n.t("editor.noInstrument") }}</p>
    </template>

    <p v-else class="hint">{{ i18n.t("editor.selectTrack") }}</p>
  </div>
</template>

<style scoped>
.pane {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 12px;
  gap: 14px;
}
.group {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.group-head {
  display: flex;
  align-items: center;
  gap: 6px;
  padding-left: 4px;
}
.group-title {
  font-size: 10.5px;
  letter-spacing: 0.8px;
  text-transform: uppercase;
  color: rgb(var(--md-on-surface-variant));
}
.badge {
  font-size: 9.5px;
  padding: 2px 7px;
  border-radius: 999px;
  background-color: rgb(var(--md-secondary-container));
  color: rgb(var(--md-on-secondary-container));
  letter-spacing: 0.4px;
}
.badge.muted {
  background-color: rgb(var(--md-surface-container-highest));
  color: rgb(var(--md-on-surface-muted));
}
.card {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding: 8px;
  border-radius: 16px;
  background-color: var(--app-inset);
}
.name-row {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 2px 10px 4px;
}
.plugin-name {
  flex: 1 1 auto;
  min-width: 0;
  font-size: 12.5px;
  font-weight: 600;
  color: rgb(var(--md-on-surface));
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
/* 打开 / 关闭插件的原生窗口 */
.editor-btn {
  flex: 0 0 auto;
  height: 26px;
  padding: 0 12px;
  border: 1px solid rgb(var(--md-outline-variant) / 0.7);
  border-radius: 999px;
  background: transparent;
  color: rgb(var(--md-primary));
  font-size: 11.5px;
  cursor: pointer;
  white-space: nowrap;
  transition: background-color 0.14s ease;
}
.editor-btn:hover {
  background-color: rgb(var(--md-primary) / 0.08);
}
.editor-btn.on {
  background-color: rgb(var(--md-secondary-container));
  border-color: transparent;
  color: rgb(var(--md-on-secondary-container));
}
.hint {
  margin: 0 8px;
  font-size: 11px;
  line-height: 1.6;
  color: rgb(var(--md-on-surface-muted));
}
</style>
