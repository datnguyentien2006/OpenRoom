// The quick device popover behind the dock's mic/cam carets: it opens from
// either caret, lists the real enumerated devices, its switches toggle, and an
// outside click closes it. (QA defect #7: the popover shipped untested.)

import { test, expect } from "@playwright/test";
import * as h from "./helpers";

test("the carets open the quick device popover, a switch flips, and an outside click closes it", async ({
  browser,
}) => {
  const pair = await h.twoPersonRoom(browser);
  try {
    const { alice } = pair;
    const quick = alice.locator("#p-quick");
    const micCaret = alice.locator("#b-mic-devices");

    await micCaret.click();
    await expect(quick).toBeVisible();
    await expect(micCaret).toHaveAttribute("aria-expanded", "true");
    // Real enumeration: the fake Chrome devices are listed.
    await expect(alice.locator("#p-quick-mics > *").first()).toBeVisible();

    // The switches are real toggles, not decoration.
    const ns = alice.locator("#p-quick-ns");
    const before = await ns.getAttribute("aria-checked");
    await ns.click();
    await expect(ns).toHaveAttribute("aria-checked", before === "true" ? "false" : "true");

    // An outside click dismisses it and clears the caret's expanded state.
    // A raw corner click is neutral: no control there can reopen or react.
    await alice.mouse.click(4, 4);
    await expect(quick).toBeHidden();
    await expect(micCaret).toHaveAttribute("aria-expanded", "false");

    // The camera caret opens the same popover.
    await alice.locator("#b-cam-devices").click();
    await expect(quick).toBeVisible();
    await expect(alice.locator("#b-cam-devices")).toHaveAttribute("aria-expanded", "true");
    await alice.mouse.click(4, 4);
    await expect(quick).toBeHidden();
  } finally {
    await pair.close();
  }
});
