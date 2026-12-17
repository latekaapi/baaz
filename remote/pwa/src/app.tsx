// The app shell: one column, a header and the current screen.
import { useEffect } from "preact/hooks";
import { loadPairings, navigate, route } from "./model";
import { Diff } from "./screens/diff";
import { Inbox } from "./screens/inbox";
import { Macs } from "./screens/macs";
import { NewSession } from "./screens/new";
import { Pair } from "./screens/pair";
import { ProjectScreen } from "./screens/project";
import { Sessions } from "./screens/sessions";
import { Toast } from "./screens/manage";
import { Session } from "./screens/session";

export { navigate, route } from "./model";

function Screen() {
  const path = route.value;
  if (path === "/pair") return <Pair />;
  if (path === "/macs") return <Macs />;
  if (path === "/sessions") return <Sessions />;
  const project = /^\/p\/([^/]+)\/([^/]+)$/.exec(path);
  if (project) return <ProjectScreen key={path} pairId={project[1]!} projectId={decodeURIComponent(project[2]!)} />;
  if (path === "/new") return <NewSession />;
  const diff = /^\/s\/([^/]+)\/([^/]+)\/diff$/.exec(path);
  if (diff) return <Diff key={path} pairId={diff[1]!} sid={decodeURIComponent(diff[2]!)} />;
  const session = /^\/s\/([^/]+)\/([^/]+)$/.exec(path);
  if (session) return <Session key={path} pairId={session[1]!} sid={decodeURIComponent(session[2]!)} />;
  return <Inbox />;
}

export function App() {
  useEffect(() => void loadPairings(), []);
  return (
    <div class="app">
      <header class="bar">
        <span class="brand">Baaz</span>
        <nav class="tabs" aria-label="Screens">
          {(
            [
              ["/", "Inbox"],
              ["/sessions", "Sessions"],
              ["/macs", "Macs"],
            ] as const
          ).map(([path, label]) => (
            <a
              key={path}
              class="tab"
              href={path}
              aria-current={route.value === path ? "page" : undefined}
              onClick={(e) => {
                e.preventDefault();
                navigate(path);
              }}
            >
              {label}
            </a>
          ))}
        </nav>
      </header>
      <main class="main">
        <Screen />
      </main>
      <Toast />
    </div>
  );
}
