/**
 * 插件清单 store：**界面侧唯一的插件数据源**。
 *
 * 它把两部分合并成一份视图：
 * - 内置音色（`data/plugins.ts`，随包发布、立即可用）；
 * - 外部插件（Tauri 后端扫描到的 VST3 / CLAP）。
 *
 * 参数表也是懒加载的：内置插件在本地就有；外部插件第一次需要时向后端要一次，之后缓存。
 */
import { defineStore } from "pinia";
import { computed, reactive, ref } from "vue";

import {
  BUILTIN_PARAMS,
  BUILTIN_PLUGINS,
  canonicalPluginId,
  type ParamSpec,
  type PluginInfo,
} from "@/data/plugins";
import {
  importSoundfont,
  listPlugins,
  listSoundfonts,
  pluginParams,
  pluginScanStatus,
  removeSoundfont,
  rescanPlugins,
} from "@/api/tauri";
import { useI18n } from "@/i18n";
import type {
  BackendParam,
  CatalogPlugin,
  PluginScanStatus,
  SkippedPlugin,
  SoundFontEntry,
} from "@/api/types";

/**
 * 内置条目的名字 / 说明 / 分类存的是 **i18n key**（外部插件的名字后端给，不翻译）。
 * 在 store 的读取边界处翻译一次，显示侧照旧用 `info.name` / `p.category`。
 */
function localize(p: PluginInfo): PluginInfo {
  const { t } = useI18n();
  return p.builtin ? { ...p, name: t(p.name), note: t(p.note), category: t(p.category) } : p;
}

/** 外部插件条目的展示分类（i18n key）。 */
const EXTERNAL_INSTRUMENT_CATEGORY = "pluginCategory.externalInstrument";
const EXTERNAL_EFFECT_CATEGORY = "pluginCategory.externalEffect";

/** 用户音色的插件 id：`sf2.user.<库 id>.<bank>.<program>`，与后端 `soundfonts::plugin_id` 一致。 */
export function soundfontPluginId(entryId: string, bank: number, program: number): string {
  return `sf2.user.${entryId}.${bank}.${program}`;
}

/** 已导入的库展开成界面条目：一个库几十个预设，就是几十条可选音色。 */
function soundfontsToInfo(entries: SoundFontEntry[], text: (key: string) => string): PluginInfo[] {
  const out: PluginInfo[] = [];
  for (const entry of entries) {
    for (const preset of entry.presets) {
      out.push({
        id: soundfontPluginId(entry.id, preset.bank, preset.program),
        name: preset.name ? `${entry.name} · ${preset.name}` : entry.name,
        kind: "instrument",
        category: text("pluginCategory.soundfont"),
        builtin: false,
        loadable: true,
        tags: ["soundfont", entry.format, entry.name, preset.name].filter(Boolean),
        note: `${entry.format.toUpperCase()} · ${preset.bank}/${preset.program}`,
        format: entry.format,
        hasEditor: false,
      });
    }
  }
  return out;
}

/** 后端参数 → 界面参数（补上步长/小数位的界面默认值）。 */
function toSpec(raw: BackendParam): ParamSpec {
  const span = raw.max - raw.min;
  return {
    id: raw.id,
    name: raw.name,
    min: raw.min,
    max: raw.max,
    step: raw.step_count && raw.step_count > 0 && span > 0 ? span / raw.step_count : span > 0 ? span / 100 : 0.01,
    default: raw.default,
    unit: raw.unit,
    digits: raw.step_count ? 0 : 2,
    automatable: raw.automatable,
    group: raw.group,
    stepCount: raw.step_count,
    valueLabels: raw.value_labels,
    isBypass: raw.is_bypass,
    isHidden: raw.is_hidden,
  };
}

/** 扫描结果 → 界面条目。 */
function toInfo(p: CatalogPlugin): PluginInfo {
  const { t } = useI18n();
  return {
    id: p.id,
    name: p.name,
    kind: p.kind,
    category: t(
      p.kind === "instrument" ? EXTERNAL_INSTRUMENT_CATEGORY : EXTERNAL_EFFECT_CATEGORY,
    ),
    builtin: false,
    loadable: true,
    tags: [p.format, p.vendor, p.name],
    note: `${p.format} · ${p.vendor}${p.has_editor ? ` · ${t("plugins.hasEditor")}` : ""}`,
    format: p.format,
    hasEditor: p.has_editor,
  };
}

