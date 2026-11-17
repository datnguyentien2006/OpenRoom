// The smallest useful DOM layer: lookups, element construction, view switching.
//
// No framework (ADR-0013): these helpers are what the components are built
// from. `h()` sets properties rather than attributes when a property exists, so
// `hidden`, `disabled` and event handlers behave as expected.

export function byId<T extends HTMLElement = HTMLElement>(id: string): T {
  const node = document.getElementById(id);
  if (!node) throw new Error(`missing #${id}`);
  return node as T;
}

export const $ = byId;

type Props = Record<string, unknown>;
type Child = Node | string | number | null | undefined | false;

export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props?: Props,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value === null || value === undefined || value === false) continue;
      if (key === "class") node.className = String(value);
      else if (key === "text") node.textContent = String(value);
      else if (key === "dataset") Object.assign(node.dataset, value as object);
      else if (key.startsWith("on") && typeof value === "function") {
        node.addEventListener(key.slice(2).toLowerCase(), value as EventListener);
      } else if (key in node) {
        (node as unknown as Record<string, unknown>)[key] = value;
      } else {
        node.setAttribute(key, String(value));
      }
    }
  }
  append(node, children);
  return node;
}

export function append(parent: Node, children: Child[]): void {
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    parent.appendChild(typeof child === "object" ? child : document.createTextNode(String(child)));
  }
}

export function clear(node: Element): void {
  node.replaceChildren();
}

export function setText(id: string, text: string): void {
  byId(id).textContent = text;
}

/** Show exactly one `.view` and nothing else. */
export function setView(activeId: string, allIds: readonly string[]): void {
  for (const id of allIds) byId(id).hidden = id !== activeId;
}

/** Error slots are `<p hidden>`; null hides, a string shows. */
export function setError(id: string, message: string | null): void {
  const node = byId(id);
  node.hidden = message === null;
  if (message !== null) node.textContent = message;
}
