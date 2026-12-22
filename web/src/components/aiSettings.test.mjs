// The AI's models and providers are set up in one place: Settings › AI
// assistant. The chat keeps only the picker to switch models, and sends whoever
// has none yet to that section (docs/ai-assistant.md, "Providers").
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = (f) => readFileSync(new URL(f, import.meta.url), 'utf8');

test('Settings › AI assistant shows the models and providers', () => {
  const settings = read('./SettingsDialog.vue');
  const ai = settings.split("section === 'ai'\" class=\"st-body\"")[1].split('</section>')[0];
  assert.match(ai, /<AiProvidersSettings\b/);
  const providers = read('./AiProvidersSettings.vue');
  for (const part of ['<AiModelSelect', 'ai:setup.embedded', 'ai:setup.detected', 'ai:api.heading', '<AiApiKeyDialog']) {
    assert.ok(providers.includes(part), `the section needs ${part}`);
  }
});

test('the chat has no settings of its own', () => {
  const chat = read('./AiSidebar.vue');
  for (const part of ['ei-setting', 'showSetup', '<AiApiKeyDialog', 'ai:api.heading']) {
    assert.ok(!chat.includes(part), `the chat still has ${part}`);
  }
});

test('the chat picks among the models and, with none, opens Settings › AI assistant', () => {
  const chat = read('./AiSidebar.vue');
  assert.match(chat, /<AiModelSelect\b/);
  const setup = chat.split('v-else-if="needsSetup')[1].split('</section>')[0];
  assert.match(setup, /openSettings\('ai'\)/);
});

test('the optimizer with no model opens Settings › AI assistant', () => {
  const alert = read('../views/OptimizerView.vue').split('v-if="aiMissing && !ai.provider"')[1].split('</el-alert>')[0];
  assert.match(alert, /openSettings\('ai'\)/);
});

test('the command palette opens Settings › AI assistant', () => {
  assert.match(read('../composables/workbenchCommands.ts'), /settings\('settings\.ai', 'ai'\)/);
});
