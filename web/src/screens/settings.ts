// Settings: appearance, language, preferred devices, and what this build is.
//
// A view rather than a dialog, reachable from the top bar and from the
// meeting's overflow menu; `nav.goBack` returns to wherever you came from, so
// opening it during a meeting does not end the meeting.

import { byId, setText } from "../dom";
import { getLang, setLang, type Lang } from "../i18n";
import { getTheme, refreshThemeAffordance, setTheme, type Theme } from "../theme";
import { fillDeviceSelect, setPreferred } from "../devices";
import { showView, goBack } from "../nav";
import { PRODUCT_CODENAME, PRODUCT_NAME } from "../identity.gen";

export function initSettings(): void {
  byId<HTMLSelectElement>("set-theme").addEventListener("change", (event) => {
    setTheme((event.currentTarget as HTMLSelectElement).value as Theme);
  });
  byId<HTMLSelectElement>("set-lang").addEventListener("change", (event) => {
    setLang((event.currentTarget as HTMLSelectElement).value as Lang);
    refreshThemeAffordance();
    void fillDevices();
  });
  // A choice made here is the same preference the pre-join preview reads.
  byId<HTMLSelectElement>("set-mic").addEventListener("change", (event) => {
    setPreferred("audioinput", (event.currentTarget as HTMLSelectElement).value);
  });
  byId<HTMLSelectElement>("set-cam").addEventListener("change", (event) => {
    setPreferred("videoinput", (event.currentTarget as HTMLSelectElement).value);
  });
  byId("b-settings-back").addEventListener("click", () => goBack());
  setText("about-line", `${PRODUCT_NAME} · ${PRODUCT_CODENAME}`);
}

export function openSettings(): void {
  byId<HTMLSelectElement>("set-theme").value = getTheme();
  byId<HTMLSelectElement>("set-lang").value = getLang();
  showView("view-settings");
  void fillDevices();
}

async function fillDevices(): Promise<void> {
  await fillDeviceSelect(byId<HTMLSelectElement>("set-mic"), "audioinput");
  await fillDeviceSelect(byId<HTMLSelectElement>("set-cam"), "videoinput");
}
