// Starts the page, which is all WebAssembly (studio/ in the repository).
import init from "./studio.js";

init({ module_or_path: new URL("studio_bg.wasm", import.meta.url) }).catch((e) => {
  document.body.textContent = `hilspy studio cannot start: ${e}`;
});
