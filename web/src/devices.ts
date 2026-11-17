// Input/output device choice, remembered per browser.
//
// Labels are only populated once the page holds a capture permission, so the
// selects are filled after the pre-join preview succeeds; without labels the
// options still work and fall back to a positional name.

import { h } from "./dom";
import { t } from "./i18n";

export type DeviceKind = "audioinput" | "videoinput" | "audiooutput";

const KEYS: Record<DeviceKind, string> = {
  audioinput: "zr.mic",
  videoinput: "zr.cam",
  audiooutput: "zr.speaker",
};

export function getPreferred(kind: DeviceKind): string | undefined {
  try {
    return localStorage.getItem(KEYS[kind]) ?? undefined;
  } catch {
    return undefined;
  }
}

export function setPreferred(kind: DeviceKind, deviceId: string): void {
  try {
    if (deviceId) localStorage.setItem(KEYS[kind], deviceId);
    else localStorage.removeItem(KEYS[kind]);
  } catch {
    /* best effort */
  }
}

export async function listDevices(kind: DeviceKind): Promise<MediaDeviceInfo[]> {
  if (!navigator.mediaDevices?.enumerateDevices) return [];
  try {
    const all = await navigator.mediaDevices.enumerateDevices();
    return all.filter((d) => d.kind === kind);
  } catch {
    return [];
  }
}

/** Fill a `<select>` with the default option plus every device of `kind`. */
export async function fillDeviceSelect(
  select: HTMLSelectElement,
  kind: DeviceKind,
  preferred = getPreferred(kind),
): Promise<void> {
  const devices = await listDevices(kind);
  const options = [
    h("option", { value: "", text: t("common.defaultDevice") }),
    ...devices.map((device, index) =>
      h("option", {
        value: device.deviceId,
        text: device.label || `${device.kind} ${index + 1}`,
      }),
    ),
  ];
  select.replaceChildren(...options);
  const known = preferred && devices.some((d) => d.deviceId === preferred);
  select.value = known ? preferred : "";
}
