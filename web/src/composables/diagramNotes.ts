import { ref, watch, type Ref } from 'vue';

// The note being typed for the selected table in the ER diagram's side panel
// (docs/er-diagram.md). It follows the selection and the stored text of that
// table's note, never the notes object itself: a save of the diagram hands
// back an equal one and must not wipe what is being typed.

export function useNoteDraft(
  selected: Ref<string | null>,
  notes: () => Record<string, string> | null | undefined,
  onSave: (key: string, text: string) => void,
) {
  const stored = (key: string | null) => {
    const n = key ? notes()?.[key] : undefined;
    return n && n.trim() ? n : '';
  };
  const draft = ref(stored(selected.value));
  watch([selected, () => stored(selected.value)], () => { draft.value = stored(selected.value); });
  function save() {
    const key = selected.value;
    if (key && draft.value !== stored(key)) onSave(key, draft.value);
  }
  return { draft, save, stored };
}
