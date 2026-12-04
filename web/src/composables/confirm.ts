// Every confirmation in the app goes through here: the key press that opened
// it never answers it, and its confirm button never starts with the focus.
//
// - `installConfirmKeys` (run once, when this module loads) applies the
//   keystroke rule (`confirmKeys.ts`) to the window's key events: an Enter
//   or Space that went down before the focus entered a dialog
//   (`aria-modal`: every ElMessageBox and el-dialog) can't act in it, not
//   with its keypress, its auto-repeat or its key-up.
// - `confirmBox` is ElMessageBox.confirm with the focus on the box itself,
//   not on its confirm button. A deliberate Enter on the box still answers
//   its confirm button, unless the call asks for no button focused
//   (`autofocus: false`): then, as before, Enter answers nothing.
// - Any dialog can opt in to the same Enter: the class `CONFIRM_ON_ENTER` on
//   the element that has the focus when it opens, `CONFIRM_BUTTON` on the
//   button that Enter presses (RunConfirmDialog).
import { ElMessageBox, type ElMessageBoxOptions, type MessageBoxData } from 'element-plus';
import { keystrokeGuard } from './confirmKeys';

/** On a dialog's focused container: a deliberate Enter on it presses its `CONFIRM_BUTTON`. */
export const CONFIRM_ON_ENTER = 'nm-confirm-on-enter';
/** The button a deliberate Enter on its `CONFIRM_ON_ENTER` dialog presses. */
export const CONFIRM_BUTTON = 'nm-confirm-button';

const modalOf = (t: EventTarget | null) => (t instanceof Element ? t.closest('[aria-modal="true"]') : null);
const withClass = (classes: string | undefined, extra: string) => (classes ? `${classes} ${extra}` : extra);

/** ElMessageBox.confirm for every confirmation (same arguments, same answer). */
export function confirmBox(
  message: ElMessageBoxOptions['message'],
  title: ElMessageBoxOptions['title'],
  options: ElMessageBoxOptions = {},
): Promise<MessageBoxData> {
  const enter = options.autofocus !== false;
  return ElMessageBox.confirm(message, title, {
    ...options,
    autofocus: false,
    customClass: enter ? withClass(options.customClass, CONFIRM_ON_ENTER) : options.customClass,
    confirmButtonClass: withClass(options.confirmButtonClass, CONFIRM_BUTTON),
  });
}

const INSTALLED = '__dbineConfirmKeys';

/** The keystroke rule and the deliberate Enter, on `win`'s key events. Once per window. */
export function installConfirmKeys(win: Window = window) {
  const flags = win as unknown as Record<string, boolean>;
  if (flags[INSTALLED]) return;
  flags[INSTALLED] = true;
  const guard = keystrokeGuard<Element>();
  // First in the capture phase: before the dialog's buttons and handlers.
  const onKey = (e: KeyboardEvent) => {
    if (guard.allows(e, modalOf(e.target))) return;
    e.preventDefault();
    e.stopImmediatePropagation();
  };
  for (const type of ['keydown', 'keypress', 'keyup'] as const) win.addEventListener(type, onKey, true);
  win.addEventListener('focusin', (e) => {
    const modal = modalOf(e.target);
    if (modal && modal !== modalOf(e.relatedTarget)) guard.entered(modal);
  }, true);
  // A deliberate Enter on the dialog itself (nothing in it focused): its
  // confirm button. A stale one never gets here (the guard stopped it).
  win.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter' || e.repeat || e.isComposing || e.defaultPrevented) return;
    const box = e.target instanceof HTMLElement && e.target.classList.contains(CONFIRM_ON_ENTER) ? e.target : null;
    const button = box?.querySelector<HTMLButtonElement>(`.${CONFIRM_BUTTON}`);
    if (!button) return;
    e.preventDefault();
    if (!button.disabled) button.click();
  });
}

if (typeof window !== 'undefined') installConfirmKeys();
