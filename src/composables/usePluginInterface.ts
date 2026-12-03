/**
 * 「打开这个插件的界面」——插件清单页与检查器共用这一条路径。
 *
 * 两种落点：
 * - **自带原生界面的外部插件**：加载到目标轨道后开它自己的窗口（对着正在发声的那个实例）；
 * - **内置合成器**：开一台合成器的独立窗口（拿不到窗口时退回侧边栏面板）；
 * - **其余**（没有原生界面的外部插件）：切到侧边栏的「插件界面」标签看参数表。
 *
 * 引擎装载插件是异步的（音频线程重建播放器后才登记编辑器句柄），所以开窗前要重试几次。
 */
import { usePluginsStore } from "@/stores/plugins";
import { useProjectStore } from "@/stores/project";
import { useLayoutStore } from "@/stores/layout";
import { useI18n } from "@/i18n";
import { canonicalPluginId, CHORUS_ID, DELAY_ID, DRIVE_ID, EQ_ID, REVERB_ID, SYNTH_ID } from "@/data/plugins";
import { openEffectPluginWindow, openEffectWindow, openPluginWindow, openSynthWindow } from "@/api/tauri";
import type { PluginGuiStream } from "@/api/tauri";

/** 有独立面板的内置效果器（点「界面」开我们自己的窗口，而不是原生窗口）。 */
const BUILTIN_EFFECT_IDS = [DELAY_ID, REVERB_ID, CHORUS_ID, DRIVE_ID, EQ_ID];

export function isBuiltinEffect(pluginId: string | undefined | null): boolean {
  return !!pluginId && BUILTIN_EFFECT_IDS.includes(canonicalPluginId(pluginId));
}

export function usePluginInterface() {
  const store = useProjectStore();
  const plugins = usePluginsStore();
  const layout = useLayoutStore();
  const { t } = useI18n();

  /**
   * 打开某条轨道上某个插件的界面。
   *
   * @param load 该轨道当前不是这个插件时，是否先把它加载上去（插件清单页要，检查器不要）。
   */
  async function open(trackId: number, pluginId: string, load = false): Promise<void> {
    const info = plugins.info(pluginId);

    if (load) {
      const current = store.project?.tracks.find((t) => t.id === trackId)?.instrument?.plugin_id;
      if (current !== pluginId) {
        try {
          await store.setTrackInstrument(trackId, pluginId);
        } catch (err) {
          layout.notify(t("panel.loadFailed", { error: String(err) }));
          return;
        }
      }
    }

    if (!info?.hasEditor) {
      // 内置合成器：一台完整的合成器面板，开在它自己的窗口里。
      if (canonicalPluginId(pluginId) === SYNTH_ID) {
        try {
          await openSynthWindow(trackId, plugins.name(pluginId));
          return;
        } catch {
          // 没有独立窗口（浏览器预览 / 建窗失败）就退回侧边栏面板，功能不打折。
        }
      }
      layout.openTab("editor");
      return;
    }

    // 后端 `open_slot_editor` 会等待目标插件的句柄就绪后再开窗，无需前端反复轮询。
    try {
      await openPluginWindow(trackId, plugins.name(pluginId));
    } catch (err) {
      layout.notify(t("panel.editorUnavailable", { error: String(err) }));
    }
  }

  /**
   * 打开效果器的原生界面。
   *
   * 返回 `null` 表示"在宿主上开了窗口"（桌面壳），返回流信息表示"容器里把界面
   * 投到页面上"（调用方会显示 canvas）。浏览器预览里没有引擎，退回侧边栏。
   */
  async function openEffect(
    trackId: number,
    pluginId: string,
  ): Promise<PluginGuiStream | null> {
    // 自带原生界面的**外部**效果器：开它自己的窗口 / 远程界面（后端负责等实例就绪）。
    if (!isBuiltinEffect(pluginId) && plugins.info(pluginId)?.hasEditor) {
      try {
        return await openEffectPluginWindow(trackId, pluginId, plugins.name(pluginId));
      } catch (err) {
        layout.notify(t("panel.editorUnavailable", { error: String(err) }));
        return null;
      }
    }

    // 内置效果器，以及没有自带界面的外部效果器：开我们自己的参数窗口。
    try {
      await openEffectWindow(trackId, pluginId, plugins.name(pluginId));
    } catch (err) {
      // 后端只会在「这个效果器已经不在链上」时失败——明说，而不是开一扇空窗。
      layout.notify(String(err));
    }
    return null;
  }

  return { open, openEffect };
}
