import { invoke } from "@tauri-apps/api/core";
import { mount } from "svelte";
import App from "./App.svelte";
import "@fontsource/chivo-mono/latin-400.css";
import "@fontsource/chivo-mono/latin-500.css";
import "@fontsource/chivo-mono/latin-800.css";
import "./style.css";

window.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !event.defaultPrevented) void invoke("dismiss");
});

const pointerArrivals = ["pointerover", "pointermove", "pointerdown"] as const;

function reportPointer() {
  for (const kind of pointerArrivals) window.removeEventListener(kind, reportPointer);
  void invoke("pointer_entered");
}

for (const kind of pointerArrivals) window.addEventListener(kind, reportPointer);

mount(App, { target: document.getElementById("app")! });
