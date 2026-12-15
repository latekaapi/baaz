import { render } from "preact";
import { App } from "./app";
import "./tokens.css";
import "./app.css";

render(<App />, document.getElementById("app")!);

if ("serviceWorker" in navigator && import.meta.env.PROD) {
  void navigator.serviceWorker.register("/sw.js", { type: "module", scope: "/" });
}
