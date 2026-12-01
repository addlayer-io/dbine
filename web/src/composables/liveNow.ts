import { onBeforeUnmount, ref, watch, type Ref } from 'vue';

/** `Date.now()` that ticks every `everyMs` while `active()` is true (a
 *  running job's or task's elapsed time), and stands still otherwise. */
export function useNow(active: () => boolean, everyMs = 1000): Ref<number> {
  const now = ref(Date.now());
  let timer: ReturnType<typeof setInterval> | null = null;
  const stop = () => {
    if (timer) clearInterval(timer);
    timer = null;
  };
  watch(active, (on) => {
    stop();
    now.value = Date.now();
    if (on) timer = setInterval(() => { now.value = Date.now(); }, everyMs);
  }, { immediate: true });
  onBeforeUnmount(stop);
  return now;
}
