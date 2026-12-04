// The keystroke rule of every confirmation: the key press that opened a
// dialog never answers it. Enter in a search field (or ⌘/Ctrl+Enter in the
// editor) opens a confirmation and its focus trap moves the focus to the
// confirm button; the rest of that same press then lands on the button:
//   - the keypress (Enter's click on a focused button), when the keydown
//     handler didn't cancel it;
//   - the auto-repeated keydowns while the key is held (Element Plus's
//     confirm button answers keydown.enter; Space's repeat arms the button
//     and its key-up clicks it);
//   - the key-up (a dialog's @keyup.enter).
// So a confirmation answers only to an Enter or Space pressed after the
// focus entered it. `confirm.ts` applies it to the window's key events.
// No imports, so node:test loads it directly.

/** The keys that press a focused button. */
function activationKey(key: string): string | null {
  return key === 'Enter' || key === ' ' ? key : null;
}

export interface KeyEventLike {
  type: string;
  key: string;
  repeat: boolean;
}

export interface KeystrokeGuard<M extends object> {
  /** The focus entered `modal` from outside it: it opened, or came back to the front. */
  entered(modal: M): void;
  /** Whether a key event may act where it lands, inside `modal` (null:
   *  outside every dialog). Keeps track of when each key went down. */
  allows(e: KeyEventLike, modal: M | null): boolean;
}

export function keystrokeGuard<M extends object>(): KeystrokeGuard<M> {
  // One clock for key presses and dialog entries: a press counts in a
  // dialog only when it's later than the dialog's entry.
  let clock = 0;
  const pressedAt = new Map<string, number>();
  const enteredAt = new WeakMap<M, number>();
  return {
    entered(modal) {
      enteredAt.set(modal, ++clock);
    },
    allows(e, modal) {
      const key = activationKey(e.key);
      if (!key) return true;
      if (e.type === 'keydown' && !e.repeat) {
        pressedAt.set(key, ++clock);
        return true;
      }
      // A press never seen counts as older than everything.
      const at = pressedAt.get(key) ?? 0;
      if (e.type === 'keyup') pressedAt.delete(key);
      return !modal || at > (enteredAt.get(modal) ?? 0);
    },
  };
}
