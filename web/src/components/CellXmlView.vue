<script setup lang="ts">
import { computed } from 'vue';
import { TEXT_SHOWN } from '../composables/cellValue';
import { XML_COLOUR_MAX, formatXml, xmlTokens, type XmlKind } from '../composables/xmlView';

// A cell's XML (the value viewer's XML view): indented when it's
// well-formed, coloured up to 256 KiB and plain text beyond, the first MiB
// shown. Every token is text interpolation: the value never becomes markup.

const props = defineProps<{ text: string }>();

const CLASS: Record<XmlKind, string> = { punct: '', text: '', tag: 'x-tag', attr: 'x-attr', value: 'x-value', comment: 'x-comment' };

const pretty = computed(() => formatXml(props.text) ?? props.text);
const shown = computed(() => pretty.value.slice(0, TEXT_SHOWN));
/** Runs of one colour (neighbouring tokens of the same class merged: fewer spans). */
const runs = computed(() => {
  const out: { c: string; t: string }[] = [];
  for (const tok of xmlTokens(shown.value.slice(0, XML_COLOUR_MAX))) {
    const c = CLASS[tok.k];
    const last = out[out.length - 1];
    if (last && last.c === c) last.t += tok.t;
    else out.push({ c, t: tok.t });
  }
  return out;
});
const plain = computed(() => shown.value.slice(XML_COLOUR_MAX));
</script>

<template>
  <pre class="xv nm-selectable"><span v-for="(r, i) in runs" :key="i" :class="r.c || undefined">{{ r.t }}</span>{{ plain }}</pre>
  <p v-if="pretty.length > TEXT_SHOWN" class="xv-note">{{ $t('results:viewer.textShown') }}</p>
</template>

<style scoped>
.xv {
  max-height: 60vh;
  overflow: auto;
  margin: 0;
  padding: 10px 12px;
  font-family: var(--nm-mono);
  font-size: 12px;
  background: var(--ide-editor);
  border: 1px solid var(--nm-border-soft);
  color: var(--nm-text);
  white-space: pre-wrap;
  word-break: break-word;
}
.x-tag { color: var(--nm-syn-keyword); }
.x-attr { color: var(--nm-syn-type); }
.x-value { color: var(--nm-syn-string); }
.x-comment { color: var(--nm-text-dim); }
.xv-note { margin: 6px 0 0; font-size: 12px; color: var(--nm-text-dim); }
</style>
