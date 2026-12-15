// The app shell: one column, a header and the current screen.
import { signal } from "@preact/signals";

/** The path the app shows; the screens arrive with their rows. */
export const route = signal(location.pathname);

addEventListener("popstate", () => (route.value = location.pathname));

export function navigate(path: string): void {
  history.pushState(null, "", path);
  route.value = path;
}

function Macs() {
  return (
    <section class="screen" aria-labelledby="macs-title">
      <h1 id="macs-title" class="title">Macs</h1>
      <div class="empty">
        <p class="empty-lead">No Macs yet</p>
        <p class="empty-body">On your Mac, open Baaz › Settings › Devices and choose Pair a phone.</p>
      </div>
    </section>
  );
}

export function App() {
  return (
    <div class="app">
      <header class="bar">
        <span class="brand">Baaz</span>
      </header>
      <main class="main">{route.value === "/" ? <Macs /> : <Macs />}</main>
    </div>
  );
}