export const usePluginsStore = defineStore("plugins", () => {
  /** 后端扫描到的外部插件。 */
  const scanned = ref<CatalogPlugin[]>([]);
  /** 最近一次扫描里崩溃 / 超时 / 读不出来的插件。 */
  const skipped = ref<SkippedPlugin[]>([]);
  /** 扫描整体没跑起来的原因（例如扫描探针缺失）；正常为 `null`。 */
  const scanError = ref<string | null>(null);
  /** 是否正在扫描。 */
  const loading = ref(false);
  /** 已导入的用户 SoundFont 库（一件库展开成多条音色条目）。 */
  const soundfonts = ref<SoundFontEntry[]>([]);
  /** 参数表缓存（内置预填 + 外部懒加载）。 */
  const params = reactive<Record<string, ParamSpec[]>>({ ...BUILTIN_PARAMS });
  /** 正在进行中的参数表请求（去重，防止 EditView / PluginEditorPane 同时并发多次实例化）。 */
  const inFlightParams = new Map<string, Promise<void>>();

  const external = computed<PluginInfo[]>(() => scanned.value.map(toInfo));
  const soundfontPlugins = computed<PluginInfo[]>(() =>
    soundfontsToInfo(soundfonts.value, (key) => useI18n().t(key)),
  );
  const all = computed<PluginInfo[]>(() => [
    ...BUILTIN_PLUGINS.map(localize),
    ...external.value,
    ...soundfontPlugins.value,
  ]);
  const instruments = computed<PluginInfo[]>(() => all.value.filter((p) => p.kind === "instrument"));
  const effects = computed<PluginInfo[]>(() => all.value.filter((p) => p.kind === "effect"));
  const categories = computed<string[]>(() => [...new Set(all.value.map((p) => p.category))]);

  /**
   * 条目信息。
   *
   * 老的「预设音色」插件 id（`builtin.synth.lead` 等）现在归内置合成器，所以先归一——
   * 否则老工程里的轨道会既没有名字也没有参数表。
   */
  function info(pluginId: string | undefined | null): PluginInfo | null {
    if (!pluginId) return null;
    const id = canonicalPluginId(pluginId);
    return all.value.find((p) => p.id === id) ?? null;
  }

  function name(pluginId: string | undefined | null): string {
    if (!pluginId) return useI18n().t("instrument.none");
    return info(pluginId)?.name ?? pluginId;
  }

  /** 参数表（同步；外部插件可能还没加载完，此时为空数组）。 */
  function paramsOf(pluginId: string | undefined | null): ParamSpec[] {
    if (!pluginId) return [];
    return params[canonicalPluginId(pluginId)] ?? [];
  }

  /** 确保某个插件的参数表已加载（外部插件会向后端要一次，并发请求复用同一个 Promise）。 */
  async function ensureParams(pluginId: string | undefined | null): Promise<void> {
    if (!pluginId) return;
    const id = canonicalPluginId(pluginId);
    if (params[id]) return;
    const pending = inFlightParams.get(id);
    if (pending) return pending;
    const task = (async () => {
      try {
        const raw = await pluginParams(id);
        params[id] = raw.map(toSpec);
      } catch {
        // 加载失败就记成空表，避免每次都重试。
        params[id] = [];
      } finally {
        inFlightParams.delete(id);
      }
    })();
    inFlightParams.set(id, task);
    return task;
  }

  /** 拉取一次插件目录与被跳过的插件。 */
  async function refresh(): Promise<void> {
    loading.value = true;
    try {
      // 跳过名单是附加信息；它取不到不该让整份插件清单也失败。
      const empty: PluginScanStatus = { skipped: [], error: null };
      const [list, status, fonts] = await Promise.all([
        listPlugins(),
        pluginScanStatus().catch(() => empty),
        // 用户音色取不到不该让整份插件清单也失败。
        listSoundfonts().catch(() => [] as SoundFontEntry[]),
      ]);
      scanned.value = list;
      soundfonts.value = fonts;
      skipped.value = status.skipped;
      scanError.value = status.error;
    } finally {
      loading.value = false;
    }
  }

  /** 让后端重新扫描本机插件（每个 VST3 起一个探针子进程，明显更慢）。 */
  async function rescan(): Promise<void> {
    loading.value = true;
    try {
      scanned.value = await rescanPlugins();
      // 跳过名单要在扫描**之后**取，否则拿到的是上一轮的结果。
      const status = await pluginScanStatus().catch(
        () => ({ skipped: [], error: null }) as PluginScanStatus,
      );
      skipped.value = status.skipped;
      scanError.value = status.error;
    } finally {
      loading.value = false;
    }
  }

  /** 只刷新用户 SoundFont 清单（导入 / 删除后调用，不必重扫 VST）。 */
  async function refreshSoundfonts(): Promise<void> {
    soundfonts.value = await listSoundfonts().catch(() => []);
  }

  /** 导入若干个 `.sf2` / `.sf3`；返回成功导入的库，失败的逐条收集原因。 */
  async function importFonts(paths: string[]): Promise<{ imported: SoundFontEntry[]; failed: string[] }> {
    const imported: SoundFontEntry[] = [];
    const failed: string[] = [];
    for (const path of paths) {
      try {
        imported.push(await importSoundfont(path));
      } catch (err) {
        failed.push(`${path}: ${String(err)}`);
      }
    }
    await refreshSoundfonts();
    return { imported, failed };
  }

  /** 删除一件库（后端连文件一起删）。 */
  async function removeFont(id: string): Promise<void> {
    soundfonts.value = await removeSoundfont(id);
  }

  return {
    scanned,
    soundfonts,
    soundfontPlugins,
    refreshSoundfonts,
    importFonts,
    removeFont,
    skipped,
    scanError,
    loading,
    all,
    instruments,
    effects,
    categories,
    info,
    name,
    paramsOf,
    ensureParams,
    refresh,
    rescan,
  };
});
