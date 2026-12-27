// Runs in every page and frame. While a video is full screen, shows a small
// button that changes how it fills the screen: as the site shows it, cropped to
// fill the whole screen, or stretched to it. Changes nothing until pressed.
(() => {
  if (window.ALEYO_UI || window.__aleyoFit) return;
  window.__aleyoFit = true;
  const modes = [["Fit", ""], ["Fill screen", "cover"], ["Stretch", "fill"]];
  let mode = 0, button = null, label = null, hideTimer = 0;

  const style = document.createElement("style");
  style.textContent = `
    [data-aleyo-fit] video, video[data-aleyo-fit] {
      width: 100vw !important; height: 100vh !important; max-width: none !important; max-height: none !important;
      left: 0 !important; top: 0 !important; transform: none !important; }
    [data-aleyo-fit=cover] video, video[data-aleyo-fit=cover] { object-fit: cover !important; }
    [data-aleyo-fit=fill] video, video[data-aleyo-fit=fill] { object-fit: fill !important; }`;

  function holder() {
    const full = document.fullscreenElement;
    return full && (full.tagName === "VIDEO" || full.querySelector("video")) ? full : null;
  }

  function apply() {
    const full = holder();
    document.querySelectorAll("[data-aleyo-fit]").forEach((e) => e !== full && e.removeAttribute("data-aleyo-fit"));
    if (!full) return;
    if (!style.isConnected) (document.head || document.documentElement).append(style);
    if (modes[mode][1]) full.setAttribute("data-aleyo-fit", modes[mode][1]);
    else full.removeAttribute("data-aleyo-fit");
    if (label) label.textContent = modes[mode][0];
  }

  function show() {
    if (!button) return;
    button.style.opacity = "1";
    clearTimeout(hideTimer);
    hideTimer = setTimeout(() => button && (button.style.opacity = "0"), 3000);
  }

  function makeButton(full) {
    // A video element shown full screen by itself has no room for a button.
    if (full.tagName === "VIDEO") return;
    const host = document.createElement("div");
    host.style.cssText = "all: initial; position: fixed; top: 16px; right: 16px; z-index: 2147483647; transition: opacity .3s;";
    const root = host.attachShadow({ mode: "closed" });
    const b = document.createElement("button");
    b.style.cssText = "font: 600 14px/1 system-ui, sans-serif; color: #fff; background: rgb(0 0 0 / .55); border: 1px solid rgb(255 255 255 / .35); border-radius: 99px; padding: 10px 16px; cursor: pointer;";
    b.title = "How the video fills the screen";
    b.textContent = modes[mode][0];
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      mode = (mode + 1) % modes.length;
      apply();
      show();
    });
    root.append(b);
    full.append(host);
    button = host;
    label = b;
  }

  document.addEventListener("fullscreenchange", () => {
    button?.remove();
    button = label = null;
    const full = holder();
    if (full) {
      makeButton(full);
      show();
    }
    apply();
    // On Android, tells Aleyo the video's shape so the phone can turn for it.
    // A frame that holds no video, such as the page around an embedded player, stays quiet.
    const video = full && (full.tagName === "VIDEO" ? full : full.querySelector("video"));
    if (video || !document.fullscreenElement) {
      try { browser.runtime.sendNativeMessage("aleyo", { wide: !!video && video.videoWidth >= video.videoHeight }); } catch {}
    }
  }, true);
  for (const kind of ["mousemove", "pointerdown", "touchstart"]) document.addEventListener(kind, () => document.fullscreenElement && show(), { passive: true, capture: true });
})();
