import { ElMessage } from 'element-plus';
import { errorMessage } from '../api/client';
import type { AiModel, AiProvider } from '../api/ai';
import { locale } from '../i18n';
import { tb } from '../i18n/backend';
import { useAiStore } from '../stores/ai';

// What the chat and Settings › AI assistant both show of the AI's models.

/** What the model selector shows: the model's own name (the built-in
 *  catalog's label, "Qwen2.5-Coder 32B"), or the provider's when it has no
 *  model to choose (Claude Code, Codex). The provider is the group header. */
export function modelName(p: AiProvider, m: AiModel): string {
  if (p.kind === 'embedded') {
    const c = useAiStore().detect?.catalog.find((x) => x.id === m.id);
    if (c) return tb(c.label);
  }
  return m.id || tb(p.label);
}

/** Download a built-in model; a failure is shown. */
export async function downloadAiModel(id: string) {
  try { await useAiStore().downloadModel(id); } catch (e) { ElMessage.error(errorMessage(e)); }
}

/** How much of a model is downloaded, 0–100. */
export function downloadPercent(id: string): number {
  const d = useAiStore().downloads[id];
  return d && d.total ? Math.floor((d.done / d.total) * 100) : 0;
}

export function modelSize(bytes: number): string {
  return `${(bytes / 1e9).toLocaleString(locale(), { minimumFractionDigits: 1, maximumFractionDigits: 1 })} GB`;
}
