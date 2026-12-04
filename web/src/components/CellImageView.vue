<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue';
import { imageMime, type ImageKind } from '../composables/cellValue';

// A cell's picture (the value viewer's image view). The bytes are recognized
// by their content (cellValue.ts `sniff`) and shown only as an image over a
// blob URL of their own type: an SVG in an image element runs no script,
// fires no handler and loads nothing, whatever it carries. The URL is
// revoked when the bytes change and when the view closes.

const props = defineProps<{ bytes: Uint8Array; kind: ImageKind }>();
const emit = defineEmits<{ size: [width: number, height: number]; failed: [] }>();

const url = ref('');
function revoke() {
  if (url.value) URL.revokeObjectURL(url.value);
  url.value = '';
}
watch(() => [props.bytes, props.kind] as const, ([bytes, kind]) => {
  revoke();
  url.value = URL.createObjectURL(new Blob([bytes as Uint8Array<ArrayBuffer>], { type: imageMime(kind) }));
}, { immediate: true });
onBeforeUnmount(revoke);

function loaded(e: Event) {
  const img = e.target as HTMLImageElement;
  emit('size', img.naturalWidth, img.naturalHeight);
}
</script>

<template>
  <div class="iv">
    <img :src="url" alt="" draggable="false" @load="loaded" @error="emit('failed')">
  </div>
</template>

<style scoped>
/* A checkerboard behind the picture shows its transparent parts. */
.iv {
  display: flex;
  align-items: center;
  justify-content: center;
  max-height: 60vh;
  overflow: auto;
  padding: 8px;
  border: 1px solid var(--nm-border-soft);
  background-color: var(--ide-editor);
  background-image:
    linear-gradient(45deg, var(--nm-border-soft) 25%, transparent 25%),
    linear-gradient(-45deg, var(--nm-border-soft) 25%, transparent 25%),
    linear-gradient(45deg, transparent 75%, var(--nm-border-soft) 75%),
    linear-gradient(-45deg, transparent 75%, var(--nm-border-soft) 75%);
  background-size: 16px 16px;
  background-position: 0 0, 0 8px, 8px -8px, -8px 0;
}
.iv img { max-width: 100%; max-height: calc(60vh - 18px); object-fit: contain; }
</style>
