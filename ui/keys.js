// Runs in every page and in the interface. Sends shortcut names only.
(() => {
  const send = window.ipc.postMessage.bind(window.ipc);
  const ctrl = {
    t: "new_tab", w: "close_tab", l: "address", d: "bookmark", h: "history", j: "downloads", f: "find",
    tab: "next_tab", pagedown: "next_tab", pageup: "prev_tab", 9: "last_tab",
    "+": "zoom_in", "=": "zoom_in", "-": "zoom_out", 0: "zoom_reset",
  };
  const ctrlShift = {
    t: "reopen_tab", n: "private_window", p: "private_tab", delete: "clear_data", b: "bookmark_bar", o: "bookmarks", x: "extensions",
    tab: "prev_tab", "+": "zoom_in",
  };
  for (let n = 1; n < 9; n++) ctrl[n] = "tab_" + n;
  // Clicking one half of a split view makes it the active tab.
  window.addEventListener("pointerdown", (e) => e.isTrusted && !window.ALEYO_UI && send("pane"), true);
  window.addEventListener("keydown", (e) => {
    if (!e.isTrusted) return;
    const key = e.code === "Tab" ? "tab" : e.key.toLowerCase();
    let name;
    if ((navigator.platform.startsWith("Mac") ? e.metaKey : e.ctrlKey) && !e.altKey) name = (e.shiftKey ? ctrlShift : ctrl)[key];
    else if (key === "f6" || (e.altKey && !e.ctrlKey && key === "d")) name = "address";
    if (e.key === "F11" && window.ALEYO_UI) name = "fullscreen";
    if (!name) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    send(window.ALEYO_UI ? JSON.stringify({ cmd: "key", name }) : name);
  }, true);
})();
