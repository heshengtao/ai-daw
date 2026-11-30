import type { ModelStatus } from "@/api/types";
import { useI18n } from "@/i18n";

/**
 * 模型的**显示名**。
 *
 * 清单条目由后端的 `local-ai::models::catalog` 下发，那里的 `name` 只有中文；界面按 id 取
 * i18n 文案，英文界面才不会是中文名。词典里没有该 id（后端加了新模型、词条还没补）时
 * 回退到后端自己的名字——宁可显示中文，也不要显示成 `model.xxx` 这种键名。
 */
export function modelName(model: { id: string; name: string }): string {
  const key = `model.${model.id}`;
  const text = useI18n().t(key);
  return text === key ? model.name : text;
}

/**
 * 模型条目**还差多少字节**没下载。
 *
 * 组条目（多个文件缺一不可）经常是「缺一两个组件」的状态——按整组体积报数会让人以为
 * 要重下几个 GB。下载器本来就会跳过已就位的文件，所以界面也该按**缺的那些**报数。
 */
export function missingBytes(model: ModelStatus): number {
  if (model.installed) return 0;
  const total = model.files.reduce((sum, f) => sum + f.approx_bytes, 0);
  const present = model.files.reduce(
    (sum, f) => (f.installed ? sum + f.approx_bytes : sum),
    0,
  );
  // 单文件条目（或清单尚未加载出来）时退回整组体积，别显示成 0。
  return total > 0 ? total - present : model.approx_bytes;
}

/** **还差几个文件**（组条目的「还差 n 个」用；单文件条目只可能是 0 或 1）。 */
export function missingFiles(model: ModelStatus): number {
  if (model.installed) return 0;
  return model.files.filter((f) => !f.installed).length;
}

/**
 * 这个模型的权重是否**仅限非商业**使用（CC BY-NC 系列）。
 *
 * 只用于**提示**：清单里的 `license` 是后端下发的 SPDX 串，真值仍在 `MODELS.md` 与
 * 发布方的模型卡里。界面据此加一个「非商业」徽标、在下载确认框里补一句许可说明——
 * 用户点下载之前就该知道这条限制。
 */
export function isNonCommercial(model: { license: string }): boolean {
  const license = model.license;
  // CC BY-NC 系列 + 我们自己给的上游许可标签（`LicenseRef-…-NC`，例如 MuLaCover）。
  return /^CC[- ]BY[- ]NC/i.test(license) || /(^|[-_])NC($|[-_])/.test(license);
}

/** 人类可读体积（`1.5 GB` / `352.0 MB`）。 */
export function humanSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}
