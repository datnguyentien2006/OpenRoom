// Dialog helpers. Both dialogs in the shell are native `<dialog>` elements, so
// the browser supplies the focus trap, the backdrop and Escape-to-close; these
// helpers only open/close and focus a chosen control.

import { byId } from "../dom";

export function openDialog(dialog: HTMLDialogElement, focusId?: string): void {
  if (dialog.open) return;
  dialog.showModal();
  if (focusId) byId(focusId).focus();
}

export function closeDialog(dialog: HTMLDialogElement): void {
  if (dialog.open) dialog.close();
}
