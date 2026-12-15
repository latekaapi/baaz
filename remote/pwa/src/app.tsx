// The app shell: one column, a header and the current screen.
import { useEffect } from "preact/hooks";
import { loadPairings, route } from "./model";
import { Macs } from "./screens/macs";
import { Pair } from "./screens/pair";

export { navigate, route } from "./model";

function Screen() {
  const path = route.value;
  if (path === "/pair") return <Pair />;
  return <Macs />;
}

export function App() {
  useEffect(() => void loadPairings(), []);
  return (
    <div class="app">
      <header class="bar">
        <span class="brand">Baaz</span>
      </header>
      <main class="main">
        <Screen />
      </main>
    </div>
  );
}
